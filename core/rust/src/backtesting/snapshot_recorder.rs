//! Snapshot Recorder
//!
//! Captures frozen inference snapshots at each evaluation tick.
//! Snapshots are immutable, append-only, and replayable.

use crate::backtesting::types::*;
use chrono::{DateTime, Utc};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::{Mutex, MutexGuard};

/// Ledger state shared by every handle of a recorder
///
/// The active flag, the snapshots and the sequence bookkeeping sit under one
/// lock, so a freeze through any clone stops later writes through all of them.
struct LedgerState {
    /// Immutable ledger of snapshots
    snapshots: Vec<InferenceSnapshot>,

    /// Next candidate for a generated sequence number
    next_sequence: EventSequenceNumber,

    /// Every sequence number already in the ledger
    used_sequences: HashSet<EventSequenceNumber>,

    /// Whether recording is active
    is_active: bool,
}

/// Records inference snapshots (immutable, append-only ledger)
///
/// Sequence numbers: `event_sequence == 0` means "not set", and the recorder
/// assigns the next free number, starting at 1 and skipping any number already
/// used. A non-zero `event_sequence` is kept as given and must be unique.
pub struct SnapshotRecorder {
    state: Arc<Mutex<LedgerState>>,
}

impl SnapshotRecorder {
    /// Create a new snapshot recorder
    pub fn new() -> Self {
        SnapshotRecorder {
            state: Arc::new(Mutex::new(LedgerState {
                snapshots: Vec::new(),
                next_sequence: 1,
                used_sequences: HashSet::new(),
                is_active: true,
            })),
        }
    }

    fn lock(&self) -> MutexGuard<'_, LedgerState> {
        self.state.lock().unwrap()
    }

    /// Record a new snapshot (append-only)
    ///
    /// Does nothing once the recorder is frozen.
    /// Panics if the snapshot ID or an explicit sequence number is already
    /// in the ledger (snapshots and event identities must stay unique).
    pub fn record_snapshot(&self, mut snapshot: InferenceSnapshot) {
        let mut state = self.lock();

        if !state.is_active {
            return;
        }

        // Verify uniqueness
        if state
            .snapshots
            .iter()
            .any(|s| s.snapshot_id == snapshot.snapshot_id)
        {
            panic!(
                "Duplicate snapshot ID: {}. Snapshots must be immutable.",
                snapshot.snapshot_id
            );
        }

        if snapshot.event_sequence == 0 {
            // Generate the next sequence number not already taken
            while state.used_sequences.contains(&state.next_sequence) {
                state.next_sequence += 1;
            }
            snapshot.event_sequence = state.next_sequence;
            state.next_sequence += 1;
        } else if state.used_sequences.contains(&snapshot.event_sequence) {
            panic!(
                "Duplicate event sequence: {}. Event identities must be unique.",
                snapshot.event_sequence
            );
        }
        state.used_sequences.insert(snapshot.event_sequence);

        // Record the timestamp
        snapshot.record_timestamp = Utc::now();

        state.snapshots.push(snapshot);
    }

    /// Get all recorded snapshots
    pub fn get_all_snapshots(&self) -> Vec<InferenceSnapshot> {
        self.lock().snapshots.clone()
    }

    /// Get snapshots for a specific instrument
    pub fn get_instrument_snapshots(&self, instrument: &str) -> Vec<InferenceSnapshot> {
        self.lock()
            .snapshots
            .iter()
            .filter(|s| s.instrument == instrument)
            .cloned()
            .collect()
    }

    /// Get the most recent snapshot for an instrument
    pub fn get_latest_snapshot(&self, instrument: &str) -> Option<InferenceSnapshot> {
        self.lock()
            .snapshots
            .iter()
            .rfind(|s| s.instrument == instrument)
            .cloned()
    }

    /// Get snapshots in a time window
    pub fn get_snapshots_in_window(
        &self,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
    ) -> Vec<InferenceSnapshot> {
        self.lock()
            .snapshots
            .iter()
            .filter(|s| s.event_timestamp >= start && s.event_timestamp <= end)
            .cloned()
            .collect()
    }

    /// Get the number of recorded snapshots
    pub fn snapshot_count(&self) -> usize {
        self.lock().snapshots.len()
    }

    /// Freeze the recorder (no more snapshots can be added through any clone)
    pub fn freeze(&self) {
        self.lock().is_active = false;
    }

    /// Is the recorder active?
    pub fn is_active(&self) -> bool {
        self.lock().is_active
    }

    /// Get snapshots where Galactus was silenced
    pub fn get_silenced_snapshots(&self) -> Vec<InferenceSnapshot> {
        self.lock()
            .snapshots
            .iter()
            .filter(|s| s.silenced)
            .cloned()
            .collect()
    }

    /// Get snapshots where kill-switch was triggered
    pub fn get_kill_switch_snapshots(&self) -> Vec<InferenceSnapshot> {
        self.lock()
            .snapshots
            .iter()
            .filter(|s| s.kill_switch_status.is_triggered())
            .cloned()
            .collect()
    }

    /// Get snapshots with high confidence (> threshold)
    pub fn get_high_confidence_snapshots(&self, threshold: f64) -> Vec<InferenceSnapshot> {
        self.lock()
            .snapshots
            .iter()
            .filter(|s| s.overall_confidence > threshold)
            .cloned()
            .collect()
    }

    /// Get snapshot by ID
    pub fn get_snapshot_by_id(&self, snapshot_id: &str) -> Option<InferenceSnapshot> {
        self.lock()
            .snapshots
            .iter()
            .find(|s| s.snapshot_id == snapshot_id)
            .cloned()
    }

    /// Export snapshots as JSON
    pub fn export_as_json(&self) -> Result<String, serde_json::Error> {
        let state = self.lock();
        serde_json::to_string_pretty(&state.snapshots)
    }

    /// Export snapshots as JSONL (one per line, for streaming)
    pub fn export_as_jsonl(&self) -> Result<String, serde_json::Error> {
        let state = self.lock();
        let lines: Result<Vec<_>, _> = state.snapshots.iter().map(serde_json::to_string).collect();

        Ok(lines?.join("\n"))
    }

    /// Get statistics about the recorded snapshots
    pub fn get_statistics(&self) -> SnapshotStatistics {
        let state = self.lock();
        let snapshots = &state.snapshots;

        let total = snapshots.len() as u64;
        let silenced = snapshots.iter().filter(|s| s.silenced).count() as u64;
        let kill_switch_triggered = snapshots
            .iter()
            .filter(|s| s.kill_switch_status.is_triggered())
            .count() as u64;

        let avg_confidence = if !snapshots.is_empty() {
            snapshots.iter().map(|s| s.overall_confidence).sum::<f64>() / snapshots.len() as f64
        } else {
            0.0
        };

        let high_confidence = snapshots
            .iter()
            .filter(|s| s.overall_confidence > 0.8)
            .count() as u64;

        SnapshotStatistics {
            total_snapshots: total,
            silenced_count: silenced,
            kill_switch_triggered_count: kill_switch_triggered,
            average_confidence: avg_confidence,
            high_confidence_count: high_confidence,
        }
    }

    /// Get regime transitions (changes in regime classification)
    ///
    /// Each instrument's previous regime is tracked separately, so snapshots
    /// of different instruments never count as a transition.
    pub fn get_regime_transitions(&self) -> Vec<RegimeTransition> {
        let state = self.lock();
        let mut transitions = Vec::new();

        let mut last_regime: HashMap<&str, &str> = HashMap::new();

        for snapshot in state.snapshots.iter() {
            let current_regime = snapshot.regime.classification.as_str();

            if let Some(prev) = last_regime.insert(snapshot.instrument.as_str(), current_regime) {
                if prev != current_regime {
                    transitions.push(RegimeTransition {
                        instrument: snapshot.instrument.clone(),
                        timestamp: snapshot.event_timestamp,
                        event_sequence: snapshot.event_sequence,
                        from_regime: prev.to_string(),
                        to_regime: current_regime.to_string(),
                        confidence: snapshot.regime.confidence,
                    });
                }
            }
        }

        transitions
    }
}

impl Default for SnapshotRecorder {
    fn default() -> Self {
        Self::new()
    }
}

impl Clone for SnapshotRecorder {
    /// Clones share one ledger, including its frozen state
    fn clone(&self) -> Self {
        SnapshotRecorder {
            state: Arc::clone(&self.state),
        }
    }
}

/// Statistics about recorded snapshots
#[derive(Debug, Clone)]
pub struct SnapshotStatistics {
    pub total_snapshots: u64,
    pub silenced_count: u64,
    pub kill_switch_triggered_count: u64,
    pub average_confidence: f64,
    pub high_confidence_count: u64,
}

/// A regime transition event
#[derive(Debug, Clone)]
pub struct RegimeTransition {
    pub instrument: String,
    pub timestamp: DateTime<Utc>,
    pub event_sequence: EventSequenceNumber,
    pub from_regime: String,
    pub to_regime: String,
    pub confidence: f64,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create_test_snapshot(id: &str, instrument: &str, regime: &str) -> InferenceSnapshot {
        InferenceSnapshot {
            snapshot_id: id.to_string(),
            event_timestamp: Utc::now(),
            event_sequence: 0,
            record_timestamp: Utc::now(),
            instrument: instrument.to_string(),
            regime: RegimeSnapshot {
                classification: regime.to_string(),
                confidence: 0.9,
                supporting_signals: vec![],
                conflicting_signals: vec![],
                time_in_regime: 0,
            },
            capital_pressure: PressureSnapshot {
                detected: false,
                intensity: 0.0,
                confidence: 0.8,
                sources: vec![],
                false_positive_rate: 0.05,
            },
            forced_flow: ForcedFlowSnapshot {
                estimated_magnitude: 0.0,
                confidence: 0.7,
                primary_driver: None,
                estimated_duration_minutes: None,
            },
            liquidity: LiquiditySnapshot {
                bid_ask_spread: 10.0,
                depth: 500.0,
                quality: "normal".to_string(),
                market_impact_time: 5.0,
            },
            overall_confidence: 0.85,
            stability_indicator: 0.9,
            silenced: false,
            kill_switch_status: KillSwitchStatus::Active,
            data_quality: DataQualitySnapshot {
                missing_sources: vec![],
                staleness_warnings: vec![],
                validation_failures: vec![],
                quality_score: 1.0,
            },
        }
    }

    #[test]
    fn test_snapshot_uniqueness() {
        let recorder = SnapshotRecorder::new();
        let snapshot = create_test_snapshot("snap1", "NIFTY", "Normal");
        recorder.record_snapshot(snapshot.clone());

        // Attempting to record duplicate should panic
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            recorder.record_snapshot(snapshot);
        }));

        assert!(result.is_err());
    }

    #[test]
    fn test_filter_by_instrument() {
        let recorder = SnapshotRecorder::new();
        recorder.record_snapshot(create_test_snapshot("snap1", "NIFTY", "Normal"));
        recorder.record_snapshot(create_test_snapshot("snap2", "BANKNIFTY", "Normal"));
        recorder.record_snapshot(create_test_snapshot("snap3", "NIFTY", "Stress"));

        let nifty = recorder.get_instrument_snapshots("NIFTY");
        assert_eq!(nifty.len(), 2);
    }

    #[test]
    fn test_regime_transitions() {
        let recorder = SnapshotRecorder::new();
        recorder.record_snapshot(create_test_snapshot("snap1", "NIFTY", "Normal"));
        recorder.record_snapshot(create_test_snapshot("snap2", "NIFTY", "Normal"));
        recorder.record_snapshot(create_test_snapshot("snap3", "NIFTY", "Stress"));

        let transitions = recorder.get_regime_transitions();
        assert_eq!(transitions.len(), 1);
        assert_eq!(transitions[0].from_regime, "Normal");
        assert_eq!(transitions[0].to_regime, "Stress");
    }

    #[test]
    fn test_regime_transitions_per_instrument() {
        let recorder = SnapshotRecorder::new();
        recorder.record_snapshot(create_test_snapshot("snap1", "NIFTY", "Normal"));
        recorder.record_snapshot(create_test_snapshot("snap2", "BANKNIFTY", "Stress"));
        recorder.record_snapshot(create_test_snapshot("snap3", "NIFTY", "Normal"));
        assert!(recorder.get_regime_transitions().is_empty());

        recorder.record_snapshot(create_test_snapshot("snap4", "BANKNIFTY", "Normal"));
        let transitions = recorder.get_regime_transitions();
        assert_eq!(transitions.len(), 1);
        assert_eq!(transitions[0].instrument, "BANKNIFTY");
        assert_eq!(transitions[0].from_regime, "Stress");
        assert_eq!(transitions[0].to_regime, "Normal");
    }

    #[test]
    fn test_generated_sequences_skip_explicit_ones() {
        let recorder = SnapshotRecorder::new();
        let mut explicit = create_test_snapshot("snap1", "NIFTY", "Normal");
        explicit.event_sequence = 1;
        recorder.record_snapshot(explicit);
        recorder.record_snapshot(create_test_snapshot("snap2", "NIFTY", "Normal"));
        recorder.record_snapshot(create_test_snapshot("snap3", "NIFTY", "Normal"));

        let seqs: Vec<_> = recorder
            .get_all_snapshots()
            .iter()
            .map(|s| s.event_sequence)
            .collect();
        assert_eq!(seqs, vec![1, 2, 3]);

        let mut duplicate = create_test_snapshot("snap4", "NIFTY", "Normal");
        duplicate.event_sequence = 2;
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            recorder.record_snapshot(duplicate);
        }));
        assert!(result.is_err());
    }

    #[test]
    fn test_freeze_applies_to_every_clone() {
        let recorder = SnapshotRecorder::new();
        let clone = recorder.clone();
        recorder.freeze();

        assert!(!clone.is_active());
        clone.record_snapshot(create_test_snapshot("snap1", "NIFTY", "Normal"));
        assert_eq!(recorder.snapshot_count(), 0);
    }
}
