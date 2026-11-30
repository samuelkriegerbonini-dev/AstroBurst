use serde_json::json;

use crate::cmd::analysis::resolve_dq_mask;
use crate::cmd::common::{blocking_cmd, cached_header, load_cached};
use crate::cmd::processing::is_display_referred;
use crate::core::imaging::colormap::Colormap;
use crate::core::imaging::scale::{
    resolve_limits_leaving_out_flagged, symmetric_about, validate_symmetric_centre, LimitMode, DEFAULT_SYMMETRIC_CENTRE,
    SYMMETRIC_FALLBACK_NOTE,
};
use crate::types::constants::{
    RES_ALGORITHM, RES_CENTRE, RES_COLORMAPS, RES_DQ_EXCLUDED, RES_MASKED, RES_NAME, RES_NODATA, RES_NOTES,
    RES_RGBA, RES_SYMMETRIC, RES_VMAX, RES_VMIN,
};
use crate::types::header::HduHeader;

const SYMMETRIC_SKIPPED_DISPLAY_REFERRED_NOTE: &str =
    "symmetric limits skipped: the image is display-referred (ABDISP=T)";

fn display_limits(
    data: &ndarray::Array2<f32>,
    excluded: Option<&ndarray::Array2<u8>>,
    header: Option<&HduHeader>,
    mode: LimitMode,
) -> anyhow::Result<(f64, f64)> {
    match mode {
        LimitMode::User { .. } => resolve_limits_leaving_out_flagged(data, excluded, mode),
        _ if is_display_referred(header) => Ok((0.0, 1.0)),
        _ => resolve_limits_leaving_out_flagged(data, excluded, mode),
    }
}

pub(crate) fn scale_limits_json(
    path: &str,
    mode: LimitMode,
    symmetric: bool,
    centre: Option<f64>,
    exclude_dq: bool,
) -> anyhow::Result<serde_json::Value> {
    let centre = centre.unwrap_or(DEFAULT_SYMMETRIC_CENTRE);
    if symmetric {
        validate_symmetric_centre(centre).map_err(|e| anyhow::anyhow!(e))?;
    }
    let cached = load_cached(path)?;
    let header = cached_header(path).ok();
    let mask = resolve_dq_mask(path, exclude_dq, cached.arr().dim());
    let (mut lo, mut hi) = display_limits(cached.arr(), mask.as_ref().map(|m| &m.map), header.as_ref(), mode)?;
    let mut notes: Vec<&str> = Vec::new();
    let mut applied = false;
    if symmetric && is_display_referred(header.as_ref()) {
        notes.push(SYMMETRIC_SKIPPED_DISPLAY_REFERRED_NOTE);
    } else if symmetric {
        let s = symmetric_about(centre, lo, hi);
        (lo, hi) = (s.vmin, s.vmax);
        applied = true;
        if s.fallback {
            notes.push(SYMMETRIC_FALLBACK_NOTE);
        }
    }
    Ok(json!({
        RES_VMIN: lo,
        RES_VMAX: hi,
        RES_ALGORITHM: mode.name(),
        RES_SYMMETRIC: applied,
        RES_CENTRE: applied.then_some(centre),
        RES_NOTES: notes,
        RES_MASKED: mask.is_some(),
        RES_DQ_EXCLUDED: mask.as_ref().map(|m| m.excluded),
    }))
}

#[tauri::command]
pub async fn compute_scale_limits_cmd(
    path: String,
    algorithm: String,
    vmin: Option<f64>,
    vmax: Option<f64>,
    percentile: Option<[f64; 2]>,
    zscale_contrast: Option<f64>,
    symmetric: Option<bool>,
    centre: Option<f64>,
    exclude_dq: Option<bool>,
) -> Result<serde_json::Value, String> {
    blocking_cmd!({
        let mode = LimitMode::from_parts(&algorithm, vmin, vmax, percentile, zscale_contrast)
            .map_err(|e| anyhow::anyhow!(e))?;
        scale_limits_json(&path, mode, symmetric.unwrap_or(false), centre, exclude_dq.unwrap_or(false))
    })
}

#[tauri::command]
pub async fn get_colormap_lut_cmd(name: String) -> Result<serde_json::Value, String> {
    blocking_cmd!({
        let cmap = Colormap::from_name(&name).map_err(|e| anyhow::anyhow!(e))?;
        let names: Vec<&str> = Colormap::ALL.iter().map(|c| c.name()).collect();
        Ok(json!({
            RES_NAME: cmap.name(),
            RES_RGBA: cmap.lut_rgba().to_vec(),
            RES_NODATA: cmap.nodata_rgb().to_vec(),
            RES_COLORMAPS: names,
        }))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infra::fits::reader::test_fixtures::{write_test_mef, HduData, TestHdu};
    use crate::types::constants::{RES_DQ_EXCLUDED, RES_MASKED};

    const DQ_CLEAR: i32 = i32::MIN;
    const DQ_DO_NOT_USE: i32 = 1 + i32::MIN;

    fn jwst_frame_with_two_flagged_outliers(dir: &tempfile::TempDir) -> String {
        let path = dir.path().join("flagged.fits");
        let mut sci: Vec<f32> = (1..=16).map(|v| v as f32).collect();
        sci[0] = -500.0;
        sci[15] = 1000.0;
        let mut dq = vec![DQ_CLEAR; 16];
        dq[0] = DQ_DO_NOT_USE;
        dq[15] = DQ_DO_NOT_USE;
        write_test_mef(
            &path,
            &[],
            &[
                TestHdu {
                    extname: Some("SCI"),
                    extver: Some(1),
                    cols: 4,
                    rows: 4,
                    data: HduData::F32(sci),
                    extra_cards: vec![("TELESCOP", "'JWST'".to_string())],
                },
                TestHdu {
                    extname: Some("DQ"),
                    extver: Some(1),
                    cols: 4,
                    rows: 4,
                    data: HduData::I32(dq),
                    extra_cards: vec![("BZERO", "2147483648".into()), ("BSCALE", "1".into())],
                },
            ],
        );
        format!("{}#hdu=1", path.to_str().unwrap())
    }

    async fn limits(path: &str, algorithm: &str, percentile: Option<[f64; 2]>, exclude_dq: Option<bool>) -> serde_json::Value {
        compute_scale_limits_cmd(path.to_string(), algorithm.to_string(), None, None, percentile, None, None, None, exclude_dq)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn dq_flagged_pixels_are_left_out_of_the_limits_for_display_when_exclude_dq_is_on() {
        let dir = tempfile::tempdir().unwrap();
        let path = jwst_frame_with_two_flagged_outliers(&dir);
        let minmax = limits(&path, "minmax", None, Some(true)).await;
        assert_eq!((minmax[RES_VMIN].as_f64(), minmax[RES_VMAX].as_f64()), (Some(2.0), Some(15.0)), "{minmax}");
        let full_range = limits(&path, "percentile", Some([0.0, 100.0]), Some(true)).await;
        assert_eq!((full_range[RES_VMIN].as_f64(), full_range[RES_VMAX].as_f64()), (Some(2.0), Some(15.0)), "{full_range}");
        assert_eq!(minmax[RES_MASKED], true, "{minmax}");
        assert_eq!(minmax[RES_DQ_EXCLUDED], 2, "{minmax}");
    }

    fn jwst_ramp_like_the_server_render_fixture(dir: &tempfile::TempDir) -> String {
        let path = dir.path().join("ramp.fits");
        let sci: Vec<f32> = (0..16).map(|v| v as f32).collect();
        let mut dq = vec![DQ_CLEAR; 16];
        dq[1] = DQ_DO_NOT_USE;
        dq[6] = DQ_DO_NOT_USE;
        write_test_mef(
            &path,
            &[],
            &[
                TestHdu {
                    extname: Some("SCI"),
                    extver: Some(1),
                    cols: 4,
                    rows: 4,
                    data: HduData::F32(sci),
                    extra_cards: vec![("TELESCOP", "'JWST'".to_string())],
                },
                TestHdu {
                    extname: Some("DQ"),
                    extver: Some(1),
                    cols: 4,
                    rows: 4,
                    data: HduData::I32(dq),
                    extra_cards: vec![("BZERO", "2147483648".into()), ("BSCALE", "1".into())],
                },
            ],
        );
        format!("{}#hdu=1", path.to_str().unwrap())
    }

    #[tokio::test]
    async fn desktop_limits_with_exclude_dq_match_the_server_render_of_the_same_frame() {
        let dir = tempfile::tempdir().unwrap();
        let path = jwst_ramp_like_the_server_render_fixture(&dir);
        let minmax = limits(&path, "minmax", None, Some(true)).await;
        assert_eq!((minmax[RES_VMIN].as_f64(), minmax[RES_VMAX].as_f64()), (Some(2.0), Some(15.0)), "{minmax}");
        let full_range = limits(&path, "percentile", Some([0.0, 100.0]), Some(true)).await;
        assert_eq!((full_range[RES_VMIN].as_f64(), full_range[RES_VMAX].as_f64()), (Some(2.0), Some(15.0)), "{full_range}");
        assert_eq!(minmax[RES_DQ_EXCLUDED], 2, "{minmax}");
        let kept = limits(&path, "minmax", None, Some(false)).await;
        assert_eq!((kept[RES_VMIN].as_f64(), kept[RES_VMAX].as_f64()), (Some(1.0), Some(15.0)), "{kept}");
    }

    #[tokio::test]
    async fn dq_flagged_pixels_stay_in_the_limits_for_display_when_exclude_dq_is_off() {
        let dir = tempfile::tempdir().unwrap();
        let path = jwst_frame_with_two_flagged_outliers(&dir);
        for exclude_dq in [None, Some(false)] {
            let minmax = limits(&path, "minmax", None, exclude_dq).await;
            assert_eq!((minmax[RES_VMIN].as_f64(), minmax[RES_VMAX].as_f64()), (Some(-500.0), Some(1000.0)), "{minmax}");
        }
    }
}
