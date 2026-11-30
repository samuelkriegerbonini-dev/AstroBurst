use crate::types::compose::{AlignMethod, WhiteBalance};
use crate::types::constants::{
    ALIGN_METHOD_AFFINE, ALIGN_METHOD_PHASE, DEFAULT_SCNR_AMOUNT, DEFAULT_WB_VALUE, SCNR_METHOD_MAXIMUM, WB_MODE_MANUAL,
    WB_MODE_NONE,
};
use crate::types::image::{ScnrConfig, ScnrMethod};
use crate::types::stacking::{CombineMethod, DrizzleKernel, NormalizationMethod, RejectionMethod, RejectionNormalization};

pub fn parse_align_method_checked(method: Option<&str>) -> anyhow::Result<AlignMethod> {
    let Some(name) = method else {
        return Ok(AlignMethod::default());
    };
    match name.trim().to_ascii_lowercase().as_str() {
        ALIGN_METHOD_PHASE => Ok(AlignMethod::PhaseCorrelation),
        ALIGN_METHOD_AFFINE => Ok(AlignMethod::Affine),
        other => anyhow::bail!(
            "unknown align method '{other}' (supported: {ALIGN_METHOD_PHASE}, {ALIGN_METHOD_AFFINE})"
        ),
    }
}

pub fn parse_drizzle_kernel(kernel: Option<&str>) -> anyhow::Result<DrizzleKernel> {
    match kernel {
        Some(name) => DrizzleKernel::from_name(name).map_err(anyhow::Error::msg),
        None => Ok(DrizzleKernel::Square),
    }
}

pub fn parse_rejection_method(name: Option<&str>) -> anyhow::Result<RejectionMethod> {
    match name {
        Some(n) => RejectionMethod::from_name(n).map_err(anyhow::Error::msg),
        None => Ok(RejectionMethod::default()),
    }
}

pub fn parse_combine_method(name: Option<&str>) -> anyhow::Result<CombineMethod> {
    match name {
        Some(n) => CombineMethod::from_name(n).map_err(anyhow::Error::msg),
        None => Ok(CombineMethod::default()),
    }
}

pub fn parse_normalization_method(name: Option<&str>) -> anyhow::Result<NormalizationMethod> {
    match name {
        Some(n) => NormalizationMethod::from_name(n).map_err(anyhow::Error::msg),
        None => Ok(NormalizationMethod::default()),
    }
}

pub fn parse_rejection_normalization(name: Option<&str>) -> anyhow::Result<RejectionNormalization> {
    match name {
        Some(n) => RejectionNormalization::from_name(n).map_err(anyhow::Error::msg),
        None => Ok(RejectionNormalization::default()),
    }
}

pub fn parse_wb(mode: Option<&str>, r: Option<f64>, g: Option<f64>, b: Option<f64>) -> WhiteBalance {
    match mode {
        Some(WB_MODE_MANUAL) => WhiteBalance::Manual(
            r.unwrap_or(DEFAULT_WB_VALUE),
            g.unwrap_or(DEFAULT_WB_VALUE),
            b.unwrap_or(DEFAULT_WB_VALUE),
        ),
        Some(WB_MODE_NONE) => WhiteBalance::None,
        _ => WhiteBalance::Auto,
    }
}

pub fn parse_scnr_config(
    enabled: Option<bool>,
    method: Option<&str>,
    amount: Option<f64>,
    preserve_luminance: Option<bool>,
) -> Option<ScnrConfig> {
    if !enabled.unwrap_or(false) {
        return None;
    }
    let m = match method {
        Some(SCNR_METHOD_MAXIMUM) => ScnrMethod::MaximumNeutral,
        _ => ScnrMethod::AverageNeutral,
    };
    Some(ScnrConfig {
        method: m,
        amount: amount.unwrap_or(DEFAULT_SCNR_AMOUNT as f64) as f32,
        preserve_luminance: preserve_luminance.unwrap_or(false),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drizzle_kernel_names_are_read_like_the_other_stacking_names() {
        assert_eq!(parse_drizzle_kernel(Some(" Gaussian ")).unwrap(), DrizzleKernel::Gaussian);
        assert_eq!(parse_drizzle_kernel(None).unwrap(), DrizzleKernel::Square);
        for (name, kernel) in [
            ("square", DrizzleKernel::Square),
            ("gaussian", DrizzleKernel::Gaussian),
            ("lanczos3", DrizzleKernel::Lanczos3),
            ("LANCZOS", DrizzleKernel::Lanczos3),
        ] {
            assert_eq!(parse_drizzle_kernel(Some(name)).unwrap(), kernel, "{name}");
            assert_eq!(DrizzleKernel::from_name(kernel.name()), Ok(kernel));
        }
        let err = parse_drizzle_kernel(Some("turbo")).expect_err("an unknown kernel ran as square");
        assert_eq!(err.to_string(), "unknown kernel 'turbo' (supported: square, gaussian, lanczos3, lanczos)");
    }
}
