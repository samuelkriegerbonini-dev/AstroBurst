use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

pub const CONFIG_VERSION: u32 = 1;

pub const RETIRED_FIELDS: [&str; 6] = [
    "default_output_dir",
    "plate_solve_max_stars",
    "auto_stretch_target_bg",
    "auto_stretch_shadow_k",
    "astrometry_api_key",
    "mast_token_transport",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    #[serde(default)]
    pub version: u32,
    pub astrometry_api_url: String,
    pub plate_solve_timeout_secs: u64,
    #[serde(default)]
    pub output_max_size_mb: Option<u64>,
    #[serde(default)]
    pub data_dir_override: Option<String>,
    #[serde(default)]
    pub mast_quota_gb: Option<f64>,
    #[serde(default)]
    pub external_catalogs: BTreeMap<String, String>,
    #[serde(default)]
    pub siril_catalog_dir: Option<String>,
    #[serde(default)]
    pub filter_datasets: BTreeMap<String, BTreeMap<String, CustomFilter>>,
    #[serde(default = "checks_for_updates_by_default")]
    pub updater_auto_check: bool,
    #[serde(default)]
    pub updater_last_auto_check: Option<u64>,
}

fn checks_for_updates_by_default() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CustomFilter {
    #[serde(rename = "lambda")]
    pub pivot_angstrom: f64,
    pub instrument: String,
    pub group: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            version: CONFIG_VERSION,
            astrometry_api_url: "https://nova.astrometry.net".into(),
            plate_solve_timeout_secs: 120,
            output_max_size_mb: None,
            data_dir_override: None,
            mast_quota_gb: None,
            external_catalogs: BTreeMap::new(),
            siril_catalog_dir: None,
            filter_datasets: BTreeMap::new(),
            updater_auto_check: checks_for_updates_by_default(),
            updater_last_auto_check: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{AppConfig, RETIRED_FIELDS};

    #[test]
    fn settings_that_nothing_reads_are_not_reported() {
        let value = serde_json::to_value(AppConfig::default()).unwrap();
        for field in RETIRED_FIELDS {
            assert!(value.get(field).is_none(), "{field} is still sent to the settings panel");
        }
    }

    #[test]
    fn a_stored_config_with_the_retired_mast_token_transport_still_loads() {
        let stored = serde_json::json!({
            "astrometry_api_url": "https://nova.astrometry.net",
            "plate_solve_timeout_secs": 120,
            "mast_token_transport": "header"
        });
        let config: AppConfig = serde_json::from_value(stored).unwrap();
        assert_eq!(config.plate_solve_timeout_secs, 120);
        let written = serde_json::to_value(&config).unwrap();
        assert!(written.get("mast_token_transport").is_none());
    }

    #[test]
    fn a_stored_config_with_retired_settings_still_loads() {
        let stored = serde_json::json!({
            "astrometry_api_key": null,
            "astrometry_api_url": "https://nova.astrometry.net",
            "default_output_dir": "/data/out",
            "plate_solve_timeout_secs": 300,
            "plate_solve_max_stars": 250,
            "auto_stretch_target_bg": 0.15,
            "auto_stretch_shadow_k": -1.5
        });
        let config: AppConfig = serde_json::from_value(stored).unwrap();
        assert_eq!(config.plate_solve_timeout_secs, 300);
        let written = serde_json::to_value(&config).unwrap();
        for field in RETIRED_FIELDS {
            assert!(written.get(field).is_none(), "{field} was written back");
        }
    }
}
