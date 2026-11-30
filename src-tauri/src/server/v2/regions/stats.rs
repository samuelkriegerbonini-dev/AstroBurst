// astroburst headless server — contributed by Jae-Joon Lee <https://github.com/leejjoon>
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use astroburst_lib::infra::wcs_source::load_wcs;
use astroburst_lib::core::imaging::region::RegionShape;
use astroburst_lib::core::imaging::statistics::{
    empty_selection_reason, evaluate_noise, evaluate_noise_in_region, evaluate_noise_window, statistics_of_selection,
    RegionNoise,
};
use astroburst_lib::core::imaging::stats::{finite_slice_stats, percentile, ZeroRule};
use astroburst_lib::infra::cache::ImageEntry;
use astroburst_lib::math::sigma_clipped_stats;
use ndarray::{s, Array2};

use crate::error::{AppError, Result};
use crate::extractors::SessionExtractor;

use super::region::{region_values, RegionSpec};

const MAX_SIGMA_CLIP_ITERS: usize = 100;
const MAX_PERCENTILES: usize = 100;

#[derive(Deserialize)]
pub struct StatsParams {
    #[serde(default, alias = "ref")]
    pub image_ref: Option<String>,
    #[serde(default)]
    pub region: Option<RegionSpec>,
    #[serde(default)]
    pub sigma_clip: Option<SigmaClipParams>,
    #[serde(default)]
    pub percentiles: Vec<f64>,
    #[serde(default)]
    pub noise: bool,
    #[serde(default)]
    pub zero_rule: ZeroRule,
}

#[derive(Deserialize)]
pub struct SigmaClipParams {
    #[serde(default = "default_sigma")]
    pub sigma: f32,
    #[serde(default = "default_maxiters")]
    pub maxiters: usize,
}

fn default_sigma() -> f32 {
    3.0
}
fn default_maxiters() -> usize {
    5
}

fn pixel_window(arr: &Array2<f32>, region: &Value) -> Option<Array2<f32>> {
    let x = region.get("x")?.as_u64()? as usize;
    let y = region.get("y")?.as_u64()? as usize;
    let width = region.get("width")?.as_u64()? as usize;
    let height = region.get("height")?.as_u64()? as usize;
    let (rows, cols) = arr.dim();
    if width == 0 || height == 0 || x + width > cols || y + height > rows {
        return None;
    }
    Some(arr.slice(s![y..y + height, x..x + width]).to_owned())
}

fn noise_for_request(
    arr: &Array2<f32>,
    shape: Option<&RegionShape>,
    region: &Value,
    explicit_region: bool,
) -> Result<RegionNoise> {
    if let Some(shape) = shape {
        return evaluate_noise_in_region(arr, shape, None)
            .map_err(|e| AppError::BadRequest(format!("noise evaluation: {e:#}")));
    }
    if !explicit_region {
        return Ok(RegionNoise::Evaluated(evaluate_noise(arr)));
    }
    Ok(match pixel_window(arr, region) {
        Some(window) => evaluate_noise_window(&window),
        None => RegionNoise::Evaluated(evaluate_noise(arr)),
    })
}

fn rect_pixel_count(region: &Value) -> Option<u64> {
    let width = region.get("width")?.as_u64()?;
    let height = region.get("height")?.as_u64()?;
    Some(width * height)
}

fn bad_param(message: String, hint: &str) -> AppError {
    AppError::BadRequestWithHint { code: "bad_request", message, hint: Some(hint.into()) }
}

fn validate_stats_params(params: &StatsParams) -> Result<()> {
    if let Some(sc) = &params.sigma_clip {
        if !(1..=MAX_SIGMA_CLIP_ITERS).contains(&sc.maxiters) {
            return Err(bad_param(
                format!("sigma_clip.maxiters must be between 1 and {MAX_SIGMA_CLIP_ITERS}, got {}", sc.maxiters),
                "5 is the default",
            ));
        }
        if !(sc.sigma.is_finite() && sc.sigma > 0.0) {
            return Err(bad_param(
                format!("sigma_clip.sigma must be a finite number greater than 0, got {}", sc.sigma),
                "3.0 is the default",
            ));
        }
    }
    if params.percentiles.len() > MAX_PERCENTILES {
        return Err(bad_param(
            format!("at most {MAX_PERCENTILES} percentiles per request, got {}", params.percentiles.len()),
            "split the request",
        ));
    }
    if let Some(p) = params.percentiles.iter().find(|p| !(p.is_finite() && (0.0..=100.0).contains(*p))) {
        return Err(bad_param(format!("percentile {p} is outside 0..100"), "percentiles are given in percent"));
    }
    Ok(())
}

pub async fn stats(
    SessionExtractor(session): SessionExtractor,
    Json(mut params): Json<StatsParams>,
) -> Result<Json<Value>> {
    validate_stats_params(&params)?;
    let target = session.target_ref(params.image_ref.take()).await?;
    let entry = session
        .cache
        .get(&target)
        .ok_or_else(|| AppError::NotFound(format!("image ref {target} not found in session")))?;
    let wcs_path = session.wcs_source_path(&target);
    tokio::task::spawn_blocking(move || stats_body(&entry, target, &wcs_path, &params))
        .await
        .map_err(|e| AppError::Internal(anyhow::anyhow!("task panic: {e}")))?
        .map(Json)
}

fn stats_body(entry: &ImageEntry, target: String, wcs_path: &str, params: &StatsParams) -> Result<Value> {
    let arr = entry.arr();
    let wcs = entry.header().and_then(|h| load_wcs(wcs_path, h).ok());
    let values = region_values(arr, params.region.as_ref(), wcs.as_ref())?;
    let n_nan = match values.shape {
        Some(_) => values.n_nan,
        None => rect_pixel_count(&values.region)
            .map(|total| total.saturating_sub(values.finite.len() as u64))
            .unwrap_or(values.n_nan),
    };
    let (exact, mut finite) = statistics_of_selection(arr, params.zero_rule, values.finite, n_nan);
    let base = finite_slice_stats(&mut finite);

    let mut body = json!({
        "ref": target,
        "region": values.region,
        "min": base.min,
        "max": base.max,
        "median": base.median,
        "mad": base.mad,
        "sigma": base.sigma,
        "mean": base.mean,
        "valid_count": base.valid_count,
        "n_nan": n_nan,
        "avg_dev": exact.avg_dev,
        "bwmv_sqrt": exact.bwmv_sqrt,
        "std_dev": exact.std_dev,
        "count_fraction": exact.fraction,
        "nan_count": exact.nan_count,
        "zero_rule": exact.zero_rule,
    });

    if params.noise {
        let explicit_region = params.region.is_some();
        let noise = noise_for_request(arr, values.shape.as_ref(), &body["region"], explicit_region)?;
        body["noise"] = serde_json::to_value(noise.evaluation())
            .map_err(|e| AppError::Internal(anyhow::anyhow!("serialising noise evaluation: {e}")))?;
        body["noise_note"] = json!(noise.note());
    }

    if let Some(shape) = &values.shape {
        body["sum"] = json!(finite.iter().map(|&v| v as f64).sum::<f64>());
        body["area"] = json!(shape.area());
    }

    if let Some(sc) = &params.sigma_clip {
        let mut vals = finite.clone();
        let n_input = vals.len();
        let (median, std) = sigma_clipped_stats(&mut vals, sc.sigma, sc.maxiters);
        let n_survivors = vals.len();
        let n_rejected = n_input - n_survivors;
        let mean = (n_survivors > 0).then(|| vals.iter().map(|&v| v as f64).sum::<f64>() / n_survivors as f64);
        body["clipped"] = json!({
            "mean": mean,
            "median": median,
            "std": std,
            "n_rejected": n_rejected,
        });
    }

    if !params.percentiles.is_empty() {
        let results: Vec<Value> = params
            .percentiles
            .iter()
            .map(|&p| {
                let v = percentile(&mut finite, p / 100.0);
                json!({ "percentile": p, "value": v })
            })
            .collect();
        body["percentiles"] = json!(results);
    }

    if let Some(reason) = empty_selection_reason(&exact) {
        for key in ["min", "max", "median", "mad", "sigma", "mean", "avg_dev", "bwmv_sqrt", "std_dev", "sum"] {
            if body.get(key).is_some() {
                body[key] = Value::Null;
            }
        }
        body["empty_reason"] = json!(reason);
    }

    Ok(body)
}

#[cfg(test)]
mod tests {
    use astroburst_lib::core::imaging::stats::compute_image_stats;
    use astroburst_lib::types::constants::MAD_TO_SIGMA;
    use ndarray::Array2;

    use super::*;

    #[test]
    fn finite_stats_keeps_zero_and_negative_pixels() {
        let region = Array2::from_shape_vec((2, 3), vec![-5.0f32, -1.0, 0.0, 2.0, 6.0, f32::NAN]).unwrap();
        let mut finite: Vec<f32> = region.iter().copied().filter(|v| v.is_finite()).collect();
        let s = finite_slice_stats(&mut finite);

        assert_eq!(s.valid_count, 5);
        assert_eq!(s.min, -5.0);
        assert_eq!(s.max, 6.0);
        assert!((s.mean - 0.4).abs() < 1e-12);
        assert_eq!(s.median, 0.0);
        assert_eq!(s.mad, 2.0);
        assert!((s.sigma - 2.0 * MAD_TO_SIGMA).abs() < 1e-12);

        let core = compute_image_stats(&region);
        assert_eq!(core.valid_count, 4);
        assert_eq!(core.min, -5.0);
    }

    #[test]
    fn sigma_clip_on_an_all_nan_image_reports_no_measurement() {
        let cache = astroburst_lib::infra::cache::ImageCache::new(4, 1 << 20);
        let arr = Array2::from_elem((3, 3), f32::NAN);
        let stats = compute_image_stats(&arr);
        cache.insert_synthetic("all-nan", std::sync::Arc::new(arr), stats);
        let entry = cache.get("all-nan").unwrap();
        let params = StatsParams {
            image_ref: None,
            region: None,
            sigma_clip: Some(SigmaClipParams { sigma: 3.0, maxiters: 5 }),
            percentiles: Vec::new(),
            noise: false,
            zero_rule: ZeroRule::Auto,
        };

        let body = stats_body(&entry, "all-nan".into(), "", &params).unwrap();

        assert_eq!(body["clipped"], json!({ "mean": null, "median": null, "std": null, "n_rejected": 0 }));
        assert!(body["mean"].is_null() && body["median"].is_null() && body["min"].is_null(), "{body}");
        assert_eq!(body["valid_count"], 0);
        assert!(body["empty_reason"].as_str().unwrap().contains("9 non-finite"), "{body}");
    }

    const ZERO_RULE_GOLDENS: &str = include_str!("../../../../tests/fixtures/zero_rule/zero_rule_goldens.json");

    fn zero_rule_case(name: &str) -> (Array2<f32>, Value) {
        let doc: Value = serde_json::from_str(ZERO_RULE_GOLDENS).unwrap();
        let found = doc["cases"].as_array().unwrap().iter().find(|c| c["name"] == name).unwrap().clone();
        let rows = found["rows"].as_u64().unwrap() as usize;
        let cols = found["cols"].as_u64().unwrap() as usize;
        let values = found["values"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap() as f32).collect();
        (Array2::from_shape_vec((rows, cols), values).unwrap(), found)
    }

    fn zero_rule_body(name: &str, request: Value) -> (Value, Value) {
        let (arr, golden) = zero_rule_case(name);
        let cache = astroburst_lib::infra::cache::ImageCache::new(4, 1 << 20);
        let stats = compute_image_stats(&arr);
        cache.insert_synthetic(name, std::sync::Arc::new(arr), stats);
        let entry = cache.get(name).unwrap();
        let params: StatsParams = serde_json::from_value(request).unwrap();
        (stats_body(&entry, name.into(), "", &params).unwrap(), golden)
    }

    #[test]
    fn zero_rule_auto_stats_match_the_desktop_on_a_poisson_count_image_and_a_zero_border_mosaic() {
        for name in ["poisson_counts", "zero_border_mosaic"] {
            let (body, golden) = zero_rule_body(name, json!({}));
            let want = &golden["whole"]["auto"];
            assert_eq!(body["valid_count"], want["count"], "{name}: {body}");
            let mean = body["mean"].as_f64().unwrap();
            let expected = want["mean"].as_f64().unwrap();
            assert!((mean - expected).abs() <= 1e-12 * expected.abs().max(1.0), "{name} mean {mean} vs numpy {expected}");
            assert_eq!(body["median"], want["median"], "{name}");
            assert_eq!(body["zero_rule"]["requested"], "auto");
            assert_eq!(body["zero_rule"]["applied"], golden["auto_applied"]);
            assert_eq!(body["zero_rule"]["zeros_left_out"], want["zeros_left_out"]);
        }
    }

    #[test]
    fn zero_rule_forced_in_the_request_overrides_the_automatic_choice() {
        for (name, rule) in [("poisson_counts", "padding"), ("zero_border_mosaic", "data")] {
            let (body, golden) = zero_rule_body(name, json!({ "zero_rule": rule }));
            let want = &golden["whole"][rule];
            assert_eq!(body["valid_count"], want["count"], "{name} {rule}");
            assert_eq!(body["median"], want["median"], "{name} {rule}");
            assert_eq!(
                body["zero_rule"],
                json!({ "requested": rule, "applied": rule, "zeros_left_out": want["zeros_left_out"], "nonfinite_left_out": 0 })
            );
        }
        assert!(serde_json::from_value::<StatsParams>(json!({ "zero_rule": "bogus" })).is_err());
    }

    #[test]
    fn zero_rule_a_selection_of_only_padding_reports_no_numbers_and_the_reason() {
        let region = json!({ "type": "shape", "shape": "circle", "x": 2.0, "y": 12.0, "r": 2.0, "system": "image" });
        let (body, _) = zero_rule_body("zero_border_mosaic", json!({ "region": region, "sigma_clip": {}, "percentiles": [50] }));
        assert_eq!(body["valid_count"], 0, "{body}");
        for key in ["mean", "median", "min", "max", "std_dev", "sum"] {
            assert!(body[key].is_null(), "{key}: {body}");
        }
        assert_eq!(body["zero_rule"]["zeros_left_out"], 13);
        assert!(body["empty_reason"].as_str().unwrap().contains("13 exact zeros left out as padding"), "{body}");
        assert_eq!(body["clipped"]["n_rejected"], 0);
        assert!(body["percentiles"][0]["value"].is_null(), "{body}");
    }

    #[test]
    fn finite_stats_matches_core_for_positive_data_and_handles_empty() {
        let region = Array2::from_shape_vec(
            (4, 4),
            vec![
                100.0f32, 101.0, 102.0, 103.0,
                104.0, 105.0, 106.0, 107.0,
                108.0, 109.0, 110.0, 111.0,
                112.0, 8000.0, 9000.0, f32::NAN,
            ],
        )
        .unwrap();
        let mut finite: Vec<f32> = region.iter().copied().filter(|v| v.is_finite()).collect();
        let ours = finite_slice_stats(&mut finite);
        let core = compute_image_stats(&region);
        assert_eq!(ours.valid_count, core.valid_count);
        assert_eq!(ours.min, core.min);
        assert_eq!(ours.max, core.max);
        assert_eq!(ours.median, core.median);
        assert_eq!(ours.mad, core.mad);
        assert!((ours.mean - core.mean).abs() < 1e-9);

        let empty = finite_slice_stats(&mut []);
        assert_eq!(empty.valid_count, 0);
    }
}
