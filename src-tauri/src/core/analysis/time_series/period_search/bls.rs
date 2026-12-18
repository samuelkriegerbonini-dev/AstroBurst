use anyhow::{bail, Result};
use rayon::prelude::*;
use serde::Serialize;

use super::periodogram::{check_lengths, check_point_count, check_values_vary, is_usable_error};

pub const MAX_BLS_POINTS: usize = 200_000;
pub const MAX_BLS_PERIODS: usize = 200_000;
pub const MAX_BLS_WORK: f64 = 1e10;
pub const MAX_PHASE_BINS: usize = 2_000_000;
pub const DEFAULT_OVERSAMPLE: usize = 10;
pub const MAX_OVERSAMPLE: usize = 100;
pub const DEFAULT_FREQUENCY_FACTOR: f64 = 1.0;
pub const DURATION_COUNT: usize = 10;
pub const DEFAULT_LONGEST_DURATION_DAYS: f64 = 0.3;
pub const LONGEST_DURATION_SHARE_OF_LONGEST_PERIOD: f64 = 0.1;
pub const DURATION_RANGE_RATIO: f64 = 10.0;
pub const MINIMUM_TRANSITS: usize = 3;
pub const SHORTEST_PERIOD_PER_LONGEST_DURATION: f64 = 2.0;
pub const ODD_EVEN_WARNING_SIGMA: f64 = 3.0;

const MAD_TO_SIGMA: f64 = 1.482602218505602;
const CONSTANT_VALUES: &str = "the values are constant: there is nothing to search";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BlsObjective {
    #[default]
    Likelihood,
    Snr,
}

impl BlsObjective {
    pub fn parse(text: &str) -> Result<Self> {
        match text {
            "likelihood" => Ok(Self::Likelihood),
            "snr" => Ok(Self::Snr),
            other => bail!("objective {other} must be likelihood or snr"),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct BlsOptions {
    pub min_period: Option<f64>,
    pub max_period: Option<f64>,
    pub min_duration: Option<f64>,
    pub max_duration: Option<f64>,
    pub frequency_factor: Option<f64>,
    pub oversample: Option<usize>,
    pub objective: BlsObjective,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct BlsInputs {
    pub min_period: f64,
    pub max_period: f64,
    pub min_duration: f64,
    pub max_duration: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PeriodGrid {
    pub period: Vec<f64>,
    pub frequency_step: f64,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoxFit {
    pub power: f64,
    pub depth: f64,
    pub depth_err: f64,
    pub duration: f64,
    pub transit_time: f64,
    pub depth_snr: f64,
    pub log_likelihood: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TransitStats {
    pub n_in_transit: usize,
    pub transit_times: Vec<f64>,
    pub per_transit_count: Vec<usize>,
    pub depth_odd: Option<f64>,
    pub depth_odd_err: Option<f64>,
    pub depth_even: Option<f64>,
    pub depth_even_err: Option<f64>,
    pub odd_even_mismatch_sigma: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BlsSearch {
    pub period: Vec<f64>,
    pub power: Vec<f64>,
    pub best_period: f64,
    pub best_power: f64,
    pub best_transit_time: f64,
    pub best_duration: f64,
    pub best_depth: f64,
    pub best_depth_err: f64,
    pub best_depth_snr: f64,
    pub best_log_likelihood: f64,
    pub n_transits: usize,
    pub n_in_transit: usize,
    pub transit_times: Vec<f64>,
    pub per_transit_count: Vec<usize>,
    pub depth_odd: Option<f64>,
    pub depth_odd_err: Option<f64>,
    pub depth_even: Option<f64>,
    pub depth_even_err: Option<f64>,
    pub odd_even_mismatch_sigma: Option<f64>,
    pub n_points: usize,
    pub n_dropped: usize,
    pub n_periods: usize,
    pub baseline_days: f64,
    pub cadence_days: f64,
    pub min_period: f64,
    pub max_period: f64,
    pub min_duration: f64,
    pub max_duration: f64,
    pub frequency_step: f64,
    pub frequency_factor: f64,
    pub durations: Vec<f64>,
    pub oversample: usize,
    pub objective: BlsObjective,
    pub weighted: bool,
    pub assumed_error: Option<f64>,
    pub notes: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PhaseWrap {
    Continuous,
    #[cfg(test)]
    AstropyFast,
}

struct PreparedSeries {
    elapsed: Vec<f64>,
    inverse_variance: Vec<f64>,
    weighted_value: Vec<f64>,
    reference_time: f64,
    assumed_error: Option<f64>,
    scatter_is_mad: bool,
}

struct BinLayout {
    width: f64,
    durations: Vec<usize>,
    longest: usize,
    #[cfg(test)]
    oversample: usize,
    total_value: f64,
    total_weight: f64,
    empty_below: f64,
    objective: BlsObjective,
    wrap: PhaseWrap,
}

impl BoxFit {
    fn none() -> Self {
        Self {
            power: f64::NEG_INFINITY,
            depth: f64::NAN,
            depth_err: f64::NAN,
            duration: f64::NAN,
            transit_time: f64::NAN,
            depth_snr: f64::NAN,
            log_likelihood: f64::NAN,
        }
    }

    fn found(&self) -> bool {
        self.power > f64::NEG_INFINITY
    }
}

impl BinLayout {
    fn best_box(&self, series: &PreparedSeries, period: f64, values: &mut Vec<f64>, weights: &mut Vec<f64>) -> BoxFit {
        let data_bins = (period / self.width).ceil() as usize;
        let (first_padded, padded, total_bins) = match self.wrap {
            PhaseWrap::Continuous => (data_bins + 1, self.longest, data_bins + self.longest),
            #[cfg(test)]
            PhaseWrap::AstropyFast => (data_bins, self.oversample, data_bins + self.oversample),
        };
        values.clear();
        values.resize(total_bins + 1, 0.0);
        weights.clear();
        weights.resize(total_bins + 1, 0.0);
        for ((x, weighted), weight) in series.elapsed.iter().zip(&series.weighted_value).zip(&series.inverse_variance) {
            let wrapped = x - period * (x / period).floor();
            let bin = ((wrapped / self.width) as usize + 1).min(data_bins);
            values[bin] += weighted;
            weights[bin] += weight;
        }
        for k in 1..=padded {
            values[first_padded + k - 1] = values[k];
            weights[first_padded + k - 1] = weights[k];
        }
        for n in 1..=total_bins {
            values[n] += values[n - 1];
            weights[n] += weights[n - 1];
        }
        let mut best = BoxFit::none();
        for &duration in &self.durations {
            let starts = match self.wrap {
                PhaseWrap::Continuous => data_bins,
                #[cfg(test)]
                PhaseWrap::AstropyFast => (total_bins + 1).saturating_sub(duration),
            };
            for n in 0..starts {
                let value_in = values[n + duration] - values[n];
                let weight_in = weights[n + duration] - weights[n];
                let value_out = self.total_value - value_in;
                let weight_out = self.total_weight - weight_in;
                if weight_in < self.empty_below || weight_out < self.empty_below {
                    continue;
                }
                let mean_in = value_in / weight_in;
                let mean_out = value_out / weight_out;
                let depth = mean_out - mean_in;
                let score = match self.objective {
                    BlsObjective::Likelihood => 0.5 * weight_in * depth * depth,
                    BlsObjective::Snr => depth / (1.0 / weight_in + 1.0 / weight_out).sqrt(),
                };
                if mean_out >= mean_in && score > best.power {
                    let depth_err = (1.0 / weight_in + 1.0 / weight_out).sqrt();
                    let duration_days = duration as f64 * self.width;
                    best = BoxFit {
                        power: score,
                        depth,
                        depth_err,
                        duration: duration_days,
                        transit_time: (n as f64 * self.width + 0.5 * duration_days) % period + series.reference_time,
                        depth_snr: depth / depth_err,
                        log_likelihood: 0.5 * weight_in * depth * depth,
                    };
                }
            }
        }
        best
    }
}

fn median_of(values: &mut [f64]) -> f64 {
    values.sort_by(f64::total_cmp);
    let middle = values.len() / 2;
    if values.len() % 2 == 1 {
        values[middle]
    } else {
        (values[middle - 1] + values[middle]) / 2.0
    }
}

pub fn median_spacing(time: &[f64]) -> Option<f64> {
    let mut sorted: Vec<f64> = time.iter().copied().filter(|t| t.is_finite()).collect();
    sorted.sort_by(f64::total_cmp);
    let mut spacing: Vec<f64> = sorted.windows(2).map(|pair| pair[1] - pair[0]).filter(|step| *step > 0.0).collect();
    (!spacing.is_empty()).then(|| median_of(&mut spacing))
}

pub fn automatic_inputs(baseline_days: f64, cadence_days: f64, options: &BlsOptions) -> BlsInputs {
    let max_period = options.max_period.unwrap_or(baseline_days / (MINIMUM_TRANSITS - 1) as f64);
    let below_shortest_period = options.min_period.map_or(f64::INFINITY, |period| period / SHORTEST_PERIOD_PER_LONGEST_DURATION);
    let automatic_longest = DEFAULT_LONGEST_DURATION_DAYS
        .min(LONGEST_DURATION_SHARE_OF_LONGEST_PERIOD * max_period)
        .min(below_shortest_period);
    let max_duration = options
        .max_duration
        .unwrap_or_else(|| options.min_duration.map_or(automatic_longest, |shortest| automatic_longest.max(shortest)));
    let min_duration = options
        .min_duration
        .unwrap_or_else(|| max_duration.min((max_duration / DURATION_RANGE_RATIO).max(cadence_days)));
    let min_period = options.min_period.unwrap_or(SHORTEST_PERIOD_PER_LONGEST_DURATION * max_duration);
    BlsInputs { min_period, max_period, min_duration, max_duration }
}

pub fn duration_grid(min_duration: f64, max_duration: f64) -> Vec<f64> {
    if min_duration == max_duration {
        return vec![min_duration];
    }
    let ratio = max_duration / min_duration;
    let last = (DURATION_COUNT - 1) as f64;
    (0..DURATION_COUNT).map(|k| min_duration * ratio.powf(k as f64 / last)).collect()
}

fn bin_width(durations: &[f64], oversample: usize) -> f64 {
    durations.iter().copied().fold(f64::INFINITY, f64::min) / oversample as f64
}

fn durations_in_bins(durations: &[f64], width: f64) -> Vec<usize> {
    durations.iter().map(|duration| (duration / width).round() as usize).collect()
}

fn periods_from(highest_frequency: f64, step: f64, count: usize) -> Vec<f64> {
    (0..count)
        .map(|k| highest_frequency - step * k as f64)
        .take_while(|frequency| *frequency > 0.0)
        .map(|frequency| 1.0 / frequency)
        .collect()
}

fn search_work(periods: &[f64], n_points: usize, durations: usize, width: f64, longest: usize) -> f64 {
    let per_box_pass = (durations + 1) as f64;
    periods
        .iter()
        .map(|period| n_points as f64 + per_box_pass * ((period / width).ceil() + longest as f64))
        .sum()
}

pub fn period_grid(
    n_points: usize,
    baseline_days: f64,
    inputs: &BlsInputs,
    durations: &[f64],
    oversample: usize,
    frequency_factor: f64,
) -> Result<PeriodGrid> {
    let step = frequency_factor * inputs.min_duration / (baseline_days * baseline_days);
    let lowest = 1.0 / inputs.max_period;
    let highest = 1.0 / inputs.min_period;
    let wanted = 1.0 + ((highest - lowest) / step).round_ties_even();
    if !(wanted.is_finite() && wanted >= 1.0) {
        bail!("the period grid from {} to {} d with a frequency step of {step:e} per day cannot be built", inputs.min_period, inputs.max_period);
    }
    let width = bin_width(durations, oversample);
    let longest = durations_in_bins(durations, width).into_iter().max().unwrap_or(0);
    let mut count = if wanted > MAX_BLS_PERIODS as f64 { MAX_BLS_PERIODS } else { wanted as usize };
    let mut grid_step = if (count as f64) < wanted { (highest - lowest) / (count - 1) as f64 } else { step };
    let mut period = periods_from(highest, grid_step, count);
    loop {
        let work = search_work(&period, n_points, durations.len(), width, longest);
        if work <= MAX_BLS_WORK || count <= 2 {
            break;
        }
        count = ((count as f64 * MAX_BLS_WORK / work).floor() as usize).clamp(2, count - 1);
        grid_step = (highest - lowest) / (count - 1) as f64;
        period = periods_from(highest, grid_step, count);
    }
    let notes = if grid_step != step {
        vec![format!(
            "period grid capped at {} periods: frequency step widened from {step:.6e} to {grid_step:.6e} per day",
            period.len()
        )]
    } else {
        Vec::new()
    };
    Ok(PeriodGrid { period, frequency_step: grid_step, notes })
}

fn robust_scatter(value: &[f64]) -> Result<(f64, bool)> {
    let middle = median_of(&mut value.to_vec());
    let mut deviation: Vec<f64> = value.iter().map(|v| (v - middle).abs()).collect();
    let scatter = median_of(&mut deviation) * MAD_TO_SIGMA;
    if scatter > 0.0 {
        return Ok((scatter, true));
    }
    let mean = value.iter().sum::<f64>() / value.len() as f64;
    let spread = (value.iter().map(|v| (v - mean) * (v - mean)).sum::<f64>() / value.len() as f64).sqrt();
    if spread > 0.0 {
        Ok((spread, false))
    } else {
        bail!(CONSTANT_VALUES)
    }
}

fn prepare(time: &[f64], value: &[f64], err: Option<&[f64]>) -> Result<PreparedSeries> {
    let reference_time = time.iter().copied().fold(f64::INFINITY, f64::min);
    let elapsed = time.iter().map(|t| t - reference_time).collect();
    let middle = median_of(&mut value.to_vec());
    let centred: Vec<f64> = value.iter().map(|v| v - middle).collect();
    let (errors, assumed_error, scatter_is_mad) = match err {
        Some(err) => (err.to_vec(), None, true),
        None => {
            let (scatter, from_mad) = robust_scatter(value)?;
            (vec![scatter; value.len()], Some(scatter), from_mad)
        }
    };
    let inverse_variance: Vec<f64> = errors.iter().map(|e| 1.0 / (e * e)).collect();
    let weighted_value = centred.iter().zip(&inverse_variance).map(|(y, w)| y * w).collect();
    Ok(PreparedSeries { elapsed, inverse_variance, weighted_value, reference_time, assumed_error, scatter_is_mad })
}

fn search(
    series: &PreparedSeries,
    periods: &[f64],
    durations: &[f64],
    oversample: usize,
    objective: BlsObjective,
    wrap: PhaseWrap,
) -> Vec<BoxFit> {
    let width = bin_width(durations, oversample);
    let in_bins = durations_in_bins(durations, width);
    let layout = BinLayout {
        width,
        longest: in_bins.iter().copied().max().unwrap_or(0),
        durations: in_bins,
        #[cfg(test)]
        oversample,
        total_value: series.weighted_value.iter().fold(0.0, |sum, v| sum + v),
        total_weight: series.inverse_variance.iter().fold(0.0, |sum, w| sum + w),
        empty_below: 0.5 * series.inverse_variance.iter().copied().fold(f64::INFINITY, f64::min),
        objective,
        wrap,
    };
    periods
        .par_iter()
        .map_init(|| (Vec::new(), Vec::new()), |(values, weights), &period| layout.best_box(series, period, values, weights))
        .collect()
}

fn weighted_level(series: &PreparedSeries, mask: &[bool]) -> Option<(f64, f64)> {
    let (count, weight, weighted) = mask
        .iter()
        .zip(series.inverse_variance.iter().zip(&series.weighted_value))
        .filter(|(inside, _)| **inside)
        .fold((0_usize, 0.0, 0.0), |(count, weight, weighted), (_, (w, wy))| (count + 1, weight + w, weighted + wy));
    (count > 0).then(|| {
        let variance = 1.0 / weight;
        (weighted * variance, variance)
    })
}

fn transit_stats(series: &PreparedSeries, period: f64, duration: f64, transit_time: f64) -> TransitStats {
    let phase = transit_time - series.reference_time;
    let half_period = 0.5 * period;
    let half_width = 0.5 * duration;
    let offset: Vec<f64> = series.elapsed.iter().map(|t| t - phase).collect();
    let in_transit: Vec<bool> = offset.iter().map(|d| ((d + half_period).rem_euclid(period) - half_period).abs() < half_width).collect();
    let odd: Vec<bool> = offset.iter().map(|d| (d.rem_euclid(2.0 * period) - period).abs() < half_width).collect();
    let even: Vec<bool> = offset.iter().map(|d| ((d + period).rem_euclid(2.0 * period) - period).abs() < half_width).collect();
    let out: Vec<bool> = in_transit.iter().map(|inside| !inside).collect();
    let level = weighted_level(series, &out);
    let depth_of = |mask: &[bool]| -> Option<(f64, f64, f64)> {
        let (out_mean, out_variance) = level?;
        let (mean, variance) = weighted_level(series, mask)?;
        Some((out_mean - mean, (variance + out_variance).sqrt(), variance))
    };
    let odd_depth = depth_of(&odd);
    let even_depth = depth_of(&even);
    let mismatch = match (odd_depth, even_depth) {
        (Some((odd, _, odd_variance)), Some((even, _, even_variance))) => Some((odd - even).abs() / (odd_variance + even_variance).sqrt()),
        _ => None,
    };
    let ids: Vec<i64> = offset
        .iter()
        .zip(&in_transit)
        .filter(|(_, inside)| **inside)
        .map(|(d, _)| (d / period).round_ties_even() as i64)
        .collect();
    let (transit_times, per_transit_count) = match (ids.iter().min(), ids.iter().max()) {
        (Some(&first), Some(&last)) => {
            let mut counts = vec![0_usize; (last - first + 1) as usize];
            for id in &ids {
                counts[(id - first) as usize] += 1;
            }
            ((first..=last).map(|k| period * k as f64 + transit_time).collect(), counts)
        }
        _ => (Vec::new(), Vec::new()),
    };
    TransitStats {
        n_in_transit: ids.len(),
        transit_times,
        per_transit_count,
        depth_odd: odd_depth.map(|d| d.0),
        depth_odd_err: odd_depth.map(|d| d.1),
        depth_even: even_depth.map(|d| d.0),
        depth_even_err: even_depth.map(|d| d.1),
        odd_even_mismatch_sigma: mismatch,
    }
}

pub fn grid_drift_warning(baseline_days: f64, grid: &PeriodGrid, min_duration: f64) -> Option<String> {
    let longest = grid.period.iter().copied().fold(0.0, f64::max);
    let drift = baseline_days * longest * grid.frequency_step;
    (drift > min_duration).then(|| {
        format!(
            "between neighbouring periods a transit at the longest period moves by {drift:.4e} d across the series, more than the shortest duration of {min_duration:.4e} d: a peak between two periods can be missed; narrow the period range or lengthen the shortest duration"
        )
    })
}

fn check_positive_days(value: Option<f64>, what: &str) -> Result<()> {
    if let Some(days) = value {
        if !(days.is_finite() && days > 0.0) {
            bail!("the {what} {days} d must be a positive number of days");
        }
    }
    Ok(())
}

fn check_options(options: &BlsOptions) -> Result<(usize, f64)> {
    check_positive_days(options.min_period, "shortest period")?;
    check_positive_days(options.max_period, "longest period")?;
    check_positive_days(options.min_duration, "shortest duration")?;
    check_positive_days(options.max_duration, "longest duration")?;
    let oversample = options.oversample.unwrap_or(DEFAULT_OVERSAMPLE);
    if !(1..=MAX_OVERSAMPLE).contains(&oversample) {
        bail!("oversample {oversample} must be between 1 and {MAX_OVERSAMPLE}");
    }
    let frequency_factor = options.frequency_factor.unwrap_or(DEFAULT_FREQUENCY_FACTOR);
    if !(frequency_factor.is_finite() && frequency_factor > 0.0) {
        bail!("frequencyFactor {frequency_factor} must be a positive number");
    }
    Ok((oversample, frequency_factor))
}

fn check_inputs(inputs: &BlsInputs, oversample: usize) -> Result<()> {
    let BlsInputs { min_period, max_period, min_duration, max_duration } = *inputs;
    if !(min_period < max_period) {
        bail!("the shortest period {min_period} d must be below the longest period {max_period} d");
    }
    if min_duration > max_duration {
        bail!("the shortest duration {min_duration} d must not exceed the longest duration {max_duration} d");
    }
    if !(max_duration < min_period) {
        bail!("the longest duration {max_duration} d must be shorter than the shortest period {min_period} d");
    }
    let width = min_duration / oversample as f64;
    let bins = (max_period / width).ceil();
    if bins > MAX_PHASE_BINS as f64 {
        bail!(
            "the longest period holds {bins} phase bins of {width:e} d, above the limit of {MAX_PHASE_BINS}: lengthen the shortest duration or shorten the longest period"
        );
    }
    Ok(())
}

fn plural(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

fn index_of_highest(fits: &[BoxFit]) -> usize {
    (1..fits.len()).fold(0, |best, k| if fits[k].power > fits[best].power { k } else { best })
}

fn method_note(objective: BlsObjective) -> String {
    let power = match objective {
        BlsObjective::Likelihood => "the log likelihood of the best box, 0.5 x (sum of 1 / err^2 in transit) x depth^2",
        BlsObjective::Snr => "the signal to noise of the depth of the best box",
    };
    format!(
        "box least squares (Kovacs, Zucker and Mazeh 2002) as in astropy BoxLeastSquares, method fast: power = {power}, maximised over phase and duration"
    )
}

fn weights_note(series: &PreparedSeries) -> String {
    match series.assumed_error {
        None => "weights 1 / err^2".to_string(),
        Some(scatter) if series.scatter_is_mad => format!(
            "no errors given: every point gets the robust scatter 1.4826 x MAD of the values, {scatter:.6e}, as its error, so the power, the depth error and the signal to noise use that scatter"
        ),
        Some(scatter) => format!(
            "no errors given: every point gets the standard deviation of the values, {scatter:.6e}, as its error (their MAD is 0), so the power, the depth error and the signal to noise use that scatter"
        ),
    }
}

fn automatic_notes(options: &BlsOptions) -> Vec<String> {
    let mut notes = Vec::new();
    if options.max_period.is_none() {
        notes.push(format!(
            "automatic longest period: the time span / {}, so that {MINIMUM_TRANSITS} transits can fall in the series (astropy autoperiod)",
            MINIMUM_TRANSITS - 1
        ));
    }
    if options.max_duration.is_none() {
        notes.push(format!(
            "automatic longest duration: the least of {DEFAULT_LONGEST_DURATION_DAYS} d, {LONGEST_DURATION_SHARE_OF_LONGEST_PERIOD} x the longest period and half the shortest period"
        ));
    }
    if options.min_duration.is_none() {
        notes.push(format!(
            "automatic shortest duration: the longest duration / {DURATION_RANGE_RATIO}, not below the median spacing of the points"
        ));
    }
    if options.min_period.is_none() {
        notes.push(format!(
            "automatic shortest period: {SHORTEST_PERIOD_PER_LONGEST_DURATION} x the longest duration (astropy autoperiod)"
        ));
    }
    notes
}

pub fn box_least_squares(time: &[f64], value: &[f64], err: Option<&[f64]>, options: &BlsOptions) -> Result<BlsSearch> {
    check_lengths(time, value, err)?;
    let kept: Vec<usize> = (0..time.len()).filter(|&i| time[i].is_finite() && value[i].is_finite()).collect();
    let n_points = kept.len();
    let n_dropped = time.len() - n_points;
    let mut notes = Vec::new();
    if n_dropped > 0 {
        notes.push(format!("{n_dropped} points without a finite time or value were left out"));
    }
    let kept_time: Vec<f64> = kept.iter().map(|&i| time[i]).collect();
    let kept_value: Vec<f64> = kept.iter().map(|&i| value[i]).collect();
    let kept_err: Option<Vec<f64>> = err.map(|err| kept.iter().map(|&i| err[i]).collect());
    let unusable_errors = kept_err.as_ref().map(|err| err.iter().filter(|e| !is_usable_error(**e)).count());
    let weighted = unusable_errors == Some(0);
    if let Some(unusable) = unusable_errors.filter(|count| *count > 0) {
        notes.push(format!(
            "errors not used: {unusable} of {n_points} points have no positive finite error; every point gets the same error"
        ));
    }
    check_point_count(n_points)?;
    if n_points > MAX_BLS_POINTS {
        bail!("{n_points} points exceed the limit of {MAX_BLS_POINTS}");
    }
    let earliest = kept_time.iter().copied().fold(f64::INFINITY, f64::min);
    let latest = kept_time.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let baseline_days = latest - earliest;
    if !(baseline_days > 0.0) {
        bail!("every point has the same time: no period can be searched");
    }
    check_values_vary(&kept_value)?;
    let (oversample, frequency_factor) = check_options(options)?;
    let cadence_days = median_spacing(&kept_time).unwrap_or(baseline_days);
    let inputs = automatic_inputs(baseline_days, cadence_days, options);
    check_inputs(&inputs, oversample)?;
    let durations = duration_grid(inputs.min_duration, inputs.max_duration);
    let grid = period_grid(n_points, baseline_days, &inputs, &durations, oversample, frequency_factor)?;
    let used_err = kept_err.as_deref().filter(|_| weighted);
    let series = prepare(&kept_time, &kept_value, used_err)?;
    let fits = search(&series, &grid.period, &durations, oversample, options.objective, PhaseWrap::Continuous);
    let empty = fits.iter().filter(|fit| !fit.found()).count();
    if empty == fits.len() {
        bail!("no trial box holds points both in and out of transit at any period: shorten the durations or search other periods");
    }
    let best_index = index_of_highest(&fits);
    let best = fits[best_index];
    let best_period = grid.period[best_index];
    let stats = transit_stats(&series, best_period, best.duration, best.transit_time);
    let n_transits = stats.per_transit_count.iter().filter(|count| **count > 0).count();

    let first_period = grid.period[0];
    let last_period = *grid.period.last().unwrap_or(&first_period);
    let mut warnings: Vec<String> = grid_drift_warning(baseline_days, &grid, inputs.min_duration).into_iter().collect();
    notes.extend(grid.notes.iter().cloned());
    notes.push(method_note(options.objective));
    notes.push(
        "the phase bins wrap without loss: a box can cross the phase origin with every duration, unlike the fast method of astropy 8.0.2, whose last phase bin never counts in transit".to_string(),
    );
    notes.push(weights_note(&series));
    notes.push(format!(
        "{} periods from {first_period:.6e} to {last_period:.6e} d, uniform in frequency with a step of {:.6e} per day (astropy autoperiod, frequency factor {frequency_factor})",
        grid.period.len(),
        grid.frequency_step
    ));
    notes.push(format!(
        "{} from {:.6e} to {:.6e} d; phase bins of {:.6e} d, the shortest duration / {oversample}",
        plural(durations.len(), "duration", "durations"),
        inputs.min_duration,
        inputs.max_duration,
        inputs.min_duration / oversample as f64
    ));
    notes.extend(automatic_notes(options));
    notes.push(
        "the mid-transit time is the first one after the first point; transit_times lists every transit of the best period from the first to the last that holds points".to_string(),
    );
    notes.push(
        "depth, its error, signal to noise and log likelihood come from the binned search; the points in transit, the transit count and the odd and even depths use the exact box of the best period, duration and mid-transit time (astropy compute_stats)".to_string(),
    );
    notes.push(
        "odd and even depths: the transits at odd and at even multiples of the period from the mid-transit time, each against the same out-of-transit level; their difference is in units of sqrt(1 / sum of 1 / err^2 in the odd transits + the same for the even ones)".to_string(),
    );
    if empty > 0 {
        notes.push(format!(
            "{} had no box with points both in and out of transit: their power is 0",
            plural(empty, "period", "periods")
        ));
    }
    if inputs.min_duration < cadence_days {
        warnings.push(format!(
            "the shortest duration, {:.4e} d, is shorter than the median spacing of the points, {cadence_days:.4e} d: a transit that short holds at most one point per crossing",
            inputs.min_duration
        ));
    }
    if grid.period.len() > 1 && best_index == 0 {
        warnings.push(format!(
            "the highest power is at the shortest period searched, {best_period:.6} d: the peak can lie below the range; lower the shortest period"
        ));
    } else if grid.period.len() > 1 && best_index == grid.period.len() - 1 {
        warnings.push(format!(
            "the highest power is at the longest period searched, {best_period:.6} d: the peak can lie above the range; raise the longest period"
        ));
    }
    if n_transits < MINIMUM_TRANSITS {
        warnings.push(format!(
            "{} of the best period {} points inside the series: with fewer than {MINIMUM_TRANSITS} the period is not checked by a repeat and can be a multiple or a fraction of the true one",
            plural(n_transits, "transit", "transits"),
            if n_transits == 1 { "holds" } else { "hold" }
        ));
    }
    if let (Some(sigma), Some(odd), Some(odd_err), Some(even), Some(even_err)) =
        (stats.odd_even_mismatch_sigma, stats.depth_odd, stats.depth_odd_err, stats.depth_even, stats.depth_even_err)
    {
        if sigma > ODD_EVEN_WARNING_SIGMA {
            warnings.push(format!(
                "odd and even transits differ in depth by {sigma:.1} sigma (odd {odd:.4e} +- {odd_err:.2e}, even {even:.4e} +- {even_err:.2e}): this can be an eclipsing binary at twice the period"
            ));
        }
    }
    let power = fits.iter().map(|fit| if fit.found() { fit.power } else { 0.0 }).collect();
    Ok(BlsSearch {
        period: grid.period,
        power,
        best_period,
        best_power: best.power,
        best_transit_time: best.transit_time,
        best_duration: best.duration,
        best_depth: best.depth,
        best_depth_err: best.depth_err,
        best_depth_snr: best.depth_snr,
        best_log_likelihood: best.log_likelihood,
        n_transits,
        n_in_transit: stats.n_in_transit,
        transit_times: stats.transit_times,
        per_transit_count: stats.per_transit_count,
        depth_odd: stats.depth_odd,
        depth_odd_err: stats.depth_odd_err,
        depth_even: stats.depth_even,
        depth_even_err: stats.depth_even_err,
        odd_even_mismatch_sigma: stats.odd_even_mismatch_sigma,
        n_points,
        n_dropped,
        n_periods: fits.len(),
        baseline_days,
        cadence_days,
        min_period: first_period,
        max_period: last_period,
        min_duration: inputs.min_duration,
        max_duration: inputs.max_duration,
        frequency_step: grid.frequency_step,
        frequency_factor,
        durations,
        oversample,
        objective: options.objective,
        weighted,
        assumed_error: series.assumed_error,
        notes,
        warnings,
    })
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::OnceLock;
    use std::time::Instant;

    use serde_json::Value;

    use super::*;

    const TIGHT: f64 = 1e-9;
    const GOLDEN: &str = "tests/fixtures/period_search/bls_astropy.json";
    const ORACLE: &str = "python -I scripts/oracle/bls_oracle.py (astropy 8.0.2, numpy 2.5.4)";
    const FAST_CASES: [&str; 5] = ["box_white", "box_white_errors", "box_white_errors_snr", "gapped_nights", "wd1856_e1"];

    fn read_json(relative: &str) -> Value {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(relative);
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))).unwrap()
    }

    fn golden() -> &'static Value {
        static GOLDEN_FILE: OnceLock<Value> = OnceLock::new();
        GOLDEN_FILE.get_or_init(|| read_json(GOLDEN))
    }

    fn case(name: &str) -> &'static Value {
        golden()["cases"].as_array().unwrap().iter().find(|c| c["name"] == name).unwrap_or_else(|| panic!("no case {name} in {GOLDEN}"))
    }

    fn floats(value: &Value) -> Vec<f64> {
        value.as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect()
    }

    fn number(value: &Value) -> f64 {
        value.as_f64().unwrap_or_else(|| panic!("not a number: {value}"))
    }

    fn series_of(golden_case: &Value) -> (Vec<f64>, Vec<f64>, Option<Vec<f64>>) {
        if let Some(from) = golden_case["series_from"].as_str() {
            let file = read_json(from.trim_start_matches("src-tauri/"));
            let column = |name: &Value| floats(&file[name.as_str().unwrap()]);
            let err = (!golden_case["err"].is_null()).then(|| column(&golden_case["err"]));
            return (column(&golden_case["time_column"]), column(&golden_case["value"]), err);
        }
        let series = &golden()["series"][golden_case["series"].as_str().unwrap()];
        let err = golden_case["err"].as_str().map(|name| floats(&series[name]));
        (floats(&series["time"]), floats(&series[golden_case["value"].as_str().unwrap()]), err)
    }

    fn objective_of(golden_case: &Value) -> BlsObjective {
        BlsObjective::parse(golden_case["objective"].as_str().unwrap()).unwrap()
    }

    fn oversample_of(golden_case: &Value) -> usize {
        golden_case["oversample"].as_u64().unwrap() as usize
    }

    fn relative(got: f64, want: f64) -> f64 {
        if want == 0.0 {
            got.abs()
        } else {
            ((got - want) / want).abs()
        }
    }

    fn assert_relative(got: f64, want: f64, tolerance: f64, what: &str) -> f64 {
        let off = relative(got, want);
        assert!(off <= tolerance, "{what}: got {got:e}, want {want:e}, relative difference {off:e}");
        off
    }

    fn assert_absolute(got: f64, want: f64, tolerance: f64, what: &str) -> f64 {
        let off = (got - want).abs();
        assert!(off <= tolerance, "{what}: got {got:e}, want {want:e}, off by {off:e}");
        off
    }

    fn searched(golden_case: &Value, wrap: PhaseWrap) -> Vec<BoxFit> {
        let (time, value, err) = series_of(golden_case);
        let series = prepare(&time, &value, err.as_deref()).unwrap();
        search(
            &series,
            &floats(&golden_case["period"]),
            &floats(&golden_case["durations"]),
            oversample_of(golden_case),
            objective_of(golden_case),
            wrap,
        )
    }

    fn index_of_highest(fits: &[BoxFit]) -> usize {
        (1..fits.len()).fold(0, |best, k| if fits[k].power > fits[best].power { k } else { best })
    }

    fn assert_best_matches(fit: &BoxFit, best: &Value, what: &str) -> f64 {
        let mut largest = 0.0_f64;
        for (got, key) in [
            (fit.power, "power"),
            (fit.duration, "duration"),
            (fit.depth, "depth"),
            (fit.depth_err, "depth_err"),
            (fit.depth_snr, "depth_snr"),
            (fit.log_likelihood, "log_likelihood"),
        ] {
            largest = largest.max(assert_relative(got, number(&best[key]), TIGHT, &format!("{what} best {key}, {ORACLE}")));
        }
        assert_absolute(fit.transit_time, number(&best["transit_time"]), 1e-9, &format!("{what} best transit_time, {ORACLE}"));
        largest
    }

    fn direct_best_power(series: &PreparedSeries, period: f64, durations: &[f64], oversample: usize, objective: BlsObjective) -> f64 {
        let width = durations.iter().copied().fold(f64::INFINITY, f64::min) / oversample as f64;
        let data_bins = (period / width).ceil() as usize;
        let mut value = vec![0.0; data_bins];
        let mut weight = vec![0.0; data_bins];
        for ((x, weighted), w) in series.elapsed.iter().zip(&series.weighted_value).zip(&series.inverse_variance) {
            let wrapped = x - period * (x / period).floor();
            let bin = ((wrapped / width) as usize).min(data_bins - 1);
            value[bin] += weighted;
            weight[bin] += w;
        }
        let total_value: f64 = value.iter().sum();
        let total_weight: f64 = weight.iter().sum();
        let empty_below = 0.5 * series.inverse_variance.iter().copied().fold(f64::INFINITY, f64::min);
        let mut best = f64::NEG_INFINITY;
        for duration in durations {
            let span = (duration / width).round() as usize;
            for start in 0..data_bins {
                let value_in: f64 = (0..span).map(|k| value[(start + k) % data_bins]).sum();
                let weight_in: f64 = (0..span).map(|k| weight[(start + k) % data_bins]).sum();
                let weight_out = total_weight - weight_in;
                if weight_in < empty_below || weight_out < empty_below {
                    continue;
                }
                let mean_in = value_in / weight_in;
                let mean_out = (total_value - value_in) / weight_out;
                let depth = mean_out - mean_in;
                let score = match objective {
                    BlsObjective::Likelihood => 0.5 * weight_in * depth * depth,
                    BlsObjective::Snr => depth / (1.0 / weight_in + 1.0 / weight_out).sqrt(),
                };
                if depth >= 0.0 && score > best {
                    best = score;
                }
            }
        }
        best
    }

    #[test]
    fn the_continuous_phase_wrap_equals_a_direct_sum_over_every_cyclic_box() {
        for name in ["box_white", "box_white_errors_snr", "gapped_nights", "wd1856_e1"] {
            let golden_case = case(name);
            let (time, value, err) = series_of(golden_case);
            let series = prepare(&time, &value, err.as_deref()).unwrap();
            let durations = floats(&golden_case["durations"]);
            let objective = objective_of(golden_case);
            let sampled: Vec<f64> = floats(&golden_case["period"]).into_iter().step_by(40).collect();
            let fits = search(&series, &sampled, &durations, oversample_of(golden_case), objective, PhaseWrap::Continuous);
            let mut largest = 0.0_f64;
            for (k, (fit, period)) in fits.iter().zip(&sampled).enumerate() {
                let direct = direct_best_power(&series, *period, &durations, oversample_of(golden_case), objective);
                largest = largest.max(assert_relative(fit.power, direct, TIGHT, &format!("{name} sampled period {k} ({period} d)")));
            }
            println!("{name}: {} sampled periods, continuous wrap against a direct cyclic sum, largest relative difference {largest:.3e}", sampled.len());
        }
    }

    #[test]
    fn astropy_fast_is_reproduced_at_every_period_when_its_phase_wrap_is_copied() {
        for name in FAST_CASES {
            let golden_case = case(name);
            let fits = searched(golden_case, PhaseWrap::AstropyFast);
            let power = floats(&golden_case["power"]);
            assert_eq!(fits.len(), power.len(), "{name}");
            let mut largest = 0.0_f64;
            for (k, (fit, want)) in fits.iter().zip(&power).enumerate() {
                largest = largest.max(assert_relative(fit.power, *want, TIGHT, &format!("{name} power[{k}], {ORACLE}")));
            }
            let best = &golden_case["best"];
            let index = index_of_highest(&fits);
            assert_eq!(index as u64, best["index"].as_u64().unwrap(), "{name} best index");
            let best_largest = assert_best_matches(&fits[index], best, name);
            println!(
                "{name}: astropy fast wrap, {} periods, largest relative difference of the power {largest:.3e}, of the best box {best_largest:.3e}",
                fits.len()
            );
        }
    }

    #[test]
    fn the_continuous_phase_wrap_keeps_the_best_box_of_astropy_fast_and_counts_where_it_departs() {
        for name in FAST_CASES {
            let golden_case = case(name);
            let fits = searched(golden_case, PhaseWrap::Continuous);
            let power = floats(&golden_case["power"]);
            let departures = fits.iter().zip(&power).filter(|(fit, want)| relative(fit.power, **want) > TIGHT).count();
            let higher = fits.iter().zip(&power).filter(|(fit, want)| relative(fit.power, **want) > TIGHT && fit.power > **want).count();
            let best = &golden_case["best"];
            let index = index_of_highest(&fits);
            assert_eq!(index as u64, best["index"].as_u64().unwrap(), "{name} best index");
            assert_best_matches(&fits[index], best, name);
            println!(
                "{name}: continuous wrap equals astropy fast at {} of {} periods; {departures} periods differ ({higher} higher, {} lower), where astropy drops its last phase bin and pads only oversample bins",
                fits.len() - departures,
                fits.len(),
                departures - higher
            );
        }
    }

    #[test]
    fn the_continuous_phase_wrap_equals_astropy_slow_on_a_binary_exact_grid() {
        let golden_case = case("wrap_binary_exact");
        let continuous = searched(golden_case, PhaseWrap::Continuous);
        let copied = searched(golden_case, PhaseWrap::AstropyFast);
        let slow = floats(&golden_case["power_slow"]);
        let fast = floats(&golden_case["power_fast"]);
        let mut largest = 0.0_f64;
        let mut fast_departs = Vec::new();
        for k in 0..slow.len() {
            largest = largest.max(assert_relative(continuous[k].power, slow[k], TIGHT, &format!("continuous power[{k}] against astropy slow")));
            assert_relative(copied[k].power, fast[k], TIGHT, &format!("astropy fast wrap power[{k}] against astropy fast"));
            if relative(copied[k].power, slow[k]) > TIGHT {
                fast_departs.push(k as u64);
            }
        }
        let listed: Vec<u64> = golden_case["fast_differs_at"].as_array().unwrap().iter().map(|k| k.as_u64().unwrap()).collect();
        assert_eq!(fast_departs, listed);
        let index = index_of_highest(&continuous);
        let best = &golden_case["best_slow"];
        assert_eq!(index as u64, best["index"].as_u64().unwrap());
        let best_largest = assert_best_matches(&continuous[index], best, "wrap_binary_exact against astropy slow");
        println!(
            "wrap case: continuous wrap against astropy slow, largest relative difference {largest:.3e} (best box {best_largest:.3e}); astropy fast departs at periods {fast_departs:?}, at the true period {:.6} against {:.6}",
            fast[index],
            slow[index]
        );
    }

    #[test]
    fn the_period_grid_is_astropy_autoperiod() {
        for name in FAST_CASES {
            let golden_case = case(name);
            let (time, _, _) = series_of(golden_case);
            let baseline = time.iter().copied().fold(f64::NEG_INFINITY, f64::max) - time.iter().copied().fold(f64::INFINITY, f64::min);
            let durations = floats(&golden_case["durations"]);
            let inputs = BlsInputs {
                min_period: number(&golden_case["minimum_period"]),
                max_period: number(&golden_case["maximum_period"]),
                min_duration: durations[0],
                max_duration: *durations.last().unwrap(),
            };
            let grid = period_grid(time.len(), baseline, &inputs, &durations, 10, number(&golden_case["frequency_factor"])).unwrap();
            let want = floats(&golden_case["period"]);
            assert_eq!(grid.period.len(), want.len(), "{name}");
            let mut largest = 0.0_f64;
            for (k, (got, want)) in grid.period.iter().zip(&want).enumerate() {
                largest = largest.max(assert_relative(*got, *want, 1e-12, &format!("{name} period[{k}], {ORACLE}")));
            }
            assert!(grid.notes.is_empty(), "{:?}", grid.notes);
            println!("{name}: {} periods, largest relative difference from astropy autoperiod {largest:.3e}", want.len());
        }
    }

    #[test]
    fn the_automatic_inputs_of_wd1856_follow_the_stated_rule() {
        let golden_case = case("wd1856_e1");
        let (time, _, _) = series_of(golden_case);
        let stated = &golden_case["app_defaults"];
        let cadence = median_spacing(&time).unwrap();
        assert_relative(cadence, number(&stated["cadence"]), 1e-12, "median spacing");
        let baseline = number(&stated["baseline"]);
        let inputs = automatic_inputs(baseline, cadence, &BlsOptions::default());
        assert_relative(inputs.max_period, number(&stated["longest_period"]), 1e-12, "longest period");
        assert_relative(inputs.min_period, number(&stated["shortest_period"]), 1e-12, "shortest period");
        let durations = duration_grid(inputs.min_duration, inputs.max_duration);
        let want = floats(&golden_case["durations"]);
        assert_eq!(durations.len(), DURATION_COUNT);
        for (k, (got, want)) in durations.iter().zip(&want).enumerate() {
            assert_relative(*got, *want, 1e-12, &format!("duration[{k}]"));
        }
        assert_eq!(inputs.max_duration, 0.1 * inputs.max_period);
        assert_eq!(inputs.min_duration, inputs.max_duration / 10.0);
    }

    #[test]
    fn the_automatic_inputs_follow_typed_values() {
        let tess = automatic_inputs(27.0, 0.0013889, &BlsOptions::default());
        assert_eq!(tess, BlsInputs { min_period: 0.6, max_period: 13.5, min_duration: 0.3 / 10.0, max_duration: 0.3 });
        let short_min = automatic_inputs(27.0, 0.0013889, &BlsOptions { min_period: Some(0.3), ..BlsOptions::default() });
        assert_eq!(short_min, BlsInputs { min_period: 0.3, max_period: 13.5, min_duration: 0.15 / 10.0, max_duration: 0.15 });
        let long_shortest = automatic_inputs(27.0, 0.0013889, &BlsOptions { min_duration: Some(0.5), ..BlsOptions::default() });
        assert_eq!(long_shortest, BlsInputs { min_period: 1.0, max_period: 13.5, min_duration: 0.5, max_duration: 0.5 });
        let sparse = automatic_inputs(100.0, 0.5, &BlsOptions::default());
        assert_eq!(sparse, BlsInputs { min_period: 0.6, max_period: 50.0, min_duration: 0.3, max_duration: 0.3 });
        assert_eq!(duration_grid(0.3, 0.3), [0.3]);
        let typed = automatic_inputs(27.0, 0.0013889, &BlsOptions { max_period: Some(5.0), max_duration: Some(0.2), ..BlsOptions::default() });
        assert_eq!(typed, BlsInputs { min_period: 0.4, max_period: 5.0, min_duration: 0.2 / 10.0, max_duration: 0.2 });
    }

    #[test]
    fn transit_stats_match_astropy_compute_stats() {
        for name in FAST_CASES {
            let golden_case = case(name);
            let (time, value, err) = series_of(golden_case);
            let series = prepare(&time, &value, err.as_deref()).unwrap();
            let best = &golden_case["best"];
            let stats = transit_stats(&series, number(&best["period"]), number(&best["duration"]), number(&best["transit_time"]));
            let want = &golden_case["stats"];
            let mut largest = 0.0_f64;
            for (got, key) in [
                (stats.depth_odd, "depth_odd"),
                (stats.depth_odd_err, "depth_odd_err"),
                (stats.depth_even, "depth_even"),
                (stats.depth_even_err, "depth_even_err"),
            ] {
                largest = largest.max(assert_relative(got.unwrap(), number(&want[key]), TIGHT, &format!("{name} {key}, {ORACLE}")));
            }
            let counts: Vec<usize> = want["per_transit_count"].as_array().unwrap().iter().map(|c| c.as_u64().unwrap() as usize).collect();
            assert_eq!(stats.per_transit_count, counts, "{name}");
            assert_eq!(stats.n_in_transit, counts.iter().sum::<usize>(), "{name}");
            let times = floats(&want["transit_times"]);
            assert_eq!(stats.transit_times.len(), times.len(), "{name}");
            for (k, (got, want)) in stats.transit_times.iter().zip(&times).enumerate() {
                assert_absolute(*got, *want, 1e-9, &format!("{name} transit_times[{k}]"));
            }
            println!("{name}: odd and even depths off astropy by {largest:.3e} relative; {} transits, {} points in transit", counts.len(), stats.n_in_transit);
        }
    }

    fn series_weight_in(series: &PreparedSeries, period: f64, duration: f64, transit_time: f64) -> f64 {
        let half = 0.5 * period;
        let phase = transit_time - series.reference_time;
        series
            .elapsed
            .iter()
            .zip(&series.inverse_variance)
            .filter(|(t, _)| ((*t - phase + half).rem_euclid(period) - half).abs() < 0.5 * duration)
            .map(|(_, w)| w)
            .sum()
    }

    #[test]
    fn the_odd_even_mismatch_is_the_depth_difference_over_its_own_error() {
        let golden_case = case("box_white_errors");
        let (time, value, err) = series_of(golden_case);
        let series = prepare(&time, &value, err.as_deref()).unwrap();
        let best = &golden_case["best"];
        let (period, duration, transit_time) = (number(&best["period"]), number(&best["duration"]), number(&best["transit_time"]));
        let stats = transit_stats(&series, period, duration, transit_time);
        let odd_weight = series_weight_in(&series, 2.0 * period, duration, transit_time + period);
        let even_weight = series_weight_in(&series, 2.0 * period, duration, transit_time);
        let want = (stats.depth_odd.unwrap() - stats.depth_even.unwrap()).abs() / (1.0 / odd_weight + 1.0 / even_weight).sqrt();
        assert_relative(stats.odd_even_mismatch_sigma.unwrap(), want, 1e-9, "odd even mismatch");
        println!("box_white_errors: odd and even differ by {:.3} sigma", stats.odd_even_mismatch_sigma.unwrap());
    }

    #[test]
    fn the_search_of_wd1856_with_the_automatic_inputs_matches_astropy() {
        let golden_case = case("wd1856_e1");
        let (time, value, err) = series_of(golden_case);
        let search = box_least_squares(&time, &value, err.as_deref(), &BlsOptions::default()).unwrap();
        let want = floats(&golden_case["period"]);
        assert_eq!(search.n_periods, want.len());
        assert_eq!(search.period, want);
        assert_eq!(search.durations, floats(&golden_case["durations"]));
        assert!(search.weighted);
        assert_eq!(search.assumed_error, None);
        let best = &golden_case["best"];
        assert_relative(search.best_period, number(&best["period"]), 1e-12, "best period");
        let fit = BoxFit {
            power: search.best_power,
            depth: search.best_depth,
            depth_err: search.best_depth_err,
            duration: search.best_duration,
            transit_time: search.best_transit_time,
            depth_snr: search.best_depth_snr,
            log_likelihood: search.best_log_likelihood,
        };
        assert_best_matches(&fit, best, "wd1856_e1 search");
        assert_eq!(search.per_transit_count, [9, 10]);
        assert_eq!((search.n_transits, search.n_in_transit), (2, 19));
        assert_eq!(search.oversample, 10);
        assert_eq!(search.objective, BlsObjective::Likelihood);
        assert_eq!(search.frequency_factor, 1.0);
        assert_eq!(
            search.warnings,
            [
                "2 transits of the best period hold points inside the series: with fewer than 3 the period is not checked by a repeat and can be a multiple or a fraction of the true one".to_string(),
                format!(
                    "odd and even transits differ in depth by {:.1} sigma (odd {:.4e} +- {:.2e}, even {:.4e} +- {:.2e}): this can be an eclipsing binary at twice the period",
                    search.odd_even_mismatch_sigma.unwrap(),
                    search.depth_odd.unwrap(),
                    search.depth_odd_err.unwrap(),
                    search.depth_even.unwrap(),
                    search.depth_even_err.unwrap()
                ),
            ]
        );
        assert!(search.odd_even_mismatch_sigma.unwrap() > 1000.0, "{:?}", search.odd_even_mismatch_sigma);
        println!("wd1856: notes {:#?}", search.notes);
    }

    #[test]
    fn the_search_without_errors_weights_every_point_by_the_robust_scatter() {
        let golden_case = case("box_white");
        let (time, value, _) = series_of(golden_case);
        let durations = floats(&golden_case["durations"]);
        let options = BlsOptions {
            min_period: Some(1.0),
            max_period: Some(8.0),
            min_duration: Some(durations[0]),
            max_duration: Some(*durations.last().unwrap()),
            frequency_factor: Some(6.0),
            ..BlsOptions::default()
        };
        let search = box_least_squares(&time, &value, None, &options).unwrap();
        assert!(!search.weighted);
        assert_relative(search.assumed_error.unwrap(), number(&golden_case["assumed_error"]), 1e-12, "assumed error, astropy mad_std");
        assert_eq!(search.n_periods, 1819);
        assert_relative(search.best_period, number(&golden_case["best"]["period"]), 1e-12, "best period");
        assert_relative(search.best_depth, number(&golden_case["best"]["depth"]), TIGHT, "best depth");
        assert!(search.notes.iter().any(|note| note.starts_with("no errors given: every point gets the robust scatter 1.4826 x MAD of the values")), "{:#?}", search.notes);
        assert_eq!(search.warnings.len(), 1, "{:#?}", search.warnings);
        assert!(search.warnings[0].starts_with("between neighbouring periods a transit at the longest period moves by 9.5934e-2 d"), "{}", search.warnings[0]);
        assert_eq!(search.n_transits, 11);
    }

    #[test]
    fn a_grid_above_the_cap_is_widened_with_a_note_and_a_drift_warning() {
        let inputs = BlsInputs { min_period: 0.5, max_period: 500.0, min_duration: 0.02, max_duration: 0.2 };
        let durations = duration_grid(0.02, 0.2);
        let grid = period_grid(2000, 1000.0, &inputs, &durations, 10, 1.0).unwrap();
        assert_eq!(grid.period.len(), MAX_BLS_PERIODS);
        let widened = (2.0 - 0.002) / (MAX_BLS_PERIODS - 1) as f64;
        assert_relative(grid.frequency_step, widened, 1e-12, "widened step");
        assert_relative(grid.period[0], 0.5, 1e-15, "first period");
        assert_relative(*grid.period.last().unwrap(), 500.0, 1e-9, "last period");
        assert_eq!(grid.notes, [format!("period grid capped at 200000 periods: frequency step widened from 2.000000e-8 to {widened:.6e} per day")]);
        let warning = grid_drift_warning(1000.0, &grid, 0.02).unwrap();
        assert_eq!(
            warning,
            format!("between neighbouring periods a transit at the longest period moves by {:.4e} d across the series, more than the shortest duration of 2.0000e-2 d: a peak between two periods can be missed; narrow the period range or lengthen the shortest duration", 1000.0 * 500.0 * widened)
        );

        let heavy = period_grid(150_000, 1000.0, &inputs, &durations, 10, 1.0).unwrap();
        assert!(heavy.period.len() < MAX_BLS_PERIODS && heavy.period.len() > 1000, "{}", heavy.period.len());
        let bins = 0.02 / 10.0;
        let work: f64 = heavy.period.iter().map(|p| 150_000.0 + 11.0 * ((p / bins).ceil() + 100.0)).sum();
        assert!(work <= MAX_BLS_WORK && work > 0.9 * MAX_BLS_WORK, "{work:e}");

        let fine = period_grid(1000, 25.0, &BlsInputs { min_period: 1.0, max_period: 8.0, min_duration: 0.05, max_duration: 0.18 }, &[0.05, 0.18], 10, 1.0).unwrap();
        assert!(fine.notes.is_empty());
        assert_eq!(grid_drift_warning(25.0, &fine, 0.05), None);
    }

    fn regular_box_series(points: usize, cadence: f64, period: f64, duration: f64) -> (Vec<f64>, Vec<f64>) {
        let noise = crate::core::analysis::periodogram::test_series::uniform_deviates(points);
        let time: Vec<f64> = (0..points).map(|i| 100.0 + cadence * i as f64).collect();
        let value = time
            .iter()
            .zip(&noise)
            .map(|(t, u)| {
                let phase = (t - 100.37 + 0.5 * period).rem_euclid(period) - 0.5 * period;
                let dip = if phase.abs() < 0.5 * duration { 0.01 } else { 0.0 };
                1.0 - dip + 0.002 * (u - 0.5)
            })
            .collect();
        (time, value)
    }

    #[test]
    fn a_best_period_at_an_edge_and_durations_shorter_than_the_cadence_are_flagged() {
        let (time, value) = regular_box_series(1500, 0.02, 2.0, 0.12);
        let above = BlsOptions { min_period: Some(2.0005), max_period: Some(2.4), max_duration: Some(0.15), ..BlsOptions::default() };
        let search = box_least_squares(&time, &value, None, &above).unwrap();
        assert_eq!(search.best_period, search.period[0]);
        assert!(
            search.warnings.contains(&format!(
                "the highest power is at the shortest period searched, {:.6} d: the peak can lie below the range; lower the shortest period",
                search.period[0]
            )),
            "{:#?}",
            search.warnings
        );
        let below = BlsOptions { min_period: Some(1.7), max_period: Some(1.9995), max_duration: Some(0.15), ..BlsOptions::default() };
        let search = box_least_squares(&time, &value, None, &below).unwrap();
        assert_eq!(search.best_period, *search.period.last().unwrap());
        assert!(
            search.warnings.contains(&format!(
                "the highest power is at the longest period searched, {:.6} d: the peak can lie above the range; raise the longest period",
                search.best_period
            )),
            "{:#?}",
            search.warnings
        );
        let short = BlsOptions { min_duration: Some(0.01), max_duration: Some(0.15), min_period: Some(1.5), max_period: Some(2.5), ..BlsOptions::default() };
        let search = box_least_squares(&time, &value, None, &short).unwrap();
        assert!((search.best_period - 2.0).abs() < 0.01, "{}", search.best_period);
        assert_eq!(
            search.warnings,
            ["the shortest duration, 1.0000e-2 d, is shorter than the median spacing of the points, 2.0000e-2 d: a transit that short holds at most one point per crossing"]
        );
        assert_relative(search.cadence_days, 0.02, 1e-9, "cadence");
    }

    #[test]
    fn missing_points_are_dropped_and_unusable_errors_are_not_used() {
        let (mut time, mut value) = regular_box_series(600, 0.02, 2.0, 0.12);
        value[3] = f64::NAN;
        time[9] = f64::INFINITY;
        let mut err = vec![0.002; 600];
        err[20] = 0.0;
        let options = BlsOptions { min_period: Some(1.5), max_period: Some(2.5), max_duration: Some(0.15), ..BlsOptions::default() };
        let search = box_least_squares(&time, &value, Some(&err), &options).unwrap();
        assert_eq!((search.n_points, search.n_dropped), (598, 2));
        assert!(!search.weighted);
        assert_eq!(search.notes[0], "2 points without a finite time or value were left out");
        assert_eq!(search.notes[1], "errors not used: 1 of 598 points have no positive finite error; every point gets the same error");
        assert!(search.power.iter().all(|p| p.is_finite()));
        let weighted = box_least_squares(&time[10..], &value[10..], Some(&vec![0.002; 590]), &options).unwrap();
        assert!(weighted.weighted);
        assert_eq!(weighted.assumed_error, None);
        assert!(weighted.notes.contains(&"weights 1 / err^2".to_string()), "{:#?}", weighted.notes);
    }

    fn refusal(result: Result<BlsSearch>) -> String {
        format!("{:#}", result.unwrap_err())
    }

    #[test]
    fn inputs_that_cannot_be_searched_are_refused_with_the_reason() {
        let (time, value) = regular_box_series(600, 0.02, 2.0, 0.12);
        let default = BlsOptions { max_duration: Some(0.15), ..BlsOptions::default() };
        assert_eq!(
            refusal(box_least_squares(&time[0..3], &value[0..4], None, &default)),
            "time has 3 values and value has 4: they must have the same length"
        );
        assert_eq!(refusal(box_least_squares(&time, &value, Some(&[0.1, 0.2]), &default)), "err has 2 values for 600 points");
        assert_eq!(
            refusal(box_least_squares(&time[0..3], &value[0..3], None, &default)),
            "a period search needs at least 4 points with a finite time and value, got 3"
        );
        assert_eq!(refusal(box_least_squares(&[5.0; 4], &value[0..4], None, &default)), "every point has the same time: no period can be searched");
        assert_eq!(refusal(box_least_squares(&time, &[2.5; 600], None, &default)), "the values are constant: there is nothing to search");
        let reversed = BlsOptions { min_period: Some(3.0), max_period: Some(2.0), ..default };
        assert_eq!(refusal(box_least_squares(&time, &value, None, &reversed)), "the shortest period 3 d must be below the longest period 2 d");
        let long_box = BlsOptions { min_period: Some(0.5), max_period: Some(3.0), max_duration: Some(0.6), ..default };
        assert_eq!(refusal(box_least_squares(&time, &value, None, &long_box)), "the longest duration 0.6 d must be shorter than the shortest period 0.5 d");
        let crossed = BlsOptions { min_duration: Some(0.2), max_duration: Some(0.1), ..default };
        assert_eq!(refusal(box_least_squares(&time, &value, None, &crossed)), "the shortest duration 0.2 d must not exceed the longest duration 0.1 d");
        let zero = BlsOptions { min_duration: Some(0.0), ..default };
        assert_eq!(refusal(box_least_squares(&time, &value, None, &zero)), "the shortest duration 0 d must be a positive number of days");
        let negative = BlsOptions { min_period: Some(-1.0), ..default };
        assert_eq!(refusal(box_least_squares(&time, &value, None, &negative)), "the shortest period -1 d must be a positive number of days");
        let none = BlsOptions { oversample: Some(0), ..default };
        assert_eq!(refusal(box_least_squares(&time, &value, None, &none)), "oversample 0 must be between 1 and 100");
        let flat = BlsOptions { frequency_factor: Some(0.0), ..default };
        assert_eq!(refusal(box_least_squares(&time, &value, None, &flat)), "frequencyFactor 0 must be a positive number");
        let fine = BlsOptions { min_duration: Some(1e-6), max_duration: Some(1e-6), min_period: Some(1.0), max_period: Some(5.0), ..default };
        let width: f64 = 1e-6 / 10.0;
        assert_eq!(
            refusal(box_least_squares(&time, &value, None, &fine)),
            format!(
                "the longest period holds {} phase bins of {width:e} d, above the limit of 2000000: lengthen the shortest duration or shorten the longest period",
                (5.0 / width).ceil()
            )
        );
        assert_eq!(BlsObjective::parse("snr").unwrap(), BlsObjective::Snr);
        assert_eq!(format!("{:#}", BlsObjective::parse("chi2").unwrap_err()), "objective chi2 must be likelihood or snr");
    }

    #[test]
    fn median_spacing_ignores_repeated_times_and_order() {
        assert_eq!(median_spacing(&[3.0, 1.0, 2.0, 2.0, 7.0]), Some(1.0));
        assert_eq!(median_spacing(&[0.0, 1.0, 3.0, 6.0, 10.0]), Some(2.5));
        assert_eq!(median_spacing(&[4.0, 4.0]), None);
        assert_eq!(median_spacing(&[]), None);
    }

    #[test]
    #[ignore = "wall time of a search of 10,000 points over 50,000 periods; run by hand with --ignored --nocapture"]
    fn a_search_of_10000_points_over_50000_periods_recovers_the_period_and_prints_its_wall_time() {
        let points = 10_000;
        let noise = crate::core::analysis::periodogram::test_series::uniform_deviates(2 * points);
        let time: Vec<f64> = (0..points).map(|i| 27.0 * noise[i]).collect();
        let value: Vec<f64> = (0..points)
            .map(|i| {
                let phase = (time[i] - 1.3 + 1.6).rem_euclid(3.2) - 1.6;
                let dip = if phase.abs() < 0.06 { 0.003 } else { 0.0 };
                1.0 - dip + 0.004 * (noise[points + i] - 0.5)
            })
            .collect();
        let options = BlsOptions {
            min_period: Some(0.5),
            max_period: Some(13.5),
            min_duration: Some(0.04),
            max_duration: Some(0.2),
            frequency_factor: Some(0.7),
            ..BlsOptions::default()
        };
        let started = Instant::now();
        let search = box_least_squares(&time, &value, None, &options).unwrap();
        let elapsed = started.elapsed();
        assert!((search.best_period / 3.2 - 1.0).abs() < 0.002, "{}", search.best_period);
        println!(
            "{points} points, {} periods, {} durations: {:.3} s, best period {:.5} d, depth {:.3e} +- {:.1e}",
            search.n_periods,
            search.durations.len(),
            elapsed.as_secs_f64(),
            search.best_period,
            search.best_depth,
            search.best_depth_err
        );
    }
}
