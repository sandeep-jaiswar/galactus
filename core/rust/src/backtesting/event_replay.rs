//! Event Replay Engine
//!
//! Replays historical market events in strict event-time order.
//! Guarantees:
//! - No future leakage
//! - Deterministic sequencing
//! - Late-event handling (re-computation triggers)

use crate::data::CanonicalEvent;
use chrono::{DateTime, Utc};
use std::collections::VecDeque;

/// Controls the replay clock
#[derive(Debug, Clone, Copy)]
pub enum ReplaySpeed {
    /// Real-time (1x)
    RealTime,
    /// Accelerated (10x)
    Fast10x,
    /// Accelerated (100x)
    Fast100x,
}

impl ReplaySpeed {
    pub fn multiplier(&self) -> f64 {
        match self {
            ReplaySpeed::RealTime => 1.0,
            ReplaySpeed::Fast10x => 10.0,
            ReplaySpeed::Fast100x => 100.0,
        }
    }
}

/// Manages event replay with strict ordering guarantees
pub struct EventReplayEngine {
    /// All historical events in event-time order
    events: Vec<CanonicalEvent>,

    /// Current position in the event stream
    current_index: usize,

    /// Current event-time
    current_time: DateTime<Utc>,

    /// Configuration
    speed: ReplaySpeed,

    /// Events that arrived late (after current_time)
    late_events: VecDeque<CanonicalEvent>,

    /// Whether late events should trigger re-computation
    trigger_recompute_on_late_events: bool,
}

impl EventReplayEngine {
    /// Create a new replay engine
    ///
    /// The replay clock starts at the first event's time. With no events it
    /// starts at the Unix epoch, so identical inputs always produce the same
    /// clock. Use [`EventReplayEngine::with_start_time`] to choose the start.
    pub fn new(events: Vec<CanonicalEvent>, speed: ReplaySpeed) -> Self {
        Self::build(events, speed, None)
    }

    /// Create a replay engine whose clock starts at `start_time`
    pub fn with_start_time(
        events: Vec<CanonicalEvent>,
        speed: ReplaySpeed,
        start_time: DateTime<Utc>,
    ) -> Self {
        Self::build(events, speed, Some(start_time))
    }

    fn build(
        mut events: Vec<CanonicalEvent>,
        speed: ReplaySpeed,
        start_time: Option<DateTime<Utc>>,
    ) -> Self {
        // Events must be sorted by event-time
        events.sort_by_key(|a| a.event_time);

        let current_time = start_time
            .or_else(|| events.first().map(|e| e.event_time))
            .unwrap_or(DateTime::<Utc>::UNIX_EPOCH);

        EventReplayEngine {
            events,
            current_index: 0,
            current_time,
            speed,
            late_events: VecDeque::new(),
            trigger_recompute_on_late_events: true,
        }
    }

    /// Get the next batch of events that should be processed at this time
    ///
    /// Returns every historical and injected event with
    /// `event_time <= current_time`, merged in event-time order. At equal
    /// times, historical events come before injected ones. Injected events
    /// that are still in the future stay queued.
    pub fn get_next_events(&mut self) -> Vec<CanonicalEvent> {
        let mut result = Vec::new();

        // On-time historical events (already sorted)
        while self.current_index < self.events.len() {
            let event = &self.events[self.current_index];
            if event.event_time <= self.current_time {
                result.push(event.clone());
                self.current_index += 1;
            } else {
                break;
            }
        }

        // Every injected event that is now due, keeping future ones queued
        let current_time = self.current_time;
        let (due, pending): (VecDeque<_>, VecDeque<_>) = self
            .late_events
            .drain(..)
            .partition(|e| e.event_time <= current_time);
        self.late_events = pending;
        result.extend(due);

        // Stable sort keeps historical-before-injected order at equal times
        result.sort_by_key(|e| e.event_time);
        result
    }

    /// Advance the replay clock by one interval
    /// Returns the new current time. Very large intervals saturate at the
    /// latest time chrono can represent instead of overflowing.
    pub fn advance_time(&mut self, interval_seconds: u64) -> DateTime<Utc> {
        let multiplied_seconds = (interval_seconds as f64 * self.speed.multiplier()) as u64;
        let step = i64::try_from(multiplied_seconds)
            .ok()
            .and_then(chrono::Duration::try_seconds)
            .unwrap_or(chrono::Duration::MAX);
        self.current_time = self
            .current_time
            .checked_add_signed(step)
            .unwrap_or(DateTime::<Utc>::MAX_UTC);
        self.current_time
    }

    /// Manually inject a late event (e.g., from a data source with latency)
    /// Queues it for processing when the clock advances to its timestamp
    pub fn inject_late_event(&mut self, event: CanonicalEvent) {
        // Queue late event for processing when clock advances to its timestamp
        self.late_events.push_back(event);
    }

    /// Check if there are late events pending recomputation
    pub fn has_pending_recompute(&self) -> bool {
        !self.late_events.is_empty() && self.trigger_recompute_on_late_events
    }

    /// Get the current event-time
    pub fn current_time(&self) -> DateTime<Utc> {
        self.current_time
    }

    /// Get the current position in the event stream
    pub fn current_index(&self) -> usize {
        self.current_index
    }

    /// Is the replay complete?
    pub fn is_complete(&self) -> bool {
        self.current_index >= self.events.len() && self.late_events.is_empty()
    }

    /// Get progress as a percentage (0.0 to 1.0)
    pub fn progress(&self) -> f64 {
        if self.events.is_empty() {
            return 1.0;
        }
        (self.current_index as f64 / self.events.len() as f64).min(1.0)
    }

    /// Get the number of events that have been replayed so far
    pub fn events_replayed(&self) -> usize {
        self.current_index
    }

    /// Get the total number of events
    pub fn total_events(&self) -> usize {
        self.events.len()
    }

    /// Check if we're in a stress period by analyzing event statistics
    ///
    /// Returns true if:
    /// - Volatility spike detected
    /// - Volume spike detected
    /// - OI decay anomaly
    pub fn is_stress_period(&self) -> bool {
        // This would need to analyze recent events
        // For now, placeholder implementation
        false
    }

    /// Get a window of recent events (up to N most recent)
    pub fn recent_events(&self, count: usize) -> Vec<&CanonicalEvent> {
        let start_index = self.current_index.saturating_sub(count);
        self.events[start_index..self.current_index]
            .iter()
            .collect()
    }

    /// Get the number of events between two timestamps
    pub fn event_count_between(&self, start: DateTime<Utc>, end: DateTime<Utc>) -> usize {
        self.events
            .iter()
            .filter(|e| e.event_time > start && e.event_time <= end)
            .count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_event_ordering() {
        let t1 = Utc::now();
        let t2 = t1 + chrono::Duration::seconds(10);
        let t3 = t2 + chrono::Duration::seconds(10);

        // Create events in reverse order
        let mut events = vec![
            CanonicalEvent {
                event_id: crate::data::EventId("e3".to_string()),
                event_type: crate::data::EventType::System,
                event_time: t3,
                source: crate::data::DataSource("Realtime".to_string()),
                instruments: vec![crate::data::Instrument("NIFTY".to_string())],
                payload: crate::data::EventPayload::NoOp,
                completeness: crate::data::Completeness::Complete,
                schema_version: crate::data::SchemaVersion("1".to_string()),
            },
            CanonicalEvent {
                event_id: crate::data::EventId("e1".to_string()),
                event_type: crate::data::EventType::System,
                event_time: t1,
                source: crate::data::DataSource("Realtime".to_string()),
                instruments: vec![crate::data::Instrument("NIFTY".to_string())],
                payload: crate::data::EventPayload::NoOp,
                completeness: crate::data::Completeness::Complete,
                schema_version: crate::data::SchemaVersion("1".to_string()),
            },
            CanonicalEvent {
                event_id: crate::data::EventId("e2".to_string()),
                event_type: crate::data::EventType::System,
                event_time: t2,
                source: crate::data::DataSource("Realtime".to_string()),
                instruments: vec![crate::data::Instrument("NIFTY".to_string())],
                payload: crate::data::EventPayload::NoOp,
                completeness: crate::data::Completeness::Complete,
                schema_version: crate::data::SchemaVersion("1".to_string()),
            },
        ];

        let engine = EventReplayEngine::new(events, ReplaySpeed::RealTime);

        // Events should be sorted
        for i in 0..engine.events.len() - 1 {
            assert!(engine.events[i].event_time <= engine.events[i + 1].event_time);
        }
    }

    fn event_at(id: &str, time: DateTime<Utc>) -> CanonicalEvent {
        CanonicalEvent {
            event_id: crate::data::EventId(id.to_string()),
            event_type: crate::data::EventType::System,
            event_time: time,
            source: crate::data::DataSource("Realtime".to_string()),
            instruments: vec![crate::data::Instrument("NIFTY".to_string())],
            payload: crate::data::EventPayload::NoOp,
            completeness: crate::data::Completeness::Complete,
            schema_version: crate::data::SchemaVersion("1".to_string()),
        }
    }

    fn ids(events: &[CanonicalEvent]) -> Vec<String> {
        events.iter().map(|e| e.event_id.0.clone()).collect()
    }

    #[test]
    fn test_empty_replay_clock_is_deterministic() {
        let a = EventReplayEngine::new(vec![], ReplaySpeed::RealTime);
        let b = EventReplayEngine::new(vec![], ReplaySpeed::RealTime);
        assert_eq!(a.current_time(), b.current_time());
        assert_eq!(a.current_time(), DateTime::<Utc>::UNIX_EPOCH);

        let start = DateTime::<Utc>::UNIX_EPOCH + chrono::Duration::days(1);
        let c = EventReplayEngine::with_start_time(vec![], ReplaySpeed::RealTime, start);
        assert_eq!(c.current_time(), start);
    }

    #[test]
    fn test_injected_events_merge_in_time_order() {
        let t0 = DateTime::<Utc>::UNIX_EPOCH;
        let t5 = t0 + chrono::Duration::seconds(5);
        let t10 = t0 + chrono::Duration::seconds(10);
        let mut engine = EventReplayEngine::new(
            vec![event_at("h0", t0), event_at("h10", t10)],
            ReplaySpeed::RealTime,
        );
        engine.advance_time(10);
        engine.inject_late_event(event_at("late5", t5));

        assert_eq!(ids(&engine.get_next_events()), vec!["h0", "late5", "h10"]);
    }

    #[test]
    fn test_future_injection_does_not_block_due_events() {
        let t0 = DateTime::<Utc>::UNIX_EPOCH;
        let mut engine = EventReplayEngine::new(vec![event_at("h0", t0)], ReplaySpeed::RealTime);
        engine.advance_time(10);
        engine.inject_late_event(event_at("future20", t0 + chrono::Duration::seconds(20)));
        engine.inject_late_event(event_at("due5", t0 + chrono::Duration::seconds(5)));

        assert_eq!(ids(&engine.get_next_events()), vec!["h0", "due5"]);
        assert!(engine.has_pending_recompute());

        engine.advance_time(10);
        assert_eq!(ids(&engine.get_next_events()), vec!["future20"]);
        assert!(engine.is_complete());
    }

    #[test]
    fn test_advance_time_saturates() {
        let mut engine = EventReplayEngine::new(vec![], ReplaySpeed::Fast100x);
        assert_eq!(engine.advance_time(u64::MAX), DateTime::<Utc>::MAX_UTC);
    }

    #[test]
    fn test_replay_progress() {
        let t1 = Utc::now();
        let events = vec![
            CanonicalEvent {
                event_id: crate::data::EventId("e1".to_string()),
                event_type: crate::data::EventType::System,
                event_time: t1,
                source: crate::data::DataSource("Realtime".to_string()),
                instruments: vec![crate::data::Instrument("NIFTY".to_string())],
                payload: crate::data::EventPayload::NoOp,
                completeness: crate::data::Completeness::Complete,
                schema_version: crate::data::SchemaVersion("1".to_string()),
            },
            CanonicalEvent {
                event_id: crate::data::EventId("e2".to_string()),
                event_type: crate::data::EventType::System,
                event_time: t1 + chrono::Duration::seconds(10),
                source: crate::data::DataSource("Realtime".to_string()),
                instruments: vec![crate::data::Instrument("NIFTY".to_string())],
                payload: crate::data::EventPayload::NoOp,
                completeness: crate::data::Completeness::Complete,
                schema_version: crate::data::SchemaVersion("1".to_string()),
            },
        ];

        let mut engine = EventReplayEngine::new(events, ReplaySpeed::RealTime);

        assert_eq!(engine.progress(), 0.0);
        engine.advance_time(1);
        let next = engine.get_next_events();
        assert!(!next.is_empty());
        assert!(engine.progress() > 0.0);
    }
}
