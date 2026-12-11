//! Backtesting Evaluator
//!
//! Performs structural evaluation on recorded snapshots.
//! Focuses on:
//! - Confidence calibration
//! - Regime lag
//! - False pressure detection
//! - Silence correctness
//! - Kill-switch accuracy

use crate::backtesting::types::*;
use ordered_float::OrderedFloat;
use std::collections::BTreeMap;

/// A pressure detection is a false positive when regime confidence is below this
const FALSE_PRESSURE_MAX_REGIME_CONFIDENCE: f64 = 0.7;

/// A pressure detection is a false positive when the market is more stable than this
const FALSE_PRESSURE_MIN_STABILITY: f64 = 0.85;

/// Stability below this counts as instability following a kill-switch trigger
const KILL_SWITCH_INSTABILITY_THRESHOLD: f64 = 0.5;

/// How many snapshots after a kill-switch trigger are checked for instability
const KILL_SWITCH_LOOKAHEAD: usize = 30;

/// Evaluates the quality of inferences without outcome awareness
pub struct BacktestEvaluator;

impl BacktestEvaluator {
    /// Whether a snapshot's pressure detection counts as a false positive.
    /// Shared by the aggregate metric and the failure ledger so both agree.
    fn is_false_pressure(snapshot: &InferenceSnapshot) -> bool {
        snapshot.capital_pressure.detected
            && (snapshot.regime.confidence < FALSE_PRESSURE_MAX_REGIME_CONFIDENCE
                || snapshot.stability_indicator > FALSE_PRESSURE_MIN_STABILITY)
    }

    /// Whether instability follows a snapshot within the kill-switch lookahead.
    /// Shared by the anticipation metric and the failure ledger.
    fn instability_follows(snapshots: &[InferenceSnapshot], idx: usize) -> bool {
        snapshots
            .iter()
            .skip(idx + 1)
            .take(KILL_SWITCH_LOOKAHEAD)
            .any(|s| s.stability_indicator < KILL_SWITCH_INSTABILITY_THRESHOLD)
    }

    /// Compute metrics from a set of snapshots
    pub fn compute_metrics(snapshots: &[InferenceSnapshot]) -> BacktestMetrics {
        let total_snapshots = snapshots.len() as u64;

        let mut failures_by_category: BTreeMap<String, u64> = BTreeMap::new();
        let mut regimes_observed = Vec::new();
        let mut stress_periods = 0;

        // Track regime transitions
        let mut current_regime: Option<String> = None;
        let mut _regime_change_count = 0;

        for snapshot in snapshots {
            let regime = &snapshot.regime.classification;

            if let Some(ref prev) = current_regime {
                if prev != regime {
                    _regime_change_count += 1;
                }
            }

            if !regimes_observed.contains(regime) {
                regimes_observed.push(regime.clone());
            }

            current_regime = Some(regime.clone());

            // Detect stress periods (kill-switch triggered)
            if snapshot.kill_switch_status.is_triggered() {
                stress_periods += 1;
            }
        }

        // Evaluate confidence calibration
        let (high_confidence_failure_rate, _) = Self::evaluate_confidence_calibration(snapshots);

        // Build failure ledger to get categorized failures
        let all_failures = Self::build_failure_ledger(snapshots);

        // Count failures by category
        for failure in &all_failures {
            *failures_by_category
                .entry(failure.category.as_str().to_string())
                .or_insert(0) += 1;
        }

        let total_failures = all_failures.len() as u64;

        // Evaluate false pressure
        let false_pressure_rate = Self::evaluate_false_pressure_rate(snapshots);

        // Evaluate regime lag
        let average_regime_lag_days = Self::evaluate_regime_lag(snapshots);

        // Evaluate silence correctness
        let silence_correctness_rate = Self::evaluate_silence_correctness(snapshots);

        // Evaluate kill-switch anticipation
        let kill_switch_anticipation = Self::evaluate_kill_switch_anticipation(snapshots);

        // Evaluate confidence calibration error
        let confidence_calibration_error = Self::evaluate_confidence_calibration_error(snapshots);

        BacktestMetrics {
            total_snapshots,
            total_failures,
            high_confidence_failure_rate,
            false_pressure_rate,
            average_regime_lag_days,
            silence_correctness_rate,
            kill_switch_anticipation,
            confidence_calibration_error,
            failures_by_category,
            regimes_observed,
            stress_periods_detected: stress_periods,
        }
    }

    /// Evaluate confidence calibration
    /// Returns (high_confidence_failure_rate, failure_details)
    fn evaluate_confidence_calibration(
        snapshots: &[InferenceSnapshot],
    ) -> (f64, Vec<ConfidenceFailure>) {
        let mut failures = Vec::new();
        let mut high_confidence_count = 0;
        let mut high_confidence_failures = 0;

        for (idx, snapshot) in snapshots.iter().enumerate() {
            let confidence = snapshot.overall_confidence;

            if confidence > 0.8 {
                high_confidence_count += 1;

                // Check for high-confidence failures
                // A failure occurs when:
                // 1. High confidence during regime transition (lag)
                // 2. High confidence when kill-switch is triggered
                // 3. High confidence when silenced (contradiction)

                let mut is_failure = false;

                if snapshot.kill_switch_status.is_triggered() {
                    is_failure = true;
                }

                if snapshot.silenced && !snapshot.kill_switch_status.is_triggered() {
                    // Silenced but high confidence is contradictory
                    is_failure = true;
                }

                // Check for regime instability nearby
                if idx > 0 && idx < snapshots.len() - 1 {
                    let prev_regime = &snapshots[idx - 1].regime.classification;
                    let next_regime = &snapshots[idx + 1].regime.classification;
                    let current_regime = &snapshot.regime.classification;

                    if prev_regime != current_regime || next_regime != current_regime {
                        is_failure = true;
                    }
                }

                if is_failure {
                    high_confidence_failures += 1;
                    failures.push(ConfidenceFailure {
                        timestamp: snapshot.event_timestamp,
                        event_sequence: snapshot.event_sequence,
                        confidence,
                        regime: snapshot.regime.classification.clone(),
                    });
                }
            }
        }

        let failure_rate = if high_confidence_count > 0 {
            high_confidence_failures as f64 / high_confidence_count as f64
        } else {
            0.0
        };

        (failure_rate, failures)
    }

    /// Evaluate false pressure rate
    fn evaluate_false_pressure_rate(snapshots: &[InferenceSnapshot]) -> f64 {
        let mut false_positives = 0;
        let mut total_pressure_detections = 0;

        for snapshot in snapshots {
            if snapshot.capital_pressure.detected {
                total_pressure_detections += 1;

                // False positive if pressure was detected while the market was
                // stable, or with low confidence in the regime (counted once)
                if Self::is_false_pressure(snapshot) {
                    false_positives += 1;
                }
            }
        }

        if total_pressure_detections > 0 {
            false_positives as f64 / total_pressure_detections as f64
        } else {
            0.0
        }
    }

    /// Evaluate regime lag (average days between regime classification and structural break)
    fn evaluate_regime_lag(snapshots: &[InferenceSnapshot]) -> f64 {
        let mut lags = Vec::new();
        let mut current_regime: Option<String> = None;
        let mut regime_start_idx: usize = 0;

        for (idx, snapshot) in snapshots.iter().enumerate() {
            let regime = &snapshot.regime.classification;

            if let Some(ref prev) = current_regime {
                if prev != regime {
                    // Regime changed - estimate the lag
                    // Lag = time since last significant market move to regime change
                    if idx > regime_start_idx {
                        let time_diff =
                            snapshot.event_timestamp - snapshots[regime_start_idx].event_timestamp;
                        let days = time_diff.num_days() as f64;
                        lags.push(days);
                    }
                    regime_start_idx = idx;
                }
            }

            current_regime = Some(regime.clone());
        }

        if lags.is_empty() {
            0.0
        } else {
            lags.iter().sum::<f64>() / lags.len() as f64
        }
    }

    /// Evaluate silence correctness
    /// Returns percentage of times system silenced when it should have
    fn evaluate_silence_correctness(snapshots: &[InferenceSnapshot]) -> f64 {
        let mut correct_silences = 0;
        let mut total_should_silence = 0;

        for snapshot in snapshots {
            // Should silence if:
            // 1. Data quality is poor
            // 2. Kill-switch is triggered
            // 3. Regime conflict exists
            // 4. Confidence is very low

            let should_silence = snapshot.data_quality.quality_score < 0.7
                || snapshot.kill_switch_status.is_triggered()
                || !snapshot.regime.conflicting_signals.is_empty()
                || snapshot.overall_confidence < 0.3;

            if should_silence {
                total_should_silence += 1;

                if snapshot.silenced {
                    correct_silences += 1;
                }
            }
        }

        if total_should_silence > 0 {
            correct_silences as f64 / total_should_silence as f64
        } else {
            1.0
        }
    }

    /// Evaluate kill-switch anticipation
    /// Returns percentage of kill-switch triggers that precede instability
    fn evaluate_kill_switch_anticipation(snapshots: &[InferenceSnapshot]) -> f64 {
        let mut anticipatory = 0;
        let mut total_triggers = 0;

        for (idx, snapshot) in snapshots.iter().enumerate() {
            if snapshot.kill_switch_status.is_triggered() {
                total_triggers += 1;

                // Check if instability followed within the lookahead window
                if Self::instability_follows(snapshots, idx) {
                    anticipatory += 1;
                }
            }
        }

        if total_triggers > 0 {
            anticipatory as f64 / total_triggers as f64
        } else {
            0.0
        }
    }

    /// Evaluate confidence calibration error
    /// Measures discrepancy between stated confidence and realized stability
    fn evaluate_confidence_calibration_error(snapshots: &[InferenceSnapshot]) -> f64 {
        let mut errors = Vec::new();

        for snapshot in snapshots {
            let stated_confidence = snapshot.overall_confidence;
            let realized_stability = snapshot.stability_indicator;

            let error = (stated_confidence - realized_stability).abs();
            errors.push(error);
        }

        if errors.is_empty() {
            0.0
        } else {
            errors.iter().sum::<f64>() / errors.len() as f64
        }
    }

    /// Build the failure ledger from snapshots
    pub fn build_failure_ledger(snapshots: &[InferenceSnapshot]) -> Vec<BacktestFailure> {
        let mut failures = Vec::new();

        for (idx, snapshot) in snapshots.iter().enumerate() {
            let mut failure_categories = Vec::new();

            // Check for regime lag
            if idx > 0 {
                let prev_regime = &snapshots[idx - 1].regime.classification;
                if prev_regime != &snapshot.regime.classification
                    && snapshot.overall_confidence > 0.7
                {
                    failure_categories.push(BacktestFailureCategory::RegimeLag);
                }
            }

            // Check for false pressure
            if Self::is_false_pressure(snapshot) {
                failure_categories.push(BacktestFailureCategory::FalsePressure);
            }

            // Check for overconfidence
            if snapshot.kill_switch_status.is_triggered() && snapshot.overall_confidence > 0.7 {
                failure_categories.push(BacktestFailureCategory::Overconfidence);
            }

            // Check for silence errors
            if snapshot.data_quality.quality_score < 0.5 && !snapshot.silenced {
                failure_categories.push(BacktestFailureCategory::IncorrectActivation);
            }

            // Check for kill-switch timing
            if snapshot.kill_switch_status.is_triggered()
                && idx + KILL_SWITCH_LOOKAHEAD < snapshots.len()
                && !Self::instability_follows(snapshots, idx)
            {
                failure_categories.push(BacktestFailureCategory::KillSwitchEarly);
            }

            // Create failure records
            for category in failure_categories {
                failures.push(BacktestFailure {
                    timestamp: snapshot.event_timestamp,
                    event_sequence: snapshot.event_sequence,
                    instrument: snapshot.instrument.clone(),
                    regime: snapshot.regime.classification.clone(),
                    confidence_at_failure: OrderedFloat(snapshot.overall_confidence),
                    was_silenced: snapshot.silenced,
                    category,
                    description: format!(
                        "{} in {} regime at seq {}",
                        category.as_str(),
                        snapshot.regime.classification,
                        snapshot.event_sequence
                    ),
                    root_cause: "To be determined".to_string(),
                    corrective_action: None,
                });
            }
        }

        failures
    }
}

/// A confidence failure for analysis
#[derive(Debug, Clone)]
#[allow(dead_code)]
struct ConfidenceFailure {
    timestamp: chrono::DateTime<chrono::Utc>,
    event_sequence: EventSequenceNumber,
    confidence: f64,
    regime: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{DateTime, Utc};

    fn snapshot(idx: u64, regime_confidence: f64, stability: f64) -> InferenceSnapshot {
        InferenceSnapshot {
            snapshot_id: format!("snap{idx}"),
            event_timestamp: DateTime::<Utc>::UNIX_EPOCH + chrono::Duration::minutes(idx as i64),
            event_sequence: idx + 1,
            record_timestamp: DateTime::<Utc>::UNIX_EPOCH,
            instrument: "NIFTY".to_string(),
            regime: RegimeSnapshot {
                classification: "Normal".to_string(),
                confidence: regime_confidence,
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
            overall_confidence: 0.5,
            stability_indicator: stability,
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

    fn ledger_count(failures: &[BacktestFailure], category: BacktestFailureCategory) -> usize {
        failures.iter().filter(|f| f.category == category).count()
    }

    #[test]
    fn test_false_pressure_metric_and_ledger_agree() {
        // Regime confidence 0.65 was a false positive for the metric (< 0.7)
        // but not for the ledger (< 0.6) before the thresholds were shared
        let mut low_confidence = snapshot(0, 0.65, 0.5);
        low_confidence.capital_pressure.detected = true;
        // Both false-positive conditions at once still count one failure
        let mut both = snapshot(1, 0.5, 0.9);
        both.capital_pressure.detected = true;
        let mut genuine = snapshot(2, 0.9, 0.5);
        genuine.capital_pressure.detected = true;
        let snapshots = vec![low_confidence, both, genuine];

        let metrics = BacktestEvaluator::compute_metrics(&snapshots);
        let failures = BacktestEvaluator::build_failure_ledger(&snapshots);

        assert!((metrics.false_pressure_rate - 2.0 / 3.0).abs() < 1e-9);
        assert_eq!(
            ledger_count(&failures, BacktestFailureCategory::FalsePressure),
            2
        );
    }

    #[test]
    fn test_kill_switch_metric_and_ledger_agree() {
        // Stability 0.4 after a trigger was instability for the metric (< 0.5)
        // but not for the ledger (< 0.3) before the thresholds were shared
        let mut snapshots: Vec<_> = (0..40).map(|i| snapshot(i, 0.9, 0.9)).collect();
        snapshots[0].kill_switch_status = KillSwitchStatus::TriggeredData;
        snapshots[5].stability_indicator = 0.4;

        let metrics = BacktestEvaluator::compute_metrics(&snapshots);
        let failures = BacktestEvaluator::build_failure_ledger(&snapshots);

        assert_eq!(metrics.kill_switch_anticipation, 1.0);
        assert_eq!(
            ledger_count(&failures, BacktestFailureCategory::KillSwitchEarly),
            0
        );
    }
}
