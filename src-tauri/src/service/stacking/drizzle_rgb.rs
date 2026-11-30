use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use serde_json::json;

use super::combine::{ensure_output_dir, StackingRun, RES_COMPANION_PLANES};
use super::parse;
use crate::core::compose::drizzle_rgb::drizzle_rgb_with;
use crate::types::compose::{DrizzleRgbConfig, DrizzleRgbResult};
use crate::types::constants::{
    ALIGN_METHOD_AFFINE, ALIGN_METHOD_PHASE,
    DEFAULT_DRIZZLE_PIXFRAC, DEFAULT_DRIZZLE_SCALE, DEFAULT_DRIZZLE_SIGMA,
    DEFAULT_DRIZZLE_SIGMA_ITERS,
    STAGE_SAVE,
    RES_DIMENSIONS, RES_ELAPSED_MS, RES_FITS_PATH,
    RES_FRAME_COUNT_B, RES_FRAME_COUNT_G, RES_FRAME_COUNT_R,
    RES_INPUT_DIMS, RES_OUTPUT_DIMS,
    RES_PNG_PATH, RES_REJECTED_PIXELS, RES_SCALE, RES_WARNINGS,
};
use crate::types::stacking::{AlignmentMethod, DrizzleConfig};

const DRIZZLE_RGB_STEM: &str = "drizzle_rgb";

const ALIGNMENT_METHOD_LEGACY_AFFINE: &str = "zncc";

fn parse_alignment_method(name: Option<&str>) -> anyhow::Result<AlignmentMethod> {
    let Some(name) = name else {
        return Ok(AlignmentMethod::PhaseCorrelation);
    };
    match name.trim().to_ascii_lowercase().as_str() {
        ALIGN_METHOD_AFFINE | ALIGNMENT_METHOD_LEGACY_AFFINE => Ok(AlignmentMethod::Affine),
        ALIGN_METHOD_PHASE => Ok(AlignmentMethod::PhaseCorrelation),
        other => anyhow::bail!(
            "unknown alignment method '{other}' (supported: {ALIGN_METHOD_PHASE}, {ALIGN_METHOD_AFFINE}, {ALIGNMENT_METHOD_LEGACY_AFFINE})"
        ),
    }
}

pub fn drizzle_rgb_tick_total(counts: &[usize], align: bool) -> u64 {
    let channel_ticks = |n: usize| {
        let aligns = if align { n.saturating_sub(1) } else { 0 };
        n + aligns + usize::from(n > 0)
    };
    (counts.iter().map(|&n| channel_ticks(n)).sum::<usize>() + 1) as u64
}

fn drizzle_rgb_output_paths(dir: &str, stamp_ms: u128, save_fits: bool) -> (String, Option<String>) {
    let stem = format!("{}/{}_{}", dir, DRIZZLE_RGB_STEM, stamp_ms);
    (format!("{}.png", stem), save_fits.then(|| format!("{}.fits", stem)))
}

pub fn drizzle_rgb_json(result: &DrizzleRgbResult, elapsed_ms: u64) -> serde_json::Value {
    let (out_h, out_w) = result.output_dims;
    let (in_h, in_w) = result.input_dims;
    json!({
        RES_PNG_PATH: result.png_path,
        RES_FITS_PATH: result.fits_path,
        RES_DIMENSIONS: [out_w, out_h],
        RES_OUTPUT_DIMS: [out_w, out_h],
        RES_INPUT_DIMS: [in_w, in_h],
        RES_FRAME_COUNT_R: result.frame_count_r,
        RES_FRAME_COUNT_G: result.frame_count_g,
        RES_FRAME_COUNT_B: result.frame_count_b,
        RES_REJECTED_PIXELS: result.rejected_pixels,
        RES_ELAPSED_MS: elapsed_ms,
        RES_SCALE: result.scale,
        RES_WARNINGS: result.warnings,
        RES_COMPANION_PLANES: result.companion_planes,
    })
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct DrizzleRgbRequest {
    pub r_paths: Option<Vec<String>>,
    pub g_paths: Option<Vec<String>>,
    pub b_paths: Option<Vec<String>>,
    pub output_dir: String,
    pub scale: Option<f64>,
    pub pixfrac: Option<f64>,
    pub kernel: Option<String>,
    pub sigma_low: Option<f32>,
    pub sigma_high: Option<f32>,
    pub rejection: Option<String>,
    pub align: Option<bool>,
    pub alignment_method: Option<String>,
    pub wb_mode: Option<String>,
    pub wb_r: Option<f64>,
    pub wb_g: Option<f64>,
    pub wb_b: Option<f64>,
    pub scnr_enabled: Option<bool>,
    pub scnr_method: Option<String>,
    pub scnr_amount: Option<f64>,
    pub save_fits: Option<bool>,
}

impl DrizzleRgbRequest {
    pub fn tick_total(&self) -> u64 {
        let counts = [&self.r_paths, &self.g_paths, &self.b_paths].map(|paths| paths.as_ref().map_or(0, Vec::len));
        drizzle_rgb_tick_total(&counts, self.align.unwrap_or(true))
    }

    pub fn config(&self) -> anyhow::Result<DrizzleRgbConfig> {
        let scale_val = self.scale.unwrap_or(DEFAULT_DRIZZLE_SCALE);

        let k = parse::parse_drizzle_kernel(self.kernel.as_deref())?;
        let rejection_method = parse::parse_rejection_method(self.rejection.as_deref())?;

        let am = parse_alignment_method(self.alignment_method.as_deref())?;

        let drizzle_cfg = DrizzleConfig {
            scale: scale_val,
            pixfrac: self.pixfrac.unwrap_or(DEFAULT_DRIZZLE_PIXFRAC),
            kernel: k,
            sigma_low: self.sigma_low.unwrap_or(DEFAULT_DRIZZLE_SIGMA),
            sigma_high: self.sigma_high.unwrap_or(DEFAULT_DRIZZLE_SIGMA),
            sigma_iterations: DEFAULT_DRIZZLE_SIGMA_ITERS,
            align: self.align.unwrap_or(true),
            alignment_method: am,
            rejection: rejection_method,
        };

        let wb = parse::parse_wb(self.wb_mode.as_deref(), self.wb_r, self.wb_g, self.wb_b);

        let scnr_cfg = parse::parse_scnr_config(
            self.scnr_enabled,
            self.scnr_method.as_deref(),
            self.scnr_amount,
            None,
        );

        Ok(DrizzleRgbConfig {
            drizzle: drizzle_cfg,
            white_balance: wb,
            auto_stretch: true,
            linked_stf: false,
            scnr: scnr_cfg,
            align: self.align.unwrap_or(true),
            align_method: match am {
                AlignmentMethod::Affine => crate::types::compose::AlignMethod::Affine,
                AlignmentMethod::PhaseCorrelation => crate::types::compose::AlignMethod::PhaseCorrelation,
            },
        })
    }
}

pub fn drizzle_rgb(request: &DrizzleRgbRequest, run: &StackingRun) -> anyhow::Result<serde_json::Value> {
    let t0 = Instant::now();
    ensure_output_dir(&request.output_dir)?;

    let config = request.config()?;

    let stamp_ms = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis());
    let (png_path, fits_out) = drizzle_rgb_output_paths(&request.output_dir, stamp_ms, request.save_fits.unwrap_or(false));

    let result = drizzle_rgb_with(
        request.r_paths.as_deref(),
        request.g_paths.as_deref(),
        request.b_paths.as_deref(),
        &png_path,
        fits_out.as_deref(),
        &config,
        run.cancelled,
        run.on_stage,
        run.memory,
    )?;

    (run.on_stage)(STAGE_SAVE);

    Ok(drizzle_rgb_json(&result, t0.elapsed().as_millis() as u64))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::compose::ChannelStats;
    use crate::types::image::StfParams;

    #[test]
    fn star_based_alignment_accepts_the_affine_name_and_the_legacy_zncc_name() {
        assert_eq!(parse_alignment_method(Some("affine")).unwrap(), AlignmentMethod::Affine);
        assert_eq!(parse_alignment_method(Some("zncc")).unwrap(), AlignmentMethod::Affine);
        assert_eq!(parse_alignment_method(Some(" Affine ")).unwrap(), AlignmentMethod::Affine);
        assert_eq!(parse_alignment_method(Some("phase_correlation")).unwrap(), AlignmentMethod::PhaseCorrelation);
        assert_eq!(parse_alignment_method(None).unwrap(), AlignmentMethod::PhaseCorrelation);
    }

    #[test]
    fn an_unknown_alignment_method_is_refused_naming_the_value_and_the_accepted_names() {
        let request = DrizzleRgbRequest { alignment_method: Some(" Stars ".into()), ..DrizzleRgbRequest::default() };
        let outcome = request.config().map(|config| config.drizzle.alignment_method);
        let Err(error) = outcome else {
            panic!("the unknown alignment method 'stars' ran as {outcome:?}");
        };
        assert_eq!(error.to_string(), "unknown alignment method 'stars' (supported: phase_correlation, affine, zncc)");
    }

    #[test]
    fn each_drizzle_rgb_run_gets_its_own_output_names() {
        let (first_png, first_fits) = drizzle_rgb_output_paths("C:/out", 1, true);
        let (second_png, second_fits) = drizzle_rgb_output_paths("C:/out", 2, true);
        assert_ne!(first_png, second_png);
        assert_ne!(first_fits, second_fits);
        for path in [&first_png, &second_png, first_fits.as_ref().unwrap(), second_fits.as_ref().unwrap()] {
            let name = path.strip_prefix("C:/out/").expect("inside the output dir");
            assert!(name.starts_with("drizzle_rgb_") && !name.contains('/'), "{path}");
        }
        assert!(first_png.ends_with(".png") && first_fits.as_deref().is_some_and(|f| f.ends_with(".fits")));
        assert_eq!(drizzle_rgb_output_paths("C:/out", 1, false).1, None);
    }

    fn write_channel(dir: &tempfile::TempDir, prefix: &str, count: usize) -> Vec<String> {
        (0..count)
            .map(|i| {
                let path = dir.path().join(format!("{prefix}{i}.fits")).to_str().unwrap().to_string();
                let frame = ndarray::Array2::from_shape_fn((96, 96), |(y, x)| {
                    let d2 = (y as f32 - 40.0).powi(2) + (x as f32 - 52.0).powi(2);
                    100.0 + i as f32 + 1000.0 * (-d2 / 18.0).exp()
                });
                crate::infra::fits::writer::write_fits_mono(&path, &frame, None).unwrap();
                path
            })
            .collect()
    }

    #[test]
    fn drizzle_rgb_tick_total_covers_every_tick() {
        use crate::core::stacking::never_cancelled;
        use crate::types::compose::{AlignMethod, WhiteBalance};
        use std::sync::atomic::{AtomicU64, Ordering};
        let dir = tempfile::tempdir().unwrap();
        let (r, g) = (write_channel(&dir, "r", 2), write_channel(&dir, "g", 2));
        let png = dir.path().join("rgb.png").to_str().unwrap().to_string();
        for align in [true, false] {
            let config = DrizzleRgbConfig {
                drizzle: DrizzleConfig { align, scale: 1.0, ..DrizzleConfig::default() },
                white_balance: WhiteBalance::None,
                auto_stretch: false,
                align: false,
                align_method: AlignMethod::PhaseCorrelation,
                scnr: None,
                ..DrizzleRgbConfig::default()
            };
            let ticks = AtomicU64::new(0);
            let count = |_: &str| {
                ticks.fetch_add(1, Ordering::Relaxed);
            };
            let result = drizzle_rgb_with(Some(&r), Some(&g), None, &png, None, &config, &never_cancelled, &count, None).unwrap();
            assert_eq!((result.frame_count_r, result.frame_count_g), (2, 2), "align {align}");
            assert_eq!(drizzle_rgb_tick_total(&[2, 2, 0], align), ticks.load(Ordering::Relaxed) + 1, "align {align}");
        }
    }

    #[test]
    fn response_names_the_companion_planes_of_the_rgb_product() {
        use crate::types::stacking::CompanionPlanesSummary;
        let stats = || ChannelStats { min: 0.0, max: 1.0, median: 0.5, mean: 0.5 };
        let result = |companion_planes: Option<CompanionPlanesSummary>| DrizzleRgbResult {
            png_path: "out.png".into(),
            fits_path: Some("out.fits".into()),
            input_dims: (100, 150),
            output_dims: (200, 300),
            scale: 2.0,
            frame_count_r: 2,
            frame_count_g: 2,
            frame_count_b: 0,
            rejected_pixels: 0,
            stf_r: StfParams::default(),
            stf_g: StfParams::default(),
            stf_b: StfParams::default(),
            stats_r: stats(),
            stats_g: stats(),
            stats_b: stats(),
            scnr_applied: false,
            warnings: Vec::new(),
            companion_planes,
        };
        let summary = CompanionPlanesSummary {
            error_extension: None,
            weight_extension: Some("WHT"),
            weight_kind: "overlap",
            dq_frames: 4,
            error_frames: 2,
            weight_frames: 0,
            excluded_pixels: 9,
        };
        assert_eq!(
            drizzle_rgb_json(&result(Some(summary)), 5)["companion_planes"],
            serde_json::json!({
                "error_extension": null,
                "weight_extension": "WHT",
                "weight_kind": "overlap",
                "dq_frames": 4,
                "error_frames": 2,
                "weight_frames": 0,
                "excluded_pixels": 9,
            })
        );
        assert_eq!(drizzle_rgb_json(&result(None), 5)["companion_planes"], serde_json::Value::Null);
    }

    #[test]
    fn response_reports_the_applied_scale_and_true_input_dims() {
        let stats = || ChannelStats { min: 0.0, max: 1.0, median: 0.5, mean: 0.5 };
        let result = DrizzleRgbResult {
            png_path: "out.png".into(),
            fits_path: None,
            input_dims: (100, 150),
            output_dims: (400, 600),
            scale: 4.0,
            frame_count_r: 2,
            frame_count_g: 2,
            frame_count_b: 0,
            rejected_pixels: 7,
            stf_r: StfParams::default(),
            stf_g: StfParams::default(),
            stf_b: StfParams::default(),
            stats_r: stats(),
            stats_g: stats(),
            stats_b: stats(),
            scnr_applied: false,
            warnings: vec!["R: Frame 3 of 3 was left out of the drizzle".into()],
            companion_planes: None,
        };
        let json = drizzle_rgb_json(&result, 5);
        assert_eq!(json[RES_SCALE], 4.0);
        assert_eq!(json[RES_INPUT_DIMS], serde_json::json!([150, 100]));
        assert_eq!(json[RES_OUTPUT_DIMS], serde_json::json!([600, 400]));
        assert_eq!(json[RES_WARNINGS], serde_json::json!(["R: Frame 3 of 3 was left out of the drizzle"]));
    }
}
