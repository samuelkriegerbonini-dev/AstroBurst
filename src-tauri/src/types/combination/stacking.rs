use ndarray::Array2;
use serde::{Deserialize, Serialize};

use crate::types::compose::AlignMethod;
use crate::types::constants::{DEFAULT_DRIZZLE_PIXFRAC, DEFAULT_DRIZZLE_SCALE, KERNEL_GAUSSIAN, KERNEL_LANCZOS, KERNEL_LANCZOS3, KERNEL_SQUARE};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RejectionMethod {
    None,
    #[default]
    SigmaClip,
    WinsorizedSigmaClip,
    LinearFitClip,
    PercentileClip,
    MinMax,
}

impl RejectionMethod {
    pub const SUPPORTED: &'static str =
        "none, sigma_clip, winsorized_sigma_clip, linear_fit_clip, percentile_clip, min_max";

    pub fn from_name(name: &str) -> Result<Self, String> {
        match name.trim().to_ascii_lowercase().as_str() {
            "none" => Ok(RejectionMethod::None),
            "sigma_clip" | "sigma" => Ok(RejectionMethod::SigmaClip),
            "winsorized_sigma_clip" | "winsorized" => Ok(RejectionMethod::WinsorizedSigmaClip),
            "linear_fit_clip" | "linear_fit" => Ok(RejectionMethod::LinearFitClip),
            "percentile_clip" | "percentile" => Ok(RejectionMethod::PercentileClip),
            "min_max" | "minmax" => Ok(RejectionMethod::MinMax),
            other => Err(format!(
                "unknown rejection method '{other}' (supported: {})",
                Self::SUPPORTED
            )),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            RejectionMethod::None => "none",
            RejectionMethod::SigmaClip => "sigma_clip",
            RejectionMethod::WinsorizedSigmaClip => "winsorized_sigma_clip",
            RejectionMethod::LinearFitClip => "linear_fit_clip",
            RejectionMethod::PercentileClip => "percentile_clip",
            RejectionMethod::MinMax => "min_max",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CombineMethod {
    #[default]
    Mean,
    Median,
    Min,
    Max,
}

impl CombineMethod {
    pub const SUPPORTED: &'static str = "mean, median, min, max";

    pub fn from_name(name: &str) -> Result<Self, String> {
        match name.trim().to_ascii_lowercase().as_str() {
            "mean" | "average" => Ok(CombineMethod::Mean),
            "median" => Ok(CombineMethod::Median),
            "min" | "minimum" => Ok(CombineMethod::Min),
            "max" | "maximum" => Ok(CombineMethod::Max),
            other => Err(format!(
                "unknown combine method '{other}' (supported: {})",
                Self::SUPPORTED
            )),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            CombineMethod::Mean => "mean",
            CombineMethod::Median => "median",
            CombineMethod::Min => "min",
            CombineMethod::Max => "max",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum NormalizationMethod {
    None,
    Additive,
    Multiplicative,
    #[default]
    AdditiveScaling,
    MultiplicativeScaling,
}

impl NormalizationMethod {
    pub const SUPPORTED: &'static str =
        "none, additive, multiplicative, additive_scaling, multiplicative_scaling";

    pub fn from_name(name: &str) -> Result<Self, String> {
        match name.trim().to_ascii_lowercase().as_str() {
            "none" => Ok(NormalizationMethod::None),
            "additive" => Ok(NormalizationMethod::Additive),
            "multiplicative" => Ok(NormalizationMethod::Multiplicative),
            "additive_scaling" | "additive_with_scaling" => Ok(NormalizationMethod::AdditiveScaling),
            "multiplicative_scaling" | "multiplicative_with_scaling" => {
                Ok(NormalizationMethod::MultiplicativeScaling)
            }
            other => Err(format!(
                "unknown normalization method '{other}' (supported: {})",
                Self::SUPPORTED
            )),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            NormalizationMethod::None => "none",
            NormalizationMethod::Additive => "additive",
            NormalizationMethod::Multiplicative => "multiplicative",
            NormalizationMethod::AdditiveScaling => "additive_scaling",
            NormalizationMethod::MultiplicativeScaling => "multiplicative_scaling",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RejectionNormalization {
    None,
    #[default]
    ScaleOffset,
}

impl RejectionNormalization {
    pub const SUPPORTED: &'static str = "none, scale_offset";

    pub fn from_name(name: &str) -> Result<Self, String> {
        match name.trim().to_ascii_lowercase().as_str() {
            "none" => Ok(RejectionNormalization::None),
            "scale_offset" | "scale+offset" => Ok(RejectionNormalization::ScaleOffset),
            other => Err(format!(
                "unknown rejection normalization '{other}' (supported: {})",
                Self::SUPPORTED
            )),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            RejectionNormalization::None => "none",
            RejectionNormalization::ScaleOffset => "scale_offset",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RejectionParams {
    pub rejection: RejectionMethod,
    pub combine: CombineMethod,
    pub sigma_low: f32,
    pub sigma_high: f32,
    pub max_iterations: usize,
    pub winsor_cutoff: f32,
    pub percentile_low: f32,
    pub percentile_high: f32,
    pub minmax_low: usize,
    pub minmax_high: usize,
}

impl Default for RejectionParams {
    fn default() -> Self {
        Self {
            rejection: RejectionMethod::SigmaClip,
            combine: CombineMethod::Mean,
            sigma_low: 4.0,
            sigma_high: 3.0,
            max_iterations: 5,
            winsor_cutoff: 5.0,
            percentile_low: 0.2,
            percentile_high: 0.1,
            minmax_low: 1,
            minmax_high: 1,
        }
    }
}

#[derive(Debug, Clone)]
pub struct StackConfig {
    pub sigma_low: f32,
    pub sigma_high: f32,
    pub max_iterations: usize,
    pub align: bool,
    pub align_method: AlignMethod,
    pub weights: Option<Vec<f64>>,
    pub rejection: RejectionMethod,
    pub combine: CombineMethod,
    pub normalization: NormalizationMethod,
    pub rejection_normalization: RejectionNormalization,
    pub winsor_cutoff: f32,
    pub percentile_low: f32,
    pub percentile_high: f32,
    pub minmax_low: usize,
    pub minmax_high: usize,
    pub rejection_maps: bool,
}

impl Default for StackConfig {
    fn default() -> Self {
        let rejection = RejectionParams::default();
        Self {
            sigma_low: rejection.sigma_low,
            sigma_high: rejection.sigma_high,
            max_iterations: rejection.max_iterations,
            align: true,
            align_method: AlignMethod::default(),
            weights: None,
            rejection: rejection.rejection,
            combine: rejection.combine,
            normalization: NormalizationMethod::AdditiveScaling,
            rejection_normalization: RejectionNormalization::ScaleOffset,
            winsor_cutoff: rejection.winsor_cutoff,
            percentile_low: rejection.percentile_low,
            percentile_high: rejection.percentile_high,
            minmax_low: rejection.minmax_low,
            minmax_high: rejection.minmax_high,
            rejection_maps: false,
        }
    }
}

impl StackConfig {
    pub fn rejection_params(&self) -> RejectionParams {
        RejectionParams {
            rejection: self.rejection,
            combine: self.combine,
            sigma_low: self.sigma_low,
            sigma_high: self.sigma_high,
            max_iterations: self.max_iterations,
            winsor_cutoff: self.winsor_cutoff,
            percentile_low: self.percentile_low,
            percentile_high: self.percentile_high,
            minmax_low: self.minmax_low,
            minmax_high: self.minmax_high,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct FrameAlignment {
    pub method: String,
    pub confidence: Option<f64>,
    pub included: bool,
    pub rejection: Option<String>,
    pub transform: Option<[f64; 6]>,
    pub rejection_terms: Option<(f64, f64)>,
    pub star_fit: Option<StarFit>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StarFit {
    pub matched_stars: usize,
    pub inliers: usize,
    pub residual_px: f64,
}

impl FrameAlignment {
    pub fn reference() -> Self {
        Self::untransformed("reference")
    }

    pub fn unaligned() -> Self {
        Self::untransformed("none")
    }

    fn untransformed(method: &str) -> Self {
        Self {
            method: method.into(),
            confidence: None,
            included: true,
            rejection: None,
            transform: None,
            rejection_terms: None,
            star_fit: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WeightKind {
    FrameCount,
    FrameWeights,
    InverseVariance,
    FrameWeightsInverseVariance,
    Overlap,
    OverlapInverseVariance,
    Relative,
    FrameWeightsRelative,
    OverlapRelative,
}

impl WeightKind {
    pub const ALL: [WeightKind; 9] = [
        WeightKind::FrameCount,
        WeightKind::FrameWeights,
        WeightKind::InverseVariance,
        WeightKind::FrameWeightsInverseVariance,
        WeightKind::Overlap,
        WeightKind::OverlapInverseVariance,
        WeightKind::Relative,
        WeightKind::FrameWeightsRelative,
        WeightKind::OverlapRelative,
    ];

    pub fn name(self) -> &'static str {
        match self {
            WeightKind::FrameCount => "frames",
            WeightKind::FrameWeights => "weights",
            WeightKind::InverseVariance => "ivar",
            WeightKind::FrameWeightsInverseVariance => "weights_ivar",
            WeightKind::Overlap => "overlap",
            WeightKind::OverlapInverseVariance => "overlap_ivar",
            WeightKind::Relative => "relative",
            WeightKind::FrameWeightsRelative => "weights_relative",
            WeightKind::OverlapRelative => "overlap_relative",
        }
    }

    pub fn from_name(name: &str) -> Option<WeightKind> {
        let name = name.trim();
        Self::ALL.into_iter().find(|kind| kind.name().eq_ignore_ascii_case(name))
    }

    pub fn is_inverse_variance(self) -> bool {
        matches!(self, WeightKind::InverseVariance | WeightKind::OverlapInverseVariance)
    }
}

pub const PRODUCT_ERROR_EXTNAME: &str = "ERR";
pub const PRODUCT_WEIGHT_EXTNAME: &str = "WHT";
pub const WEIGHT_KIND_MIXED: &str = "mixed";
pub const WEIGHT_KIND_CARD: &str = "WHTTYPE";

#[derive(Debug, Clone)]
pub struct ProductPlanes {
    pub error: Option<Array2<f32>>,
    pub weight: Array2<f32>,
    pub weight_kind: WeightKind,
    pub dq_frames: usize,
    pub error_frames: usize,
    pub weight_frames: usize,
    pub excluded_pixels: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CompanionPlanesSummary {
    pub error_extension: Option<&'static str>,
    pub weight_extension: Option<&'static str>,
    pub weight_kind: &'static str,
    pub dq_frames: usize,
    pub error_frames: usize,
    pub weight_frames: usize,
    pub excluded_pixels: u64,
}

impl ProductPlanes {
    pub fn summary(&self) -> CompanionPlanesSummary {
        CompanionPlanesSummary {
            error_extension: self.error.as_ref().map(|_| PRODUCT_ERROR_EXTNAME),
            weight_extension: Some(PRODUCT_WEIGHT_EXTNAME),
            weight_kind: self.weight_kind.name(),
            dq_frames: self.dq_frames,
            error_frames: self.error_frames,
            weight_frames: self.weight_frames,
            excluded_pixels: self.excluded_pixels,
        }
    }
}

#[derive(Debug, Clone)]
pub struct StackResult {
    pub image: Array2<f32>,
    pub frame_count: usize,
    pub rejected_pixels: u64,
    pub offsets: Vec<(i32, i32)>,
    pub rejection_low: Option<Array2<u16>>,
    pub rejection_high: Option<Array2<u16>>,
    pub normalization_applied: Vec<(f64, f64)>,
    pub weights_applied: Vec<Option<f64>>,
    pub alignment: Vec<FrameAlignment>,
    pub warnings: Vec<String>,
    pub planes: Option<ProductPlanes>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AlignmentMethod {
    PhaseCorrelation,
    Affine,
}

impl Default for AlignmentMethod {
    fn default() -> Self {
        Self::PhaseCorrelation
    }
}

#[derive(Debug, Clone)]
pub struct DrizzleConfig {
    pub scale: f64,
    pub pixfrac: f64,
    pub kernel: DrizzleKernel,
    pub sigma_low: f32,
    pub sigma_high: f32,
    pub sigma_iterations: usize,
    pub align: bool,
    pub alignment_method: AlignmentMethod,
    pub rejection: RejectionMethod,
}

impl Default for DrizzleConfig {
    fn default() -> Self {
        Self {
            scale: DEFAULT_DRIZZLE_SCALE,
            pixfrac: DEFAULT_DRIZZLE_PIXFRAC,
            kernel: DrizzleKernel::Square,
            sigma_low: 3.0,
            sigma_high: 3.0,
            sigma_iterations: 5,
            align: true,
            alignment_method: AlignmentMethod::default(),
            rejection: RejectionMethod::SigmaClip,
        }
    }
}

impl DrizzleConfig {
    pub fn rejection_params(&self) -> RejectionParams {
        RejectionParams {
            rejection: self.rejection,
            combine: CombineMethod::Mean,
            sigma_low: self.sigma_low,
            sigma_high: self.sigma_high,
            max_iterations: self.sigma_iterations.max(1),
            ..RejectionParams::default()
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DrizzleKernel {
    Square,
    Gaussian,
    Lanczos3,
}

impl DrizzleKernel {
    pub const SUPPORTED: &'static str = "square, gaussian, lanczos3, lanczos";

    pub fn from_name(name: &str) -> Result<Self, String> {
        match name.trim().to_ascii_lowercase().as_str() {
            KERNEL_SQUARE => Ok(DrizzleKernel::Square),
            KERNEL_GAUSSIAN => Ok(DrizzleKernel::Gaussian),
            KERNEL_LANCZOS3 | KERNEL_LANCZOS => Ok(DrizzleKernel::Lanczos3),
            other => Err(format!(
                "unknown kernel '{other}' (supported: {})",
                Self::SUPPORTED
            )),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            DrizzleKernel::Square => KERNEL_SQUARE,
            DrizzleKernel::Gaussian => KERNEL_GAUSSIAN,
            DrizzleKernel::Lanczos3 => KERNEL_LANCZOS3,
        }
    }
}

#[derive(Debug, Clone)]
pub struct DrizzleResult {
    pub image: Array2<f32>,
    pub frame_count: usize,
    pub output_scale: f64,
    pub input_dims: (usize, usize),
    pub output_dims: (usize, usize),
    pub offsets: Vec<(f64, f64)>,
    pub rejected_pixels: u64,
    pub alignment: Vec<FrameAlignment>,
    pub warnings: Vec<String>,
    pub planes: Option<ProductPlanes>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RLConfig {
    pub iterations: usize,
    pub regularization: f64,
    pub deringing: bool,
    pub deringing_threshold: f32,
}

impl Default for RLConfig {
    fn default() -> Self {
        Self {
            iterations: 20,
            regularization: 0.001,
            deringing: true,
            deringing_threshold: 0.1,
        }
    }
}

#[derive(Debug, Clone)]
pub struct RLResult {
    pub image: Array2<f32>,
    pub iterations_run: usize,
    pub convergence: f64,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum CanvasSpec {
    Auto { north_up: bool, reference: Option<usize> },
    Like { cards: Vec<(String, String)> },
}

impl Default for CanvasSpec {
    fn default() -> Self {
        CanvasSpec::Auto { north_up: false, reference: None }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum LevelModel {
    #[default]
    Offset,
    OffsetScale,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct RejectSpec {
    pub snr: f32,
    pub scale: f32,
}

impl Default for RejectSpec {
    fn default() -> Self {
        Self { snr: 3.5, scale: 1.2 }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct MosaicConfig {
    pub canvas: CanvasSpec,
    pub levels: LevelModel,
    pub references: Vec<Option<usize>>,
    pub feather_px: f32,
    pub min_overlap_frac: f64,
    pub dq_mask: bool,
    pub reject: Option<RejectSpec>,
    pub max_tiles: usize,
    pub max_side_px: usize,
    pub max_area_ratio: f64,
    pub max_ram_bytes: u64,
}

impl Default for MosaicConfig {
    fn default() -> Self {
        Self {
            canvas: CanvasSpec::default(),
            levels: LevelModel::default(),
            references: Vec::new(),
            feather_px: 64.0,
            min_overlap_frac: 0.02,
            dq_mask: true,
            reject: None,
            max_tiles: 50,
            max_side_px: 40_000,
            max_area_ratio: 3.0,
            max_ram_bytes: 4 << 30,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejection_method_names_round_trip_and_reject_unknown() {
        for m in [
            RejectionMethod::None,
            RejectionMethod::SigmaClip,
            RejectionMethod::WinsorizedSigmaClip,
            RejectionMethod::LinearFitClip,
            RejectionMethod::PercentileClip,
            RejectionMethod::MinMax,
        ] {
            assert_eq!(RejectionMethod::from_name(m.name()), Ok(m));
            assert_eq!(serde_json::to_value(m).unwrap(), serde_json::json!(m.name()));
        }
        assert_eq!(RejectionMethod::from_name(" Winsorized_Sigma_Clip "), Ok(RejectionMethod::WinsorizedSigmaClip));
        assert!(RejectionMethod::from_name("bogus").unwrap_err().contains("bogus"));
    }

    #[test]
    fn combine_and_normalization_names_round_trip() {
        for m in [CombineMethod::Mean, CombineMethod::Median, CombineMethod::Min, CombineMethod::Max] {
            assert_eq!(CombineMethod::from_name(m.name()), Ok(m));
        }
        for m in [
            NormalizationMethod::None,
            NormalizationMethod::Additive,
            NormalizationMethod::Multiplicative,
            NormalizationMethod::AdditiveScaling,
            NormalizationMethod::MultiplicativeScaling,
        ] {
            assert_eq!(NormalizationMethod::from_name(m.name()), Ok(m));
        }
        for m in [RejectionNormalization::None, RejectionNormalization::ScaleOffset] {
            assert_eq!(RejectionNormalization::from_name(m.name()), Ok(m));
        }
        assert!(CombineMethod::from_name("mode").is_err());
        assert!(NormalizationMethod::from_name("robust").is_err());
        assert!(RejectionNormalization::from_name("scale").is_err());
    }

    #[test]
    fn stack_config_defaults_follow_pixinsight() {
        let c = StackConfig::default();
        assert_eq!(c.rejection, RejectionMethod::SigmaClip);
        assert_eq!(c.combine, CombineMethod::Mean);
        assert_eq!(c.normalization, NormalizationMethod::AdditiveScaling);
        assert_eq!(c.rejection_normalization, RejectionNormalization::ScaleOffset);
        assert_eq!(c.sigma_low, 4.0);
        assert_eq!(c.sigma_high, 3.0);
        assert_eq!(c.winsor_cutoff, 5.0);
        assert_eq!((c.percentile_low, c.percentile_high), (0.2, 0.1));
        assert_eq!((c.minmax_low, c.minmax_high), (1, 1));
        assert!(!c.rejection_maps);
        let p = c.rejection_params();
        assert_eq!(p, RejectionParams::default());
    }

    #[test]
    fn mosaic_config_defaults_follow_the_plan() {
        let c = MosaicConfig::default();
        assert_eq!(c.canvas, CanvasSpec::Auto { north_up: false, reference: None });
        assert_eq!(c.levels, LevelModel::Offset);
        assert!(c.references.is_empty());
        assert_eq!(c.feather_px, 64.0);
        assert_eq!(c.min_overlap_frac, 0.02);
        assert!(c.dq_mask);
        assert_eq!(c.reject, None);
        assert_eq!(RejectSpec::default(), RejectSpec { snr: 3.5, scale: 1.2 });
        let reject = serde_json::to_value(RejectSpec::default()).unwrap();
        assert_eq!((reject["snr"].as_f64(), reject["scale"].as_f64()), (Some(3.5), Some(f64::from(1.2f32))));
        assert_eq!(serde_json::from_value::<RejectSpec>(serde_json::json!({ "snr": 4.0, "scale": 0.7 })).unwrap(), RejectSpec { snr: 4.0, scale: 0.7 });
        assert_eq!((c.max_tiles, c.max_side_px, c.max_area_ratio), (50, 40_000, 3.0));
        assert_eq!(c.max_ram_bytes, 4 * 1024 * 1024 * 1024);
        assert_eq!(serde_json::to_value(LevelModel::OffsetScale).unwrap(), serde_json::json!("offset_scale"));
        assert_eq!(serde_json::from_value::<LevelModel>(serde_json::json!("offset")).unwrap(), LevelModel::Offset);
    }
}
