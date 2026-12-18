use std::time::Instant;

use serde_json::json;

use crate::cmd::common::blocking_cmd;
use crate::core::analysis::periodogram::{decimate_peaks, periodogram, PeriodogramOptions};
use crate::core::analysis::time_series::period_search::bls::{box_least_squares, BlsObjective, BlsOptions};
use crate::types::constants::RES_ELAPSED_MS;

pub const MAX_RETURNED_SAMPLES: usize = 20_000;

pub(crate) fn periodogram_json(
    time: &[f64],
    value: &[f64],
    err: Option<&[f64]>,
    options: &PeriodogramOptions,
) -> anyhow::Result<serde_json::Value> {
    let started = Instant::now();
    let mut search = periodogram(time, value, err, options)?;
    if search.n_frequencies > MAX_RETURNED_SAMPLES {
        let (frequency, power) = decimate_peaks(&search.frequency, &search.power, MAX_RETURNED_SAMPLES);
        search.frequency = frequency;
        search.power = power;
        search.notes.push(format!(
            "the returned curve keeps the highest power of every {} consecutive frequencies ({} searched)",
            search.n_frequencies.div_ceil(MAX_RETURNED_SAMPLES),
            search.n_frequencies
        ));
    }
    let mut result = serde_json::to_value(&search)?;
    result[RES_ELAPSED_MS] = json!(started.elapsed().as_millis() as u64);
    Ok(result)
}

pub(crate) fn bls_json(
    time: &[f64],
    value: &[f64],
    err: Option<&[f64]>,
    options: &BlsOptions,
) -> anyhow::Result<serde_json::Value> {
    let started = Instant::now();
    let mut search = box_least_squares(time, value, err, options)?;
    if search.n_periods > MAX_RETURNED_SAMPLES {
        let (period, power) = decimate_peaks(&search.period, &search.power, MAX_RETURNED_SAMPLES);
        search.period = period;
        search.power = power;
        search.notes.push(format!(
            "the returned curve keeps the highest power of every {} consecutive periods ({} searched)",
            search.n_periods.div_ceil(MAX_RETURNED_SAMPLES),
            search.n_periods
        ));
    }
    let mut result = serde_json::to_value(&search)?;
    result[RES_ELAPSED_MS] = json!(started.elapsed().as_millis() as u64);
    Ok(result)
}

#[tauri::command]
pub async fn light_curve_periodogram_cmd(
    time: Vec<f64>,
    value: Vec<f64>,
    err: Option<Vec<f64>>,
    min_frequency: Option<f64>,
    max_frequency: Option<f64>,
    samples_per_peak: Option<f64>,
) -> Result<serde_json::Value, String> {
    let options = PeriodogramOptions { min_frequency, max_frequency, samples_per_peak };
    blocking_cmd!(periodogram_json(&time, &value, err.as_deref(), &options))
}

#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn light_curve_bls_cmd(
    time: Vec<f64>,
    value: Vec<f64>,
    err: Option<Vec<f64>>,
    min_period: Option<f64>,
    max_period: Option<f64>,
    min_duration: Option<f64>,
    max_duration: Option<f64>,
    objective: Option<String>,
    frequency_factor: Option<f64>,
    oversample: Option<usize>,
) -> Result<serde_json::Value, String> {
    let objective = match objective.as_deref() {
        None => BlsObjective::default(),
        Some(text) => BlsObjective::parse(text).map_err(|error| format!("{error:#}"))?,
    };
    let options = BlsOptions { min_period, max_period, min_duration, max_duration, frequency_factor, oversample, objective };
    blocking_cmd!(bls_json(&time, &value, err.as_deref(), &options))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::analysis::periodogram::test_series::series_a;

    const RESULT_KEYS: [&str; 21] = [
        "baseline_days",
        "best_frequency",
        "best_period",
        "best_power",
        "cadence_days",
        "elapsed_ms",
        "false_alarm_probability",
        "fap_method",
        "first_frequency",
        "frequency",
        "frequency_step",
        "last_frequency",
        "n_dropped",
        "n_frequencies",
        "n_points",
        "normalization",
        "notes",
        "power",
        "upper_limit",
        "warnings",
        "weighted",
    ];

    #[test]
    fn periodogram_json_serialises_the_search_with_the_field_names_the_frontend_reads() {
        let (time, value, err) = series_a();
        let json = periodogram_json(&time, &value, Some(&err), &PeriodogramOptions::default()).unwrap();
        let mut keys: Vec<&str> = json.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, RESULT_KEYS);
        assert_eq!(json["frequency"].as_array().unwrap().len(), 500);
        assert_eq!(json["power"].as_array().unwrap().len(), 500);
        assert!((json["best_period"].as_f64().unwrap() - 2.895261402175141).abs() < 1e-9, "{}", json["best_period"]);
        assert!(json["false_alarm_probability"].is_number(), "{}", json["false_alarm_probability"]);
        assert!(json["elapsed_ms"].is_u64(), "{}", json["elapsed_ms"]);
        assert_eq!(json["n_frequencies"], 500);
        assert_eq!(json["notes"].as_array().unwrap().len(), 5);
        assert_eq!(json["warnings"], json!([]));
        assert_eq!(json["upper_limit"], "five_mean_nyquist");
        assert!(json["cadence_days"].is_null(), "{}", json["cadence_days"]);
    }

    #[test]
    fn periodogram_json_shortens_a_long_curve_and_keeps_the_true_peak() {
        let (time, value, err) = series_a();
        let options = PeriodogramOptions { max_frequency: Some(1000.0), ..PeriodogramOptions::default() };
        let json = periodogram_json(&time, &value, Some(&err), &options).unwrap();
        let frequency = json["frequency"].as_array().unwrap();
        let power: Vec<f64> = json["power"].as_array().unwrap().iter().map(|p| p.as_f64().unwrap()).collect();
        assert!(frequency.len() <= MAX_RETURNED_SAMPLES, "{}", frequency.len());
        assert_eq!(frequency.len(), power.len());
        assert_eq!(json["n_frequencies"], 72_381);
        let highest_returned = power.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        assert_eq!(json["best_power"].as_f64().unwrap(), highest_returned);
        let last_note = json["notes"].as_array().unwrap().last().unwrap().as_str().unwrap();
        assert!(
            last_note.starts_with("the returned curve keeps the highest power of every 4 consecutive frequencies (72381 searched)"),
            "{last_note}"
        );
    }

    #[tokio::test]
    async fn the_command_passes_the_error_text_through() {
        let refusal = light_curve_periodogram_cmd(vec![0.0, 1.0, 2.0], vec![1.0, 2.0, 3.0], None, None, None, None)
            .await
            .unwrap_err();
        assert!(refusal.contains("at least 4 points"), "{refusal}");
    }

    const BLS_RESULT_KEYS: [&str; 38] = [
        "assumed_error",
        "baseline_days",
        "best_depth",
        "best_depth_err",
        "best_depth_snr",
        "best_duration",
        "best_log_likelihood",
        "best_period",
        "best_power",
        "best_transit_time",
        "cadence_days",
        "depth_even",
        "depth_even_err",
        "depth_odd",
        "depth_odd_err",
        "durations",
        "elapsed_ms",
        "frequency_factor",
        "frequency_step",
        "max_period",
        "min_period",
        "n_dropped",
        "n_in_transit",
        "n_periods",
        "n_points",
        "n_transits",
        "notes",
        "objective",
        "odd_even_mismatch_sigma",
        "oversample",
        "per_transit_count",
        "period",
        "power",
        "transit_times",
        "warnings",
        "weighted",
        "min_duration",
        "max_duration",
    ];

    fn box_series() -> (Vec<f64>, Vec<f64>) {
        let time: Vec<f64> = (0..600).map(|i| 0.02 * i as f64).collect();
        let value = time
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let phase = (t - 0.37 + 1.0).rem_euclid(2.0) - 1.0;
                let dip = if phase.abs() < 0.06 { 0.01 } else { 0.0 };
                1.0 - dip + 0.001 * ((7 * i % 11) as f64 / 11.0 - 0.5)
            })
            .collect();
        (time, value)
    }

    #[test]
    fn bls_json_serialises_the_search_with_the_field_names_the_frontend_reads() {
        let (time, value) = box_series();
        let options = BlsOptions { min_period: Some(1.5), max_period: Some(2.5), max_duration: Some(0.15), ..BlsOptions::default() };
        let json = bls_json(&time, &value, None, &options).unwrap();
        let mut keys: Vec<&str> = json.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort_unstable();
        let mut want = BLS_RESULT_KEYS.to_vec();
        want.sort_unstable();
        assert_eq!(keys, want);
        let periods = json["period"].as_array().unwrap().len();
        assert_eq!(json["power"].as_array().unwrap().len(), periods);
        assert_eq!(json["n_periods"].as_u64().unwrap() as usize, periods);
        assert!((json["best_period"].as_f64().unwrap() - 2.0).abs() < 0.01, "{}", json["best_period"]);
        assert_eq!(json["objective"], "likelihood");
        assert_eq!(json["weighted"], false);
        assert!(json["assumed_error"].is_number(), "{}", json["assumed_error"]);
        assert!(json["elapsed_ms"].is_u64(), "{}", json["elapsed_ms"]);
        assert_eq!(json["min_duration"], json["durations"][0]);
        assert_eq!(json["max_duration"], json["durations"][9]);
        assert_eq!(json["max_duration"].as_f64().unwrap(), 0.15);
        assert!(json["warnings"].as_array().unwrap().is_empty(), "{}", json["warnings"]);
    }

    #[test]
    fn bls_json_shortens_a_long_curve_and_keeps_the_true_peak() {
        let (time, value) = box_series();
        let options = BlsOptions {
            min_period: Some(0.5),
            max_period: Some(5.0),
            min_duration: Some(0.1),
            max_duration: Some(0.1),
            frequency_factor: Some(0.01),
            ..BlsOptions::default()
        };
        let json = bls_json(&time, &value, None, &options).unwrap();
        let searched = json["n_periods"].as_u64().unwrap() as usize;
        assert!(searched > MAX_RETURNED_SAMPLES, "{searched}");
        let power: Vec<f64> = json["power"].as_array().unwrap().iter().map(|p| p.as_f64().unwrap()).collect();
        assert!(power.len() <= MAX_RETURNED_SAMPLES, "{}", power.len());
        assert_eq!(json["period"].as_array().unwrap().len(), power.len());
        assert_eq!(json["best_power"].as_f64().unwrap(), power.iter().copied().fold(f64::NEG_INFINITY, f64::max));
        let last_note = json["notes"].as_array().unwrap().last().unwrap().as_str().unwrap();
        assert_eq!(
            last_note,
            format!(
                "the returned curve keeps the highest power of every {} consecutive periods ({searched} searched)",
                searched.div_ceil(MAX_RETURNED_SAMPLES)
            )
        );
    }

    #[tokio::test]
    async fn the_bls_command_reads_the_objective_and_passes_the_error_text_through() {
        let refusal = light_curve_bls_cmd(vec![0.0, 1.0, 2.0], vec![1.0, 2.0, 3.0], None, None, None, None, None, None, None, None)
            .await
            .unwrap_err();
        assert!(refusal.contains("at least 4 points"), "{refusal}");
        let (time, value) = box_series();
        let refusal = light_curve_bls_cmd(time.clone(), value.clone(), None, None, None, None, None, Some("chi2".to_string()), None, None)
            .await
            .unwrap_err();
        assert_eq!(refusal, "objective chi2 must be likelihood or snr");
        let json = light_curve_bls_cmd(time, value, None, Some(1.5), Some(2.5), None, Some(0.15), Some("snr".to_string()), None, None)
            .await
            .unwrap();
        assert_eq!(json["objective"], "snr");
        assert!((json["best_period"].as_f64().unwrap() - 2.0).abs() < 0.01, "{}", json["best_period"]);
        assert_eq!(json["best_power"], json["best_depth_snr"]);
    }
}
