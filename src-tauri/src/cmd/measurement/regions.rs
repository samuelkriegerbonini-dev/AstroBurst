use std::time::Instant;

use anyhow::{anyhow, bail};
use serde::Deserialize;
use serde_json::{json, Value};

use ndarray::Array2;

use crate::cmd::analysis::{
    dq_not_applied_warning, layer_report, pixel_units, processed_data_note, resolve_pixel_mask, PixelMask, HEADER_PROCESSING_PROVENANCE,
    RES_PHOTCAL,
};
use crate::cmd::catalog::uncalibrated_reason;
use crate::cmd::common::{blocking_cmd, load_cached_full, load_companions};
use crate::core::astrometry::wcs::{position_angle_deg, WcsTransform};
use crate::infra::wcs_source::load_wcs;
use crate::core::imaging::region::{
    ellipse_geometry, elliptical_profile, encircled_radius_from_bins, line_cut, major_axis_angle_deg,
    petrosian_radius, radial_profile, region_data_stats_with_zero_rule, EllipticalBin, EllipticalProfile, PhysicalMap,
    RegionShape, RegionStats, RegionSystem, SigmaClip, MAX_SB_BIN_WIDTH, MIN_SB_BIN_WIDTH, PETROSIAN_ETA,
};
use crate::core::imaging::stats::{zero_decision_for_plane, ZeroDecision, ZeroRule};
use crate::core::imaging::region_file::{parse_reg_with_physical, write_reg_with_physical, Region};
use crate::core::metadata::photcal::{missing_calibration_reason, FluxConvention, PhotCal, AB_MAG_ZERO_POINT};
use crate::infra::cache::ImageEntry;
use crate::types::constants::{
    RES_BINS, RES_CALIBRATED, RES_CALIBRATION_WARNINGS, RES_DEC, RES_DQ_EXCLUDED, RES_ELAPSED_MS, RES_ERROR,
    RES_HAS_WCS, RES_ID, RES_LABEL, RES_MAG_AB_CUMULATIVE, RES_MASKED, RES_MU_AB, RES_MU_ERR, RES_NOTES,
    RES_PETROSIAN_RADIUS_PX, RES_PIXEL_AREA_ARCSEC2, RES_PIXEL_SCALE_ARCSEC, RES_R50_PX, RES_R80_PX, RES_R90_PX,
    RES_RA, RES_REGIONS, RES_REGION_EXCLUDED, RES_REG_TEXT, RES_SKY, RES_SKY_PA_DEG, RES_SMA_ARCSEC, RES_STATS,
    RES_SYSTEM, RES_TOTAL_MAG_AB, RES_WARNINGS,
};
use crate::types::header::HduHeader;

const MAX_REGIONS_PER_CALL: usize = 512;
const MAX_EXCLUDE_REGIONS: usize = 20_000;
const MAX_REG_TEXT_BYTES: usize = 4 * 1024 * 1024;
const MAX_SIGMA_CLIP_ITERS: usize = 100;
const PIXEL_SCALE_ANISOTROPY_TOLERANCE: f64 = 0.01;
const ARCSEC_PER_DEGREE: f64 = 3600.0;
const POSITION_ANGLE_PROBE_PX: f64 = 1.0;
const POSITION_ANGLE_PERIOD_DEG: f64 = 180.0;
const FLUX_SOURCE_NET: &str = "net";
const FLUX_SOURCE_SUM: &str = "sum";
const RES_FLUX_SOURCE: &str = "flux_source";
const RES_FLUX_NATIVE: &str = "flux_native";
const RES_FLUX_ERR_NATIVE: &str = "flux_err_native";
const RES_FLUX_JY: &str = "flux_jy";
const RES_FLUX_ERR_JY: &str = "flux_err_jy";
const RES_MAG_AB: &str = "mag_ab";
const RES_MAG_AB_ERR: &str = "mag_ab_err";
const RES_ST_MAG: &str = "st_mag";
const RES_AREA_ARCSEC2: &str = "area_arcsec2";
const RES_GEOMETRIC_AREA_ARCSEC2: &str = "geometric_area_arcsec2";
const RES_SB_MAG_ARCSEC2: &str = "sb_mag_arcsec2";
const RES_PA_SKY_DEG: &str = "pa_sky_deg";
const DEFAULT_SB_BIN_WIDTH: f64 = 1.0;
const SB_COARSE_BIN_NOTE: &str = "integer-lattice membership: bins below 3 px are biased";
const SB_NO_BACKGROUND_NOTE: &str = "no background subtracted";
const SB_AXES_SWAPPED_NOTE: &str =
    "ellipse normalised: ry exceeded rx, so the major axis is ry and the position angle was rotated by 90 deg";

#[derive(Deserialize)]
pub struct RegionStatsRequest {
    pub id: String,
    pub shape: RegionShape,
    #[serde(default)]
    pub background: Option<RegionShape>,
}

fn entry_wcs(path: &str, entry: &ImageEntry) -> Option<WcsTransform> {
    entry.header().and_then(|h| load_wcs(path, h).ok())
}

fn entry_physical(entry: &ImageEntry) -> PhysicalMap {
    entry.header().map(PhysicalMap::from_header).unwrap_or_else(PhysicalMap::identity)
}

fn sigma_clip_params(sigma: Option<f32>, maxiters: Option<usize>) -> anyhow::Result<SigmaClip> {
    let defaults = SigmaClip::default();
    let sigma = sigma.unwrap_or(defaults.sigma);
    let maxiters = maxiters.unwrap_or(defaults.maxiters);
    if !(sigma.is_finite() && sigma > 0.0) {
        bail!("sigma must be a finite number greater than 0, got {}", sigma);
    }
    if !(1..=MAX_SIGMA_CLIP_ITERS).contains(&maxiters) {
        bail!("maxiters must be between 1 and {}, got {}", MAX_SIGMA_CLIP_ITERS, maxiters);
    }
    Ok(SigmaClip { sigma, maxiters })
}

pub(crate) fn companion_err(path: &str, dims: (usize, usize)) -> Option<ImageEntry> {
    match load_companions(path) {
        Ok(comps) => comps.err.filter(|e| e.arr().dim() == dims),
        Err(e) => {
            log::warn!("ERR companion unavailable for {}: {:#}", path, e);
            None
        }
    }
}

pub(crate) struct EntryCalibration {
    pub photcal: Option<PhotCal>,
    pub wcs: Option<WcsTransform>,
    pub pixel_area_arcsec2: Option<f64>,
    pub warnings: Vec<String>,
}

impl EntryCalibration {
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn none() -> Self {
        Self { photcal: None, wcs: None, pixel_area_arcsec2: None, warnings: Vec::new() }
    }
}

fn header_card_text(header: &HduHeader, key: &str) -> Option<String> {
    header
        .get(key)
        .map(|v| v.trim().trim_matches('\'').trim().to_string())
        .filter(|v| !v.is_empty())
}

fn axis_pixel_scales_arcsec(wcs: &WcsTransform) -> (f64, f64) {
    let cd = wcs.raw_params().4;
    let scale_x = (cd[0][0].powi(2) + cd[1][0].powi(2)).sqrt() * ARCSEC_PER_DEGREE;
    let scale_y = (cd[0][1].powi(2) + cd[1][1].powi(2)).sqrt() * ARCSEC_PER_DEGREE;
    (scale_x, scale_y)
}

fn anisotropy_warning(wcs: &WcsTransform) -> Option<String> {
    let (scale_x, scale_y) = axis_pixel_scales_arcsec(wcs);
    let larger = scale_x.max(scale_y);
    if !(larger.is_finite() && larger > 0.0) {
        return None;
    }
    ((scale_x - scale_y).abs() / larger > PIXEL_SCALE_ANISOTROPY_TOLERANCE).then(|| {
        format!(
            "pixel scales differ per axis ({scale_x:.5} x {scale_y:.5} arcsec); the pixel area is the CD determinant and lengths in arcsec use the mean scale"
        )
    })
}

fn wcs_pixel_area_arcsec2(wcs: &WcsTransform) -> f64 {
    let cd = wcs.raw_params().4;
    (cd[0][0] * cd[1][1] - cd[0][1] * cd[1][0]).abs() * ARCSEC_PER_DEGREE.powi(2)
}

fn positive_finite(value: f64) -> Option<f64> {
    (value.is_finite() && value > 0.0).then_some(value)
}

pub(crate) fn entry_calibration(path: &str, entry: &ImageEntry) -> EntryCalibration {
    let wcs = entry_wcs(path, entry);
    let header = entry.header();
    let mut warnings = Vec::new();
    let photcal = match header.and_then(uncalibrated_reason) {
        Some(reason) => {
            warnings.push(reason);
            None
        }
        None => header.and_then(|h| {
            let cal = PhotCal::from_header(h, wcs.as_ref())?;
            warnings.extend(cal.jansky_unavailable_reason());
            warnings.extend(cal.warnings.iter().cloned());
            cal.converts_to_jansky().then_some(cal)
        }),
    };
    if photcal.is_none() && warnings.is_empty() {
        warnings.push(missing_calibration_reason(header));
    }
    if let Some((h, provenance)) = header.and_then(|h| header_card_text(h, HEADER_PROCESSING_PROVENANCE).map(|p| (h, p))) {
        warnings.push(processed_data_note(&provenance, h));
    }
    let pixel_area_arcsec2 = match &photcal {
        Some(PhotCal { convention: FluxConvention::JwstMjySr { pixar_a2: Some(a2), .. }, .. }) => positive_finite(*a2),
        _ => wcs.as_ref().and_then(|w| {
            warnings.extend(anisotropy_warning(w));
            positive_finite(wcs_pixel_area_arcsec2(w))
        }),
    };
    EntryCalibration { photcal, wcs, pixel_area_arcsec2, warnings }
}

fn sky_centre(shape: &RegionShape, wcs: Option<&WcsTransform>) -> (Option<f64>, Option<f64>) {
    let Some(wcs) = wcs else { return (None, None) };
    let (x, y) = shape.centre();
    let coord = wcs.pixel_to_world(x, y);
    if coord.ra.is_finite() && coord.dec.is_finite() {
        (Some(coord.ra), Some(coord.dec))
    } else {
        (None, None)
    }
}

fn sky_position_angle_deg(shape: &RegionShape, wcs: Option<&WcsTransform>) -> Option<f64> {
    let wcs = wcs?;
    let (sin, cos) = major_axis_angle_deg(shape)?.to_radians().sin_cos();
    let (x, y) = shape.centre();
    let from = wcs.pixel_to_world(x, y);
    let to = wcs.pixel_to_world(x + POSITION_ANGLE_PROBE_PX * cos, y + POSITION_ANGLE_PROBE_PX * sin);
    if ![from.ra, from.dec, to.ra, to.dec].iter().all(|v| v.is_finite()) {
        return None;
    }
    let pa = position_angle_deg(from.ra, from.dec, to.ra, to.dec).rem_euclid(POSITION_ANGLE_PERIOD_DEG);
    if !pa.is_finite() {
        return None;
    }
    Some(if pa >= POSITION_ANGLE_PERIOD_DEG { 0.0 } else { pa })
}

fn surface_brightness_mag_arcsec2(flux_jy: f64, area_arcsec2: Option<f64>) -> Option<f64> {
    let area = area_arcsec2.filter(|a| *a > 0.0)?;
    (flux_jy > 0.0).then(|| -2.5 * (flux_jy / area).log10() + AB_MAG_ZERO_POINT)
}

struct RegionSky {
    ra: Option<f64>,
    dec: Option<f64>,
    pa_sky_deg: Option<f64>,
    area_arcsec2: Option<f64>,
    geometric_area_arcsec2: Option<f64>,
}

fn region_sky(stats: &RegionStats, shape: &RegionShape, cal: &EntryCalibration) -> RegionSky {
    let (ra, dec) = sky_centre(shape, cal.wcs.as_ref());
    RegionSky {
        ra,
        dec,
        pa_sky_deg: sky_position_angle_deg(shape, cal.wcs.as_ref()),
        area_arcsec2: cal.pixel_area_arcsec2.map(|a| stats.count as f64 * a),
        geometric_area_arcsec2: cal.pixel_area_arcsec2.map(|a| stats.area * a),
    }
}

fn region_sky_json(stats: &RegionStats, shape: &RegionShape, cal: &EntryCalibration) -> Value {
    if cal.wcs.is_none() && cal.pixel_area_arcsec2.is_none() {
        return Value::Null;
    }
    let sky = region_sky(stats, shape, cal);
    json!({
        RES_RA: sky.ra,
        RES_DEC: sky.dec,
        RES_PA_SKY_DEG: sky.pa_sky_deg,
        RES_AREA_ARCSEC2: sky.area_arcsec2,
        RES_GEOMETRIC_AREA_ARCSEC2: sky.geometric_area_arcsec2,
    })
}

pub(crate) fn calibrated_flux_json(stats: &RegionStats, shape: &RegionShape, cal: &EntryCalibration) -> Value {
    let Some(photcal) = &cal.photcal else { return Value::Null };
    let (flux_source, flux_native, flux_err_native) = match stats.net_sum {
        Some(net_sum) => (FLUX_SOURCE_NET, net_sum, stats.net_err),
        None => (FLUX_SOURCE_SUM, stats.sum, stats.sum_err),
    };
    let Some(c) = photcal.calibrate(flux_native, flux_err_native) else { return Value::Null };
    let sky = region_sky(stats, shape, cal);
    json!({
        RES_FLUX_SOURCE: flux_source,
        RES_FLUX_NATIVE: flux_native,
        RES_FLUX_ERR_NATIVE: flux_err_native,
        RES_FLUX_JY: c.flux_jy,
        RES_FLUX_ERR_JY: c.flux_err_jy,
        RES_MAG_AB: c.mag_ab,
        RES_MAG_AB_ERR: c.mag_ab_err,
        RES_ST_MAG: c.st_mag,
        RES_AREA_ARCSEC2: sky.area_arcsec2,
        RES_GEOMETRIC_AREA_ARCSEC2: sky.geometric_area_arcsec2,
        RES_SB_MAG_ARCSEC2: surface_brightness_mag_arcsec2(c.flux_jy, sky.area_arcsec2),
        RES_RA: sky.ra,
        RES_DEC: sky.dec,
        RES_PA_SKY_DEG: sky.pa_sky_deg,
    })
}

fn photcal_json(cal: &PhotCal) -> anyhow::Result<Value> {
    let mut val = serde_json::to_value(cal)?;
    if let Some(obj) = val.as_object_mut() {
        obj.insert(RES_LABEL.to_string(), json!(cal.label()));
    }
    Ok(val)
}

fn exclude_shapes(exclude: Option<Vec<RegionShape>>) -> anyhow::Result<Vec<RegionShape>> {
    let shapes = exclude.unwrap_or_default();
    if shapes.len() > MAX_EXCLUDE_REGIONS {
        bail!("too many exclude regions in one call ({}); the limit is {}", shapes.len(), MAX_EXCLUDE_REGIONS);
    }
    Ok(shapes)
}

fn mask_notes(mask: Option<&PixelMask>) -> Vec<String> {
    mask.map_or_else(Vec::new, PixelMask::notes)
}

fn with_mask(mut body: Value, mask: Option<&PixelMask>, t0: Instant) -> Value {
    if let Some(obj) = body.as_object_mut() {
        obj.insert(RES_MASKED.to_string(), json!(mask.is_some_and(PixelMask::masked)));
        obj.insert(RES_DQ_EXCLUDED.to_string(), json!(mask.and_then(|m| m.dq_excluded)));
        obj.insert(RES_REGION_EXCLUDED.to_string(), json!(mask.map_or(0, |m| m.region_excluded)));
        obj.insert(RES_ELAPSED_MS.to_string(), json!(t0.elapsed().as_millis() as u64));
        let notes = obj.entry(RES_NOTES).or_insert_with(|| json!([]));
        if let Some(list) = notes.as_array_mut() {
            list.extend(mask_notes(mask).into_iter().map(Value::String));
        }
    }
    body
}

fn with_units(mut body: Value, entry: &ImageEntry) -> Value {
    let (bunit, summed_unit) = pixel_units(entry.header());
    if let Some(obj) = body.as_object_mut() {
        obj.insert("bunit".to_string(), json!(bunit));
        obj.insert("summed_unit".to_string(), json!(summed_unit));
    }
    body
}

fn dq_request_note(path: &str, entry: &ImageEntry, exclude_dq: bool, mask: Option<&PixelMask>) -> Option<String> {
    if !exclude_dq || mask.is_some_and(|m| m.dq_excluded.is_some()) {
        return None;
    }
    dq_not_applied_warning(&layer_report(path, entry))
}

fn with_note(mut body: Value, note: Option<String>) -> Value {
    if let (Some(note), Some(list)) = (note, body.get_mut(RES_NOTES).and_then(Value::as_array_mut)) {
        list.push(Value::String(note));
    }
    body
}

#[cfg(test)]
pub(crate) fn stats_for_entry(
    entry: &ImageEntry,
    regions: &[RegionStatsRequest],
    excluded: Option<&Array2<u8>>,
    err: Option<&Array2<f32>>,
    clip: SigmaClip,
    cal: &EntryCalibration,
) -> Vec<Value> {
    let zero = zero_decision_for_plane(ZeroRule::Auto, entry.arr().iter().copied());
    stats_for_entry_with_zero_rule(entry, regions, excluded, err, clip, cal, zero)
}

pub(crate) fn stats_for_entry_with_zero_rule(
    entry: &ImageEntry,
    regions: &[RegionStatsRequest],
    excluded: Option<&Array2<u8>>,
    err: Option<&Array2<f32>>,
    clip: SigmaClip,
    cal: &EntryCalibration,
    zero: ZeroDecision,
) -> Vec<Value> {
    regions
        .iter()
        .map(|req| {
            let stats = region_data_stats_with_zero_rule(entry.arr(), &req.shape, req.background.as_ref(), excluded, err, clip, zero)
                .map_err(|e| e.to_string())
                .and_then(|stats| {
                    let mut value = serde_json::to_value(&stats).map_err(|e| e.to_string())?;
                    if let Some(obj) = value.as_object_mut() {
                        obj.insert(RES_CALIBRATED.to_string(), calibrated_flux_json(&stats, &req.shape, cal));
                        obj.insert(RES_SKY.to_string(), region_sky_json(&stats, &req.shape, cal));
                    }
                    Ok(value)
                });
            match stats {
                Ok(value) => json!({ RES_ID: req.id, RES_STATS: value, RES_ERROR: Value::Null }),
                Err(e) => json!({ RES_ID: req.id, RES_STATS: Value::Null, RES_ERROR: e }),
            }
        })
        .collect()
}

pub(crate) fn import_for_entry(path: &str, entry: &ImageEntry, reg_text: &str) -> anyhow::Result<Value> {
    let wcs = entry_wcs(path, entry);
    let parsed = parse_reg_with_physical(reg_text, wcs.as_ref(), &entry_physical(entry))?;
    Ok(json!({
        RES_REGIONS: parsed.regions,
        RES_WARNINGS: parsed.warnings,
        RES_HAS_WCS: wcs.is_some(),
    }))
}

pub(crate) fn export_for_entry(
    path: &str,
    entry: &ImageEntry,
    regions: &[Region],
    system: RegionSystem,
    sexagesimal: bool,
) -> anyhow::Result<String> {
    let wcs = entry_wcs(path, entry);
    Ok(write_reg_with_physical(regions, system, wcs.as_ref(), sexagesimal, &entry_physical(entry))?)
}

#[tauri::command]
pub async fn region_stats_cmd(
    path: String,
    regions: Vec<RegionStatsRequest>,
    exclude_dq: Option<bool>,
    sigma: Option<f32>,
    maxiters: Option<usize>,
    exclude: Option<Vec<RegionShape>>,
    zero_rule: Option<ZeroRule>,
) -> Result<Value, String> {
    blocking_cmd!({
        let t0 = Instant::now();
        if regions.len() > MAX_REGIONS_PER_CALL {
            bail!("too many regions in one call ({}); the limit is {}", regions.len(), MAX_REGIONS_PER_CALL);
        }
        let exclude = exclude_shapes(exclude)?;
        let clip = sigma_clip_params(sigma, maxiters)?;
        let entry = load_cached_full(&path)?;
        let exclude_dq = exclude_dq.unwrap_or(false);
        let mask = resolve_pixel_mask(&path, exclude_dq, &exclude, entry.arr().dim());
        let dq_note = dq_request_note(&path, &entry, exclude_dq, mask.as_ref());
        let err_entry = companion_err(&path, entry.arr().dim());
        let cal = entry_calibration(&path, &entry);
        let zero = zero_decision_for_plane(zero_rule.unwrap_or_default(), entry.arr().iter().copied());
        let entries = stats_for_entry_with_zero_rule(
            &entry,
            &regions,
            mask.as_ref().map(|m| &m.map),
            err_entry.as_ref().map(|e| e.arr()),
            clip,
            &cal,
            zero,
        );
        let photcal = match &cal.photcal {
            Some(photcal) => photcal_json(photcal)?,
            None => Value::Null,
        };
        let (bunit, summed_unit) = pixel_units(entry.header());
        let body = json!({
            RES_REGIONS: entries,
            RES_MASKED: mask.as_ref().is_some_and(PixelMask::masked),
            RES_DQ_EXCLUDED: mask.as_ref().and_then(|m| m.dq_excluded),
            RES_REGION_EXCLUDED: mask.as_ref().map_or(0, |m| m.region_excluded),
            RES_NOTES: mask_notes(mask.as_ref()),
            RES_ELAPSED_MS: t0.elapsed().as_millis() as u64,
            RES_PHOTCAL: photcal,
            RES_CALIBRATION_WARNINGS: cal.warnings,
            RES_PIXEL_AREA_ARCSEC2: cal.pixel_area_arcsec2,
            "bunit": bunit,
            "summed_unit": summed_unit,
        });
        Ok(with_note(body, dq_note))
    })
}

#[tauri::command]
pub async fn radial_profile_cmd(
    path: String,
    x: f64,
    y: f64,
    max_radius: f64,
    background: Option<[f64; 2]>,
    exclude_dq: Option<bool>,
    exclude: Option<Vec<RegionShape>>,
) -> Result<Value, String> {
    blocking_cmd!({
        let t0 = Instant::now();
        let exclude = exclude_shapes(exclude)?;
        let entry = load_cached_full(&path)?;
        let exclude_dq = exclude_dq.unwrap_or(false);
        let mask = resolve_pixel_mask(&path, exclude_dq, &exclude, entry.arr().dim());
        let dq_note = dq_request_note(&path, &entry, exclude_dq, mask.as_ref());
        let profile = radial_profile(
            entry.arr(),
            x,
            y,
            max_radius,
            background.map(|b| (b[0], b[1])),
            mask.as_ref().map(|m| &m.map),
        )?;
        Ok(with_note(with_units(with_mask(serde_json::to_value(profile)?, mask.as_ref(), t0), &entry), dq_note))
    })
}

#[tauri::command]
pub async fn line_cut_cmd(
    path: String,
    x1: f64,
    y1: f64,
    x2: f64,
    y2: f64,
    exclude_dq: Option<bool>,
    exclude: Option<Vec<RegionShape>>,
) -> Result<Value, String> {
    blocking_cmd!({
        let t0 = Instant::now();
        let exclude = exclude_shapes(exclude)?;
        let entry = load_cached_full(&path)?;
        let exclude_dq = exclude_dq.unwrap_or(false);
        let mask = resolve_pixel_mask(&path, exclude_dq, &exclude, entry.arr().dim());
        let dq_note = dq_request_note(&path, &entry, exclude_dq, mask.as_ref());
        let cut = line_cut(entry.arr(), x1, y1, x2, y2, mask.as_ref().map(|m| &m.map))?;
        Ok(with_note(with_units(with_mask(serde_json::to_value(cut)?, mask.as_ref(), t0), &entry), dq_note))
    })
}

fn sb_bin_surface_brightness(bin: &EllipticalBin, photcal: Option<&PhotCal>, pixel_area: Option<f64>) -> (Option<f64>, Option<f64>) {
    let (Some(photcal), Some(mean)) = (photcal, bin.mean) else { return (None, None) };
    let mean_err = bin.std.map(|std| std / (bin.count as f64).sqrt());
    let Some(c) = photcal.calibrate(mean, mean_err) else { return (None, None) };
    let mu_ab = surface_brightness_mag_arcsec2(c.flux_jy, pixel_area);
    (mu_ab, mu_ab.and(c.mag_ab_err))
}

fn sb_bin_json(bin: &EllipticalBin, cal: &EntryCalibration, pixel_scale: Option<f64>) -> anyhow::Result<Value> {
    let mut value = serde_json::to_value(bin)?;
    let obj = value.as_object_mut().ok_or_else(|| anyhow!("profile bin did not serialise to an object"))?;
    let (mu_ab, mu_err) = sb_bin_surface_brightness(bin, cal.photcal.as_ref(), cal.pixel_area_arcsec2);
    let cumulative = cal.photcal.as_ref().and_then(|p| p.calibrate(bin.cumulative_sum, None)).and_then(|c| c.mag_ab);
    obj.insert(RES_SMA_ARCSEC.to_string(), json!(pixel_scale.map(|s| bin.sma * s)));
    obj.insert(RES_MU_AB.to_string(), json!(mu_ab));
    obj.insert(RES_MU_ERR.to_string(), json!(mu_err));
    obj.insert(RES_MAG_AB_CUMULATIVE.to_string(), json!(cumulative));
    Ok(value)
}

fn sb_profile_notes(shape: &RegionShape, background: Option<&RegionShape>) -> Vec<String> {
    let mut notes = vec![SB_COARSE_BIN_NOTE.to_string()];
    notes.push(match background {
        Some(bg) => format!("background from {} region", bg.kind()),
        None => SB_NO_BACKGROUND_NOTE.to_string(),
    });
    if let RegionShape::Ellipse { rx, ry, .. } = shape {
        if rx < ry {
            notes.push(SB_AXES_SWAPPED_NOTE.to_string());
        }
    }
    notes
}

pub(crate) fn sb_profile_json(
    profile: &EllipticalProfile,
    shape: &RegionShape,
    background: Option<&RegionShape>,
    cal: &EntryCalibration,
    mask: Option<&PixelMask>,
    t0: Instant,
) -> anyhow::Result<Value> {
    let pixel_scale = cal.wcs.as_ref().map(|w| w.pixel_scale_arcsec()).and_then(positive_finite);
    let bins = profile.bins.iter().map(|b| sb_bin_json(b, cal, pixel_scale)).collect::<anyhow::Result<Vec<Value>>>()?;
    let total_mag_ab = profile
        .bins
        .last()
        .and_then(|b| cal.photcal.as_ref().and_then(|p| p.calibrate(b.cumulative_sum, None)))
        .and_then(|c| c.mag_ab);
    let photcal = match &cal.photcal {
        Some(photcal) => photcal_json(photcal)?,
        None => Value::Null,
    };
    let mut body = serde_json::to_value(profile)?;
    let obj = body.as_object_mut().ok_or_else(|| anyhow!("profile did not serialise to an object"))?;
    obj.insert(RES_BINS.to_string(), Value::Array(bins));
    obj.insert(RES_R50_PX.to_string(), json!(encircled_radius_from_bins(&profile.bins, 0.5)));
    obj.insert(RES_R80_PX.to_string(), json!(encircled_radius_from_bins(&profile.bins, 0.8)));
    obj.insert(RES_R90_PX.to_string(), json!(encircled_radius_from_bins(&profile.bins, 0.9)));
    obj.insert(RES_PETROSIAN_RADIUS_PX.to_string(), json!(petrosian_radius(&profile.bins, PETROSIAN_ETA)));
    obj.insert(RES_PIXEL_SCALE_ARCSEC.to_string(), json!(pixel_scale));
    obj.insert(RES_PIXEL_AREA_ARCSEC2.to_string(), json!(cal.pixel_area_arcsec2));
    obj.insert(RES_SKY_PA_DEG.to_string(), json!(sky_position_angle_deg(shape, cal.wcs.as_ref())));
    obj.insert(RES_PHOTCAL.to_string(), photcal);
    obj.insert(RES_CALIBRATION_WARNINGS.to_string(), json!(cal.warnings));
    obj.insert(RES_TOTAL_MAG_AB.to_string(), json!(total_mag_ab));
    obj.insert(RES_NOTES.to_string(), json!(sb_profile_notes(shape, background)));
    Ok(with_mask(body, mask, t0))
}

#[tauri::command]
pub async fn sb_profile_cmd(
    path: String,
    shape: RegionShape,
    bin_width: Option<f64>,
    background: Option<RegionShape>,
    exclude_dq: Option<bool>,
    exclude: Option<Vec<RegionShape>>,
) -> Result<Value, String> {
    blocking_cmd!({
        let t0 = Instant::now();
        let bin_width = bin_width.unwrap_or(DEFAULT_SB_BIN_WIDTH);
        if !bin_width.is_finite() || !(MIN_SB_BIN_WIDTH..=MAX_SB_BIN_WIDTH).contains(&bin_width) {
            bail!("bin_width must be between {} and {} px, got {}", MIN_SB_BIN_WIDTH, MAX_SB_BIN_WIDTH, bin_width);
        }
        let (x, y, sma_max, ellipticity, angle_deg) = ellipse_geometry(&shape)?;
        if let Some(bg) = &background {
            bg.validate()?;
        }
        let exclude = exclude_shapes(exclude)?;
        let entry = load_cached_full(&path)?;
        let exclude_dq = exclude_dq.unwrap_or(false);
        let mask = resolve_pixel_mask(&path, exclude_dq, &exclude, entry.arr().dim());
        let dq_note = dq_request_note(&path, &entry, exclude_dq, mask.as_ref());
        let profile = elliptical_profile(
            entry.arr(),
            x,
            y,
            sma_max,
            ellipticity,
            angle_deg,
            bin_width,
            background.as_ref(),
            mask.as_ref().map(|m| &m.map),
        )?;
        let cal = entry_calibration(&path, &entry);
        let body = sb_profile_json(&profile, &shape, background.as_ref(), &cal, mask.as_ref(), t0)?;
        Ok(with_note(with_units(body, &entry), dq_note))
    })
}

#[tauri::command]
pub async fn regions_import_cmd(path: String, reg_text: String) -> Result<Value, String> {
    blocking_cmd!({
        if reg_text.len() > MAX_REG_TEXT_BYTES {
            bail!("region file is too large ({} bytes); the limit is {} bytes", reg_text.len(), MAX_REG_TEXT_BYTES);
        }
        let entry = load_cached_full(&path)?;
        import_for_entry(&path, &entry, &reg_text)
    })
}

#[tauri::command]
pub async fn regions_export_cmd(
    path: String,
    regions: Vec<Region>,
    system: String,
    sexagesimal: Option<bool>,
) -> Result<Value, String> {
    blocking_cmd!({
        let system = RegionSystem::parse(&system).map_err(|e| anyhow!(e))?;
        let entry = load_cached_full(&path)?;
        let text = export_for_entry(&path, &entry, &regions, system, sexagesimal.unwrap_or(true))?;
        Ok(json!({ RES_REG_TEXT: text, RES_SYSTEM: system.name() }))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::analysis::layer_fixtures::{afw_star_mef, flat};
    use crate::cmd::analysis::{resolve_dq_mask, DQ_NOT_APPLIED_PREFIX};
    use crate::core::imaging::region::region_data_stats;
    use crate::core::imaging::region::test_support::{header_with_cd, north_up_cd};
    use crate::core::imaging::region_file::RegionProperties;
    use crate::infra::fits::reader::test_fixtures::{sci_err_dq_mef_with_dq_cards, write_test_mef, HduData, TestHdu};
    use crate::infra::fits::writer::write_fits_mono;
    use ndarray::Array2;

    const STAR_X: usize = 30;
    const STAR_Y: usize = 30;

    fn req(id: &str, shape: RegionShape) -> RegionStatsRequest {
        RegionStatsRequest { id: id.into(), shape, background: None }
    }

    fn write_star_field(dir: &std::path::Path) -> String {
        let mut arr = Array2::<f32>::from_elem((64, 64), 1.0);
        arr[[STAR_Y, STAR_X]] = 100.0;
        let path = dir.join("star_field.fits");
        write_fits_mono(path.to_str().unwrap(), &arr, None).unwrap();
        path.to_str().unwrap().to_string()
    }

    fn lattice(shape: &RegionShape) -> u64 {
        shape.masked_values(&Array2::<f32>::zeros((64, 64)), None).n_inside
    }

    fn star_exclusion() -> RegionShape {
        RegionShape::Circle { x: STAR_X as f64, y: STAR_Y as f64, r: 5.0 }
    }

    #[tokio::test]
    async fn region_stats_leave_out_pixels_inside_exclude_regions_and_report_the_count() {
        let dir = tempfile::tempdir().unwrap();
        let key = write_star_field(dir.path());
        let outer = RegionShape::Circle { x: 32.0, y: 32.0, r: 20.0 };
        let inner = lattice(&star_exclusion());
        assert!(inner > 0 && inner < lattice(&outer));

        let out = region_stats_cmd(key.clone(), vec![req("outer", outer.clone())], None, None, None, Some(vec![star_exclusion()]), None)
            .await
            .unwrap();
        assert!(out[RES_REGIONS][0][RES_ERROR].is_null(), "{out}");
        let stats = &out[RES_REGIONS][0][RES_STATS];
        assert_eq!(stats["count"], lattice(&outer) - inner, "{stats}");
        assert_eq!(stats["mean"], 1.0, "{stats}");
        assert_eq!(stats["n_excluded"], inner, "{stats}");
        assert_eq!(out[RES_REGION_EXCLUDED], inner, "{out}");
        assert_eq!(out[RES_MASKED], true, "{out}");
        assert!(out[RES_DQ_EXCLUDED].is_null(), "{out}");

        let plain = region_stats_cmd(key, vec![req("outer", outer)], None, None, None, None, None).await.unwrap();
        let stats = &plain[RES_REGIONS][0][RES_STATS];
        assert!(stats["mean"].as_f64().unwrap() > 1.0, "{stats}");
        assert_eq!(stats["n_excluded"], 0, "{stats}");
        assert_eq!(plain[RES_REGION_EXCLUDED], 0, "{plain}");
        assert_eq!(plain[RES_MASKED], false, "{plain}");
    }

    #[tokio::test]
    async fn region_stats_combine_dq_and_exclude_regions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("dq_and_exclude.fits");
        let mut dq = vec![-2147483648i32; 16];
        dq[1] = -2147483647;
        dq[6] = -2147483645;
        dq[9] = -2147483646;
        sci_err_dq_mef_with_dq_cards(&path, 4, 4, dq, vec![("TELESCOP", "'JWST'".into())]);
        let key = format!("{}#hdu=1", path.to_str().unwrap());
        let whole = RegionShape::Box { x: 1.5, y: 1.5, width: 4.0, height: 4.0, angle: 0.0 };
        let overlapping_dq_pixel_6 = RegionShape::Box { x: 2.5, y: 1.5, width: 2.0, height: 2.0, angle: 0.0 };

        let run = |rule: Option<ZeroRule>| {
            region_stats_cmd(key.clone(), vec![req("all", whole.clone())], Some(true), None, None, Some(vec![overlapping_dq_pixel_6.clone()]), rule)
        };
        let out = run(Some(ZeroRule::Padding)).await.unwrap();
        assert_eq!(out[RES_DQ_EXCLUDED], 2, "{out}");
        assert_eq!(out[RES_REGION_EXCLUDED], 3, "{out}");
        assert_eq!(out[RES_MASKED], true, "{out}");
        let stats = &out[RES_REGIONS][0][RES_STATS];
        assert_eq!(stats["n_excluded"], 5, "{stats}");
        assert_eq!(stats["n_padding"], 1, "{stats}");
        assert_eq!(stats["count"], 10, "{stats}");
        assert_eq!(stats["sum"], 85.0, "{stats}");
        assert_eq!(stats["zero_rule"], json!({ "requested": "padding", "applied": "padding", "zeros_left_out": 1, "nonfinite_left_out": 0 }));

        let auto = run(None).await.unwrap();
        let stats = &auto[RES_REGIONS][0][RES_STATS];
        assert_eq!(
            (stats["n_padding"].as_u64(), stats["n_no_err"].as_u64(), stats["count"].as_u64(), stats["sum"].as_f64()),
            (Some(0), Some(1), Some(10), Some(85.0)),
            "the measured zero is data and its ERR of 0 leaves it out as a pixel without a usable error: {stats}"
        );
        assert_eq!(stats["zero_rule"], json!({ "requested": "auto", "applied": "data", "zeros_left_out": 0, "nonfinite_left_out": 0 }));
    }

    const NO_DQ_PLANE_NOTE: &str = "DQ exclusion requested but not applied: this image has no DQ plane";

    fn dq_not_applied_notes(out: &Value) -> Vec<&str> {
        out[RES_NOTES]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n.as_str().unwrap())
            .filter(|n| n.starts_with(DQ_NOT_APPLIED_PREFIX))
            .collect()
    }

    #[tokio::test]
    async fn region_stats_notes_say_when_dq_exclusion_was_requested_and_not_applied() {
        let dir = tempfile::tempdir().unwrap();
        let key = write_star_field(dir.path());
        let target = || vec![req("c", RegionShape::Circle { x: 32.0, y: 32.0, r: 5.0 })];

        let requested = region_stats_cmd(key.clone(), target(), Some(true), None, None, None, None).await.unwrap();
        assert_eq!(requested[RES_NOTES], json!([NO_DQ_PLANE_NOTE]), "{requested}");
        assert!(requested[RES_DQ_EXCLUDED].is_null(), "{requested}");
        assert_eq!(requested[RES_MASKED], false, "{requested}");

        let not_requested = region_stats_cmd(key.clone(), target(), None, None, None, None, None).await.unwrap();
        assert_eq!(not_requested[RES_NOTES], json!([]), "{not_requested}");

        let with_exclude_region =
            region_stats_cmd(key, target(), Some(true), None, None, Some(vec![star_exclusion()]), None).await.unwrap();
        assert_eq!(with_exclude_region[RES_MASKED], true, "{with_exclude_region}");
        assert!(with_exclude_region[RES_DQ_EXCLUDED].is_null(), "{with_exclude_region}");
        assert_eq!(with_exclude_region[RES_NOTES], json!([NO_DQ_PLANE_NOTE]), "{with_exclude_region}");

        let path = dir.path().join("usable_dq.fits");
        let mut dq = vec![-2147483648i32; 16];
        dq[1] = -2147483647;
        sci_err_dq_mef_with_dq_cards(&path, 4, 4, dq, vec![("TELESCOP", "'JWST'".into())]);
        let whole = RegionShape::Box { x: 1.5, y: 1.5, width: 4.0, height: 4.0, angle: 0.0 };
        let applied = region_stats_cmd(format!("{}#hdu=1", path.to_str().unwrap()), vec![req("all", whole)], Some(true), None, None, None, None)
            .await
            .unwrap();
        assert_eq!(applied[RES_DQ_EXCLUDED], 1, "{applied}");
        assert!(dq_not_applied_notes(&applied).is_empty(), "{applied}");
    }

    #[tokio::test]
    async fn profiles_and_line_cut_say_when_dq_exclusion_was_requested_and_not_applied() {
        let dir = tempfile::tempdir().unwrap();
        let key = write_star_field(dir.path());
        let ellipse = || RegionShape::Ellipse { x: 32.0, y: 32.0, rx: 12.0, ry: 8.0, angle: 0.0 };

        let radial = radial_profile_cmd(key.clone(), 32.0, 32.0, 10.0, None, Some(true), None).await.unwrap();
        assert_eq!(radial[RES_NOTES], json!([NO_DQ_PLANE_NOTE]), "{}", radial[RES_NOTES]);
        let cut = line_cut_cmd(key.clone(), 5.0, 5.0, 50.0, 50.0, Some(true), None).await.unwrap();
        assert_eq!(cut[RES_NOTES], json!([NO_DQ_PLANE_NOTE]), "{}", cut[RES_NOTES]);
        let sb = sb_profile_cmd(key.clone(), ellipse(), None, None, Some(true), None).await.unwrap();
        assert_eq!(sb[RES_NOTES], json!([SB_COARSE_BIN_NOTE, SB_NO_BACKGROUND_NOTE, NO_DQ_PLANE_NOTE]), "{}", sb[RES_NOTES]);

        let radial = radial_profile_cmd(key.clone(), 32.0, 32.0, 10.0, None, None, None).await.unwrap();
        assert_eq!(radial[RES_NOTES], json!([]), "{}", radial[RES_NOTES]);
        let cut = line_cut_cmd(key.clone(), 5.0, 5.0, 50.0, 50.0, None, None).await.unwrap();
        assert_eq!(cut[RES_NOTES], json!([]), "{}", cut[RES_NOTES]);
        let sb = sb_profile_cmd(key, ellipse(), None, None, None, None).await.unwrap();
        assert_eq!(sb[RES_NOTES], json!([SB_COARSE_BIN_NOTE, SB_NO_BACKGROUND_NOTE]), "{}", sb[RES_NOTES]);
    }

    #[tokio::test]
    async fn region_statistics_use_a_named_mask_and_a_converted_error_layer() {
        let dir = tempfile::tempdir().unwrap();
        let key = afw_star_mef(&dir.path().join("calexp.fits"), flat("VARIANCE", 4.0));
        let out = region_stats_cmd(key, vec![req("c", RegionShape::Circle { x: 32.0, y: 32.0, r: 5.0 })], Some(true), None, None, None, None)
            .await
            .unwrap();
        assert!(out[RES_DQ_EXCLUDED].as_u64().is_some_and(|excluded| excluded > 0), "{out}");
        assert!(out[RES_REGIONS][0][RES_STATS]["sum_err"].is_number(), "{out}");
        assert!(dq_not_applied_notes(&out).is_empty(), "{out}");
    }

    #[tokio::test]
    async fn region_stats_and_radial_profile_apply_exclude_regions_to_the_background_annulus() {
        let dir = tempfile::tempdir().unwrap();
        let key = write_star_field(dir.path());
        let inner = lattice(&star_exclusion());
        let annulus = RegionShape::Annulus { x: 20.0, y: 20.0, r_inner: 5.0, r_outer: 22.0 };
        let sky = lattice(&annulus);
        assert!(annulus.contains(STAR_X as f64, STAR_Y as f64));
        let target = || RegionStatsRequest {
            id: "net".into(),
            shape: RegionShape::Circle { x: 20.0, y: 20.0, r: 3.0 },
            background: Some(annulus.clone()),
        };

        let open = region_stats_cmd(key.clone(), vec![target()], None, None, None, None, None).await.unwrap();
        assert_eq!(open[RES_REGIONS][0][RES_STATS]["background"]["count"], sky, "{open}");

        let masked = region_stats_cmd(key.clone(), vec![target()], None, None, None, Some(vec![star_exclusion()]), None).await.unwrap();
        let stats = &masked[RES_REGIONS][0][RES_STATS];
        assert_eq!(stats["background"]["count"], sky - inner, "{stats}");
        assert_eq!(stats["n_excluded"], 0, "{stats}");
        assert_eq!(masked[RES_REGION_EXCLUDED], inner, "{masked}");

        let radial_open = radial_profile_cmd(key.clone(), 20.0, 20.0, 4.0, Some([5.0, 22.0]), None, None).await.unwrap();
        assert_eq!(radial_open["background"]["count"], sky, "{radial_open}");
        let radial = radial_profile_cmd(key, 20.0, 20.0, 4.0, Some([5.0, 22.0]), None, Some(vec![star_exclusion()]))
            .await
            .unwrap();
        assert_eq!(radial["background"]["count"], sky - inner, "{radial}");
        assert_eq!(radial[RES_REGION_EXCLUDED], inner, "{radial}");
    }

    #[tokio::test]
    async fn a_region_inside_an_exclude_region_reports_the_exclusion_not_missing_pixels() {
        let dir = tempfile::tempdir().unwrap();
        let key = write_star_field(dir.path());
        let core = RegionShape::Circle { x: STAR_X as f64, y: STAR_Y as f64, r: 2.0 };
        let out = region_stats_cmd(key, vec![req("core", core)], None, None, None, Some(vec![star_exclusion()]), None).await.unwrap();
        let row = &out[RES_REGIONS][0];
        assert!(row[RES_STATS].is_null(), "{row}");
        let err = row[RES_ERROR].as_str().unwrap();
        assert!(err.contains("no pixels left after exclusion"), "{err}");
        assert_eq!(out[RES_REGION_EXCLUDED], lattice(&star_exclusion()), "{out}");
    }

    #[tokio::test]
    async fn profiles_and_line_cut_honour_exclude_regions() {
        let dir = tempfile::tempdir().unwrap();
        let key = write_star_field(dir.path());
        let inner = lattice(&star_exclusion());
        let exclude = Some(vec![star_exclusion()]);
        let (cx, cy) = (STAR_X as f64, STAR_Y as f64);

        let radial = radial_profile_cmd(key.clone(), cx, cy, 15.0, None, None, exclude.clone()).await.unwrap();
        let bins = radial[RES_BINS].as_array().unwrap();
        for bin in &bins[..5] {
            assert_eq!(bin["count"], 0, "{bin}");
        }
        assert!(bins[5]["count"].as_u64().unwrap() > 0, "{}", bins[5]);
        assert_eq!(radial[RES_REGION_EXCLUDED], inner, "{radial}");
        assert_eq!(radial[RES_MASKED], true, "{radial}");
        assert!(radial[RES_DQ_EXCLUDED].is_null(), "{radial}");

        let cut = line_cut_cmd(key.clone(), 10.0, cy, 50.0, cy, None, exclude.clone()).await.unwrap();
        let xs = cut["xs"].as_array().unwrap();
        let values = cut["values"].as_array().unwrap();
        let at = |x: f64| xs.iter().position(|v| (v.as_f64().unwrap() - x).abs() < 1e-9).unwrap();
        assert_eq!(values[at(10.0)], 1.0, "{cut}");
        assert!(values[at(30.0)].is_null(), "{cut}");
        assert!(values[at(26.0)].is_null(), "{cut}");
        assert_eq!(values[at(50.0)], 1.0, "{cut}");
        assert_eq!(cut[RES_REGION_EXCLUDED], inner, "{cut}");
        assert_eq!(cut[RES_MASKED], true, "{cut}");

        let disc = RegionShape::Circle { x: cx, y: cy, r: 15.0 };
        let sb = sb_profile_cmd(key.clone(), disc, Some(1.0), None, None, exclude).await.unwrap();
        let bins = sb[RES_BINS].as_array().unwrap();
        assert_eq!(bins[0]["count"], 0, "{}", bins[0]);
        assert_eq!(bins[4]["count"], 0, "{}", bins[4]);
        assert!(bins[6]["count"].as_u64().unwrap() > 0, "{}", bins[6]);
        assert_eq!(sb[RES_REGION_EXCLUDED], inner, "{sb}");
        assert_eq!(sb[RES_MASKED], true, "{sb}");

        let open = radial_profile_cmd(key, cx, cy, 15.0, None, None, None).await.unwrap();
        assert!(open[RES_BINS][0]["count"].as_u64().unwrap() > 0, "{open}");
        assert_eq!(open[RES_REGION_EXCLUDED], 0, "{open}");
        assert_eq!(open[RES_MASKED], false, "{open}");
    }

    fn invalid_exclusions() -> Vec<RegionShape> {
        vec![
            RegionShape::Circle { x: 10.0, y: 10.0, r: 0.0 },
            RegionShape::Annulus { x: 10.0, y: 10.0, r_inner: 6.0, r_outer: 6.0 },
            RegionShape::Polygon { points: vec![[1.0, 1.0], [5.0, 5.0]] },
            RegionShape::Box { x: 10.0, y: 10.0, width: 0.0, height: 4.0, angle: 0.0 },
        ]
    }

    fn mixed_exclusions() -> Vec<RegionShape> {
        let mut shapes = invalid_exclusions();
        shapes.insert(2, star_exclusion());
        shapes
    }

    const FOUR_SKIPPED: &str = "4 exclude regions skipped: invalid shape";

    #[tokio::test]
    async fn region_stats_skip_invalid_exclude_shapes_and_say_so_in_the_notes() {
        let dir = tempfile::tempdir().unwrap();
        let key = write_star_field(dir.path());
        let outer = RegionShape::Circle { x: 32.0, y: 32.0, r: 20.0 };
        let inner = lattice(&star_exclusion());

        let out = region_stats_cmd(key.clone(), vec![req("outer", outer.clone())], None, None, None, Some(mixed_exclusions()), None)
            .await
            .unwrap();
        assert!(out[RES_REGIONS][0][RES_ERROR].is_null(), "{out}");
        assert_eq!(out[RES_REGIONS][0][RES_STATS]["n_excluded"], inner, "{out}");
        assert_eq!(out[RES_REGION_EXCLUDED], inner, "{out}");
        assert_eq!(out[RES_MASKED], true, "{out}");
        assert_eq!(out[RES_NOTES], json!([FOUR_SKIPPED]), "{out}");

        let one = region_stats_cmd(key.clone(), vec![req("outer", outer.clone())], None, None, None, Some(invalid_exclusions()[..1].to_vec()), None)
            .await
            .unwrap();
        assert_eq!(one[RES_NOTES], json!(["1 exclude region skipped: invalid shape"]), "{one}");
        assert_eq!(one[RES_REGION_EXCLUDED], 0, "{one}");
        assert_eq!(one[RES_MASKED], false, "{one}");
        assert_eq!(one[RES_REGIONS][0][RES_STATS]["n_excluded"], 0, "{one}");

        let plain = region_stats_cmd(key, vec![req("outer", outer)], None, None, None, None, None).await.unwrap();
        assert_eq!(plain[RES_NOTES], json!([]), "{plain}");
    }

    #[tokio::test]
    async fn radial_profile_skips_invalid_exclude_shapes_and_says_so_in_the_notes() {
        let dir = tempfile::tempdir().unwrap();
        let key = write_star_field(dir.path());
        let (cx, cy) = (STAR_X as f64, STAR_Y as f64);
        let radial = radial_profile_cmd(key.clone(), cx, cy, 15.0, None, None, Some(mixed_exclusions())).await.unwrap();
        assert_eq!(radial[RES_BINS][0]["count"], 0, "{radial}");
        assert_eq!(radial[RES_REGION_EXCLUDED], lattice(&star_exclusion()), "{radial}");
        assert_eq!(radial[RES_NOTES], json!([FOUR_SKIPPED]), "{radial}");
        let open = radial_profile_cmd(key, cx, cy, 15.0, None, None, None).await.unwrap();
        assert_eq!(open[RES_NOTES], json!([]), "{open}");
    }

    #[tokio::test]
    async fn line_cut_skips_invalid_exclude_shapes_and_says_so_in_the_notes() {
        let dir = tempfile::tempdir().unwrap();
        let key = write_star_field(dir.path());
        let cy = STAR_Y as f64;
        let cut = line_cut_cmd(key.clone(), 10.0, cy, 50.0, cy, None, Some(mixed_exclusions())).await.unwrap();
        let xs = cut["xs"].as_array().unwrap();
        let values = cut["values"].as_array().unwrap();
        let at = |x: f64| xs.iter().position(|v| (v.as_f64().unwrap() - x).abs() < 1e-9).unwrap();
        assert!(values[at(30.0)].is_null(), "{cut}");
        assert_eq!(values[at(10.0)], 1.0, "{cut}");
        assert_eq!(cut[RES_REGION_EXCLUDED], lattice(&star_exclusion()), "{cut}");
        assert_eq!(cut[RES_NOTES], json!([FOUR_SKIPPED]), "{cut}");
        let open = line_cut_cmd(key, 10.0, cy, 50.0, cy, None, None).await.unwrap();
        assert_eq!(open[RES_NOTES], json!([]), "{open}");
    }

    #[tokio::test]
    async fn sb_profile_skips_invalid_exclude_shapes_and_appends_the_note_to_its_own() {
        let dir = tempfile::tempdir().unwrap();
        let key = write_star_field(dir.path());
        let disc = RegionShape::Circle { x: STAR_X as f64, y: STAR_Y as f64, r: 15.0 };
        let sb = sb_profile_cmd(key.clone(), disc.clone(), Some(1.0), None, None, Some(mixed_exclusions())).await.unwrap();
        assert_eq!(sb[RES_BINS][0]["count"], 0, "{sb}");
        assert_eq!(sb[RES_REGION_EXCLUDED], lattice(&star_exclusion()), "{sb}");
        let notes = sb[RES_NOTES].as_array().unwrap();
        assert_eq!(notes[0], SB_COARSE_BIN_NOTE, "{sb}");
        assert_eq!(notes[1], SB_NO_BACKGROUND_NOTE, "{sb}");
        assert_eq!(notes.last().unwrap(), FOUR_SKIPPED, "{sb}");
        let open = sb_profile_cmd(key, disc, Some(1.0), None, None, None).await.unwrap();
        assert_eq!(open[RES_NOTES], json!([SB_COARSE_BIN_NOTE, SB_NO_BACKGROUND_NOTE]), "{open}");
    }

    fn write_half_plane(dir: &std::path::Path) -> String {
        let arr = Array2::<f32>::from_shape_fn((64, 64), |(_, x)| if x > 20 { 100.0 } else { 1.0 });
        let path = dir.join("half_plane.fits");
        write_fits_mono(path.to_str().unwrap(), &arr, None).unwrap();
        path.to_str().unwrap().to_string()
    }

    #[tokio::test]
    async fn an_exclude_disc_inside_the_background_annulus_moves_the_background_median() {
        let dir = tempfile::tempdir().unwrap();
        let key = write_half_plane(dir.path());
        let annulus = RegionShape::Annulus { x: 20.0, y: 20.0, r_inner: 5.0, r_outer: 22.0 };
        let dark_side = RegionShape::Circle { x: 11.0, y: 20.0, r: 8.0 };
        let count = |pred: &dyn Fn(i64, i64) -> bool| {
            (0..64i64).flat_map(|y| (0..64i64).map(move |x| (x, y))).filter(|&(x, y)| pred(x, y)).count() as u64
        };
        let in_annulus = |x: i64, y: i64| annulus.contains(x as f64, y as f64);
        let ones = count(&|x, y| in_annulus(x, y) && x <= 20);
        let hundreds = count(&|x, y| in_annulus(x, y) && x > 20);
        let removed = count(&|x, y| in_annulus(x, y) && dark_side.contains(x as f64, y as f64));
        assert!(ones > hundreds && ones - removed < hundreds, "{ones} {hundreds} {removed}");
        assert_eq!(count(&|x, y| in_annulus(x, y) && x > 20 && dark_side.contains(x as f64, y as f64)), 0);
        let target = || RegionStatsRequest {
            id: "net".into(),
            shape: RegionShape::Circle { x: 20.0, y: 20.0, r: 3.0 },
            background: Some(annulus.clone()),
        };

        let open = region_stats_cmd(key.clone(), vec![target()], None, None, None, None, None).await.unwrap();
        let bg = &open[RES_REGIONS][0][RES_STATS]["background"];
        assert_eq!(bg["median"], 1.0, "{bg}");
        assert_eq!(bg["count"], ones + hundreds, "{bg}");

        let masked = region_stats_cmd(key.clone(), vec![target()], None, None, None, Some(vec![dark_side.clone()]), None).await.unwrap();
        let bg = &masked[RES_REGIONS][0][RES_STATS]["background"];
        assert_eq!(bg["median"], 100.0, "{bg}");
        assert_eq!(bg["count"], ones + hundreds - removed, "{bg}");
        assert_eq!(masked[RES_REGION_EXCLUDED], lattice(&dark_side), "{masked}");

        let radial_open = radial_profile_cmd(key.clone(), 20.0, 20.0, 4.0, Some([5.0, 22.0]), None, None).await.unwrap();
        assert_eq!(radial_open["background"]["median"], 1.0, "{radial_open}");
        let radial = radial_profile_cmd(key, 20.0, 20.0, 4.0, Some([5.0, 22.0]), None, Some(vec![dark_side])).await.unwrap();
        assert_eq!(radial["background"]["median"], 100.0, "{radial}");
        assert_eq!(radial["background"]["count"], ones + hundreds - removed, "{radial}");
    }

    fn exclude_circles(n: usize) -> Vec<RegionShape> {
        (0..n).map(|i| RegionShape::Circle { x: (i % 64) as f64, y: 1.0, r: 1.0 }).collect()
    }

    #[tokio::test]
    async fn region_stats_cmd_refuses_more_exclude_shapes_than_the_limit() {
        let too_many = exclude_circles(20_001);
        let shape = RegionShape::Circle { x: 4.0, y: 4.0, r: 2.0 };
        let err = region_stats_cmd("nowhere.fits".into(), vec![req("r", shape)], None, None, None, Some(too_many), None)
            .await
            .unwrap_err();
        assert!(err.contains("too many exclude regions in one call (20001); the limit is 20000"), "{err}");
    }

    #[tokio::test]
    async fn profile_commands_refuse_more_exclude_shapes_than_the_limit() {
        let too_many = exclude_circles(20_001);
        let expected = "too many exclude regions in one call (20001); the limit is 20000";
        let radial = radial_profile_cmd("nowhere.fits".into(), 4.0, 4.0, 2.0, None, None, Some(too_many.clone()))
            .await
            .unwrap_err();
        assert!(radial.contains(expected), "{radial}");
        let cut = line_cut_cmd("nowhere.fits".into(), 0.0, 4.0, 8.0, 4.0, None, Some(too_many.clone())).await.unwrap_err();
        assert!(cut.contains(expected), "{cut}");
        let shape = RegionShape::Circle { x: 4.0, y: 4.0, r: 2.0 };
        let sb = sb_profile_cmd("nowhere.fits".into(), shape, Some(1.0), None, None, Some(too_many)).await.unwrap_err();
        assert!(sb.contains(expected), "{sb}");
    }

    #[tokio::test]
    async fn six_hundred_exclude_regions_are_accepted() {
        let dir = tempfile::tempdir().unwrap();
        let key = write_star_field(dir.path());
        let exclude: Vec<RegionShape> = (0..600)
            .map(|i| RegionShape::Circle { x: (i % 25) as f64 * 2.5, y: 2.0 + (i / 25) as f64 * 0.5, r: 0.4 })
            .collect();
        let include = RegionShape::Circle { x: 32.0, y: 40.0, r: 6.0 };
        let out = region_stats_cmd(key.clone(), vec![req("in", include)], None, None, None, Some(exclude.clone()), None).await;
        assert!(out.is_ok(), "{out:?}");
        let out = out.unwrap();
        assert!(out[RES_REGIONS][0][RES_ERROR].is_null(), "{out}");
        assert_eq!(out[RES_REGIONS][0][RES_STATS]["mean"], 1.0, "{out}");
        let radial = radial_profile_cmd(key, 32.0, 40.0, 4.0, None, None, Some(exclude)).await;
        assert!(radial.is_ok(), "{radial:?}");
    }

    #[tokio::test]
    async fn exclude_cap_is_twenty_thousand() {
        let dir = tempfile::tempdir().unwrap();
        let key = write_star_field(dir.path());
        let include = RegionShape::Circle { x: 32.0, y: 40.0, r: 6.0 };
        let at_cap =
            region_stats_cmd(key.clone(), vec![req("in", include.clone())], None, None, None, Some(exclude_circles(20_000)), None).await;
        assert!(at_cap.as_ref().is_ok_and(|v| v[RES_REGIONS][0][RES_ERROR].is_null()), "{at_cap:?}");
        let over = region_stats_cmd(key, vec![req("in", include)], None, None, None, Some(exclude_circles(20_001)), None).await;
        let err = over.expect_err("20 001 exclude regions were accepted");
        assert!(err.contains("too many exclude regions in one call (20001); the limit is 20000"), "{err}");
    }

    #[tokio::test]
    async fn region_stats_on_an_stf_export_report_the_display_referred_reason_and_no_photcal() {
        let dir = tempfile::tempdir().unwrap();
        let source = write_jwst_disc(dir.path(), "calibrated_source.fits", &[]);
        let out = dir.path().join("calibrated_source_stf.fits").to_str().unwrap().to_string();
        let reply = crate::cmd::export::export_fits(
            source.clone(),
            out.clone(),
            Some(true),
            None,
            None,
            None,
            Some(true),
            Some(true),
            None,
            None,
            None,
        )
        .await
        .unwrap();
        assert_eq!(reply[crate::types::constants::RES_DISPLAY_REFERRED], true, "{reply}");

        let stats = region_stats_cmd(out.clone(), vec![req("r4", circle(4.0))], None, None, None, None, None).await.unwrap();
        assert!(stats[RES_PHOTCAL].is_null(), "{stats}");
        let warnings: Vec<&str> =
            stats[RES_CALIBRATION_WARNINGS].as_array().unwrap().iter().map(|w| w.as_str().unwrap()).collect();
        assert!(warnings[0].contains("display-referred (ABDISP=T)"), "{warnings:?}");
        assert!(!warnings.iter().any(|w| w.contains("no photometric calibration in the header")), "{warnings:?}");
        assert!(warnings.iter().any(|w| *w == "photometry on processed data (stf_export)"), "{warnings:?}");
        assert!(stats[RES_REGIONS][0][RES_STATS][RES_CALIBRATED].is_null(), "{stats}");

        let sb = sb_profile_cmd(out, circle(4.0), Some(1.0), None, None, None).await.unwrap();
        assert!(sb[RES_PHOTCAL].is_null(), "{sb}");
        assert!(sb[RES_CALIBRATION_WARNINGS][0].as_str().unwrap().contains("display-referred (ABDISP=T)"), "{sb}");

        let linear = region_stats_cmd(source, vec![req("r4", circle(4.0))], None, None, None, None, None).await.unwrap();
        assert!(linear[RES_PHOTCAL].is_object(), "{linear}");
        assert!(linear[RES_CALIBRATION_WARNINGS].as_array().unwrap().is_empty(), "{linear}");
    }

    #[test]
    fn stats_for_entry_reports_dq_exclusion_and_isolates_errors() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("regions.fits");
        let mut dq = vec![-2147483648i32; 16];
        dq[1] = -2147483647;
        dq[6] = -2147483645;
        dq[9] = -2147483646;
        sci_err_dq_mef_with_dq_cards(&path, 4, 4, dq, vec![("TELESCOP", "'JWST'".into())]);
        let key = format!("{}#hdu=1", path.to_str().unwrap());
        let entry = load_cached_full(&key).unwrap();
        let mask = resolve_dq_mask(&key, true, entry.arr().dim()).expect("mask");
        assert_eq!(mask.excluded, 2);

        let whole = RegionShape::Box { x: 1.5, y: 1.5, width: 4.0, height: 4.0, angle: 0.0 };
        let regions = vec![
            req("all", whole.clone()),
            req("empty", RegionShape::Circle { x: 100.0, y: 100.0, r: 2.0 }),
        ];
        let out = stats_for_entry(&entry, &regions, Some(&mask.map), None, SigmaClip::default(), &EntryCalibration::none());
        assert_eq!(out.len(), 2);
        assert_eq!(out[0][RES_ID], "all");
        assert!(out[0][RES_ERROR].is_null());
        assert_eq!(out[0][RES_STATS]["n_excluded"], 2);
        assert_eq!(out[0][RES_STATS]["n_padding"], 0);
        assert_eq!(out[0][RES_STATS]["count"], 14);
        assert_eq!(out[1][RES_ID], "empty");
        assert!(out[1][RES_STATS].is_null());
        assert!(out[1][RES_ERROR].as_str().unwrap().contains("no finite pixels"));

        let unmasked = stats_for_entry(&entry, &regions[..1], None, None, SigmaClip::default(), &EntryCalibration::none());
        assert_eq!(unmasked[0][RES_STATS]["n_excluded"], 0);
        assert_eq!(unmasked[0][RES_STATS]["n_padding"], 0);
        assert_eq!(unmasked[0][RES_STATS]["count"], 16);
        assert_eq!(unmasked[0][RES_STATS]["sum"], 120.0);
        let padded = stats_for_entry_with_zero_rule(
            &entry,
            &regions[..1],
            None,
            None,
            SigmaClip::default(),
            &EntryCalibration::none(),
            ZeroDecision::forced(ZeroRule::Padding),
        );
        assert_eq!((padded[0][RES_STATS]["n_padding"].as_u64(), padded[0][RES_STATS]["count"].as_u64()), (Some(1), Some(15)));

        let invalid = stats_for_entry(
            &entry,
            &[req("bad", RegionShape::Circle { x: 1.0, y: 1.0, r: -1.0 })],
            None,
            None,
            SigmaClip::default(),
            &EntryCalibration::none(),
        );
        assert!(invalid[0][RES_ERROR].as_str().unwrap().contains("invalid region"));
    }

    #[test]
    fn stats_for_entry_propagates_the_err_companion_of_a_mef() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("err_regions.fits");
        let mut dq = vec![-2147483648i32; 16];
        dq[1] = -2147483647;
        dq[6] = -2147483645;
        sci_err_dq_mef_with_dq_cards(&path, 4, 4, dq, vec![("TELESCOP", "'JWST'".into())]);
        let key = format!("{}#hdu=1", path.to_str().unwrap());
        let entry = load_cached_full(&key).unwrap();
        let err = companion_err(&key, entry.arr().dim()).expect("ERR companion");
        assert_eq!(err.arr()[[0, 2]], 1.0);

        let whole = RegionShape::Box { x: 1.5, y: 1.5, width: 4.0, height: 4.0, angle: 0.0 };
        let regions = vec![req("all", whole)];
        let out = stats_for_entry(&entry, &regions, None, Some(err.arr()), SigmaClip::default(), &EntryCalibration::none());
        let sum_err = out[0][RES_STATS]["sum_err"].as_f64().unwrap();
        let expected: f64 = (0..16).map(|i| (0.5 * i as f64).powi(2)).sum::<f64>().sqrt();
        assert!((sum_err - expected).abs() < 1e-6, "sum_err={sum_err} expected={expected}");
        assert!(out[0][RES_STATS]["weighted_mean"].as_f64().unwrap().is_finite());

        let mask = resolve_dq_mask(&key, true, entry.arr().dim()).expect("mask");
        let masked = stats_for_entry(&entry, &regions, Some(&mask.map), Some(err.arr()), SigmaClip::default(), &EntryCalibration::none());
        let expected_masked: f64 = (0..16)
            .filter(|i| *i != 1 && *i != 6)
            .map(|i| (0.5 * i as f64).powi(2))
            .sum::<f64>()
            .sqrt();
        let masked_err = masked[0][RES_STATS]["sum_err"].as_f64().unwrap();
        assert!((masked_err - expected_masked).abs() < 1e-6, "sum_err={masked_err} expected={expected_masked}");

        let without = stats_for_entry(&entry, &regions, None, None, SigmaClip::default(), &EntryCalibration::none());
        assert!(without[0][RES_STATS]["sum_err"].is_null());
        assert!(without[0][RES_STATS]["weighted_mean"].is_null());

        assert!(companion_err(&key, (8, 8)).is_none());
        assert!(companion_err(&format!("{}#hdu=4", path.to_str().unwrap()), (4, 4)).is_none());
    }

    #[test]
    fn region_stats_agree_with_the_statistics_region_mode_on_a_zero_padded_frame() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("drz_edge.fits");
        let arr = Array2::from_shape_fn((12, 12), |(y, x)| if x < 5 { 0.0 } else { ((x + 3 * y) % 7) as f32 - 3.5 });
        write_fits_mono(path.to_str().unwrap(), &arr, None).unwrap();
        let entry = load_cached_full(path.to_str().unwrap()).unwrap();
        let shape = RegionShape::Box { x: 5.5, y: 5.5, width: 12.0, height: 12.0, angle: 0.0 };

        let out = stats_for_entry(&entry, &[req("frame", shape.clone())], None, None, SigmaClip::default(), &EntryCalibration::none());
        let region = &out[0][RES_STATS];
        let statistics = crate::core::imaging::statistics::statistics_for_region(entry.arr(), &shape, None).unwrap();
        assert_eq!(region["count"], statistics.count);
        assert_eq!(region["n_padding"], statistics.padding);
        assert_eq!(region["count"], 84);
        assert_eq!(region["median"].as_f64().unwrap(), statistics.median);
        assert_eq!(region["min"].as_f64().unwrap(), statistics.min);
        assert_eq!(region["max"].as_f64().unwrap(), statistics.max);
        assert!((region["mean"].as_f64().unwrap() - statistics.mean).abs() < 1e-12);
        assert_eq!(statistics.min, -3.5);
    }

    #[test]
    fn export_then_import_round_trips_in_image_and_fk5() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wcs_regions.fits");
        let arr = Array2::<f32>::from_elem((100, 100), 3.0);
        let header = header_with_cd(north_up_cd());
        write_fits_mono(path.to_str().unwrap(), &arr, Some(&header)).unwrap();
        let key = path.to_str().unwrap().to_string();
        let entry = load_cached_full(&key).unwrap();
        assert!(entry_wcs(&key, &entry).is_some(), "header should carry the WCS cards");

        let regions = vec![
            Region {
                shape: RegionShape::Circle { x: 49.5, y: 49.5, r: 3.5 },
                props: RegionProperties { color: Some("red".into()), text: Some("star A".into()), ..Default::default() },
            },
            Region {
                shape: RegionShape::Box { x: 20.0, y: 30.0, width: 10.0, height: 4.0, angle: 25.0 },
                props: RegionProperties { include: false, ..Default::default() },
            },
        ];

        let text = export_for_entry(&key, &entry, &regions, RegionSystem::Image, true).unwrap();
        assert!(text.lines().nth(3).unwrap().starts_with("circle(50.5,50.5,3.5)"));
        let back = import_for_entry(&key, &entry, &text).unwrap();
        assert_eq!(back[RES_HAS_WCS], true);
        assert!(back[RES_WARNINGS].as_array().unwrap().is_empty());
        let shapes: Vec<Region> = serde_json::from_value(back[RES_REGIONS].clone()).unwrap();
        assert_eq!(shapes[0].shape, regions[0].shape);
        assert_eq!(shapes[0].props.color.as_deref(), Some("red"));
        assert_eq!(shapes[0].props.text.as_deref(), Some("star A"));
        assert!(!shapes[1].props.include);
        assert_eq!(shapes[1].shape, regions[1].shape);

        let text = export_for_entry(&key, &entry, &regions, RegionSystem::Fk5, true).unwrap();
        assert_eq!(text.lines().nth(2), Some("fk5"));
        let back = import_for_entry(&key, &entry, &text).unwrap();
        let shapes: Vec<Region> = serde_json::from_value(back[RES_REGIONS].clone()).unwrap();
        let (x, y) = shapes[0].shape.centre();
        assert!((x - 49.5).abs() < 1e-2 && (y - 49.5).abs() < 1e-2, "({x},{y})");
        match &shapes[0].shape {
            RegionShape::Circle { r, .. } => assert!((r - 3.5).abs() < 1e-6),
            other => panic!("{other:?}"),
        }
        match &shapes[1].shape {
            RegionShape::Box { x, y, width, height, angle } => {
                assert!((x - 20.0).abs() < 1e-2 && (y - 30.0).abs() < 1e-2);
                assert!((width - 10.0).abs() < 1e-6 && (height - 4.0).abs() < 1e-6);
                assert!((angle - 25.0).abs() < 1e-6);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn import_without_wcs_rejects_sky_regions_and_reports_has_wcs_false() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("plain.fits");
        let arr = Array2::<f32>::from_elem((8, 8), 1.0);
        write_fits_mono(path.to_str().unwrap(), &arr, None).unwrap();
        let entry = load_cached_full(path.to_str().unwrap()).unwrap();
        let back = import_for_entry(path.to_str().unwrap(), &entry, "image\ncircle(4,4,2)\n").unwrap();
        assert_eq!(back[RES_HAS_WCS], false);
        assert_eq!(back[RES_REGIONS].as_array().unwrap().len(), 1);
        let err = import_for_entry(path.to_str().unwrap(), &entry, "fk5\ncircle(150,2,3\")\n").unwrap_err();
        assert!(err.to_string().contains("requires a WCS"));
        assert!(export_for_entry(path.to_str().unwrap(), &entry, &[], RegionSystem::Icrs, true).is_err());
    }

    #[test]
    fn physical_regions_follow_the_ltv_offset_of_a_cutout() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cutout.fits");
        let arr = Array2::<f32>::from_elem((64, 64), 1.0);
        let mut header = crate::types::header::HduHeader::empty();
        header.set_f64("LTV1", -10.0);
        header.set_f64("LTV2", -20.0);
        write_fits_mono(path.to_str().unwrap(), &arr, Some(&header)).unwrap();
        let entry = load_cached_full(path.to_str().unwrap()).unwrap();

        let back = import_for_entry(path.to_str().unwrap(), &entry, "physical\ncircle(31,51,2)\n").unwrap();
        let shapes: Vec<Region> = serde_json::from_value(back[RES_REGIONS].clone()).unwrap();
        assert_eq!(shapes[0].shape, RegionShape::Circle { x: 20.0, y: 30.0, r: 2.0 });

        let text = export_for_entry(path.to_str().unwrap(), &entry, &shapes, RegionSystem::Physical, true).unwrap();
        assert_eq!(text.lines().nth(2), Some("physical"));
        assert!(text.lines().nth(3).unwrap().starts_with("circle(31,51,2)"), "{text}");
        let image = export_for_entry(path.to_str().unwrap(), &entry, &shapes, RegionSystem::Image, true).unwrap();
        assert!(image.lines().nth(3).unwrap().starts_with("circle(21,31,2)"), "{image}");
    }

    #[tokio::test]
    async fn region_stats_cmd_rejects_a_non_positive_sigma_and_an_unbounded_maxiters() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clip.fits");
        let data = Array2::<f32>::from_shape_fn((8, 8), |(y, x)| (y * 8 + x) as f32 + 1.0);
        write_fits_mono(path.to_str().unwrap(), &data, None).unwrap();
        let key = path.to_str().unwrap().to_string();
        let regions = || vec![req("all", RegionShape::Box { x: 3.5, y: 3.5, width: 8.0, height: 8.0, angle: 0.0 })];

        for sigma in [-1.0f32, 0.0, f32::NAN, f32::INFINITY] {
            let err = region_stats_cmd(key.clone(), regions(), None, Some(sigma), None, None, None).await.unwrap_err();
            assert!(err.contains("sigma must be a finite number greater than 0"), "{err}");
        }
        for maxiters in [0usize, MAX_SIGMA_CLIP_ITERS + 1] {
            let err = region_stats_cmd(key.clone(), regions(), None, None, Some(maxiters), None, None).await.unwrap_err();
            assert!(err.contains("maxiters must be between 1 and 100"), "{err}");
        }
        let ok = region_stats_cmd(key, regions(), None, Some(2.5), Some(MAX_SIGMA_CLIP_ITERS), None, None).await.unwrap();
        assert!(ok[RES_REGIONS][0][RES_ERROR].is_null(), "{ok}");
        assert_eq!(ok[RES_REGIONS][0][RES_STATS]["count"], 64);
    }

    const JWST_PIXAR_SR: f64 = 2.0e-14;
    const JWST_PIXAR_A2: f64 = 8.5e-4;
    const DISC_RADIUS: f64 = 10.0;
    const DISC_VALUE: f32 = 4.0;
    const FLOOR_VALUE: f32 = 1.0;
    const DISC_CENTRE: f64 = 50.0;

    fn jwst_north_up_cd() -> [[f64; 2]; 2] {
        let s = JWST_PIXAR_SR.sqrt().to_degrees();
        [[-s, 0.0], [0.0, s]]
    }

    fn jwst_header(extra: &[(&str, &str)]) -> crate::types::header::HduHeader {
        let mut header = header_with_cd(jwst_north_up_cd());
        header.set("BUNIT", "MJy/sr".into());
        header.set_f64("PIXAR_SR", JWST_PIXAR_SR);
        header.set_f64("PIXAR_A2", JWST_PIXAR_A2);
        for (k, v) in extra {
            header.set(k, (*v).to_string());
        }
        header
    }

    fn disc_frame() -> Array2<f32> {
        Array2::from_shape_fn((100, 100), |(y, x)| {
            let dx = x as f64 - DISC_CENTRE;
            let dy = y as f64 - DISC_CENTRE;
            if dx * dx + dy * dy <= DISC_RADIUS * DISC_RADIUS { DISC_VALUE } else { FLOOR_VALUE }
        })
    }

    fn lattice_count(shape: &RegionShape) -> u64 {
        (0..100).flat_map(|y| (0..100).map(move |x| (x, y))).filter(|(x, y)| shape.contains(*x as f64, *y as f64)).count() as u64
    }

    fn write_jwst_disc(dir: &std::path::Path, name: &str, extra: &[(&str, &str)]) -> String {
        let path = dir.join(name);
        write_fits_mono(path.to_str().unwrap(), &disc_frame(), Some(&jwst_header(extra))).unwrap();
        path.to_str().unwrap().to_string()
    }

    fn circle(r: f64) -> RegionShape {
        RegionShape::Circle { x: DISC_CENTRE, y: DISC_CENTRE, r }
    }

    #[tokio::test]
    async fn region_stats_calibrate_a_jwst_mjy_sr_disc_to_jansky_ab_and_surface_brightness() {
        let dir = tempfile::tempdir().unwrap();
        let key = write_jwst_disc(dir.path(), "jwst_disc.fits", &[]);
        let annulus = RegionShape::Annulus { x: DISC_CENTRE, y: DISC_CENTRE, r_inner: 14.0, r_outer: 18.0 };
        let ellipse = RegionShape::Ellipse { x: DISC_CENTRE, y: DISC_CENTRE, rx: 6.0, ry: 3.0, angle: 0.0 };
        let regions = vec![
            req("r4", circle(4.0)),
            req("r6", circle(6.0)),
            RegionStatsRequest { id: "net".into(), shape: circle(4.0), background: Some(annulus) },
            req("ellipse", ellipse.clone()),
            req("polygon", RegionShape::Polygon { points: vec![[45.0, 45.0], [55.0, 45.0], [50.0, 55.0]] }),
        ];
        let out = region_stats_cmd(key.clone(), regions, None, None, None, None, None).await.unwrap();
        assert!(out[RES_PHOTCAL][RES_LABEL].as_str().unwrap().contains("JWST MJy/sr"), "{out}");
        assert_eq!(out[RES_PHOTCAL]["convention"]["kind"], "jwst_mjy_sr");
        assert!(out[RES_CALIBRATION_WARNINGS].as_array().unwrap().is_empty(), "{out}");
        assert!((out[RES_PIXEL_AREA_ARCSEC2].as_f64().unwrap() - JWST_PIXAR_A2).abs() < 1e-15);

        let entries = out[RES_REGIONS].as_array().unwrap();
        let r4 = &entries[0][RES_STATS];
        let count = lattice_count(&circle(4.0));
        assert_eq!(count, 49);
        assert_eq!(r4["count"], count);
        let cal = &r4[RES_CALIBRATED];
        assert_eq!(cal["flux_source"], "sum");
        let expected_jy = DISC_VALUE as f64 * count as f64 * JWST_PIXAR_SR * 1e6;
        let flux_jy = cal["flux_jy"].as_f64().unwrap();
        assert!((flux_jy - expected_jy).abs() / expected_jy < 1e-9, "flux_jy={flux_jy} expected={expected_jy}");
        assert!((cal["flux_native"].as_f64().unwrap() - DISC_VALUE as f64 * count as f64).abs() < 1e-6);
        assert!(cal["flux_err_native"].is_null() && cal["flux_err_jy"].is_null() && cal["mag_ab_err"].is_null());
        let mag_ab = cal["mag_ab"].as_f64().unwrap();
        assert!((mag_ab - (-2.5 * flux_jy.log10() + 8.90)).abs() < 1e-9, "mag_ab={mag_ab}");
        assert!(cal["st_mag"].is_null());
        let area = cal["area_arcsec2"].as_f64().unwrap();
        assert!((area - count as f64 * JWST_PIXAR_A2).abs() < 1e-12, "area={area}");
        let geometric = cal["geometric_area_arcsec2"].as_f64().unwrap();
        assert!((geometric - std::f64::consts::PI * 16.0 * JWST_PIXAR_A2).abs() < 1e-12, "geometric={geometric}");
        let sb = cal["sb_mag_arcsec2"].as_f64().unwrap();
        assert!((sb - (-2.5 * (flux_jy / area).log10() + 8.90)).abs() < 1e-9, "sb={sb}");

        let r6 = &entries[1][RES_STATS][RES_CALIBRATED];
        assert_eq!(entries[1][RES_STATS]["count"], lattice_count(&circle(6.0)));
        let sb6 = r6["sb_mag_arcsec2"].as_f64().unwrap();
        assert!((sb6 - sb).abs() < 1e-6, "sb r4={sb} r6={sb6}");
        assert!(r6["flux_jy"].as_f64().unwrap() > flux_jy);

        let net = &entries[2][RES_STATS][RES_CALIBRATED];
        assert_eq!(net["flux_source"], "net");
        let net_jy = net["flux_jy"].as_f64().unwrap();
        let expected_net = (DISC_VALUE - FLOOR_VALUE) as f64 * count as f64 * JWST_PIXAR_SR * 1e6;
        assert!((net_jy - expected_net).abs() / expected_net < 1e-9, "net_jy={net_jy} expected={expected_net}");

        let entry = load_cached_full(&key).unwrap();
        let wcs = entry_wcs(&key, &entry).expect("wcs");
        let centre = wcs.pixel_to_world(DISC_CENTRE, DISC_CENTRE);
        for e in entries {
            let cal = &e[RES_STATS][RES_CALIBRATED];
            assert!(cal.is_object(), "{e}");
            for key in [RES_RA, RES_DEC, RES_PA_SKY_DEG, RES_AREA_ARCSEC2, RES_GEOMETRIC_AREA_ARCSEC2] {
                assert_eq!(e[RES_STATS][RES_SKY][key], cal[key], "{key}: {e}");
            }
            if e[RES_ID] == "polygon" {
                assert!(cal["pa_sky_deg"].is_null());
                continue;
            }
            assert!((cal["ra"].as_f64().unwrap() - centre.ra).abs() < 1e-9, "{e}");
            assert!((cal["dec"].as_f64().unwrap() - centre.dec).abs() < 1e-9, "{e}");
        }
        let pa = entries[3][RES_STATS][RES_CALIBRATED]["pa_sky_deg"].as_f64().unwrap();
        assert!((pa - 90.0).abs() < 1e-6, "an east-west major axis on a north-up frame has PA 90, got {pa}");
        assert!(entries[0][RES_STATS][RES_CALIBRATED]["pa_sky_deg"].is_null());

        let rotated = RegionShape::Box { x: DISC_CENTRE, y: DISC_CENTRE, width: 8.0, height: 4.0, angle: 30.0 };
        let cal = entry_calibration(&key, &entry);
        let stats = region_data_stats(entry.arr(), &rotated, None, None, None, SigmaClip::default()).unwrap();
        let value = calibrated_flux_json(&stats, &rotated, &cal);
        let pa = value["pa_sky_deg"].as_f64().unwrap();
        assert!((pa - 120.0).abs() < 1e-6, "a box rotated 30 deg counter-clockwise from east-west has PA 120, got {pa}");
        assert_eq!(value["flux_source"], "sum");
    }

    const FAINT_FRAME_SIZE: usize = 128;
    const FAINT_SKY_LEVEL: f32 = 0.25;
    const FAINT_SKY_STEP: f32 = 1.0 / 128.0;
    const FAINT_GALAXY_EXCESS: f32 = 1.0 / 64.0;
    const FAINT_ERR_PLANE: f32 = 1.0 / 64.0;
    const HDU_SCI_WITH_ERR: usize = 1;
    const HDU_SCI_WITHOUT_ERR: usize = 3;

    fn faint_galaxy() -> RegionShape {
        RegionShape::Ellipse { x: 64.0, y: 64.0, rx: 40.0, ry: 16.0, angle: 0.0 }
    }

    fn faint_galaxy_requests() -> Vec<RegionStatsRequest> {
        let sky = RegionShape::Annulus { x: 64.0, y: 64.0, r_inner: 45.0, r_outer: 52.0 };
        vec![
            RegionStatsRequest { id: "net".into(), shape: faint_galaxy(), background: Some(sky) },
            req("gross", faint_galaxy()),
        ]
    }

    fn faint_galaxy_pixels() -> Vec<f32> {
        let galaxy = faint_galaxy();
        (0..FAINT_FRAME_SIZE * FAINT_FRAME_SIZE)
            .map(|i| {
                let (x, y) = (i % FAINT_FRAME_SIZE, i / FAINT_FRAME_SIZE);
                let sky = FAINT_SKY_LEVEL + (((x + y) % 3) as f32 - 1.0) * FAINT_SKY_STEP;
                if galaxy.contains(x as f64, y as f64) { sky + FAINT_GALAXY_EXCESS } else { sky }
            })
            .collect()
    }

    fn write_faint_galaxy_i2d(dir: &std::path::Path) -> String {
        let n = FAINT_FRAME_SIZE;
        let sci = |extver| TestHdu {
            extname: Some("SCI"),
            extver: Some(extver),
            cols: n,
            rows: n,
            data: HduData::F32(faint_galaxy_pixels()),
            extra_cards: vec![("BUNIT", "'MJy/sr'".into()), ("PIXAR_SR", format!("{JWST_PIXAR_SR:.14E}"))],
        };
        let err = TestHdu {
            extname: Some("ERR"),
            extver: Some(1),
            cols: n,
            rows: n,
            data: HduData::F32(vec![FAINT_ERR_PLANE; n * n]),
            extra_cards: vec![("BUNIT", "'MJy/sr'".into())],
        };
        let path = dir.join("faint_galaxy_i2d.fits");
        write_test_mef(&path, &[], &[sci(1), err, sci(2)]);
        path.to_str().unwrap().to_string()
    }

    fn number(value: &Value, key: &str) -> f64 {
        value[key].as_f64().unwrap_or_else(|| panic!("{key} is not a number in {value}"))
    }

    fn assert_close(label: &str, measured: f64, expected: f64) {
        assert!((measured / expected - 1.0).abs() < 1e-12, "{label}: measured {measured}, expected {expected}");
    }

    #[tokio::test]
    async fn net_flux_errors_add_the_background_level_term_to_the_err_plane() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_faint_galaxy_i2d(dir.path());
        let key = format!("{path}#hdu={HDU_SCI_WITH_ERR}");
        let out = region_stats_cmd(key, faint_galaxy_requests(), None, None, None, None, None).await.unwrap();
        assert_eq!(out[RES_PHOTCAL]["convention"]["kind"], "jwst_mjy_sr", "{out}");
        let net = &out[RES_REGIONS][0][RES_STATS];
        assert_eq!((net["count"].as_u64(), net["background"]["count"].as_u64()), (Some(2001), Some(2136)), "{net}");
        assert_eq!(net["net_sum"], 31.2890625, "{net}");
        assert_close("sum_err, the ERR plane over the gross sum", number(net, "sum_err"), 0.698_945_913_948_282_5);
        let cal = &net[RES_CALIBRATED];
        assert_eq!(cal[RES_FLUX_SOURCE], FLUX_SOURCE_NET, "{cal}");
        assert_close(
            "flux_err_native = sqrt(sum_err^2 + n^2 sigma_bg^2 / n_bg)",
            number(cal, RES_FLUX_ERR_NATIVE),
            0.860_241_559_892_618,
        );
        assert_close("flux_err_jy", number(cal, RES_FLUX_ERR_JY), 1.720_483_119_785_236e-8);
        assert_close("mag_ab_err", number(cal, RES_MAG_AB_ERR), 0.029_850_539_830_428_725);
        assert_close("flux_jy", number(cal, RES_FLUX_JY), 6.257_812_5e-7);
        assert_close("mag_ab", number(cal, RES_MAG_AB), 24.408_943_633_909_075);
        assert_close("net_err", number(net, "net_err"), 0.860_241_559_892_618);
        assert_close("net_snr = net_sum / net_err", number(net, "net_snr"), 36.372_414_399_399_33);
        assert_eq!(net["net_err_terms"], "err_plane+background_level", "{net}");

        let gross = &out[RES_REGIONS][1][RES_STATS];
        for field in ["net_sum", "net_err", "net_snr", "net_err_terms"] {
            assert!(gross.get(field).is_some_and(Value::is_null), "{field}: {gross}");
        }
        assert_eq!(gross[RES_CALIBRATED][RES_FLUX_SOURCE], FLUX_SOURCE_SUM, "{gross}");
        assert_close(
            "flux_err_native of a region without a background stays the ERR plane sum",
            number(&gross[RES_CALIBRATED], RES_FLUX_ERR_NATIVE),
            0.698_945_913_948_282_5,
        );
    }

    #[tokio::test]
    async fn net_flux_errors_without_an_err_plane_come_from_the_background_scatter() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_faint_galaxy_i2d(dir.path());
        let key = format!("{path}#hdu={HDU_SCI_WITHOUT_ERR}");
        let out = region_stats_cmd(key, faint_galaxy_requests(), None, None, None, None, None).await.unwrap();
        let net = &out[RES_REGIONS][0][RES_STATS];
        assert!(net["sum_err"].is_null(), "{net}");
        assert_eq!(net["net_sum"], 31.2890625, "{net}");
        assert_close("background sigma", number(&net["background"], "sigma"), 0.011_582_812_5);
        let cal = &net[RES_CALIBRATED];
        assert_close(
            "flux_err_native = sqrt(n sigma_bg^2 + n^2 sigma_bg^2 / n_bg)",
            number(cal, RES_FLUX_ERR_NATIVE),
            0.721_073_784_787_109_8,
        );
        assert_close("flux_err_jy", number(cal, RES_FLUX_ERR_JY), 1.442_147_569_574_219_7e-8);
        assert_close("mag_ab_err", number(cal, RES_MAG_AB_ERR), 0.025_021_392_521_598_77);
        assert_close("net_err", number(net, "net_err"), 0.721_073_784_787_109_8);
        assert_close("net_snr = net_sum / net_err", number(net, "net_snr"), 43.392_317_346_882_606);
        assert_eq!(net["net_err_terms"], "background_scatter+background_level", "{net}");

        let gross = &out[RES_REGIONS][1][RES_STATS][RES_CALIBRATED];
        assert_eq!(gross[RES_FLUX_SOURCE], FLUX_SOURCE_SUM, "{gross}");
        for field in [RES_FLUX_ERR_NATIVE, RES_FLUX_ERR_JY, RES_MAG_AB_ERR] {
            assert!(gross.get(field).is_some_and(Value::is_null), "{field}: {gross}");
        }
    }

    #[tokio::test]
    async fn region_stats_refuse_calibration_on_display_referred_or_processed_data() {
        let dir = tempfile::tempdir().unwrap();
        let key = write_jwst_disc(dir.path(), "stretched.fits", &[("ABDISP", "T"), ("ABPROC", "arcsinh_stretch")]);
        let out = region_stats_cmd(key, vec![req("r4", circle(4.0))], None, None, None, None, None).await.unwrap();
        assert!(out[RES_PHOTCAL].is_null(), "{out}");
        let warnings: Vec<&str> = out[RES_CALIBRATION_WARNINGS].as_array().unwrap().iter().map(|w| w.as_str().unwrap()).collect();
        assert!(warnings[0].contains("display-referred"), "{warnings:?}");
        assert!(warnings.iter().any(|w| *w == "photometry on processed data (arcsinh_stretch)"), "{warnings:?}");
        let stats = &out[RES_REGIONS][0][RES_STATS];
        assert!(stats[RES_CALIBRATED].is_null(), "{stats}");
        assert_eq!(stats["count"], 49);
        let wcs_area = JWST_PIXAR_SR * crate::core::metadata::photcal::ARCSEC_PER_RADIAN.powi(2);
        let area = out[RES_PIXEL_AREA_ARCSEC2].as_f64().unwrap();
        assert!((area - wcs_area).abs() / wcs_area < 1e-9, "refused calibration falls back to the WCS pixel area: {area} vs {wcs_area}");
        assert!(stats[RES_SKY][RES_RA].is_f64() && stats[RES_SKY][RES_DEC].is_f64(), "{stats}");
        assert!((stats[RES_SKY][RES_AREA_ARCSEC2].as_f64().unwrap() - 49.0 * area).abs() < 1e-12, "{stats}");
    }

    #[tokio::test]
    async fn region_stats_without_calibration_cards_report_null_photcal_and_the_missing_reason() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("plain_disc.fits");
        write_fits_mono(path.to_str().unwrap(), &disc_frame(), None).unwrap();
        let key = path.to_str().unwrap().to_string();
        let out = region_stats_cmd(key.clone(), vec![req("r4", circle(4.0))], None, None, None, None, None).await.unwrap();
        assert!(out[RES_PHOTCAL].is_null());
        assert!(out[RES_PIXEL_AREA_ARCSEC2].is_null());
        let warnings = out[RES_CALIBRATION_WARNINGS].as_array().unwrap();
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].as_str().unwrap().contains("BUNIT"), "{warnings:?}");
        let stats = &out[RES_REGIONS][0][RES_STATS];
        assert!(stats.get(RES_CALIBRATED).is_some_and(Value::is_null), "{stats}");
        assert!(stats.get(RES_SKY).is_some_and(Value::is_null), "{stats}");
        assert_eq!(stats["count"], 49);

        let entry = load_cached_full(&key).unwrap();
        let cal = entry_calibration(&key, &entry);
        assert!(cal.photcal.is_none() && cal.wcs.is_none() && cal.pixel_area_arcsec2.is_none());
        let regions = vec![req("r4", circle(4.0)), req("r6", circle(6.0))];
        let with_none = stats_for_entry(&entry, &regions, None, None, SigmaClip::default(), &EntryCalibration::none());
        let with_entry = stats_for_entry(&entry, &regions, None, None, SigmaClip::default(), &cal);
        assert_eq!(with_none, with_entry);
        assert_eq!(with_none[0][RES_STATS]["sum"], DISC_VALUE as f64 * 49.0);
    }

    #[test]
    fn entry_calibration_warns_about_anisotropic_pixel_scales_and_takes_the_area_from_the_cd_determinant() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("anisotropic.fits");
        let s = 1.0 / 3600.0;
        let header = header_with_cd([[-s, 0.0], [0.0, 1.05 * s]]);
        write_fits_mono(path.to_str().unwrap(), &disc_frame(), Some(&header)).unwrap();
        let entry = load_cached_full(path.to_str().unwrap()).unwrap();
        let cal = entry_calibration(path.to_str().unwrap(), &entry);
        assert!(cal.photcal.is_none());
        assert!(cal.warnings.iter().any(|w| w.contains("pixel scales differ per axis")), "{:?}", cal.warnings);
        assert!((cal.pixel_area_arcsec2.unwrap() - 1.05).abs() < 1e-9, "{:?}", cal.pixel_area_arcsec2);

        let isotropic = header_with_cd(north_up_cd());
        let path = dir.path().join("isotropic.fits");
        write_fits_mono(path.to_str().unwrap(), &disc_frame(), Some(&isotropic)).unwrap();
        let entry = load_cached_full(path.to_str().unwrap()).unwrap();
        let cal = entry_calibration(path.to_str().unwrap(), &entry);
        assert!(!cal.warnings.iter().any(|w| w.contains("pixel scales differ")), "{:?}", cal.warnings);
        assert!((cal.pixel_area_arcsec2.unwrap() - 1.0).abs() < 1e-9);
    }

    const SPAXEL_SCALES_ARCSEC: (f64, f64) = (0.29, 0.68);
    const SPAXEL_AREA_ARCSEC2: f64 = 0.1972;
    const SPAXEL_ZERO_POINT: f64 = 25.0;
    const SHEAR_DEG: f64 = 5.7;

    fn write_zero_point_disc(dir: &std::path::Path, name: &str, cd: [[f64; 2]; 2]) -> String {
        let mut header = header_with_cd(cd);
        header.set("BUNIT", "ADU".into());
        header.set_f64("MAGZPT", SPAXEL_ZERO_POINT);
        let path = dir.join(name);
        write_fits_mono(path.to_str().unwrap(), &disc_frame(), Some(&header)).unwrap();
        path.to_str().unwrap().to_string()
    }

    #[tokio::test]
    async fn region_and_profile_pixel_area_is_the_cd_determinant_for_rectangular_and_sheared_pixels() {
        let dir = tempfile::tempdir().unwrap();
        let s = 1.0 / ARCSEC_PER_DEGREE;
        let spaxels = [[-SPAXEL_SCALES_ARCSEC.0 * s, 0.0], [0.0, SPAXEL_SCALES_ARCSEC.1 * s]];
        let key = write_zero_point_disc(dir.path(), "spaxels.fits", spaxels);
        let out = region_stats_cmd(key.clone(), vec![req("r4", circle(4.0))], None, None, None, None, None).await.unwrap();
        assert_eq!(out[RES_PHOTCAL]["convention"]["kind"], "generic_zero_point", "{out}");
        let pixel_area = out[RES_PIXEL_AREA_ARCSEC2].as_f64().unwrap();
        assert!((pixel_area - SPAXEL_AREA_ARCSEC2).abs() < 1e-9, "0.29 x 0.68 arcsec pixels cover 0.1972 arcsec2, got {pixel_area}");
        let stats = &out[RES_REGIONS][0][RES_STATS];
        assert_eq!(stats["count"], 49);
        let cal = &stats[RES_CALIBRATED];
        assert!((cal[RES_AREA_ARCSEC2].as_f64().unwrap() - 49.0 * SPAXEL_AREA_ARCSEC2).abs() < 1e-7, "{cal}");
        assert!((stats[RES_SKY][RES_AREA_ARCSEC2].as_f64().unwrap() - 49.0 * SPAXEL_AREA_ARCSEC2).abs() < 1e-7, "{stats}");
        let expected_sb = SPAXEL_ZERO_POINT - 2.5 * (DISC_VALUE as f64 / SPAXEL_AREA_ARCSEC2).log10();
        assert!((expected_sb - 21.732_12).abs() < 1e-4, "4 ADU per 0.1972 arcsec2 at zero point 25 is 21.732 mag/arcsec2, got {expected_sb}");
        let sb = cal[RES_SB_MAG_ARCSEC2].as_f64().unwrap();
        assert!((sb - expected_sb).abs() < 1e-6, "region surface brightness {sb}, expected {expected_sb}");
        let warnings: Vec<&str> = out[RES_CALIBRATION_WARNINGS].as_array().unwrap().iter().filter_map(|w| w.as_str()).collect();
        let anisotropy = "pixel scales differ per axis (0.29000 x 0.68000 arcsec); the pixel area is the CD determinant and lengths in arcsec use the mean scale";
        assert!(warnings.contains(&anisotropy), "{warnings:?}");

        let profile = sb_profile_cmd(key, circle(8.0), None, None, None, None).await.unwrap();
        assert!((profile[RES_PIXEL_AREA_ARCSEC2].as_f64().unwrap() - SPAXEL_AREA_ARCSEC2).abs() < 1e-9, "{profile}");
        let mean_scale = (SPAXEL_SCALES_ARCSEC.0 + SPAXEL_SCALES_ARCSEC.1) / 2.0;
        assert!((profile[RES_PIXEL_SCALE_ARCSEC].as_f64().unwrap() - mean_scale).abs() < 1e-9, "{profile}");
        let bin = &profile[RES_BINS][1];
        assert_eq!(bin["mean"], DISC_VALUE as f64, "{bin}");
        let mu = bin[RES_MU_AB].as_f64().unwrap();
        assert!((mu - expected_sb).abs() < 1e-6, "profile surface brightness {mu}, expected {expected_sb}");

        let (sin, cos) = SHEAR_DEG.to_radians().sin_cos();
        let sheared = write_zero_point_disc(dir.path(), "sheared.fits", [[-s, s * sin], [0.0, s * cos]]);
        let out = region_stats_cmd(sheared, vec![req("r4", circle(4.0))], None, None, None, None, None).await.unwrap();
        let pixel_area = out[RES_PIXEL_AREA_ARCSEC2].as_f64().unwrap();
        assert!((pixel_area - cos).abs() < 1e-9, "a 1 arcsec pixel sheared by 5.7 deg covers cos(5.7 deg) = 0.99506 arcsec2, got {pixel_area}");
        let warnings = out[RES_CALIBRATION_WARNINGS].as_array().unwrap();
        assert!(!warnings.iter().any(|w| w.as_str().unwrap().contains("pixel scales differ")), "equal axis scales: {warnings:?}");
    }

    #[tokio::test]
    async fn export_cmd_rejects_unsupported_system() {
        let err = regions_export_cmd("nowhere.fits".into(), vec![], "galactic".into(), None)
            .await
            .unwrap_err();
        assert!(err.contains("unsupported coordinate system 'galactic'"), "{err}");
    }

    const SB_DISC_VALUE: f32 = 3.0;
    const SB_DISC_RADIUS: f64 = 10.0;
    const SB_DISC_FLOOR: f32 = -0.01;
    const SB_PIXEL_SCALE_ARCSEC: f64 = 0.03;

    fn square_arcsec_sr() -> f64 {
        (1.0f64 / ARCSEC_PER_DEGREE).to_radians().powi(2)
    }

    fn sb_north_up_cd() -> [[f64; 2]; 2] {
        let s = SB_PIXEL_SCALE_ARCSEC / ARCSEC_PER_DEGREE;
        [[-s, 0.0], [0.0, s]]
    }

    fn write_flat_sb_disc(dir: &std::path::Path) -> String {
        let arr = Array2::from_shape_fn((100, 100), |(y, x)| {
            let dx = x as f64 - DISC_CENTRE;
            let dy = y as f64 - DISC_CENTRE;
            if dx * dx + dy * dy <= SB_DISC_RADIUS * SB_DISC_RADIUS { SB_DISC_VALUE } else { SB_DISC_FLOOR }
        });
        let mut header = header_with_cd(sb_north_up_cd());
        header.set("BUNIT", "MJy/sr".into());
        header.set_f64("PIXAR_SR", square_arcsec_sr() * SB_PIXEL_SCALE_ARCSEC.powi(2));
        header.set_f64("PIXAR_A2", SB_PIXEL_SCALE_ARCSEC.powi(2));
        let path = dir.join("sb_disc.fits");
        write_fits_mono(path.to_str().unwrap(), &arr, Some(&header)).unwrap();
        path.to_str().unwrap().to_string()
    }

    fn axis_angle_gap_deg(a: f64, b: f64) -> f64 {
        let d = (a - b).rem_euclid(POSITION_ANGLE_PERIOD_DEG);
        d.min(POSITION_ANGLE_PERIOD_DEG - d)
    }

    #[tokio::test]
    async fn sb_profile_cmd_calibrates_a_flat_jwst_disc_to_a_constant_surface_brightness() {
        let dir = tempfile::tempdir().unwrap();
        let key = write_flat_sb_disc(dir.path());
        let shape = RegionShape::Ellipse { x: DISC_CENTRE, y: DISC_CENTRE, rx: 24.0, ry: 12.0, angle: 30.0 };
        let out = sb_profile_cmd(key.clone(), shape, None, None, None, None).await.unwrap();
        assert!(out[RES_PHOTCAL][RES_LABEL].as_str().unwrap().contains("JWST MJy/sr"), "{out}");
        assert!(out[RES_CALIBRATION_WARNINGS].as_array().unwrap().is_empty(), "{out}");
        assert!((out[RES_PIXEL_AREA_ARCSEC2].as_f64().unwrap() - SB_PIXEL_SCALE_ARCSEC.powi(2)).abs() < 1e-15);
        assert!((out[RES_PIXEL_SCALE_ARCSEC].as_f64().unwrap() - SB_PIXEL_SCALE_ARCSEC).abs() < 1e-9);
        assert_eq!(out["bin_width"], 1.0);
        assert_eq!(out["ellipticity"], 0.5);
        assert_eq!(out["angle_deg"], 30.0);
        assert_eq!(out[RES_MASKED], false);
        assert!(out["background"].is_null());

        let expected_mu = -2.5 * (SB_DISC_VALUE as f64 * 1e6 * square_arcsec_sr()).log10() + 8.90;
        assert!((expected_mu - 19.279_32).abs() < 1e-4, "3 MJy/sr is 19.279 mag/arcsec^2, got {expected_mu}");
        let bins = out[RES_BINS].as_array().unwrap();
        assert_eq!(bins.len(), 24);
        let mut inside = 0;
        for bin in bins {
            let sma = bin["sma"].as_f64().unwrap();
            assert!((bin[RES_SMA_ARCSEC].as_f64().unwrap() - sma * SB_PIXEL_SCALE_ARCSEC).abs() < 1e-9, "{bin}");
            if bin["sma_outer"].as_f64().unwrap() <= SB_DISC_RADIUS {
                inside += 1;
                let mu = bin[RES_MU_AB].as_f64().unwrap();
                assert!((mu - expected_mu).abs() < 1e-6, "sma {sma}: mu {mu} expected {expected_mu}");
                if bin["count"] == 1 {
                    assert!(bin[RES_MU_ERR].is_null(), "{bin}");
                } else {
                    assert_eq!(bin[RES_MU_ERR], 0.0, "{bin}");
                }
                assert!(bin[RES_MAG_AB_CUMULATIVE].as_f64().unwrap().is_finite());
            }
        }
        assert_eq!(inside, 10);
        assert!(bins.last().unwrap()[RES_MU_AB].is_null(), "a negative outer bin has no surface brightness");
        assert!(bins.last().unwrap()[RES_MU_ERR].is_null());
        assert!((bins.last().unwrap()["mean"].as_f64().unwrap() - SB_DISC_FLOOR as f64).abs() < 1e-9);
        assert!(out[RES_TOTAL_MAG_AB].as_f64().unwrap().is_finite());
        assert!(out[RES_R50_PX].as_f64().unwrap() > 0.0);
        assert!(out[RES_R80_PX].as_f64().unwrap() > out[RES_R50_PX].as_f64().unwrap());
        assert!(out[RES_R90_PX].as_f64().unwrap() > out[RES_R80_PX].as_f64().unwrap());
        assert!(out[RES_PETROSIAN_RADIUS_PX].as_f64().unwrap() > 0.0);
        let notes: Vec<&str> = out[RES_NOTES].as_array().unwrap().iter().map(|n| n.as_str().unwrap()).collect();
        assert_eq!(notes, vec![SB_COARSE_BIN_NOTE, SB_NO_BACKGROUND_NOTE]);
    }

    #[tokio::test]
    async fn sb_profile_sky_position_angle_matches_the_calibrated_region_block_on_a_north_up_frame() {
        let dir = tempfile::tempdir().unwrap();
        let key = write_flat_sb_disc(dir.path());
        let wide = RegionShape::Ellipse { x: DISC_CENTRE, y: DISC_CENTRE, rx: 16.0, ry: 8.0, angle: 30.0 };
        let out = sb_profile_cmd(key.clone(), wide.clone(), Some(2.0), None, None, None).await.unwrap();
        let pa = out[RES_SKY_PA_DEG].as_f64().unwrap();
        assert!((pa - 120.0).abs() < 1e-6, "major axis 30 deg from the x axis on a north-up frame has PA 120, got {pa}");

        let entry = load_cached_full(&key).unwrap();
        let cal = entry_calibration(&key, &entry);
        let stats = region_data_stats(entry.arr(), &wide, None, None, None, SigmaClip::default()).unwrap();
        let region_pa = calibrated_flux_json(&stats, &wide, &cal)["pa_sky_deg"].as_f64().unwrap();
        assert!((pa - region_pa).abs() < 1e-9, "profile {pa} vs region block {region_pa}");

        let tall = RegionShape::Ellipse { x: DISC_CENTRE, y: DISC_CENTRE, rx: 8.0, ry: 16.0, angle: -60.0 };
        let swapped = sb_profile_cmd(key.clone(), tall, Some(2.0), None, None, None).await.unwrap();
        assert!((swapped[RES_SKY_PA_DEG].as_f64().unwrap() - 120.0).abs() < 1e-6, "{swapped}");
        assert_eq!(swapped["angle_deg"], 30.0);
        assert_eq!(swapped[RES_BINS], out[RES_BINS]);
        let notes = swapped[RES_NOTES].as_array().unwrap();
        assert_eq!(notes.last().unwrap(), SB_AXES_SWAPPED_NOTE);

        let annulus = RegionShape::Annulus { x: DISC_CENTRE, y: DISC_CENTRE, r_inner: 20.0, r_outer: 30.0 };
        let with_bg = sb_profile_cmd(key, circle(12.0), Some(1.0), Some(annulus), None, None).await.unwrap();
        assert!((with_bg["background"]["median"].as_f64().unwrap() - SB_DISC_FLOOR as f64).abs() < 1e-9, "{with_bg}");
        assert!(with_bg[RES_SKY_PA_DEG].is_null(), "a circle has no major axis: {with_bg}");
        assert_eq!(with_bg[RES_NOTES][1], "background from annulus region");
    }

    #[tokio::test]
    async fn region_stats_report_sky_centre_pa_and_area_on_a_wcs_only_frame_without_flux_calibration() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wcs_only.fits");
        write_fits_mono(path.to_str().unwrap(), &disc_frame(), Some(&header_with_cd(jwst_north_up_cd()))).unwrap();
        let key = path.to_str().unwrap().to_string();
        let ellipse = RegionShape::Ellipse { x: DISC_CENTRE, y: DISC_CENTRE, rx: 6.0, ry: 3.0, angle: 0.0 };
        let out = region_stats_cmd(key.clone(), vec![req("r4", circle(4.0)), req("e", ellipse)], None, None, None, None, None)
            .await
            .unwrap();
        assert!(out[RES_PHOTCAL].is_null(), "{out}");
        let pixel_area = out[RES_PIXEL_AREA_ARCSEC2].as_f64().unwrap();
        let expected_area = JWST_PIXAR_SR * crate::core::metadata::photcal::ARCSEC_PER_RADIAN.powi(2);
        assert!((pixel_area - expected_area).abs() / expected_area < 1e-9, "{pixel_area} vs {expected_area}");

        let centre = entry_wcs(&key, &load_cached_full(&key).unwrap()).unwrap().pixel_to_world(DISC_CENTRE, DISC_CENTRE);
        let r4 = &out[RES_REGIONS][0][RES_STATS];
        assert!(r4[RES_CALIBRATED].is_null(), "{r4}");
        let sky = &r4[RES_SKY];
        assert!((sky[RES_RA].as_f64().unwrap() - centre.ra).abs() < 1e-9, "{sky}");
        assert!((sky[RES_DEC].as_f64().unwrap() - centre.dec).abs() < 1e-9, "{sky}");
        assert!(sky[RES_PA_SKY_DEG].is_null(), "{sky}");
        assert!((sky[RES_AREA_ARCSEC2].as_f64().unwrap() - 49.0 * pixel_area).abs() < 1e-12, "{sky}");
        let geometric = std::f64::consts::PI * 16.0 * pixel_area;
        assert!((sky[RES_GEOMETRIC_AREA_ARCSEC2].as_f64().unwrap() - geometric).abs() < 1e-12, "{sky}");

        let pa = out[RES_REGIONS][1][RES_STATS][RES_SKY][RES_PA_SKY_DEG].as_f64().unwrap();
        assert!((pa - 90.0).abs() < 1e-6, "an east-west ellipse on a north-up frame has PA 90, got {pa}");
    }

    #[tokio::test]
    async fn region_position_angle_follows_the_major_axis_of_tall_ellipses_and_boxes_like_the_sb_profile() {
        let dir = tempfile::tempdir().unwrap();
        let key = write_flat_sb_disc(dir.path());
        let entry = load_cached_full(&key).unwrap();
        let cal = entry_calibration(&key, &entry);
        let region_pa = |shape: &RegionShape| {
            let stats = region_data_stats(entry.arr(), shape, None, None, None, SigmaClip::default()).unwrap();
            calibrated_flux_json(&stats, shape, &cal)[RES_PA_SKY_DEG].as_f64().unwrap()
        };
        let ellipse = |rx: f64, ry: f64, angle: f64| RegionShape::Ellipse { x: DISC_CENTRE, y: DISC_CENTRE, rx, ry, angle };
        let tall_ellipses = [
            (ellipse(8.0, 16.0, -60.0), 120.0),
            (ellipse(8.0, 16.0, 300.0), 120.0),
            (ellipse(3.0, 8.0, 0.0), 0.0),
        ];
        for (tall, expected) in tall_ellipses {
            let pa = region_pa(&tall);
            assert!(axis_angle_gap_deg(pa, expected) < 1e-6, "{tall:?}: major-axis PA {expected}, got {pa}");
            let profile = sb_profile_cmd(key.clone(), tall.clone(), Some(2.0), None, None, None).await.unwrap();
            assert_eq!(profile[RES_SKY_PA_DEG].as_f64().unwrap(), pa, "{tall:?}");
        }
        let boxed = |width: f64, height: f64, angle: f64| RegionShape::Box { x: DISC_CENTRE, y: DISC_CENTRE, width, height, angle };
        let boxes = [(boxed(4.0, 8.0, 0.0), 0.0), (boxed(8.0, 4.0, 30.0), 120.0), (boxed(4.0, 8.0, -60.0), 120.0)];
        for (shape, expected) in boxes {
            let pa = region_pa(&shape);
            assert!(axis_angle_gap_deg(pa, expected) < 1e-6, "{shape:?}: major-axis PA {expected}, got {pa}");
        }
    }

    #[tokio::test]
    async fn position_angles_on_galactic_and_ecliptic_images_are_measured_from_equatorial_north() {
        use crate::core::astrometry::frames::{ecliptic_j2000_to_icrs, galactic_to_icrs};
        let dir = tempfile::tempdir().unwrap();
        let reference_pixel = 49.5;
        let along_x = RegionShape::Ellipse { x: reference_pixel, y: reference_pixel, rx: 10.0, ry: 3.0, angle: 0.0 };
        let cases = [
            ("GLON-TAN", "GLAT-TAN", galactic_to_icrs(0.0, 90.0), 31.40),
            ("ELON-TAN", "ELAT-TAN", ecliptic_j2000_to_icrs(0.0, 90.0), 90.0 - 23.4393),
        ];
        for (ctype1, ctype2, pole, approximate) in cases {
            let mut header = header_with_cd(north_up_cd());
            header.set("CTYPE1", ctype1.into());
            header.set("CTYPE2", ctype2.into());
            header.set_f64("CRVAL1", 0.0);
            header.set_f64("CRVAL2", 0.0);
            header.set("BUNIT", "MJy/sr".into());
            let path = dir.path().join(format!("{ctype1}.fits"));
            write_fits_mono(path.to_str().unwrap(), &disc_frame(), Some(&header)).unwrap();
            let key = path.to_str().unwrap().to_string();
            let wcs = entry_wcs(&key, &load_cached_full(&key).unwrap()).expect("wcs");
            let centre = wcs.pixel_to_world(reference_pixel, reference_pixel);
            let native_north = position_angle_deg(centre.ra, centre.dec, pole.0, pole.1);
            let expected = (native_north + 90.0).rem_euclid(POSITION_ANGLE_PERIOD_DEG);
            assert!((expected - approximate).abs() < 0.01, "{ctype1}: native equator at the reference point has PA {expected}");

            let out = region_stats_cmd(key.clone(), vec![req("e", along_x.clone())], None, None, None, None, None).await.unwrap();
            let stats = &out[RES_REGIONS][0][RES_STATS];
            let pa = stats[RES_CALIBRATED][RES_PA_SKY_DEG].as_f64().unwrap();
            assert!(axis_angle_gap_deg(pa, expected) < 1e-6, "{ctype1}: the pixel x axis has equatorial PA {expected}, got {pa}");
            assert_eq!(stats[RES_SKY][RES_PA_SKY_DEG], stats[RES_CALIBRATED][RES_PA_SKY_DEG]);

            let far = wcs.pixel_to_world(reference_pixel + 20.0, reference_pixel);
            let line_pa = position_angle_deg(centre.ra, centre.dec, far.ra, far.dec);
            assert!(axis_angle_gap_deg(pa, line_pa) < 1e-6, "{ctype1}: region {pa} vs a line along the same axis {line_pa}");

            let sb = sb_profile_cmd(key, along_x.clone(), None, None, None, None).await.unwrap();
            assert_eq!(sb[RES_SKY_PA_DEG].as_f64().unwrap(), pa, "{ctype1}");
        }
    }

    #[tokio::test]
    async fn a_circle_a_round_ellipse_or_a_square_box_has_no_sky_position_angle_in_either_panel() {
        let dir = tempfile::tempdir().unwrap();
        let key = write_flat_sb_disc(dir.path());
        let round = RegionShape::Ellipse { x: DISC_CENTRE, y: DISC_CENTRE, rx: 10.0, ry: 10.0, angle: 37.0 };
        let square = RegionShape::Box { x: DISC_CENTRE, y: DISC_CENTRE, width: 8.0, height: 8.0, angle: 20.0 };
        for shape in [circle(10.0), round.clone()] {
            let out = sb_profile_cmd(key.clone(), shape.clone(), Some(2.0), None, None, None).await.unwrap();
            assert!(out[RES_SKY_PA_DEG].is_null(), "{shape:?}: {}", out[RES_SKY_PA_DEG]);
        }
        let regions = vec![req("circle", circle(10.0)), req("round", round), req("square", square)];
        let out = region_stats_cmd(key, regions, None, None, None, None, None).await.unwrap();
        for entry in out[RES_REGIONS].as_array().unwrap() {
            assert!(entry[RES_STATS][RES_CALIBRATED].is_object(), "{entry}");
            assert!(entry[RES_STATS][RES_CALIBRATED][RES_PA_SKY_DEG].is_null(), "{entry}");
            assert!(entry[RES_STATS][RES_SKY][RES_PA_SKY_DEG].is_null(), "{entry}");
            assert!(entry[RES_STATS][RES_SKY][RES_RA].is_f64(), "{entry}");
        }
    }

    #[tokio::test]
    async fn region_stats_and_sb_profile_treat_hst_counts_without_exptime_as_uncalibrated() {
        let dir = tempfile::tempdir().unwrap();
        let mut header = header_with_cd(north_up_cd());
        header.set("BUNIT", "COUNTS".into());
        header.set_f64("PHOTFLAM", 1.5e-19);
        header.set_f64("PHOTPLAM", 5921.0);
        let path = dir.path().join("hst_counts_no_exptime.fits");
        write_fits_mono(path.to_str().unwrap(), &disc_frame(), Some(&header)).unwrap();
        let key = path.to_str().unwrap().to_string();
        let out = region_stats_cmd(key.clone(), vec![req("r4", circle(4.0))], None, None, None, None, None).await.unwrap();
        assert!(out[RES_PHOTCAL].is_null(), "a PhotCal that cannot reach Jy must not be reported as calibration: {out}");
        assert!(out[RES_REGIONS][0][RES_STATS][RES_CALIBRATED].is_null(), "{out}");
        let first = out[RES_CALIBRATION_WARNINGS][0].as_str().unwrap();
        assert!(first.starts_with("EXPTIME missing"), "{first}");
        assert!((out[RES_PIXEL_AREA_ARCSEC2].as_f64().unwrap() - 1.0).abs() < 1e-9, "{out}");
        let sb = sb_profile_cmd(key, circle(8.0), None, None, None, None).await.unwrap();
        assert!(sb[RES_PHOTCAL].is_null(), "{sb}");
        assert!(sb[RES_CALIBRATION_WARNINGS][0].as_str().unwrap().starts_with("EXPTIME missing"), "{sb}");

        header.set_f64("EXPTIME", 500.0);
        let path = dir.path().join("hst_counts_with_exptime.fits");
        write_fits_mono(path.to_str().unwrap(), &disc_frame(), Some(&header)).unwrap();
        let out = region_stats_cmd(path.to_str().unwrap().into(), vec![req("r4", circle(4.0))], None, None, None, None, None).await.unwrap();
        assert!(out[RES_PHOTCAL].is_object(), "{out}");
        assert!(out[RES_REGIONS][0][RES_STATS][RES_CALIBRATED]["flux_jy"].as_f64().is_some(), "{out}");
    }

    #[tokio::test]
    async fn a_refused_calibration_names_its_missing_jansky_factor_before_the_derived_pixel_area_warning() {
        let dir = tempfile::tempdir().unwrap();
        for (name, photmjsr) in [("photmjsr_zero", 0.0), ("photmjsr_negative", -1.2)] {
            let mut header = header_with_cd(north_up_cd());
            header.set("BUNIT", "DN/s".into());
            header.set_f64("PHOTMJSR", photmjsr);
            let path = dir.path().join(format!("{name}.fits"));
            write_fits_mono(path.to_str().unwrap(), &disc_frame(), Some(&header)).unwrap();
            let key = path.to_str().unwrap().to_string();
            let out = region_stats_cmd(key.clone(), vec![req("r4", circle(4.0))], None, None, None, None, None).await.unwrap();
            assert!(out[RES_PHOTCAL].is_null(), "{name}: {out}");
            let warnings: Vec<&str> =
                out[RES_CALIBRATION_WARNINGS].as_array().unwrap().iter().filter_map(|w| w.as_str()).collect();
            assert!(warnings[0].contains("no finite positive conversion to Jy"), "{name}: {warnings:?}");
            assert!(warnings.iter().any(|w| w.contains("pixel area derived from the WCS")), "{name}: {warnings:?}");
            let sb = sb_profile_cmd(key, circle(8.0), None, None, None, None).await.unwrap();
            assert!(sb[RES_PHOTCAL].is_null(), "{name}: {sb}");
            let first = sb[RES_CALIBRATION_WARNINGS][0].as_str().unwrap();
            assert!(first.contains("no finite positive conversion to Jy"), "{name}: {first}");
        }
    }

    #[tokio::test]
    async fn sb_profile_single_pixel_bin_keeps_its_surface_brightness_but_has_no_error() {
        let dir = tempfile::tempdir().unwrap();
        let key = write_flat_sb_disc(dir.path());
        let out = sb_profile_cmd(key, circle(8.0), Some(1.0), None, None, None).await.unwrap();
        let first = &out[RES_BINS][0];
        assert_eq!(first["count"], 1, "{first}");
        assert!(first["std"].is_null(), "{first}");
        assert!(first[RES_MU_ERR].is_null(), "{first}");
        assert!(first[RES_MU_AB].as_f64().unwrap().is_finite(), "{first}");
        let second = &out[RES_BINS][1];
        assert!(second["count"].as_u64().unwrap() > 1, "{second}");
        assert_eq!(second["std"], 0.0, "{second}");
        assert_eq!(second[RES_MU_ERR], 0.0, "{second}");
    }

    #[tokio::test]
    async fn sb_profile_cmd_rejects_too_elongated_or_too_large_regions_before_loading() {
        let thin = RegionShape::Ellipse { x: 5.0, y: 5.0, rx: 100.0, ry: 4.0, angle: 0.0 };
        let err = sb_profile_cmd("nowhere.fits".into(), thin, None, None, None, None).await.unwrap_err();
        assert!(err.contains("rx = 100, ry = 4") && err.contains("too elongated"), "{err}");
        let tall = RegionShape::Ellipse { x: 5.0, y: 5.0, rx: 4.0, ry: 100.0, angle: 0.0 };
        let err = sb_profile_cmd("nowhere.fits".into(), tall, None, None, None, None).await.unwrap_err();
        assert!(err.contains("rx = 4, ry = 100") && err.contains("too elongated"), "{err}");
        let huge = RegionShape::Circle { x: 5.0, y: 5.0, r: 5000.0 };
        let err = sb_profile_cmd("nowhere.fits".into(), huge, None, None, None, None).await.unwrap_err();
        assert!(err.contains("circle radius r must be at most 4096 px") && err.contains("got 5000 px"), "{err}");
        let wide = RegionShape::Ellipse { x: 5.0, y: 5.0, rx: 3000.0, ry: 5000.0, angle: 0.0 };
        let err = sb_profile_cmd("nowhere.fits".into(), wide, None, None, None, None).await.unwrap_err();
        assert!(err.contains("semi-major axis") && err.contains("got 5000 px"), "{err}");
        let at_limit = RegionShape::Ellipse { x: 5.0, y: 5.0, rx: 100.0, ry: 5.0, angle: 0.0 };
        assert_eq!(ellipse_geometry(&at_limit).unwrap().3, 0.95);
    }

    #[tokio::test]
    async fn sb_profile_cmd_rejects_bad_bin_widths_and_non_elliptical_shapes_before_loading() {
        let boxed = RegionShape::Box { x: 5.0, y: 5.0, width: 4.0, height: 2.0, angle: 0.0 };
        let err = sb_profile_cmd("nowhere.fits".into(), boxed, None, None, None, None).await.unwrap_err();
        assert!(err.contains("needs a circle or ellipse region, got box"), "{err}");
        for bin_width in [0.25, 100.0, f64::NAN] {
            let err = sb_profile_cmd("nowhere.fits".into(), circle(4.0), Some(bin_width), None, None, None).await.unwrap_err();
            assert!(err.contains("bin_width must be between 0.5 and 64 px"), "{err}");
        }
        let bad_bg = RegionShape::Circle { x: 1.0, y: 1.0, r: -2.0 };
        let err = sb_profile_cmd("nowhere.fits".into(), circle(4.0), None, Some(bad_bg), None, None).await.unwrap_err();
        assert!(err.contains("invalid region"), "{err}");
    }

    #[tokio::test]
    async fn region_statistics_name_the_pixel_unit_and_the_unit_of_a_sum() {
        let dir = tempfile::tempdir().unwrap();
        let key = write_jwst_disc(dir.path(), "unit_disc.fits", &[]);
        let out = region_stats_cmd(key, vec![req("c", circle(4.0))], None, None, None, None, None).await.unwrap();
        assert_eq!(out["bunit"], "MJy/sr");
        assert_eq!(out["summed_unit"], "MJy/sr x pix");
    }

    #[tokio::test]
    async fn region_statistics_of_an_uncalibrated_image_still_name_its_unit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("adu_ones.fits");
        let mut header = HduHeader::empty();
        header.set("BUNIT", "adu".into());
        write_fits_mono(path.to_str().unwrap(), &Array2::<f32>::from_elem((64, 64), 1.0), Some(&header)).unwrap();
        let key = path.to_str().unwrap().to_string();
        let out = region_stats_cmd(key, vec![req("c", circle(4.0))], None, None, None, None, None).await.unwrap();
        assert!(out[RES_PHOTCAL].is_null());
        assert_eq!(out["bunit"], "adu");
        assert_eq!(out["summed_unit"], "adu");

        let star = write_star_field(dir.path());
        let shape = RegionShape::Circle { x: STAR_X as f64, y: STAR_Y as f64, r: 4.0 };
        let out = region_stats_cmd(star, vec![req("c", shape)], None, None, None, None, None).await.unwrap();
        let obj = out.as_object().unwrap();
        assert!(obj.contains_key("bunit") && obj.contains_key("summed_unit"));
        assert!(out["bunit"].is_null());
        assert!(out["summed_unit"].is_null());
    }

    #[tokio::test]
    async fn profiles_and_the_line_cut_name_the_pixel_unit() {
        let dir = tempfile::tempdir().unwrap();
        let ellipse = RegionShape::Ellipse { x: DISC_CENTRE, y: DISC_CENTRE, rx: 12.0, ry: 8.0, angle: 0.0 };
        let key = write_jwst_disc(dir.path(), "unit_disc.fits", &[]);
        let results = [
            radial_profile_cmd(key.clone(), DISC_CENTRE, DISC_CENTRE, 12.0, None, None, None).await.unwrap(),
            line_cut_cmd(key.clone(), 40.0, 50.0, 60.0, 50.0, None, None).await.unwrap(),
            sb_profile_cmd(key.clone(), ellipse.clone(), None, None, None, None).await.unwrap(),
        ];
        for out in &results {
            assert_eq!(out["bunit"], "MJy/sr");
            assert_eq!(out["summed_unit"], "MJy/sr x pix");
        }

        let star = write_star_field(dir.path());
        let star_ellipse = RegionShape::Ellipse { x: STAR_X as f64, y: STAR_Y as f64, rx: 12.0, ry: 8.0, angle: 0.0 };
        let results = [
            radial_profile_cmd(star.clone(), STAR_X as f64, STAR_Y as f64, 12.0, None, None, None).await.unwrap(),
            line_cut_cmd(star.clone(), 20.0, 30.0, 40.0, 30.0, None, None).await.unwrap(),
            sb_profile_cmd(star.clone(), star_ellipse, None, None, None, None).await.unwrap(),
        ];
        for out in &results {
            let obj = out.as_object().unwrap();
            assert!(obj.contains_key("bunit") && obj.contains_key("summed_unit"));
            assert!(out["bunit"].is_null());
            assert!(out["summed_unit"].is_null());
        }
    }

    #[tokio::test]
    async fn the_unit_keys_change_no_other_key_of_the_region_results() {
        let dir = tempfile::tempdir().unwrap();
        let key = write_jwst_disc(dir.path(), "unit_disc.fits", &[]);
        let out = region_stats_cmd(key, vec![req("c", circle(4.0))], None, None, None, None, None).await.unwrap();
        let mut keys: Vec<&str> = out.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort_unstable();
        let mut expected = vec![
            RES_REGIONS,
            RES_MASKED,
            RES_DQ_EXCLUDED,
            RES_REGION_EXCLUDED,
            RES_NOTES,
            RES_ELAPSED_MS,
            RES_PHOTCAL,
            RES_CALIBRATION_WARNINGS,
            RES_PIXEL_AREA_ARCSEC2,
            "bunit",
            "summed_unit",
        ];
        expected.sort_unstable();
        assert_eq!(keys, expected);
    }
}
