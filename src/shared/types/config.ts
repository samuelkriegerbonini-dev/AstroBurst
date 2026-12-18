export interface AppConfig {
  astrometry_api_url: string;
  plate_solve_timeout_secs: number;
  output_max_size_mb: number | null;
  data_dir_override: string | null;
  mast_quota_gb: number | null;
  updater_auto_check: boolean;
}

export interface LoadedConfig extends AppConfig {
  updater_last_auto_check?: number | null;
  version: number;
  warnings: string[];
}

export interface ApiKeyResult {
  stored: boolean;
  hint: string | null;
  service: string;
}
