export interface AppConfig {
  astrometry_api_url: string;
  plate_solve_timeout_secs: number;
  output_max_size_mb: number | null;
  mast_token_transport: "header" | "cookie" | null;
  data_dir_override: string | null;
  mast_quota_gb: number | null;
}

export interface LoadedConfig extends AppConfig {
  version: number;
  warnings: string[];
}

export interface ApiKeyResult {
  stored: boolean;
  hint: string | null;
  service: string;
}
