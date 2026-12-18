export interface PeriodogramResult {
  frequency: number[];
  power: number[];
  best_frequency: number;
  best_period: number;
  best_power: number;
  n_points: number;
  n_dropped: number;
  n_frequencies: number;
  baseline_days: number;
  frequency_step: number;
  normalization: "standard";
  weighted: boolean;
  false_alarm_probability: number | null;
  fap_method: "baluev";
  notes: string[];
  warnings: string[];
  elapsed_ms: number;
}

export interface PeriodogramOptions {
  minFrequency?: number | null;
  maxFrequency?: number | null;
  samplesPerPeak?: number | null;
}

export type BlsObjective = "likelihood" | "snr";

export interface BlsResult {
  period: number[];
  power: number[];
  best_period: number;
  best_power: number;
  best_transit_time: number;
  best_duration: number;
  best_depth: number;
  best_depth_err: number;
  best_depth_snr: number;
  best_log_likelihood: number;
  n_transits: number;
  n_in_transit: number;
  transit_times: number[];
  per_transit_count: number[];
  depth_odd: number | null;
  depth_odd_err: number | null;
  depth_even: number | null;
  depth_even_err: number | null;
  odd_even_mismatch_sigma: number | null;
  n_points: number;
  n_dropped: number;
  n_periods: number;
  baseline_days: number;
  cadence_days: number;
  min_period: number;
  max_period: number;
  min_duration: number;
  max_duration: number;
  frequency_step: number;
  frequency_factor: number;
  durations: number[];
  oversample: number;
  objective: BlsObjective;
  weighted: boolean;
  assumed_error: number | null;
  notes: string[];
  warnings: string[];
  elapsed_ms: number;
}

export interface BlsOptions {
  minPeriod?: number | null;
  maxPeriod?: number | null;
  minDuration?: number | null;
  maxDuration?: number | null;
  objective?: BlsObjective | null;
  frequencyFactor?: number | null;
  oversample?: number | null;
}
