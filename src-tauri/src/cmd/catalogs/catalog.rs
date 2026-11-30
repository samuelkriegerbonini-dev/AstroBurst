use std::time::Instant;

use ndarray::Array2;
use serde::Serialize;
use serde_json::{json, Value};

use crate::cmd::analysis::area::AreaWeights;
use crate::cmd::analysis::{photometry_planes, processed_data_note, HEADER_PROCESSING_PROVENANCE};
use crate::cmd::common::{blocking_cmd, load_cached_full, HEADER_DISPLAY_REFERRED};
use crate::cmd::pixelmath::DEFAULT_PIXELMATH_SUFFIX;
use crate::cmd::processing::{ABPROC_HDRMT, ABPROC_LHE};
use crate::core::analysis::photometry::{
    measure_star_prepared, saturation_level, MaskedImage, PhotometryConfig, AUTO_APERTURE_FWHM_FACTOR, DQ_SATURATION_SOURCE,
    MAX_APERTURE_RADIUS, MIN_APERTURE_RADIUS,
};
use crate::core::analysis::star_detection::{detect_stars, DetectedStar};
use crate::core::astrometry::catalog::{
    cross_match, fit_zero_point, observation_epoch_year, propagate_epoch, query_gaia_cached, CatalogRow,
    ConeQuery, CrossMatch, ZeroPointFit, ZeroPointStatus, DEFAULT_MAX_ROWS, GAIA_VIZIER_TABLE, MAX_CONE_RADIUS_DEG,
    MIN_CONE_RADIUS_DEG,
};
use crate::core::astrometry::wcs::{pixel_center, WcsTransform};
use crate::infra::wcs_source::load_wcs;
use crate::core::metadata::photcal::PhotCal;
use crate::infra::cache::ImageEntry;
use crate::math::exact_median_f64;
use crate::types::constants::{RES_ELAPSED_MS, RES_OUTPUT_PATH, RES_WARNINGS};
use crate::types::header::HduHeader;

pub const DEFAULT_MATCH_RADIUS_ARCSEC: f64 = 2.0;
pub const DEFAULT_DETECTION_SIGMA: f64 = 5.0;
pub const DEFAULT_MAX_STARS: usize = 500;
pub const DEFAULT_BAND: &str = "G";
pub const CSV_KIND_CATALOG: &str = "catalog";
pub const CSV_KIND_SOURCES: &str = "sources";
pub const CSV_KIND_MATCHES: &str = "matches";
pub const RES_N: &str = "n";
const ARCMIN_PER_DEGREE: f64 = 60.0;
const CSV_LINE_END: &str = "\r\n";
const GAIA_MAG_SYSTEM: &str = "vega";
const UNCALIBRATED_PROVENANCE: [&str; 3] = [ABPROC_LHE, ABPROC_HDRMT, DEFAULT_PIXELMATH_SUFFIX];

pub const CATALOG_CSV_COLUMNS: &[(&str, &str)] = &[
    ("id", "id"),
    ("ra", "ra"),
    ("dec", "dec"),
    ("ra_epoch", "ra_epoch"),
    ("dec_epoch", "dec_epoch"),
    ("pm_ra_masyr", "pm_ra_masyr"),
    ("pm_dec_masyr", "pm_dec_masyr"),
    ("parallax_mas", "parallax_mas"),
    ("g", "g"),
    ("bp", "bp"),
    ("rp", "rp"),
    ("bp_rp", "bp_rp"),
    ("x", "x"),
    ("y", "y"),
    ("on_image", "on_image"),
];

pub const SOURCES_CSV_COLUMNS: &[(&str, &str)] = &[
    ("x", "x"),
    ("y", "y"),
    ("ra", "ra"),
    ("dec", "dec"),
    ("flux", "flux"),
    ("mag_inst", "mag_inst"),
    ("mag_ab", "mag_ab"),
    ("fwhm", "fwhm"),
    ("snr", "snr"),
    ("saturated", "saturated"),
    ("aperture_radius", "aperture_radius"),
];

pub const MATCHES_CSV_COLUMNS: &[(&str, &str)] = &[
    ("id", "row.id"),
    ("x", "star.x"),
    ("y", "star.y"),
    ("ra", "star.ra"),
    ("dec", "star.dec"),
    ("flux", "star.flux"),
    ("mag_inst", "star.mag_inst"),
    ("mag_ab", "star.mag_ab"),
    ("fwhm", "star.fwhm"),
    ("snr", "star.snr"),
    ("cat_ra", "row.ra"),
    ("cat_dec", "row.dec"),
    ("g", "row.g"),
    ("bp", "row.bp"),
    ("rp", "row.rp"),
    ("bp_rp", "row.bp_rp"),
    ("sep_arcsec", "sep_arcsec"),
    ("d_ra_arcsec", "d_ra_arcsec"),
    ("d_dec_arcsec", "d_dec_arcsec"),
    ("saturated", "star.saturated"),
    ("aperture_radius", "star.aperture_radius"),
    ("zp_status", "zp_status"),
];

#[derive(Debug, Clone, Serialize)]
pub struct PlacedRow {
    #[serde(flatten)]
    pub row: CatalogRow,
    pub x: Option<f64>,
    pub y: Option<f64>,
    pub on_image: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ConeSearchResult {
    pub rows: Vec<PlacedRow>,
    pub epoch_year: Option<f64>,
    pub n_total: usize,
    pub n_on_image: usize,
    pub radius_arcmin: f64,
    pub center_ra: f64,
    pub center_dec: f64,
    pub catalog_source: &'static str,
    pub mag_limit: Option<f64>,
    pub max_rows: usize,
    pub catalog_table: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct MeasuredSource {
    pub x: f64,
    pub y: f64,
    pub ra: f64,
    pub dec: f64,
    pub flux: f64,
    pub fwhm: Option<f64>,
    pub snr: f64,
    pub mag_inst: f64,
    pub mag_ab: Option<f64>,
    pub saturated: bool,
    pub aperture_radius: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct MatchedRow {
    pub id: String,
    pub ra: f64,
    pub dec: f64,
    pub g: Option<f64>,
    pub bp: Option<f64>,
    pub rp: Option<f64>,
    pub bp_rp: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MatchEntry {
    pub star: MeasuredSource,
    pub row: MatchedRow,
    pub sep_arcsec: f64,
    pub d_ra_arcsec: f64,
    pub d_dec_arcsec: f64,
    pub zp_status: Option<ZeroPointStatus>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AstrometrySummary {
    pub median_d_ra_arcsec: f64,
    pub median_d_dec_arcsec: f64,
    pub rms_arcsec: f64,
    pub n: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ZeroPointAperture {
    Fixed {
        radius_px: f64,
    },
    Auto {
        fwhm_factor: f64,
        median_radius_px: Option<f64>,
        min_radius_px: Option<f64>,
        max_radius_px: Option<f64>,
    },
}

#[derive(Debug, Clone, Serialize)]
pub struct CrossMatchResult {
    pub matches: Vec<MatchEntry>,
    pub sources: Vec<MeasuredSource>,
    pub astrometry: Option<AstrometrySummary>,
    pub zero_point: Option<ZeroPointFit>,
    pub photcal_present: bool,
    pub epoch_year: Option<f64>,
    pub n_detected: usize,
    pub n_catalog: usize,
    pub band: String,
    pub match_radius_arcsec: f64,
    pub catalog_source: &'static str,
    pub aperture: ZeroPointAperture,
    pub catalog_query: CatalogQueryInfo,
    pub catalog_table: &'static str,
    pub mag_system: &'static str,
    pub detection_sigma: f64,
    pub max_stars: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct CatalogQueryInfo {
    pub radius_arcmin: f64,
    pub field_radius_arcmin: f64,
    pub mag_limit: Option<f64>,
    pub max_rows: usize,
    pub row_cap_reached: bool,
    pub cone_smaller_than_field: bool,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct CrossMatchArgs {
    pub sigma: Option<f64>,
    pub max_stars: Option<usize>,
    pub radius_arcsec: Option<f64>,
    pub band: Option<String>,
    pub colour_term: Option<bool>,
    pub aperture_radius: Option<f64>,
    pub cone_radius_arcmin: Option<f64>,
    pub mag_limit: Option<f64>,
    pub max_rows: Option<usize>,
}

pub(crate) struct FieldGeometry {
    pub center_ra: f64,
    pub center_dec: f64,
    pub diagonal_arcmin: f64,
}

pub(crate) fn field_geometry(wcs: &WcsTransform, cols: usize, rows: usize) -> FieldGeometry {
    let (cx, cy) = pixel_center(cols, rows);
    let center = wcs.pixel_to_world(cx, cy);
    let (fov_w, fov_h) = wcs.field_of_view(cols, rows);
    FieldGeometry {
        center_ra: center.ra,
        center_dec: center.dec,
        diagonal_arcmin: (fov_w * fov_w + fov_h * fov_h).sqrt(),
    }
}

pub(crate) fn cone_query_for_field(
    geometry: &FieldGeometry,
    radius_arcmin: Option<f64>,
    mag_limit: Option<f64>,
    max_rows: Option<usize>,
) -> ConeQuery {
    let radius_arcmin = radius_arcmin
        .filter(|r| r.is_finite() && *r > 0.0)
        .unwrap_or(geometry.diagonal_arcmin / 2.0);
    ConeQuery {
        ra: geometry.center_ra,
        dec: geometry.center_dec,
        radius_deg: (radius_arcmin / ARCMIN_PER_DEGREE).clamp(MIN_CONE_RADIUS_DEG, MAX_CONE_RADIUS_DEG),
        mag_limit: mag_limit.filter(|m| m.is_finite()),
        max_rows: max_rows.filter(|n| *n > 0).unwrap_or(DEFAULT_MAX_ROWS),
    }
}

fn usable_radius_arcmin(radius_arcmin: Option<f64>) -> Option<f64> {
    radius_arcmin.filter(|r| r.is_finite() && *r > 0.0)
}

fn wcs_for<'a>(entry: &'a ImageEntry, path: &str) -> anyhow::Result<(&'a HduHeader, WcsTransform)> {
    let header = entry
        .header()
        .ok_or_else(|| anyhow::anyhow!("No FITS header available for {}", path))?;
    let wcs = load_wcs(path, header)
        .map_err(|e| anyhow::anyhow!("No usable celestial WCS in the header of {}: {:#}", path, e))?;
    Ok((header, wcs))
}

pub(crate) fn place_rows(wcs: &WcsTransform, rows: Vec<CatalogRow>, cols: usize, image_rows: usize) -> Vec<PlacedRow> {
    let sky: Vec<(f64, f64)> = rows.iter().map(|r| (r.ra_epoch, r.dec_epoch)).collect();
    let pixels = wcs.world_to_pixel_batch(&sky);
    rows.into_iter()
        .zip(pixels)
        .map(|(row, (x, y))| {
            let finite = x.is_finite() && y.is_finite();
            let on_image = finite && x >= -0.5 && y >= -0.5 && x < cols as f64 - 0.5 && y < image_rows as f64 - 0.5;
            PlacedRow {
                row,
                x: finite.then_some(x),
                y: finite.then_some(y),
                on_image,
            }
        })
        .collect()
}

fn with_envelope(body: Value, elapsed_ms: u64, warnings: Vec<String>) -> Value {
    let mut value = body;
    if let Some(obj) = value.as_object_mut() {
        obj.insert(RES_ELAPSED_MS.to_string(), json!(elapsed_ms));
        obj.insert(RES_WARNINGS.to_string(), json!(warnings));
    }
    value
}

fn epoch_propagated_rows(header: &HduHeader, catalog: &[CatalogRow], warnings: &mut Vec<String>) -> (Vec<CatalogRow>, Option<f64>) {
    let mut rows = catalog.to_vec();
    let epoch_year = observation_epoch_year(header);
    match epoch_year {
        Some(year) => propagate_epoch(&mut rows, year),
        None => warnings.push(
            "no observation date in the header (DATE-OBS/MJD-OBS); catalog positions are left at J2016.0".to_string(),
        ),
    }
    (rows, epoch_year)
}

pub(crate) fn cone_search_for_path(
    path: &str,
    radius_arcmin: Option<f64>,
    mag_limit: Option<f64>,
    max_rows: Option<usize>,
) -> anyhow::Result<Value> {
    let t0 = Instant::now();
    let entry = load_cached_full(path)?;
    let (header, wcs) = wcs_for(&entry, path)?;
    let (image_rows, cols) = entry.arr().dim();
    let geometry = field_geometry(&wcs, cols, image_rows);
    let query = cone_query_for_field(&geometry, radius_arcmin, mag_limit, max_rows);
    let mut warnings: Vec<String> = Vec::new();
    warnings.extend(wcs.pv_warning().map(str::to_string));
    let hit = query_gaia_cached(&query).map_err(|e| anyhow::anyhow!(e))?;
    if hit.rows.len() >= query.max_rows {
        warnings.push(format!(
            "VizieR row cap of {} reached; raise the row limit or lower the magnitude limit",
            query.max_rows
        ));
    }
    let needed_radius_deg =
        usable_radius_arcmin(radius_arcmin).unwrap_or(geometry.diagonal_arcmin / 2.0) / ARCMIN_PER_DEGREE;
    if needed_radius_deg > MAX_CONE_RADIUS_DEG {
        warnings.push(format!(
            "Gaia cone limited to {} deg: {:.1} deg was needed, so rows beyond the cone are not listed",
            MAX_CONE_RADIUS_DEG, needed_radius_deg
        ));
    }
    let (rows, epoch_year) = epoch_propagated_rows(header, &hit.rows, &mut warnings);
    let placed = place_rows(&wcs, rows, cols, image_rows);
    let n_on_image = placed.iter().filter(|r| r.on_image).count();
    let body = serde_json::to_value(ConeSearchResult {
        n_total: placed.len(),
        n_on_image,
        rows: placed,
        epoch_year,
        radius_arcmin: query.radius_deg * ARCMIN_PER_DEGREE,
        center_ra: query.ra,
        center_dec: query.dec,
        catalog_source: hit.source_name(),
        mag_limit: query.mag_limit,
        max_rows: query.max_rows,
        catalog_table: GAIA_VIZIER_TABLE,
    })?;
    Ok(with_envelope(body, t0.elapsed().as_millis() as u64, warnings))
}

fn normalize_band(band: Option<String>) -> anyhow::Result<String> {
    let name = band.as_deref().map(str::trim).filter(|b| !b.is_empty()).unwrap_or(DEFAULT_BAND).to_ascii_uppercase();
    match name.as_str() {
        "G" | "BP" | "RP" => Ok(name),
        other => anyhow::bail!("unknown Gaia band '{}': use G, BP or RP", other),
    }
}

fn band_magnitude(row: &CatalogRow, band: &str) -> Option<f64> {
    match band {
        "BP" => row.bp,
        "RP" => row.rp,
        _ => row.g,
    }
}

fn measure_sources(
    source: &MaskedImage,
    err: Option<&Array2<f32>>,
    saturated: Option<&Array2<u8>>,
    stars: &[DetectedStar],
    config: &PhotometryConfig,
    wcs: &WcsTransform,
    photcal: Option<&PhotCal>,
) -> Vec<MeasuredSource> {
    let mut sources: Vec<MeasuredSource> = Vec::with_capacity(stars.len());
    for star in stars {
        let Ok(phot) = measure_star_prepared(source, err, saturated, star.x, star.y, config) else {
            continue;
        };
        if !phot.net_flux.is_finite() || phot.net_flux <= 0.0 {
            continue;
        }
        let sky = wcs.pixel_to_world(phot.x, phot.y);
        let mag_ab = photcal
            .and_then(|cal| cal.calibrate(phot.net_flux, Some(phot.flux_err)))
            .and_then(|c| c.mag_ab);
        sources.push(MeasuredSource {
            x: phot.x,
            y: phot.y,
            ra: sky.ra,
            dec: sky.dec,
            flux: phot.net_flux,
            fwhm: phot.fwhm,
            snr: phot.snr,
            mag_inst: phot.mag_inst,
            mag_ab,
            saturated: phot.saturated,
            aperture_radius: phot.aperture_radius,
        });
    }
    sources
}

fn header_text(header: &HduHeader, key: &str) -> Option<String> {
    header
        .get(key)
        .map(|v| v.trim().trim_matches('\'').trim().to_string())
        .filter(|v| !v.is_empty())
}

pub(crate) fn uncalibrated_reason(header: &HduHeader) -> Option<String> {
    if header_text(header, HEADER_DISPLAY_REFERRED).is_some_and(|v| v.eq_ignore_ascii_case("T")) {
        return Some(format!(
            "header flux calibration ignored: the pixel values are display-referred ({}=T)",
            HEADER_DISPLAY_REFERRED
        ));
    }
    header_text(header, HEADER_PROCESSING_PROVENANCE)
        .filter(|p| UNCALIBRATED_PROVENANCE.iter().any(|u| p.eq_ignore_ascii_case(u)))
        .map(|p| format!("header flux calibration ignored: {} changed the pixel values non-linearly or rescaled them", p))
}

fn trusted_photcal(header: &HduHeader, wcs: &WcsTransform, warnings: &mut Vec<String>) -> Option<PhotCal> {
    if let Some(provenance) = header_text(header, HEADER_PROCESSING_PROVENANCE) {
        warnings.push(processed_data_note(&provenance, header));
    }
    let photcal = PhotCal::from_header(header, Some(wcs))?;
    match uncalibrated_reason(header) {
        Some(reason) => {
            warnings.push(reason);
            None
        }
        None => {
            warnings.extend(photcal.warnings.iter().cloned());
            Some(photcal)
        }
    }
}

fn summarize_astrometry(matches: &[CrossMatch]) -> Option<AstrometrySummary> {
    if matches.is_empty() {
        return None;
    }
    let d_ra: Vec<f64> = matches.iter().map(|m| m.d_ra_arcsec).collect();
    let d_dec: Vec<f64> = matches.iter().map(|m| m.d_dec_arcsec).collect();
    let rms = (matches.iter().map(|m| m.sep_arcsec * m.sep_arcsec).sum::<f64>() / matches.len() as f64).sqrt();
    Some(AstrometrySummary {
        median_d_ra_arcsec: exact_median_f64(&d_ra),
        median_d_dec_arcsec: exact_median_f64(&d_dec),
        rms_arcsec: rms,
        n: matches.len(),
    })
}

pub(crate) fn crossmatch_with(path: &str, args: &CrossMatchArgs) -> anyhow::Result<Value> {
    let t0 = Instant::now();
    let band = normalize_band(args.band.clone())?;
    let entry = load_cached_full(path)?;
    let (header, wcs) = wcs_for(&entry, path)?;
    let dims = entry.arr().dim();
    let (image_rows, cols) = dims;
    let mut warnings: Vec<String> = Vec::new();
    warnings.extend(wcs.pv_warning().map(str::to_string));
    let planes = photometry_planes(path, dims);
    let mut photcal = trusted_photcal(header, &wcs, &mut warnings);
    let area = AreaWeights::resolve(path, &entry, photcal.as_mut(), &mut warnings);
    let source = area.masked_image(&entry, None).map_err(anyhow::Error::msg)?;

    let detection_sigma = args.sigma.filter(|s| s.is_finite() && *s > 0.0).unwrap_or(DEFAULT_DETECTION_SIGMA);
    let mut stars = detect_stars(entry.arr(), detection_sigma).stars;
    let n_detected = stars.len();
    let max_stars = args.max_stars.filter(|n| *n > 0).unwrap_or(DEFAULT_MAX_STARS);
    stars.truncate(max_stars);

    let (level, level_source) = saturation_level(Some(header), entry.stats().max);
    let saturation_source = if planes.saturated.is_some() { DQ_SATURATION_SOURCE } else { level_source };
    let fixed_aperture = args
        .aperture_radius
        .filter(|r| r.is_finite() && *r > 0.0)
        .map(|r| r.clamp(MIN_APERTURE_RADIUS, MAX_APERTURE_RADIUS));
    let config = PhotometryConfig {
        aperture_radius: fixed_aperture,
        saturation: Some((level, level_source)),
        ..PhotometryConfig::default()
    };
    let sources = measure_sources(
        &source,
        planes.err.as_ref().map(|e| e.arr()),
        planes.saturated.as_ref(),
        &stars,
        &config,
        &wcs,
        photcal.as_ref(),
    );

    let geometry = field_geometry(&wcs, cols, image_rows);
    let query = cone_query_for_field(&geometry, args.cone_radius_arcmin, args.mag_limit, args.max_rows);
    let hit = query_gaia_cached(&query).map_err(|e| anyhow::anyhow!(e))?;
    let row_cap_reached = hit.rows.len() >= query.max_rows;
    if row_cap_reached {
        warnings.push(format!(
            "VizieR row cap of {} reached: the Gaia list holds only the brightest stars in G within the cone, so fainter detections find no partner",
            query.max_rows
        ));
    }
    let field_radius_arcmin = geometry.diagonal_arcmin / 2.0;
    let field_radius_deg = field_radius_arcmin / ARCMIN_PER_DEGREE;
    let cone_radius_arcmin = query.radius_deg * ARCMIN_PER_DEGREE;
    let cone_smaller_than_field = field_radius_deg > query.radius_deg;
    let cone_as_asked =
        usable_radius_arcmin(args.cone_radius_arcmin).is_some_and(|r| r / ARCMIN_PER_DEGREE == query.radius_deg);
    if cone_smaller_than_field && cone_as_asked {
        warnings.push(format!(
            "Gaia cone of {:.1} arcmin is smaller than the field, which reaches {:.1} arcmin from its centre: detections beyond the cone find no partner",
            cone_radius_arcmin, field_radius_arcmin
        ));
    } else if cone_smaller_than_field {
        warnings.push(format!(
            "Gaia cone limited to {} deg: the field reaches {:.1} deg from its centre, so detections beyond the cone find no partner",
            query.radius_deg, field_radius_deg
        ));
    }
    let (rows, epoch_year) = epoch_propagated_rows(header, &hit.rows, &mut warnings);

    let match_radius = args
        .radius_arcsec
        .filter(|r| r.is_finite() && *r > 0.0)
        .unwrap_or(DEFAULT_MATCH_RADIUS_ARCSEC);
    let sky: Vec<(f64, f64)> = sources.iter().map(|s| (s.ra, s.dec)).collect();
    let pairs = cross_match(&sky, &rows, match_radius);
    if pairs.is_empty() {
        warnings.push(format!(
            "no catalog match within {:.1} arcsec for {} measured stars; check the WCS solution and the observation epoch",
            match_radius,
            sources.len()
        ));
    }

    let usable: Vec<&CrossMatch> = pairs.iter().filter(|m| !sources[m.star_index].saturated).collect();
    let mag_inst: Vec<f64> = usable.iter().map(|m| sources[m.star_index].mag_inst).collect();
    let cat_mag: Vec<f64> = usable
        .iter()
        .map(|m| band_magnitude(&rows[m.row_index], &band).unwrap_or(f64::NAN))
        .collect();
    let colour: Vec<Option<f64>> = usable.iter().map(|m| rows[m.row_index].bp_rp).collect();
    let zero_point = fit_zero_point(&mag_inst, &cat_mag, &colour, args.colour_term.unwrap_or(true), &band);
    if pairs.len() > usable.len() {
        warnings.push(format!(
            "{} saturated star(s) excluded from the zero point (saturation from {})",
            pairs.len() - usable.len(),
            saturation_source
        ));
    }
    if let Some(cal) = &photcal {
        warnings.push(format!(
            "image is already flux-calibrated ({}); the Gaia zero point is informational",
            cal.label()
        ));
    }

    let astrometry = summarize_astrometry(&pairs);
    let mut fitted = zero_point.iter().flat_map(|fit| fit.sample_status.iter().copied());
    let matches: Vec<MatchEntry> = pairs
        .iter()
        .map(|m| {
            let row = &rows[m.row_index];
            let star = sources[m.star_index].clone();
            let zp_status = if star.saturated { Some(ZeroPointStatus::Saturated) } else { fitted.next().flatten() };
            MatchEntry {
                star,
                row: MatchedRow {
                    id: row.id.clone(),
                    ra: row.ra_epoch,
                    dec: row.dec_epoch,
                    g: row.g,
                    bp: row.bp,
                    rp: row.rp,
                    bp_rp: row.bp_rp,
                },
                sep_arcsec: m.sep_arcsec,
                d_ra_arcsec: m.d_ra_arcsec,
                d_dec_arcsec: m.d_dec_arcsec,
                zp_status,
            }
        })
        .collect();
    let aperture = match fixed_aperture {
        Some(radius_px) => ZeroPointAperture::Fixed { radius_px },
        None => {
            let radii: Vec<f64> = matches
                .iter()
                .filter(|m| m.zp_status == Some(ZeroPointStatus::Used))
                .map(|m| m.star.aperture_radius)
                .collect();
            ZeroPointAperture::Auto {
                fwhm_factor: AUTO_APERTURE_FWHM_FACTOR,
                median_radius_px: (!radii.is_empty()).then(|| exact_median_f64(&radii)),
                min_radius_px: radii.iter().copied().reduce(f64::min),
                max_radius_px: radii.iter().copied().reduce(f64::max),
            }
        }
    };

    let body = serde_json::to_value(CrossMatchResult {
        matches,
        sources,
        astrometry,
        zero_point,
        photcal_present: photcal.is_some(),
        epoch_year,
        n_detected,
        n_catalog: rows.len(),
        band,
        match_radius_arcsec: match_radius,
        catalog_source: hit.source_name(),
        aperture,
        catalog_query: CatalogQueryInfo {
            radius_arcmin: cone_radius_arcmin,
            field_radius_arcmin,
            mag_limit: query.mag_limit,
            max_rows: query.max_rows,
            row_cap_reached,
            cone_smaller_than_field,
        },
        catalog_table: GAIA_VIZIER_TABLE,
        mag_system: GAIA_MAG_SYSTEM,
        detection_sigma,
        max_stars,
    })?;
    Ok(with_envelope(body, t0.elapsed().as_millis() as u64, warnings))
}

fn csv_columns(kind: &str) -> anyhow::Result<&'static [(&'static str, &'static str)]> {
    match kind {
        CSV_KIND_CATALOG => Ok(CATALOG_CSV_COLUMNS),
        CSV_KIND_SOURCES => Ok(SOURCES_CSV_COLUMNS),
        CSV_KIND_MATCHES => Ok(MATCHES_CSV_COLUMNS),
        other => anyhow::bail!("unknown CSV export kind '{}': use catalog, sources or matches", other),
    }
}

fn lookup<'a>(item: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.').try_fold(item, |current, key| current.get(key))
}

pub(crate) fn  csv_escape(text: &str) -> String {
    if text.contains(['"', ',', '\n', '\r']) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text.to_string()
    }
}

pub(crate) fn js_number_string(f: f64) -> String {
    if f == 0.0 {
        return "0".to_string();
    }
    if !f.is_finite() {
        return String::new();
    }
    let magnitude = f.abs();
    if !(1e-6..1e21).contains(&magnitude) {
        let exp = format!("{:e}", f);
        return match exp.find('e') {
            Some(i) if !exp[i + 1..].starts_with('-') => format!("{}e+{}", &exp[..i], &exp[i + 1..]),
            _ => exp,
        };
    }
    f.to_string()
}

fn csv_cell(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => csv_escape(s),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(n)) if n.is_f64() => n.as_f64().map_or_else(String::new, js_number_string),
        Some(Value::Number(n)) => n.to_string(),
        Some(other) => csv_escape(&other.to_string()),
    }
}

pub(crate) fn build_csv(kind: &str, items: &[Value]) -> anyhow::Result<String> {
    let columns = csv_columns(kind)?;
    let mut out = String::new();
    let header: Vec<String> = columns.iter().map(|(name, _)| csv_escape(name)).collect();
    out.push_str(&header.join(","));
    out.push_str(CSV_LINE_END);
    for item in items {
        let cells: Vec<String> = columns.iter().map(|(_, path)| csv_cell(lookup(item, path))).collect();
        out.push_str(&cells.join(","));
        out.push_str(CSV_LINE_END);
    }
    Ok(out)
}

pub(crate) fn build_csv_with_header(kind: &str, items: &[Value], header_lines: &[String]) -> anyhow::Result<String> {
    let mut out = String::new();
    for (index, line) in header_lines.iter().enumerate() {
        if !line.starts_with('#') || line.contains(['\r', '\n']) {
            anyhow::bail!("header line {} must start with '#' and hold no line break", index + 1);
        }
        out.push_str(line);
        out.push_str(CSV_LINE_END);
    }
    out.push_str(&build_csv(kind, items)?);
    Ok(out)
}

pub(crate) fn write_csv_with_header(
    output_path: &str,
    kind: &str,
    items: &[Value],
    header_lines: &[String],
) -> anyhow::Result<usize> {
    let csv = build_csv_with_header(kind, items, header_lines)?;
    std::fs::write(output_path, csv).map_err(|e| anyhow::anyhow!("cannot write {}: {}", output_path, e))?;
    Ok(items.len())
}

#[tauri::command]
pub async fn catalog_cone_search_cmd(
    path: String,
    radius_arcmin: Option<f64>,
    mag_limit: Option<f64>,
    max_rows: Option<usize>,
) -> Result<Value, String> {
    blocking_cmd!(cone_search_for_path(&path, radius_arcmin, mag_limit, max_rows))
}

#[tauri::command]
pub async fn catalog_crossmatch_cmd(
    path: String,
    sigma: Option<f64>,
    max_stars: Option<usize>,
    radius_arcsec: Option<f64>,
    band: Option<String>,
    colour_term: Option<bool>,
    aperture_radius: Option<f64>,
    cone_radius_arcmin: Option<f64>,
    mag_limit: Option<f64>,
    max_rows: Option<usize>,
) -> Result<Value, String> {
    blocking_cmd!({
        crossmatch_with(
            &path,
            &CrossMatchArgs {
                sigma,
                max_stars,
                radius_arcsec,
                band,
                colour_term,
                aperture_radius,
                cone_radius_arcmin,
                mag_limit,
                max_rows,
            },
        )
    })
}

#[tauri::command]
pub async fn catalog_export_csv_cmd(
    path: String,
    output_path: String,
    kind: String,
    rows: Option<Vec<Value>>,
    matches: Option<Vec<Value>>,
    header_lines: Option<Vec<String>>,
) -> Result<Value, String> {
    blocking_cmd!({
        let items = if kind == CSV_KIND_MATCHES { matches } else { rows }.unwrap_or_default();
        let n = write_csv_with_header(&output_path, &kind, &items, &header_lines.unwrap_or_default())?;
        log::info!("catalog CSV ({}) for {} -> {} ({} rows)", kind, path, output_path, n);
        Ok(json!({ RES_OUTPUT_PATH: output_path, RES_N: n }))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::astrometry::catalog::{catalog_cache_key, query_gaia_cached_with};
    use crate::core::astrometry::time::jd_from_gregorian;
    use crate::core::astrometry::catalog::julian_epoch_year;
    use crate::infra::fits::writer::write_fits_mono;

    const IMAGE_SIZE: usize = 128;
    const STAR_SIGMA_PX: f64 = 2.0;
    const STAR_POSITIONS: [(f64, f64); 5] = [(30.0, 30.0), (90.0, 40.0), (60.0, 95.0), (100.0, 100.0), (25.0, 80.0)];
    const STAR_AMPLITUDES: [f64; 5] = [4000.0, 2500.0, 1500.0, 900.0, 600.0];
    const TEST_ZERO_POINT: f64 = 25.0;
    const MATCHES_CSV_HEADER: &str = "id,x,y,ra,dec,flux,mag_inst,mag_ab,fwhm,snr,cat_ra,cat_dec,g,bp,rp,bp_rp,sep_arcsec,d_ra_arcsec,d_dec_arcsec,saturated,aperture_radius,zp_status";

    fn wcs_header(extra: &[(&str, &str)]) -> HduHeader {
        let mut header = HduHeader::empty();
        let scale = 1.0 / 3600.0;
        for (k, v) in [
            ("NAXIS1", IMAGE_SIZE.to_string()),
            ("NAXIS2", IMAGE_SIZE.to_string()),
            ("CRPIX1", "64.5".to_string()),
            ("CRPIX2", "64.5".to_string()),
            ("CRVAL1", "150.0".to_string()),
            ("CRVAL2", "2.0".to_string()),
            ("CD1_1", format!("{:.12e}", -scale)),
            ("CD1_2", "0.0".to_string()),
            ("CD2_1", "0.0".to_string()),
            ("CD2_2", format!("{:.12e}", scale)),
            ("CTYPE1", "RA---TAN".to_string()),
            ("CTYPE2", "DEC--TAN".to_string()),
        ] {
            header.set(k, v);
        }
        for (k, v) in extra {
            header.set(k, v.to_string());
        }
        header
    }

    fn star_field() -> Array2<f32> {
        let mut arr = Array2::<f32>::from_elem((IMAGE_SIZE, IMAGE_SIZE), 100.0);
        for r in 0..IMAGE_SIZE {
            for c in 0..IMAGE_SIZE {
                let mut v = 100.0f64;
                for ((sx, sy), amp) in STAR_POSITIONS.iter().zip(STAR_AMPLITUDES) {
                    let dx = c as f64 - sx;
                    let dy = r as f64 - sy;
                    v += amp * (-(dx * dx + dy * dy) / (2.0 * STAR_SIGMA_PX * STAR_SIGMA_PX)).exp();
                }
                arr[[r, c]] = v as f32;
            }
        }
        arr
    }

    fn expected_total_flux(amp: f64) -> f64 {
        2.0 * std::f64::consts::PI * amp * STAR_SIGMA_PX * STAR_SIGMA_PX
    }

    fn write_star_field(dir: &tempfile::TempDir, name: &str, extra: &[(&str, &str)]) -> String {
        let path = dir.path().join(name);
        write_fits_mono(path.to_str().unwrap(), &star_field(), Some(&wcs_header(extra))).unwrap();
        path.to_str().unwrap().to_string()
    }

    fn catalog_rows_for_field(wcs: &WcsTransform) -> Vec<CatalogRow> {
        STAR_POSITIONS
            .iter()
            .zip(STAR_AMPLITUDES)
            .enumerate()
            .map(|(i, ((x, y), amp))| {
                let sky = wcs.pixel_to_world(*x, *y);
                CatalogRow {
                    id: format!("star{}", i),
                    ra: sky.ra,
                    dec: sky.dec,
                    ra_epoch: sky.ra,
                    dec_epoch: sky.dec,
                    pm_ra_masyr: None,
                    pm_dec_masyr: None,
                    g: Some(TEST_ZERO_POINT - 2.5 * expected_total_flux(amp).log10()),
                    bp: None,
                    rp: None,
                    bp_rp: Some(0.8),
                    parallax_mas: None,
                    teff_k: None,
                }
            })
            .collect()
    }

    fn prime_cache(query: &ConeQuery, rows: Vec<CatalogRow>) {
        query_gaia_cached_with(query, |_| Ok(rows)).unwrap();
    }

    fn crossmatch_for_path(
        path: &str,
        sigma: Option<f64>,
        max_stars: Option<usize>,
        radius_arcsec: Option<f64>,
        band: Option<String>,
        colour_term: Option<bool>,
        aperture_radius: Option<f64>,
    ) -> anyhow::Result<Value> {
        crossmatch_with(
            path,
            &CrossMatchArgs { sigma, max_stars, radius_arcsec, band, colour_term, aperture_radius, ..Default::default() },
        )
    }

    #[test]
    fn csv_export_escapes_fields_and_writes_empty_cells_for_missing_values() {
        let items = vec![
            json!({"x": 1.5, "y": 2.0, "ra": 150.0, "dec": 2.0, "flux": 1234.5, "mag_inst": -7.73, "mag_ab": 17.27, "fwhm": 4.7, "snr": 120.0, "saturated": false, "aperture_radius": 7.05}),
            json!({"x": 3.0, "y": 4.0, "ra": 150.1, "dec": 2.1, "flux": 10.0, "mag_inst": -2.5, "mag_ab": null, "fwhm": 4.1, "snr": 5.0, "saturated": true, "aperture_radius": 6.0}),
        ];
        let csv = build_csv(CSV_KIND_SOURCES, &items).unwrap();
        let lines: Vec<&str> = csv.split(CSV_LINE_END).collect();
        assert_eq!(lines[0], "x,y,ra,dec,flux,mag_inst,mag_ab,fwhm,snr,saturated,aperture_radius");
        assert_eq!(lines[1], "1.5,2,150,2,1234.5,-7.73,17.27,4.7,120,false,7.05");
        assert_eq!(lines[2], "3,4,150.1,2.1,10,-2.5,,4.1,5,true,6");
        assert_eq!(lines[3], "");
        assert_eq!(lines.len(), 4, "file ends with a single line terminator");

        let tricky = vec![json!({
            "id": "say \"hi\", friend",
            "ra": 1.0, "dec": 2.0, "ra_epoch": 1.0, "dec_epoch": 2.0,
            "pm_ra_masyr": null, "pm_dec_masyr": null, "parallax_mas": null,
            "g": 9.5, "bp": null, "rp": null, "bp_rp": null, "x": 10.0, "y": 20.0, "on_image": true
        }), json!({
            "id": "multi\nline", "ra": 3.0, "dec": 4.0, "ra_epoch": 3.0, "dec_epoch": 4.0,
            "g": null, "x": null, "y": null, "on_image": false
        })];
        let csv = build_csv(CSV_KIND_CATALOG, &tricky).unwrap();
        let lines: Vec<&str> = csv.split(CSV_LINE_END).collect();
        assert_eq!(lines[0], "id,ra,dec,ra_epoch,dec_epoch,pm_ra_masyr,pm_dec_masyr,parallax_mas,g,bp,rp,bp_rp,x,y,on_image");
        assert_eq!(lines[1], "\"say \"\"hi\"\", friend\",1,2,1,2,,,,9.5,,,,10,20,true");
        assert_eq!(lines[2], "\"multi\nline\",3,4,3,4,,,,,,,,,,false");

        let matched = vec![json!({
            "star": {"x": 30.0, "y": 30.0, "ra": 150.0, "dec": 2.0, "flux": 100.0, "mag_inst": -5.0, "mag_ab": null, "fwhm": 4.0, "snr": 50.0},
            "row": {"id": "gaia1", "ra": 150.0001, "dec": 2.0001, "g": 20.0, "bp": null, "rp": null, "bp_rp": 0.8},
            "sep_arcsec": 0.3, "d_ra_arcsec": 0.2, "d_dec_arcsec": -0.1
        })];
        let csv = build_csv(CSV_KIND_MATCHES, &matched).unwrap();
        let lines: Vec<&str> = csv.split(CSV_LINE_END).collect();
        assert_eq!(lines[0], MATCHES_CSV_HEADER);
        assert_eq!(lines[1], "gaia1,30,30,150,2,100,-5,,4,50,150.0001,2.0001,20,,,0.8,0.3,0.2,-0.1,,,");

        let err = build_csv("bogus", &[]).unwrap_err().to_string();
        assert!(err.contains("bogus"), "{err}");

        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("sources.csv");
        let n = write_csv_with_header(out.to_str().unwrap(), CSV_KIND_SOURCES, &items, &[]).unwrap();
        assert_eq!(n, 2);
        let written = std::fs::read_to_string(&out).unwrap();
        assert_eq!(written, build_csv(CSV_KIND_SOURCES, &items).unwrap());
    }

    #[test]
    fn csv_numbers_use_the_shortest_round_trip_form_like_the_frontend_copy() {
        let items = vec![json!({
            "x": 2.0, "y": 30, "ra": 0.1, "dec": 0.000123, "flux": 1234.5, "mag_inst": -7.0,
            "mag_ab": 0.30000000000000004, "fwhm": 4.0, "snr": 120.0, "saturated": false
        })];
        let csv = build_csv(CSV_KIND_SOURCES, &items).unwrap();
        let lines: Vec<&str> = csv.split(CSV_LINE_END).collect();
        assert_eq!(lines[1], "2,30,0.1,0.000123,1234.5,-7,0.30000000000000004,4,120,false,");
        assert_eq!(csv_cell(Some(&json!(2.0))), "2");
        assert_eq!(csv_cell(Some(&json!(2))), "2");
        assert_eq!(csv_cell(Some(&json!(-0.5))), "-0.5");

        assert_eq!(csv_cell(Some(&json!(1e-7))), "1e-7");
        assert_eq!(csv_cell(Some(&json!(1.5e-7))), "1.5e-7");
        assert_eq!(csv_cell(Some(&json!(9.999e-7))), "9.999e-7");
        assert_eq!(csv_cell(Some(&json!(1e-6))), "0.000001");
        assert_eq!(csv_cell(Some(&json!(-2.5e-9))), "-2.5e-9");
        assert_eq!(csv_cell(Some(&json!(1e21))), "1e+21");
        assert_eq!(csv_cell(Some(&json!(1e20))), "100000000000000000000");
        assert_eq!(csv_cell(Some(&json!(5e-324))), "5e-324");
        assert_eq!(csv_cell(Some(&json!(1.7976931348623157e308))), "1.7976931348623157e+308");
        assert_eq!(js_number_string(0.0), "0");
        assert_eq!(js_number_string(-0.0), "0");
        assert_eq!(js_number_string(f64::NAN), "");
        assert_eq!(js_number_string(f64::INFINITY), "");
        assert_eq!(js_number_string(f64::NEG_INFINITY), "");
        assert_eq!(js_number_string(123456789.125), "123456789.125");
    }

    #[test]
    fn csv_cells_keep_the_digits_of_numbers_parsed_from_json_text() {
        let texts = ["138.29577366690881", "111.97071720555235", "19.180804403618346", "1e-7"];
        let parsed: Value = serde_json::from_str(&format!("[{}]", texts.join(","))).unwrap();
        for (i, text) in texts.iter().enumerate() {
            assert_eq!(csv_cell(Some(&parsed[i])), *text, "value {i} parsed from the IPC body as {}", parsed[i]);
        }
    }

    #[test]
    fn cone_search_reports_the_catalog_source() {
        let dir = tempfile::tempdir().unwrap();
        let centre = [("CRVAL1", "151.0"), ("CRVAL2", "3.0"), ("DATE-OBS", "2016-01-01T00:00:00")];
        let path = write_star_field(&dir, "source.fits", &centre);
        let wcs = WcsTransform::from_header(&wcs_header(&centre)).unwrap();
        let geometry = field_geometry(&wcs, IMAGE_SIZE, IMAGE_SIZE);
        assert!((geometry.center_ra - 151.0).abs() < 1e-6, "{}", geometry.center_ra);
        assert!((geometry.center_dec - 3.0).abs() < 1e-6, "{}", geometry.center_dec);
        prime_cache(&cone_query_for_field(&geometry, Some(2.0), Some(17.0), Some(200)), catalog_rows_for_field(&wcs));

        let cone = cone_search_for_path(&path, Some(2.0), Some(17.0), Some(200)).unwrap();
        assert_eq!(cone["catalog_source"], "memory", "{cone:?}");
        assert_eq!(cone["n_total"], 5);

        prime_cache(&cone_query_for_field(&geometry, None, None, None), catalog_rows_for_field(&wcs));
        let matched = crossmatch_for_path(&path, Some(5.0), Some(50), Some(2.0), None, Some(false), None).unwrap();
        assert_eq!(matched["catalog_source"], "memory", "{:?}", matched["catalog_source"]);
        assert_eq!(matched["n_catalog"], 5);
    }

    #[test]
    fn cone_search_places_epoch_propagated_rows_on_the_image_from_the_cache() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_star_field(&dir, "cone.fits", &[("DATE-OBS", "2026-01-01T00:00:00")]);
        let header = wcs_header(&[]);
        let wcs = WcsTransform::from_header(&header).unwrap();
        let geometry = field_geometry(&wcs, IMAGE_SIZE, IMAGE_SIZE);
        let query = cone_query_for_field(&geometry, Some(1.5), Some(18.0), Some(50));
        assert!((query.radius_deg - 1.5 / 60.0).abs() < 1e-12);
        assert_eq!(query.mag_limit, Some(18.0));
        assert_eq!(query.max_rows, 50);

        let mut rows = catalog_rows_for_field(&wcs);
        rows[0].pm_ra_masyr = Some(0.0);
        rows[0].pm_dec_masyr = Some(-1000.0);
        let outside = wcs.pixel_to_world(400.0, 400.0);
        rows.push(CatalogRow {
            id: "outside".into(),
            ra: outside.ra,
            dec: outside.dec,
            ra_epoch: outside.ra,
            dec_epoch: outside.dec,
            pm_ra_masyr: None,
            pm_dec_masyr: None,
            g: Some(15.0),
            bp: None,
            rp: None,
            bp_rp: None,
            parallax_mas: None,
            teff_k: None,
        });
        prime_cache(&query, rows);

        let out = cone_search_for_path(&path, Some(1.5), Some(18.0), Some(50)).unwrap();
        assert_eq!(out["n_total"], 6);
        assert_eq!(out["n_on_image"], 5);
        let epoch = out["epoch_year"].as_f64().unwrap();
        assert!((epoch - julian_epoch_year(jd_from_gregorian(2026, 1, 1.0))).abs() < 1e-9);
        assert!((out["radius_arcmin"].as_f64().unwrap() - 1.5).abs() < 1e-9);
        assert!(out[RES_ELAPSED_MS].is_number());
        assert!(out[RES_WARNINGS].as_array().unwrap().is_empty(), "{:?}", out[RES_WARNINGS]);

        let placed = out["rows"].as_array().unwrap();
        assert_eq!(placed.len(), 6);
        let moved = &placed[0];
        assert_eq!(moved["id"], "star0");
        let dy = moved["y"].as_f64().unwrap() - STAR_POSITIONS[0].1;
        assert!((dy - (-10.0)).abs() < 0.05, "10 years of -1000 mas/yr moves the star 10 px south: dy={dy}");
        assert!((moved["x"].as_f64().unwrap() - STAR_POSITIONS[0].0).abs() < 0.05);
        assert_eq!(moved["on_image"], true);
        for (i, (x, y)) in STAR_POSITIONS.iter().enumerate().skip(1) {
            assert!((placed[i]["x"].as_f64().unwrap() - x).abs() < 1e-6);
            assert!((placed[i]["y"].as_f64().unwrap() - y).abs() < 1e-6);
            assert_eq!(placed[i]["on_image"], true);
        }
        assert_eq!(placed[5]["id"], "outside");
        assert_eq!(placed[5]["on_image"], false);

        let no_wcs = dir.path().join("plain.fits");
        write_fits_mono(no_wcs.to_str().unwrap(), &star_field(), None).unwrap();
        let err = cone_search_for_path(no_wcs.to_str().unwrap(), None, None, None).unwrap_err().to_string();
        assert!(err.contains("WCS"), "{err}");
    }

    #[test]
    fn crossmatch_measures_detected_stars_and_recovers_the_zero_point() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_star_field(&dir, "match.fits", &[("DATE-OBS", "2016-01-01T00:00:00")]);
        let header = wcs_header(&[]);
        let wcs = WcsTransform::from_header(&header).unwrap();
        let geometry = field_geometry(&wcs, IMAGE_SIZE, IMAGE_SIZE);
        let query = cone_query_for_field(&geometry, None, None, None);
        assert!((geometry.diagonal_arcmin - (IMAGE_SIZE as f64) * 2f64.sqrt() / 60.0).abs() < 1e-9);
        assert_eq!(catalog_cache_key(&query), catalog_cache_key(&cone_query_for_field(&geometry, None, None, None)));
        prime_cache(&query, catalog_rows_for_field(&wcs));

        let out = crossmatch_for_path(&path, Some(5.0), Some(50), Some(2.0), None, Some(false), None).unwrap();
        assert_eq!(out["n_catalog"], 5);
        assert_eq!(out["band"], "G");
        assert_eq!(out["photcal_present"], false);
        assert!((out["match_radius_arcsec"].as_f64().unwrap() - 2.0).abs() < 1e-12);
        let sources = out["sources"].as_array().unwrap();
        assert!(sources.len() >= 5, "{} sources", sources.len());
        let matches = out["matches"].as_array().unwrap();
        assert_eq!(matches.len(), 5, "{matches:?}");
        for m in matches {
            assert!(m["sep_arcsec"].as_f64().unwrap() < 0.3, "{m:?}");
            assert!(m["star"]["mag_ab"].is_null());
            assert!(m["star"]["mag_inst"].as_f64().unwrap() < 0.0);
            assert!(m["row"]["id"].as_str().unwrap().starts_with("star"));
        }
        let astrometry = &out["astrometry"];
        assert_eq!(astrometry["n"], 5);
        assert!(astrometry["rms_arcsec"].as_f64().unwrap() < 0.3);
        assert!(astrometry["median_d_ra_arcsec"].as_f64().unwrap().abs() < 0.3);
        let brightest = sources
            .iter()
            .max_by(|a, b| a["flux"].as_f64().unwrap().total_cmp(&b["flux"].as_f64().unwrap()))
            .unwrap();
        assert_eq!(brightest["saturated"], false, "a single peak at the image maximum is not a flat top: {brightest:?}");
        assert!(sources.iter().all(|s| s["saturated"] == false), "{sources:?}");
        let zp = &out["zero_point"];
        assert_eq!(zp["band"], "G");
        assert_eq!(zp["colour_term_used"], false);
        assert_eq!(zp["n_used"], 5, "every matched star of an unsaturated field enters the zero-point fit");
        assert_eq!(zp["n_rejected"], 0);
        assert_eq!(zp["n_without_colour"], 0);
        let value = zp["zp"].as_f64().unwrap();
        assert!((value - TEST_ZERO_POINT).abs() < 0.1, "zp={value}");
        let warnings = out[RES_WARNINGS].as_array().unwrap();
        assert!(!warnings.iter().any(|w| w.as_str().unwrap().contains("saturated")), "{warnings:?}");
        assert!(!warnings.iter().any(|w| w.as_str().unwrap().contains("flux-calibrated")), "{warnings:?}");

        let with_colour = crossmatch_for_path(&path, None, None, None, Some("G".into()), Some(true), None).unwrap();
        let zp = &with_colour["zero_point"];
        assert_eq!(zp["colour_term_used"], false, "identical colours cannot support a colour term");
        assert!((zp["zp"].as_f64().unwrap() - TEST_ZERO_POINT).abs() < 0.1);

        let bad_band = crossmatch_for_path(&path, None, None, None, Some("V".into()), None, None).unwrap_err().to_string();
        assert!(bad_band.contains("band"), "{bad_band}");

        let rp_band = crossmatch_for_path(&path, None, None, None, Some("rp".into()), None, None).unwrap();
        assert_eq!(rp_band["band"], "RP");
        assert!(rp_band["zero_point"].is_null(), "no RP magnitudes in the catalog rows");
        assert_eq!(rp_band["matches"].as_array().unwrap().len(), 5);
    }

    #[test]
    fn crossmatch_excludes_stars_above_the_header_saturation_level_from_the_zero_point() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_star_field(&dir, "saturate.fits", &[("DATE-OBS", "2016-01-01T00:00:00"), ("SATURATE", "4000")]);
        let header = wcs_header(&[]);
        let wcs = WcsTransform::from_header(&header).unwrap();
        let geometry = field_geometry(&wcs, IMAGE_SIZE, IMAGE_SIZE);
        prime_cache(&cone_query_for_field(&geometry, None, None, None), catalog_rows_for_field(&wcs));

        let out = crossmatch_for_path(&path, Some(5.0), Some(50), Some(2.0), None, Some(false), None).unwrap();
        let sources = out["sources"].as_array().unwrap();
        let brightest = sources
            .iter()
            .max_by(|a, b| a["flux"].as_f64().unwrap().total_cmp(&b["flux"].as_f64().unwrap()))
            .unwrap();
        assert_eq!(brightest["saturated"], true, "peak 4100 sits above 95% of SATURATE 4000: {brightest:?}");
        assert_eq!(sources.iter().filter(|s| s["saturated"] == true).count(), 1, "{sources:?}");
        assert_eq!(out["matches"].as_array().unwrap().len(), 5);
        let zp = &out["zero_point"];
        assert_eq!(zp["n_used"], 4, "the saturated star stays matched but leaves the zero-point fit");
        assert!((zp["zp"].as_f64().unwrap() - TEST_ZERO_POINT).abs() < 0.1, "{zp:?}");
        let warnings = out[RES_WARNINGS].as_array().unwrap();
        assert!(
            warnings
                .iter()
                .any(|w| w.as_str().unwrap() == "1 saturated star(s) excluded from the zero point (saturation from SATURATE)"),
            "{warnings:?}"
        );
    }

    #[test]
    fn crossmatch_warns_when_the_image_is_already_flux_calibrated() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_star_field(
            &dir,
            "calibrated.fits",
            &[("MAGZPT", "25.0"), ("BUNIT", "ADU"), ("DATE-OBS", "2016-01-01")],
        );
        let header = wcs_header(&[]);
        let wcs = WcsTransform::from_header(&header).unwrap();
        let geometry = field_geometry(&wcs, IMAGE_SIZE, IMAGE_SIZE);
        prime_cache(&cone_query_for_field(&geometry, None, None, None), catalog_rows_for_field(&wcs));

        let out = crossmatch_for_path(&path, None, None, None, None, None, None).unwrap();
        assert_eq!(out["photcal_present"], true);
        let warnings = out[RES_WARNINGS].as_array().unwrap();
        assert!(
            warnings.iter().any(|w| {
                let text = w.as_str().unwrap();
                text.starts_with("image is already flux-calibrated (zero point MAGZPT")
                    && text.ends_with("the Gaia zero point is informational")
            }),
            "{warnings:?}"
        );
        let matches = out["matches"].as_array().unwrap();
        assert_eq!(matches.len(), 5);
        for m in matches {
            let mag_ab = m["star"]["mag_ab"].as_f64().unwrap();
            let mag_inst = m["star"]["mag_inst"].as_f64().unwrap();
            assert!((mag_ab - (mag_inst + 25.0)).abs() < 1e-6, "{m:?}");
        }
    }

    fn warning_texts(out: &Value) -> Vec<String> {
        out[RES_WARNINGS]
            .as_array()
            .unwrap()
            .iter()
            .map(|w| w.as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn crossmatch_ignores_header_calibration_on_rescaled_or_display_referred_data() {
        let dir = tempfile::tempdir().unwrap();
        let wcs = WcsTransform::from_header(&wcs_header(&[])).unwrap();
        let geometry = field_geometry(&wcs, IMAGE_SIZE, IMAGE_SIZE);
        prime_cache(&cone_query_for_field(&geometry, None, None, None), catalog_rows_for_field(&wcs));

        for (name, marker, processed, reason) in [
            ("old_lhe.fits", ("ABPROC", "lhe"), Some("lhe"), "header flux calibration ignored: lhe changed"),
            ("old_hdr.fits", ("ABPROC", "hdrmt"), Some("hdrmt"), "header flux calibration ignored: hdrmt changed"),
            ("old_pm.fits", ("ABPROC", "pixelmath"), Some("pixelmath"), "header flux calibration ignored: pixelmath changed"),
            ("display.fits", ("ABDISP", "T"), None, "display-referred (ABDISP=T)"),
        ] {
            let path = write_star_field(&dir, name, &[("MAGZERO", "30.0"), ("DATE-OBS", "2016-01-01"), marker]);
            let out = crossmatch_for_path(&path, None, None, None, None, Some(false), None).unwrap();
            assert_eq!(out["photcal_present"], false, "{name}");
            let matches = out["matches"].as_array().unwrap();
            assert_eq!(matches.len(), 5, "{name}");
            assert!(matches.iter().all(|m| m["star"]["mag_ab"].is_null()), "{name}: {matches:?}");
            assert!(out["sources"].as_array().unwrap().iter().all(|s| s["mag_ab"].is_null()), "{name}");
            assert!((out["zero_point"]["zp"].as_f64().unwrap() - TEST_ZERO_POINT).abs() < 0.1, "{name}");
            let warnings = warning_texts(&out);
            assert!(!warnings.iter().any(|w| w.contains("flux-calibrated")), "{name}: {warnings:?}");
            assert!(warnings.iter().any(|w| w.contains(reason)), "{name}: {warnings:?}");
            match processed {
                Some(p) => assert!(warnings.contains(&format!("photometry on processed data ({p})")), "{name}: {warnings:?}"),
                None => assert!(!warnings.iter().any(|w| w.starts_with("photometry on processed data")), "{name}: {warnings:?}"),
            }
        }
    }

    #[test]
    fn crossmatch_keeps_the_calibration_of_linear_processed_data_and_names_the_provenance() {
        let dir = tempfile::tempdir().unwrap();
        let wcs = WcsTransform::from_header(&wcs_header(&[])).unwrap();
        let geometry = field_geometry(&wcs, IMAGE_SIZE, IMAGE_SIZE);
        prime_cache(&cone_query_for_field(&geometry, None, None, None), catalog_rows_for_field(&wcs));

        let path = write_star_field(
            &dir,
            "resampled.fits",
            &[("MAGZPT", "25.0"), ("BUNIT", "ADU"), ("DATE-OBS", "2016-01-01"), ("ABPROC", "resampled")],
        );
        let out = crossmatch_for_path(&path, None, None, None, None, None, None).unwrap();
        assert_eq!(out["photcal_present"], true);
        let warnings = warning_texts(&out);
        assert!(warnings.contains(&"photometry on processed data (resampled)".to_string()), "{warnings:?}");
        assert!(warnings.iter().any(|w| w.starts_with("image is already flux-calibrated")), "{warnings:?}");
        assert!(!warnings.iter().any(|w| w.contains("calibration ignored")), "{warnings:?}");
        for m in out["matches"].as_array().unwrap() {
            let mag_ab = m["star"]["mag_ab"].as_f64().unwrap();
            let mag_inst = m["star"]["mag_inst"].as_f64().unwrap();
            assert!((mag_ab - (mag_inst + 25.0)).abs() < 1e-6, "{m:?}");
        }
    }

    #[test]
    fn crossmatch_measures_a_jwst_cal_through_its_area_map_like_the_photometry_panel() {
        use crate::service::area::test_fixtures::{
            area_hdu, cal_sci_cards, jwst_cal_mef, uniform_area, CalPlanes, AREA_BLOCK_VALUE, CAL_APERTURE_RADIUS, CAL_SIZE,
        };
        use crate::cmd::analysis::{photometry_for_path, RES_PHOTCAL};
        use crate::types::constants::{RES_LABEL, RES_PHOTOMETRY};

        let dir = tempfile::tempdir().unwrap();
        let mut cards = cal_sci_cards();
        cards.extend(cal_tan_cards());
        let fixture = jwst_cal_mef(
            &dir.path().join("cal_area.fits"),
            &[],
            cards,
            CalPlanes::ALL,
            vec![area_hdu(uniform_area(AREA_BLOCK_VALUE), CAL_SIZE, Some(1))],
        );
        let mut header = HduHeader::empty();
        header.set("NAXIS1", CAL_SIZE.to_string());
        header.set("NAXIS2", CAL_SIZE.to_string());
        for (key, value) in cal_tan_cards() {
            header.set(key, value);
        }
        let wcs = WcsTransform::from_header(&header).unwrap();
        let star = wcs.pixel_to_world(32.0, 32.0);
        let geometry = field_geometry(&wcs, CAL_SIZE, CAL_SIZE);
        let row = CatalogRow {
            id: "centre".into(),
            ra: star.ra,
            dec: star.dec,
            ra_epoch: star.ra,
            dec_epoch: star.dec,
            pm_ra_masyr: None,
            pm_dec_masyr: None,
            g: Some(18.0),
            bp: None,
            rp: None,
            bp_rp: Some(0.8),
            parallax_mas: None,
            teff_k: None,
        };
        prime_cache(&cone_query_for_field(&geometry, None, None, None), vec![row]);

        let out = crossmatch_for_path(&fixture.key, Some(5.0), Some(10), Some(2.0), None, Some(false), Some(CAL_APERTURE_RADIUS)).unwrap();
        let panel = photometry_for_path(&fixture.key, 32.0, 32.0, Some(CAL_APERTURE_RADIUS), None, false, false, None).unwrap();
        assert_eq!(panel[RES_PHOTOMETRY]["area_applied"], true, "{}", panel[RES_PHOTCAL]);
        let panel_label = panel[RES_PHOTCAL][RES_LABEL].as_str().unwrap();
        assert!(panel_label.contains("AREA pixel-area map applied"), "{panel_label}");

        let matches = out["matches"].as_array().unwrap();
        assert_eq!(matches.len(), 1, "{matches:?}");
        let star = &matches[0]["star"];
        let (catalog_mag, panel_mag) = (star["mag_ab"].as_f64().unwrap(), panel[RES_PHOTOMETRY]["mag_ab"].as_f64().unwrap());
        assert!(
            (catalog_mag - panel_mag).abs() < 1e-9,
            "the catalogue cross-match and the Photometry panel measure one star on one file: mag_ab {catalog_mag} vs {panel_mag} (gap {:+.4} mag, 2.5 log10 of the aperture mean AREA is {:.4})",
            catalog_mag - panel_mag,
            2.5 * f64::from(AREA_BLOCK_VALUE).log10()
        );
        let (catalog_flux, panel_flux) = (star["flux"].as_f64().unwrap(), panel[RES_PHOTOMETRY]["net_flux"].as_f64().unwrap());
        assert!((catalog_flux - panel_flux).abs() <= 1e-9 * panel_flux.abs(), "flux {catalog_flux} vs {panel_flux}");
        let warnings = warning_texts(&out);
        assert!(
            warnings.iter().any(|w| w == &format!("image is already flux-calibrated ({panel_label}); the Gaia zero point is informational")),
            "{warnings:?}"
        );
    }

    fn cal_tan_cards() -> Vec<(&'static str, String)> {
        let deg = 0.0312 / 3600.0;
        vec![
            ("CTYPE1", "'RA---TAN'".into()),
            ("CTYPE2", "'DEC--TAN'".into()),
            ("CRPIX1", "32.5".into()),
            ("CRPIX2", "32.5".into()),
            ("CRVAL1", "150.0".into()),
            ("CRVAL2", "2.0".into()),
            ("CD1_1", format!("{:.12E}", -deg)),
            ("CD1_2", "0.0".into()),
            ("CD2_1", "0.0".into()),
            ("CD2_2", format!("{:.12E}", deg)),
        ]
    }

    #[test]
    fn catalogue_tools_on_a_tan_pv_header_warn_that_the_pv_distortion_is_not_applied() {
        use crate::infra::wcs_source::test_fixtures::PV_DISTORTION_CARDS;
        const PV_WARNING: &str = "PV distortion not applied: PV1_0, PV1_1, PV1_2, PV1_4, PV2_0, PV2_2, PV2_10";

        let dir = tempfile::tempdir().unwrap();
        let mut extra: Vec<(&str, &str)> = vec![("DATE-OBS", "2016-01-01T00:00:00")];
        extra.extend(PV_DISTORTION_CARDS.iter().copied());
        let distorted = write_star_field(&dir, "tanpv.fits", &extra);
        let linear = write_star_field(&dir, "tan.fits", &[("DATE-OBS", "2016-01-01T00:00:00")]);
        let wcs = WcsTransform::from_header(&wcs_header(&[])).unwrap();
        let geometry = field_geometry(&wcs, IMAGE_SIZE, IMAGE_SIZE);
        prime_cache(&cone_query_for_field(&geometry, None, None, None), catalog_rows_for_field(&wcs));

        let cone = cone_search_for_path(&distorted, None, None, None).unwrap();
        assert!(warning_texts(&cone).contains(&PV_WARNING.to_string()), "{:?}", warning_texts(&cone));
        let matched = crossmatch_for_path(&distorted, Some(5.0), Some(50), Some(2.0), None, Some(false), None).unwrap();
        assert!(warning_texts(&matched).contains(&PV_WARNING.to_string()), "{:?}", warning_texts(&matched));
        assert_eq!(matched["matches"].as_array().unwrap().len(), 5, "the linear TAN still matches the field");

        let plain = crossmatch_for_path(&linear, Some(5.0), Some(50), Some(2.0), None, Some(false), None).unwrap();
        assert!(!warning_texts(&plain).iter().any(|w| w.starts_with("PV distortion")), "{:?}", warning_texts(&plain));
    }

    fn star_field_at(dir: &tempfile::TempDir, name: &str, cards: &[(&str, &str)]) -> (String, WcsTransform, ConeQuery) {
        let path = write_star_field(dir, name, cards);
        let wcs = WcsTransform::from_header(&wcs_header(cards)).unwrap();
        let query = cone_query_for_field(&field_geometry(&wcs, IMAGE_SIZE, IMAGE_SIZE), None, None, None);
        (path, wcs, query)
    }

    fn zp_status_by_id(out: &Value) -> std::collections::BTreeMap<String, Value> {
        out["matches"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| (m["row"]["id"].as_str().unwrap().to_string(), m["zp_status"].clone()))
            .collect()
    }

    fn status_by_id(expected: &[(&str, Value)]) -> std::collections::BTreeMap<String, Value> {
        expected.iter().map(|(id, status)| (id.to_string(), status.clone())).collect()
    }

    #[test]
    fn crossmatch_warns_when_the_gaia_list_is_cut_at_the_row_cap() {
        let dir = tempfile::tempdir().unwrap();
        let cards = [("CRVAL1", "152.0"), ("CRVAL2", "4.0"), ("DATE-OBS", "2016-01-01T00:00:00")];
        let (path, wcs, query) = star_field_at(&dir, "capped.fits", &cards);
        assert_eq!(query.max_rows, DEFAULT_MAX_ROWS);
        let mut rows = catalog_rows_for_field(&wcs);
        let template = rows[0].clone();
        rows.extend((rows.len()..DEFAULT_MAX_ROWS).map(|i| {
            let dec = 4.2 + i as f64 * 1e-5;
            CatalogRow { id: format!("faint{i}"), dec, dec_epoch: dec, g: Some(20.0), ..template.clone() }
        }));
        prime_cache(&query, rows);

        let capped = crossmatch_for_path(&path, Some(5.0), Some(50), Some(2.0), None, Some(false), None).unwrap();
        assert_eq!(capped["n_catalog"], DEFAULT_MAX_ROWS);
        assert_eq!(capped["matches"].as_array().unwrap().len(), 5);
        let warnings = warning_texts(&capped);
        assert!(
            warnings.contains(
                &"VizieR row cap of 5000 reached: the Gaia list holds only the brightest stars in G within the cone, so fainter detections find no partner"
                    .to_string()
            ),
            "{warnings:?}"
        );

        let (whole_path, whole_wcs, whole_query) = star_field_at(&dir, "whole.fits", &[("DATE-OBS", "2016-01-01T00:00:00")]);
        prime_cache(&whole_query, catalog_rows_for_field(&whole_wcs));
        let whole = crossmatch_for_path(&whole_path, Some(5.0), Some(50), Some(2.0), None, Some(false), None).unwrap();
        let warnings = warning_texts(&whole);
        assert!(!warnings.iter().any(|w| w.starts_with("VizieR row cap") || w.starts_with("Gaia cone limited")), "{warnings:?}");
    }

    #[test]
    fn crossmatch_warns_when_the_field_is_wider_than_the_largest_gaia_cone() {
        let dir = tempfile::tempdir().unwrap();
        let cards = [
            ("CRVAL1", "153.0"),
            ("CRVAL2", "5.0"),
            ("CD1_1", "-8.5e-2"),
            ("CD2_2", "8.5e-2"),
            ("DATE-OBS", "2016-01-01T00:00:00"),
        ];
        let (path, wcs, query) = star_field_at(&dir, "wide.fits", &cards);
        assert_eq!(query.radius_deg, MAX_CONE_RADIUS_DEG, "half the 15.4 deg diagonal does not fit the cone");
        prime_cache(&query, catalog_rows_for_field(&wcs));

        let out = crossmatch_for_path(&path, Some(5.0), Some(50), Some(2.0), None, Some(false), None).unwrap();
        let warnings = warning_texts(&out);
        assert!(
            warnings.contains(
                &"Gaia cone limited to 5 deg: the field reaches 7.7 deg from its centre, so detections beyond the cone find no partner"
                    .to_string()
            ),
            "{warnings:?}"
        );
    }

    #[test]
    fn crossmatch_tells_for_each_match_how_it_entered_the_zero_point() {
        let dir = tempfile::tempdir().unwrap();
        let cards = [("CRVAL1", "154.0"), ("CRVAL2", "6.0"), ("DATE-OBS", "2016-01-01T00:00:00"), ("SATURATE", "4000")];
        let (path, wcs, query) = star_field_at(&dir, "status.fits", &cards);
        let mut rows = catalog_rows_for_field(&wcs);
        for (row, offset) in rows.iter_mut().zip([0.0, 0.0, 0.02, -0.02, 1.5]) {
            row.g = row.g.map(|g| g + offset);
        }
        prime_cache(&query, rows);

        let out = crossmatch_for_path(&path, Some(5.0), Some(50), Some(2.0), None, Some(false), None).unwrap();
        let zp = &out["zero_point"];
        assert_eq!((zp["n_used"].as_u64(), zp["n_rejected"].as_u64()), (Some(3), Some(1)), "{zp:?}");
        assert_eq!(
            zp_status_by_id(&out),
            status_by_id(&[
                ("star0", json!("saturated")),
                ("star1", json!("used")),
                ("star2", json!("used")),
                ("star3", json!("used")),
                ("star4", json!("clipped")),
            ]),
            "the plot must draw the sets of the fit: the saturated star sits on the line and was never fitted"
        );

        let no_magnitudes = crossmatch_for_path(&path, Some(5.0), Some(50), Some(2.0), Some("RP".into()), Some(false), None).unwrap();
        assert!(no_magnitudes["zero_point"].is_null());
        assert_eq!(
            zp_status_by_id(&no_magnitudes),
            status_by_id(&[
                ("star0", json!("saturated")),
                ("star1", Value::Null),
                ("star2", Value::Null),
                ("star3", Value::Null),
                ("star4", Value::Null),
            ]),
            "a match without a magnitude in the band is no zero-point sample"
        );
    }

    #[test]
    fn crossmatch_marks_matches_without_a_colour_as_left_out_of_the_colour_fit() {
        let dir = tempfile::tempdir().unwrap();
        let cards = [("CRVAL1", "155.0"), ("CRVAL2", "7.0"), ("DATE-OBS", "2016-01-01T00:00:00")];
        let (path, wcs, query) = star_field_at(&dir, "colour.fits", &cards);
        let mut rows = catalog_rows_for_field(&wcs);
        let colours = [Some(0.4), Some(0.8), Some(1.2), Some(1.6), None];
        let scatter = [0.01, -0.01, -0.01, 0.01, 0.0];
        for ((row, colour), noise) in rows.iter_mut().zip(colours).zip(scatter) {
            row.bp_rp = colour;
            row.g = row.g.map(|g| g + 0.1 * colour.unwrap_or(0.0) + noise);
        }
        prime_cache(&query, rows);

        let out = crossmatch_for_path(&path, Some(5.0), Some(50), Some(2.0), None, Some(true), None).unwrap();
        let zp = &out["zero_point"];
        assert_eq!(zp["colour_term_used"], true, "{zp:?}");
        assert_eq!(
            (zp["n_used"].as_u64(), zp["n_rejected"].as_u64(), zp["n_without_colour"].as_u64()),
            (Some(4), Some(0), Some(1)),
            "{zp:?}"
        );
        assert!((zp["colour_coeff"].as_f64().unwrap() - 0.1).abs() < 0.01, "{zp:?}");
        assert_eq!(
            zp_status_by_id(&out),
            status_by_id(&[
                ("star0", json!("used")),
                ("star1", json!("used")),
                ("star2", json!("used")),
                ("star3", json!("used")),
                ("star4", json!("no_colour")),
            ])
        );
    }

    #[test]
    fn crossmatch_states_the_aperture_behind_the_zero_point() {
        let dir = tempfile::tempdir().unwrap();
        let (path, wcs, query) = star_field_at(&dir, "aperture.fits", &[("DATE-OBS", "2016-01-01T00:00:00")]);
        prime_cache(&query, catalog_rows_for_field(&wcs));
        let run = |aperture_radius: Option<f64>| {
            crossmatch_for_path(&path, Some(5.0), Some(50), Some(2.0), None, Some(false), aperture_radius).unwrap()
        };
        let source_radii = |out: &Value| -> Vec<f64> {
            out["sources"].as_array().unwrap().iter().map(|s| s["aperture_radius"].as_f64().unwrap()).collect()
        };

        let auto = run(None);
        assert_eq!(auto["aperture"]["kind"], "auto", "the result must say which aperture the zero point was measured in: {:?}", auto["aperture"]);
        assert_eq!(auto["aperture"]["fwhm_factor"], 1.5);
        for m in auto["matches"].as_array().unwrap() {
            let radius = m["star"]["aperture_radius"].as_f64().unwrap();
            assert!(m["star"]["fwhm"].is_number(), "every star of this field has a measurable FWHM: {m:?}");
            assert!(
                (radius - expected_automatic_radius(&m["star"])).abs() < 1e-9,
                "the automatic aperture is 1.5 x FWHM of each star: {m:?}"
            );
        }
        let mut radii: Vec<f64> = auto["matches"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["star"]["aperture_radius"].as_f64().unwrap())
            .collect();
        radii.sort_by(f64::total_cmp);
        assert_eq!(radii.len(), 5);
        assert!(radii[0] > 6.0 && radii[4] < 8.0, "a Gaussian of sigma 2 px has FWHM 4.71 px: {radii:?}");
        assert_eq!(auto["aperture"]["median_radius_px"].as_f64(), Some(radii[2]));
        assert_eq!(auto["aperture"]["min_radius_px"].as_f64(), Some(radii[0]));
        assert_eq!(auto["aperture"]["max_radius_px"].as_f64(), Some(radii[4]));

        let six = run(Some(6.0));
        assert_eq!(six["aperture"], json!({"kind": "fixed", "radius_px": 6.0}));
        assert!(source_radii(&six).iter().all(|r| *r == 6.0), "{:?}", source_radii(&six));
        let four = run(Some(4.0));
        assert_eq!(four["aperture"], json!({"kind": "fixed", "radius_px": 4.0}));
        let shift = six["zero_point"]["zp"].as_f64().unwrap() - four["zero_point"]["zp"].as_f64().unwrap();
        let expected_shift = 2.5 * ((1.0 - (-4.5f64).exp()) / (1.0 - (-2.0f64).exp())).log10();
        assert!(
            (shift - expected_shift).abs() < 0.02,
            "a Gaussian of sigma 2 px holds 98.9% of its flux within 6 px and 86.5% within 4 px: zero point shift {shift} vs {expected_shift}"
        );

        let clamped = run(Some(0.5));
        assert_eq!(clamped["aperture"], json!({"kind": "fixed", "radius_px": 2.0}), "the radius that was used, not the one that was asked");
        assert!(source_radii(&clamped).iter().all(|r| *r == 2.0), "{:?}", source_radii(&clamped));
    }

    const FALLBACK_APERTURE_RADIUS: f64 = 6.0;
    const FLAT_BLOCK: (usize, usize) = (60, 60);
    const FLAT_BLOCK_EXCESS: f32 = 500.0;

    fn expected_automatic_radius(star: &Value) -> f64 {
        match star["fwhm"].as_f64() {
            Some(fwhm) => (AUTO_APERTURE_FWHM_FACTOR * fwhm).clamp(MIN_APERTURE_RADIUS, MAX_APERTURE_RADIUS),
            None => FALLBACK_APERTURE_RADIUS,
        }
    }

    #[test]
    fn a_source_whose_fwhm_cannot_be_measured_has_no_fwhm_and_the_fallback_aperture() {
        let dir = tempfile::tempdir().unwrap();
        let cards = [("CRVAL1", "156.0"), ("CRVAL2", "8.0"), ("DATE-OBS", "2016-01-01T00:00:00")];
        let mut image = star_field();
        let (x, y) = FLAT_BLOCK;
        image.slice_mut(ndarray::s![y - 1..=y + 1, x - 1..=x + 1]).mapv_inplace(|v| v + FLAT_BLOCK_EXCESS);
        let path = dir.path().join("block.fits");
        write_fits_mono(path.to_str().unwrap(), &image, Some(&wcs_header(&cards))).unwrap();
        let wcs = WcsTransform::from_header(&wcs_header(&cards)).unwrap();
        let query = cone_query_for_field(&field_geometry(&wcs, IMAGE_SIZE, IMAGE_SIZE), None, None, None);
        let mut rows = catalog_rows_for_field(&wcs);
        let sky = wcs.pixel_to_world(x as f64, y as f64);
        let block_flux = 9.0 * f64::from(FLAT_BLOCK_EXCESS);
        rows.push(CatalogRow {
            id: "block".into(),
            ra: sky.ra,
            dec: sky.dec,
            ra_epoch: sky.ra,
            dec_epoch: sky.dec,
            g: Some(TEST_ZERO_POINT - 2.5 * block_flux.log10()),
            ..rows[0].clone()
        });
        prime_cache(&query, rows);

        let out = crossmatch_for_path(path.to_str().unwrap(), Some(5.0), Some(50), Some(2.0), None, Some(false), None).unwrap();
        let matches = out["matches"].as_array().unwrap();
        assert_eq!(matches.len(), 6, "{matches:?}");
        for m in matches {
            let radius = m["star"]["aperture_radius"].as_f64().unwrap();
            assert!((radius - expected_automatic_radius(&m["star"])).abs() < 1e-9, "{m:?}");
        }
        assert_eq!(matches.iter().filter(|m| m["star"]["fwhm"].is_number()).count(), 5, "{matches:?}");
        let block = &matches.iter().find(|m| m["row"]["id"] == "block").expect("the block is matched")["star"];
        assert!(block["fwhm"].is_null(), "a flat block has no FWHM to measure: {block:?}");
        assert_eq!(block["aperture_radius"], FALLBACK_APERTURE_RADIUS);
        assert!((block["flux"].as_f64().unwrap() - block_flux).abs() < 1e-6 * block_flux, "{block:?}");
        let csv = build_csv(CSV_KIND_SOURCES, std::slice::from_ref(block)).unwrap();
        let cells: Vec<&str> = csv.split(CSV_LINE_END).nth(1).unwrap().split(',').collect();
        assert_eq!(cells[7], "", "the fwhm cell of {csv}");
        assert_ne!(cells[8], "", "the snr cell of {csv}");
    }

    #[test]
    fn cone_search_warns_when_the_cone_is_limited_to_five_degrees() {
        let dir = tempfile::tempdir().unwrap();
        let wide_cards = [
            ("CRVAL1", "161.0"),
            ("CRVAL2", "13.0"),
            ("CD1_1", "-8.5e-2"),
            ("CD2_2", "8.5e-2"),
            ("DATE-OBS", "2016-01-01T00:00:00"),
        ];
        let (wide_path, wide_wcs, wide_query) = star_field_at(&dir, "wide_cone.fits", &wide_cards);
        prime_cache(&wide_query, catalog_rows_for_field(&wide_wcs));
        let wide = cone_search_for_path(&wide_path, None, None, None).unwrap();
        assert!(
            warning_texts(&wide)
                .contains(&"Gaia cone limited to 5 deg: 7.7 deg was needed, so rows beyond the cone are not listed".to_string()),
            "{:?}",
            warning_texts(&wide)
        );

        let small_cards = [("CRVAL1", "157.0"), ("CRVAL2", "9.0"), ("DATE-OBS", "2016-01-01T00:00:00")];
        let (small_path, small_wcs, _) = star_field_at(&dir, "small_cone.fits", &small_cards);
        let geometry = field_geometry(&small_wcs, IMAGE_SIZE, IMAGE_SIZE);
        prime_cache(&cone_query_for_field(&geometry, Some(400.0), None, None), catalog_rows_for_field(&small_wcs));
        let asked = cone_search_for_path(&small_path, Some(400.0), None, None).unwrap();
        assert!(
            warning_texts(&asked)
                .contains(&"Gaia cone limited to 5 deg: 6.7 deg was needed, so rows beyond the cone are not listed".to_string()),
            "{:?}",
            warning_texts(&asked)
        );
        assert_eq!(asked["radius_arcmin"], 300.0);
    }

    #[test]
    fn the_matches_and_sources_csv_carry_the_aperture_the_saturation_flag_and_the_zero_point_status() {
        let sources = vec![json!({"x": 3.0, "y": 4.0, "ra": 150.1, "dec": 2.1, "flux": 10.0, "mag_inst": -2.5, "mag_ab": null, "fwhm": 4.1, "snr": 5.0, "saturated": true, "aperture_radius": 6.0})];
        let csv = build_csv(CSV_KIND_SOURCES, &sources).unwrap();
        let lines: Vec<&str> = csv.split(CSV_LINE_END).collect();
        assert_eq!(lines[0], "x,y,ra,dec,flux,mag_inst,mag_ab,fwhm,snr,saturated,aperture_radius");
        assert_eq!(lines[1], "3,4,150.1,2.1,10,-2.5,,4.1,5,true,6");

        let star = json!({"x": 30.0, "y": 30.0, "ra": 150.0, "dec": 2.0, "flux": 100.0, "mag_inst": -5.0, "mag_ab": null, "fwhm": 4.0, "snr": 50.0, "saturated": false, "aperture_radius": 6.0});
        let row = json!({"id": "gaia1", "ra": 150.0001, "dec": 2.0001, "g": 20.0, "bp": null, "rp": null, "bp_rp": 0.8});
        let mut saturated_star = star.clone();
        saturated_star["saturated"] = json!(true);
        let mut old_caller_star = star.clone();
        old_caller_star.as_object_mut().unwrap().retain(|key, _| key != "saturated" && key != "aperture_radius");
        let matched = vec![
            json!({"star": star, "row": row, "sep_arcsec": 0.3, "d_ra_arcsec": 0.2, "d_dec_arcsec": -0.1, "zp_status": "used"}),
            json!({"star": saturated_star, "row": row, "sep_arcsec": 0.3, "d_ra_arcsec": 0.2, "d_dec_arcsec": -0.1, "zp_status": null}),
            json!({"star": old_caller_star, "row": row, "sep_arcsec": 0.3, "d_ra_arcsec": 0.2, "d_dec_arcsec": -0.1}),
        ];
        let csv = build_csv(CSV_KIND_MATCHES, &matched).unwrap();
        let lines: Vec<&str> = csv.split(CSV_LINE_END).collect();
        assert_eq!(lines[0], MATCHES_CSV_HEADER);
        assert_eq!(lines[1], "gaia1,30,30,150,2,100,-5,,4,50,150.0001,2.0001,20,,,0.8,0.3,0.2,-0.1,false,6,used");
        assert!(lines[2].ends_with(",-0.1,true,6,"), "{}", lines[2]);
        assert!(lines[3].ends_with(",-0.1,,,"), "{}", lines[3]);
        assert_eq!(lines.len(), 5);
    }

    #[test]
    fn crossmatch_lists_the_warnings_of_the_header_calibration_once() {
        const PIXAR_SR_WARNING: &str = "PIXAR_SR missing; pixel area derived from the WCS pixel scale";
        let dir = tempfile::tempdir().unwrap();
        let cards = [("CRVAL1", "162.0"), ("CRVAL2", "14.0"), ("BUNIT", "MJy/sr"), ("DATE-OBS", "2016-01-01T00:00:00")];
        let (path, wcs, query) = star_field_at(&dir, "mjysr.fits", &cards);
        prime_cache(&query, catalog_rows_for_field(&wcs));
        let out = crossmatch_for_path(&path, Some(5.0), Some(50), Some(2.0), None, Some(false), None).unwrap();
        assert_eq!(out["photcal_present"], true);
        let warnings = warning_texts(&out);
        assert_eq!(warnings.iter().filter(|w| w.starts_with(PIXAR_SR_WARNING)).count(), 1, "{warnings:?}");

        let lhe_cards = [
            ("CRVAL1", "162.0"),
            ("CRVAL2", "14.0"),
            ("BUNIT", "MJy/sr"),
            ("DATE-OBS", "2016-01-01T00:00:00"),
            ("ABPROC", "lhe"),
        ];
        let (lhe_path, lhe_wcs, lhe_query) = star_field_at(&dir, "mjysr_lhe.fits", &lhe_cards);
        prime_cache(&lhe_query, catalog_rows_for_field(&lhe_wcs));
        let lhe = crossmatch_for_path(&lhe_path, Some(5.0), Some(50), Some(2.0), None, Some(false), None).unwrap();
        assert_eq!(lhe["photcal_present"], false);
        let warnings = warning_texts(&lhe);
        assert!(!warnings.iter().any(|w| w.starts_with(PIXAR_SR_WARNING)), "{warnings:?}");
        assert!(warnings.iter().any(|w| w.contains("header flux calibration ignored: lhe changed")), "{warnings:?}");
    }

    fn default_run_args() -> CrossMatchArgs {
        CrossMatchArgs {
            sigma: Some(5.0),
            max_stars: Some(50),
            radius_arcsec: Some(2.0),
            colour_term: Some(false),
            ..Default::default()
        }
    }

    #[test]
    fn crossmatch_says_which_gaia_list_it_used() {
        let dir = tempfile::tempdir().unwrap();
        let cards = [("CRVAL1", "158.0"), ("CRVAL2", "10.0"), ("DATE-OBS", "2016-01-01T00:00:00")];
        let (path, wcs, query) = star_field_at(&dir, "which_list.fits", &cards);
        let half_diagonal = field_geometry(&wcs, IMAGE_SIZE, IMAGE_SIZE).diagonal_arcmin / 2.0;
        assert!((half_diagonal - 1.5085).abs() < 1e-4, "{half_diagonal}");
        prime_cache(&query, catalog_rows_for_field(&wcs));
        let out = crossmatch_for_path(&path, Some(5.0), Some(50), Some(2.0), None, Some(false), None).unwrap();

        let info = &out["catalog_query"];
        assert!((info["radius_arcmin"].as_f64().unwrap() - half_diagonal).abs() < 1e-9, "{info:?}");
        assert!((info["field_radius_arcmin"].as_f64().unwrap() - half_diagonal).abs() < 1e-9, "{info:?}");
        assert!(info["mag_limit"].is_null(), "{info:?}");
        assert_eq!(info["max_rows"], 5000);
        assert_eq!(info["row_cap_reached"], false);
        assert_eq!(info["cone_smaller_than_field"], false);
        assert_eq!(out["catalog_table"], "I/355/gaiadr3");
        assert_eq!(out["mag_system"], "vega");
        assert_eq!(out["detection_sigma"], 5.0);
        assert_eq!(out["max_stars"], 50);

        prime_cache(&query, catalog_rows_for_field(&wcs));
        let through_args = crossmatch_with(&path, &default_run_args()).unwrap();
        for key in ["zero_point", "matches", "astrometry", "n_catalog", RES_WARNINGS] {
            assert_eq!(out[key], through_args[key], "{key}");
        }
    }

    #[test]
    fn crossmatch_asks_for_the_cone_and_the_g_limit_it_is_given() {
        let dir = tempfile::tempdir().unwrap();
        let cards = [("CRVAL1", "159.0"), ("CRVAL2", "11.0"), ("DATE-OBS", "2016-01-01T00:00:00")];
        let (path, wcs, _) = star_field_at(&dir, "limited.fits", &cards);
        let geometry = field_geometry(&wcs, IMAGE_SIZE, IMAGE_SIZE);
        let limited = cone_query_for_field(&geometry, Some(1.0), Some(13.8), Some(200));
        let brighter: Vec<CatalogRow> =
            catalog_rows_for_field(&wcs).into_iter().filter(|row| row.g.is_some_and(|g| g < 13.8)).collect();
        assert_eq!(brighter.len(), 3);
        let args = CrossMatchArgs {
            cone_radius_arcmin: Some(1.0),
            mag_limit: Some(13.8),
            max_rows: Some(200),
            ..default_run_args()
        };

        prime_cache(&limited, brighter.clone());
        let out = crossmatch_with(&path, &args).unwrap();
        assert_eq!(out["n_catalog"], 3);
        assert_eq!(out["catalog_source"], "memory");
        let mut ids: Vec<&str> = out["matches"].as_array().unwrap().iter().map(|m| m["row"]["id"].as_str().unwrap()).collect();
        ids.sort_unstable();
        assert_eq!(ids, ["star0", "star1", "star2"]);
        let info = &out["catalog_query"];
        assert!((info["radius_arcmin"].as_f64().unwrap() - 1.0).abs() < 1e-12, "{info:?}");
        assert!((info["field_radius_arcmin"].as_f64().unwrap() - 1.5085).abs() < 1e-3, "{info:?}");
        assert_eq!(info["mag_limit"], 13.8);
        assert_eq!(info["max_rows"], 200);
        assert_eq!(info["row_cap_reached"], false);
        assert_eq!(info["cone_smaller_than_field"], true);
        let warnings = warning_texts(&out);
        assert!(
            warnings.contains(
                &"Gaia cone of 1.0 arcmin is smaller than the field, which reaches 1.5 arcmin from its centre: detections beyond the cone find no partner"
                    .to_string()
            ),
            "{warnings:?}"
        );
        assert!(!warnings.iter().any(|w| w.starts_with("Gaia cone limited")), "{warnings:?}");

        prime_cache(&limited, brighter);
        let cone = cone_search_for_path(&path, Some(1.0), Some(13.8), Some(200)).unwrap();
        assert_eq!(cone["n_total"], 3);
        assert_eq!(cone["catalog_source"], "memory");
        assert_eq!(cone["mag_limit"], 13.8);
        assert_eq!(cone["max_rows"], 200);
        assert_eq!(cone["catalog_table"], "I/355/gaiadr3");

        let limit_cards = [("CRVAL1", "160.0"), ("CRVAL2", "12.0"), ("DATE-OBS", "2016-01-01T00:00:00")];
        let (limit_path, limit_wcs, default_query) = star_field_at(&dir, "limits.fits", &limit_cards);
        let half_diagonal = field_geometry(&limit_wcs, IMAGE_SIZE, IMAGE_SIZE).diagonal_arcmin / 2.0;
        for (cone_radius_arcmin, mag_limit, max_rows) in [
            (Some(f64::NAN), None, None),
            (Some(0.0), None, None),
            (Some(-3.0), None, None),
            (None, None, Some(0)),
            (None, Some(f64::INFINITY), None),
        ] {
            prime_cache(&default_query, catalog_rows_for_field(&limit_wcs));
            let out = crossmatch_with(&limit_path, &CrossMatchArgs { cone_radius_arcmin, mag_limit, max_rows, ..default_run_args() }).unwrap();
            let info = &out["catalog_query"];
            let case = format!("{cone_radius_arcmin:?} {mag_limit:?} {max_rows:?}");
            assert_eq!(out["catalog_source"], "memory", "{case}");
            assert!((info["radius_arcmin"].as_f64().unwrap() - half_diagonal).abs() < 1e-9, "{case}: {info:?}");
            assert!(info["mag_limit"].is_null(), "{case}: {info:?}");
            assert_eq!(info["max_rows"], 5000, "{case}");
            assert_eq!(info["cone_smaller_than_field"], false, "{case}");
        }
    }

    #[test]
    fn a_catalogue_csv_starts_with_the_header_lines_it_is_given() {
        let items = vec![json!({"x": 1.5, "y": 2.0, "ra": 150.0, "dec": 2.0, "flux": 1234.5, "mag_inst": -7.73, "mag_ab": 17.27, "fwhm": 4.7, "snr": 120.0, "saturated": false, "aperture_radius": 7.05})];
        let header_lines = vec!["# software: AstroBurst v0.8.0".to_string(), "# unit x: px".to_string()];
        let plain = build_csv(CSV_KIND_SOURCES, &items).unwrap();
        let csv = build_csv_with_header(CSV_KIND_SOURCES, &items, &header_lines).unwrap();
        assert_eq!(csv, format!("# software: AstroBurst v0.8.0\r\n# unit x: px\r\n{plain}"));
        assert_eq!(build_csv_with_header(CSV_KIND_SOURCES, &items, &[]).unwrap(), plain);

        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("sources.csv");
        let n = write_csv_with_header(out.to_str().unwrap(), CSV_KIND_SOURCES, &items, &header_lines).unwrap();
        assert_eq!(n, 1);
        assert_eq!(std::fs::read_to_string(&out).unwrap(), csv);

        let err = build_csv_with_header(CSV_KIND_SOURCES, &items, &["software: x".to_string()]).unwrap_err().to_string();
        assert!(err.contains("header line 1 must start with '#'"), "{err}");
        let err = build_csv_with_header(CSV_KIND_SOURCES, &items, &["# a".to_string(), "# b\nc".to_string()])
            .unwrap_err()
            .to_string();
        assert!(err.contains("header line 2"), "{err}");
        let err = build_csv_with_header(CSV_KIND_SOURCES, &items, &["# a\r".to_string()]).unwrap_err().to_string();
        assert!(err.contains("header line 1"), "{err}");
    }
}
