use std::path::Path;
use std::sync::{Arc, Condvar, LazyLock, Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::core::astrometry::catalog_disk;
use crate::core::astrometry::gaia_tie::GaiaRow;
use crate::core::astrometry::spectral::mid_exposure_jd;
use crate::core::astrometry::time::JD_J2000;
use crate::core::astrometry::wcs::angular_separation;
#[cfg(feature = "vizier")]
use crate::infra::net::http::{
    host_and_port, net_advice, net_kind, net_predicate, status_failure_text, NetKind, RedirectRule,
};
use crate::math::exact_median_f64;
use crate::types::constants::MAD_TO_SIGMA;
use crate::types::header::HduHeader;

pub const GAIA_REFERENCE_EPOCH_YEAR: f64 = 2016.0;
pub const DEFAULT_MAX_ROWS: usize = 5000;
pub const CATALOG_CACHE_CAPACITY: usize = 16;
pub const TIE_CACHE_CAPACITY: usize = 8;
pub const ZERO_POINT_CLIP_SIGMA: f64 = 3.0;
pub const ZERO_POINT_CLIP_ITERATIONS: usize = 5;
pub const GAIA_VIZIER_TABLE: &str = "I/355/gaiadr3";
pub const GAIA_TSV_COLUMNS: &str = "Source,RA_ICRS,DE_ICRS,pmRA,pmDE,Plx,Gmag,BPmag,RPmag,BP-RP";
pub const GAIA_TIE_TSV_COLUMNS: &str = "Source,RA_ICRS,DE_ICRS,e_RA_ICRS,e_DE_ICRS,pmRA,e_pmRA,pmDE,e_pmDE,Plx,e_Plx,RApmRAcor,DEpmDEcor,RUWE,sepsi,Solved,Dup,IPDfmp,Gmag,BP-RP";
pub const VIZIER_ASU_TSV_URL: &str = "https://vizier.cds.unistra.fr/viz-bin/asu-tsv";
pub const VIZIER_MIRROR_ASU_TSV_URL: &str = "https://vizier.cfa.harvard.edu/viz-bin/asu-tsv";
pub const VIZIER_MIRROR_HOST: &str = "vizier.cfa.harvard.edu";
pub const VIZIER_TIMEOUT_SECS: u64 = 30;
pub const VIZIER_TIE_TIMEOUT_SECS: u64 = 150;
pub const MIN_CONE_RADIUS_DEG: f64 = 0.001;
pub const MAX_CONE_RADIUS_DEG: f64 = 5.0;
pub const ENV_VIZIER_URL: &str = "ASTROBURST_VIZIER_URL";
pub const SPCC_GAIA_MAG_LIMIT: f64 = 17.0;
pub const SPCC_GAIA_MAX_ROWS: usize = 500;
pub const SPCC_MIN_CONE_RADIUS_DEG: f64 = 0.01;
pub const GAIA_MATCH_MAG_LIMIT: f64 = 17.0;
pub const GAIA_MATCH_FALLBACK_ROWS: usize = 500;

const MIN_FIT_SAMPLES_WITH_COLOUR: usize = 3;
const DAYS_PER_JULIAN_YEAR: f64 = 365.25;
const MAS_PER_DEGREE: f64 = 3_600_000.0;
const ARCSEC_PER_DEGREE: f64 = 3600.0;
const CACHE_POSITION_QUANTUM_DEG: f64 = 1e-4;
const CACHE_MAG_QUANTUM: f64 = 1e-2;
const SIGMA_FLOOR_MAG: f64 = 1e-6;
const DEGENERATE_COLOUR_SPREAD: f64 = 1e-10;
const ANSWERING_HOSTS_CAPACITY: usize = 64;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CatalogRow {
    pub id: String,
    pub ra: f64,
    pub dec: f64,
    pub ra_epoch: f64,
    pub dec_epoch: f64,
    pub pm_ra_masyr: Option<f64>,
    pub pm_dec_masyr: Option<f64>,
    pub g: Option<f64>,
    pub bp: Option<f64>,
    pub rp: Option<f64>,
    pub bp_rp: Option<f64>,
    pub parallax_mas: Option<f64>,
    #[serde(default)]
    pub teff_k: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ConeQuery {
    pub ra: f64,
    pub dec: f64,
    pub radius_deg: f64,
    pub mag_limit: Option<f64>,
    pub max_rows: usize,
}

#[cfg(test)]
impl ConeQuery {
    pub fn new(ra: f64, dec: f64, radius_deg: f64) -> Self {
        Self {
            ra,
            dec,
            radius_deg,
            mag_limit: None,
            max_rows: DEFAULT_MAX_ROWS,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CatalogSource {
    Network,
    Memory,
    Disk,
}

#[derive(Debug, Clone)]
pub struct CatalogHit {
    pub rows: Arc<Vec<CatalogRow>>,
    pub source: CatalogSource,
}

impl CatalogSource {
    pub fn name(self) -> &'static str {
        match self {
            CatalogSource::Network => "network",
            CatalogSource::Memory => "memory",
            CatalogSource::Disk => "disk",
        }
    }
}

impl CatalogHit {
    pub fn source_name(&self) -> &'static str {
        self.source.name()
    }
}

#[derive(Debug, Clone)]
pub struct TieHit {
    pub rows: Arc<Vec<GaiaRow>>,
    pub source: CatalogSource,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct CrossMatch {
    pub star_index: usize,
    pub row_index: usize,
    pub sep_arcsec: f64,
    pub d_ra_arcsec: f64,
    pub d_dec_arcsec: f64,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ZeroPointStatus {
    Used,
    Clipped,
    Saturated,
    NoColour,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ZeroPointFit {
    pub zp: f64,
    pub zp_err: Option<f64>,
    pub colour_coeff: Option<f64>,
    pub rms: f64,
    pub n_used: usize,
    pub n_rejected: usize,
    pub n_without_colour: usize,
    pub band: String,
    pub colour_term_used: bool,
    #[serde(skip)]
    pub sample_status: Vec<Option<ZeroPointStatus>>,
}

struct ColumnMap {
    ra: usize,
    dec: usize,
    id: Option<usize>,
    pm_ra: Option<usize>,
    pm_dec: Option<usize>,
    parallax: Option<usize>,
    g: Option<usize>,
    bp: Option<usize>,
    rp: Option<usize>,
    bp_rp: Option<usize>,
}

fn split_fields(line: &str) -> Vec<&str> {
    line.split('\t').map(str::trim).collect()
}

fn is_rule_line(fields: &[&str]) -> bool {
    !fields.is_empty() && fields.iter().all(|f| !f.is_empty() && f.chars().all(|c| c == '-'))
}

fn column_map(fields: &[&str]) -> Result<ColumnMap, String> {
    let find = |name: &str| fields.iter().position(|f| *f == name);
    let ra = find("RA_ICRS").ok_or("VizieR header line has no RA_ICRS column")?;
    let dec = find("DE_ICRS").ok_or("VizieR header line has no DE_ICRS column")?;
    Ok(ColumnMap {
        ra,
        dec,
        id: find("Source"),
        pm_ra: find("pmRA"),
        pm_dec: find("pmDE"),
        parallax: find("Plx"),
        g: find("Gmag"),
        bp: find("BPmag"),
        rp: find("RPmag"),
        bp_rp: find("BP-RP"),
    })
}

fn cell_f64(fields: &[&str], col: Option<usize>) -> Option<f64> {
    col.and_then(|c| fields.get(c))
        .and_then(|f| f.parse::<f64>().ok())
        .filter(|v| v.is_finite())
}

fn fallback_id(ra: f64, dec: f64) -> String {
    format!("J{:.5}{:+.5}", ra, dec)
}

fn table_lines(body: &str) -> Result<impl Iterator<Item = &str>, String> {
    let lines = || body.lines().map(|raw| raw.trim_end_matches('\r'));
    if let Some(error) = lines().find_map(|line| line.strip_prefix("#INFO")?.trim_start().strip_prefix("Error=")) {
        return Err(format!(
            "VizieR answered with an error instead of the star list: {}; try again in a few minutes",
            error.trim()
        ));
    }
    Ok(lines().filter(|line| !line.trim().is_empty() && !line.starts_with('#')))
}

pub fn parse_gaia_tsv(body: &str) -> Result<Vec<CatalogRow>, String> {
    let mut columns: Option<ColumnMap> = None;
    let mut rows = Vec::new();
    for line in table_lines(body)? {
        let fields = split_fields(line);
        let Some(map) = &columns else {
            columns = Some(column_map(&fields)?);
            continue;
        };
        if is_rule_line(&fields) {
            continue;
        }
        let (Some(ra), Some(dec)) = (cell_f64(&fields, Some(map.ra)), cell_f64(&fields, Some(map.dec))) else {
            continue;
        };
        if !(0.0..360.0).contains(&ra) || !(-90.0..=90.0).contains(&dec) {
            continue;
        }
        let id = map
            .id
            .and_then(|c| fields.get(c))
            .map(|s| s.to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| fallback_id(ra, dec));
        let bp = cell_f64(&fields, map.bp);
        let rp = cell_f64(&fields, map.rp);
        let bp_rp = cell_f64(&fields, map.bp_rp).or_else(|| match (bp, rp) {
            (Some(b), Some(r)) => Some(b - r),
            _ => None,
        });
        rows.push(CatalogRow {
            id,
            ra,
            dec,
            ra_epoch: ra,
            dec_epoch: dec,
            pm_ra_masyr: cell_f64(&fields, map.pm_ra),
            pm_dec_masyr: cell_f64(&fields, map.pm_dec),
            g: cell_f64(&fields, map.g),
            bp,
            rp,
            bp_rp,
            parallax_mas: cell_f64(&fields, map.parallax),
            teff_k: None,
        });
    }
    Ok(rows)
}

pub fn parse_gaia_tie_tsv(body: &str) -> Result<Vec<GaiaRow>, String> {
    let mut columns: Option<Vec<String>> = None;
    let mut rows = Vec::new();
    for line in table_lines(body)? {
        let fields = split_fields(line);
        let Some(names) = &columns else {
            column_map(&fields)?;
            columns = Some(fields.iter().map(|f| f.to_string()).collect());
            continue;
        };
        if is_rule_line(&fields) {
            continue;
        }
        let col = |name: &str| names.iter().position(|n| n == name);
        let value = |name: &str| cell_f64(&fields, col(name));
        let (Some(ra), Some(dec)) = (value("RA_ICRS"), value("DE_ICRS")) else {
            continue;
        };
        if !(0.0..360.0).contains(&ra) || !(-90.0..=90.0).contains(&dec) {
            continue;
        }
        let id = col("Source")
            .and_then(|c| fields.get(c))
            .map(|s| s.to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| fallback_id(ra, dec));
        rows.push(GaiaRow {
            id,
            ra_deg: ra,
            dec_deg: dec,
            pm_ra_masyr: value("pmRA"),
            pm_dec_masyr: value("pmDE"),
            parallax_mas: value("Plx"),
            e_ra_mas: value("e_RA_ICRS"),
            e_dec_mas: value("e_DE_ICRS"),
            e_pm_ra_masyr: value("e_pmRA"),
            e_pm_dec_masyr: value("e_pmDE"),
            e_parallax_mas: value("e_Plx"),
            ra_pm_ra_corr: value("RApmRAcor"),
            dec_pm_dec_corr: value("DEpmDEcor"),
            ruwe: value("RUWE"),
            solved: value("Solved").filter(|v| (0.0..=255.0).contains(v)).map(|v| v as u8),
            dup: value("Dup").map(|v| v != 0.0),
            ipd_frac_multi_peak: value("IPDfmp"),
            sepsi: value("sepsi"),
            g: value("Gmag"),
            bp_rp: value("BP-RP"),
        });
    }
    Ok(rows)
}

pub fn propagate_epoch(rows: &mut [CatalogRow], epoch_year: f64) {
    propagate_epoch_from(rows, GAIA_REFERENCE_EPOCH_YEAR, epoch_year);
}

pub fn propagate_epoch_from(rows: &mut [CatalogRow], reference_epoch_year: f64, epoch_year: f64) {
    let dt_years = epoch_year - reference_epoch_year;
    for row in rows.iter_mut() {
        row.ra_epoch = row.ra;
        row.dec_epoch = row.dec;
        let (Some(pm_ra), Some(pm_dec)) = (row.pm_ra_masyr, row.pm_dec_masyr) else {
            continue;
        };
        if !pm_ra.is_finite() || !pm_dec.is_finite() || !dt_years.is_finite() {
            continue;
        }
        let cos_dec = row.dec.to_radians().cos();
        let d_ra_deg = if cos_dec.abs() > 1e-12 {
            pm_ra * dt_years / MAS_PER_DEGREE / cos_dec
        } else {
            0.0
        };
        row.ra_epoch = (row.ra + d_ra_deg).rem_euclid(360.0);
        row.dec_epoch = (row.dec + pm_dec * dt_years / MAS_PER_DEGREE).clamp(-90.0, 90.0);
    }
}

pub fn julian_epoch_year(jd: f64) -> f64 {
    2000.0 + (jd - JD_J2000) / DAYS_PER_JULIAN_YEAR
}

pub fn observation_epoch_year(header: &HduHeader) -> Option<f64> {
    mid_exposure_jd(header)
        .map(|(jd, _)| julian_epoch_year(jd))
        .filter(|year| year.is_finite())
}

fn residual_arcsec(star_ra: f64, star_dec: f64, row_ra: f64, row_dec: f64) -> (f64, f64) {
    let mut d_ra = star_ra - row_ra;
    if d_ra > 180.0 {
        d_ra -= 360.0;
    } else if d_ra < -180.0 {
        d_ra += 360.0;
    }
    let cos_dec = ((star_dec + row_dec) / 2.0).to_radians().cos();
    (d_ra * cos_dec * ARCSEC_PER_DEGREE, (star_dec - row_dec) * ARCSEC_PER_DEGREE)
}

pub fn cross_match(stars: &[(f64, f64)], rows: &[CatalogRow], radius_arcsec: f64) -> Vec<CrossMatch> {
    if stars.is_empty() || rows.is_empty() || !(radius_arcsec > 0.0) {
        return Vec::new();
    }
    let radius_deg = radius_arcsec / ARCSEC_PER_DEGREE;
    let mut order: Vec<usize> = (0..rows.len())
        .filter(|&i| rows[i].ra_epoch.is_finite() && rows[i].dec_epoch.is_finite())
        .collect();
    order.sort_by(|&a, &b| rows[a].dec_epoch.total_cmp(&rows[b].dec_epoch));
    let sorted_decs: Vec<f64> = order.iter().map(|&i| rows[i].dec_epoch).collect();

    let mut claims: Vec<CrossMatch> = Vec::new();
    for (star_index, &(ra, dec)) in stars.iter().enumerate() {
        if !ra.is_finite() || !dec.is_finite() {
            continue;
        }
        let start = sorted_decs.partition_point(|&d| d < dec - radius_deg);
        let mut best: Option<CrossMatch> = None;
        for k in start..sorted_decs.len() {
            if sorted_decs[k] > dec + radius_deg {
                break;
            }
            let row_index = order[k];
            let row = &rows[row_index];
            let sep_arcsec = angular_separation(ra, dec, row.ra_epoch, row.dec_epoch) * ARCSEC_PER_DEGREE;
            if sep_arcsec > radius_arcsec || best.as_ref().is_some_and(|b| sep_arcsec >= b.sep_arcsec) {
                continue;
            }
            let (d_ra_arcsec, d_dec_arcsec) = residual_arcsec(ra, dec, row.ra_epoch, row.dec_epoch);
            best = Some(CrossMatch {
                star_index,
                row_index,
                sep_arcsec,
                d_ra_arcsec,
                d_dec_arcsec,
            });
        }
        if let Some(m) = best {
            claims.push(m);
        }
    }

    claims.sort_by(|a, b| a.sep_arcsec.total_cmp(&b.sep_arcsec));
    let mut claimed = vec![false; rows.len()];
    let mut matches: Vec<CrossMatch> = claims
        .into_iter()
        .filter(|m| {
            if claimed[m.row_index] {
                return false;
            }
            claimed[m.row_index] = true;
            true
        })
        .collect();
    matches.sort_by_key(|m| m.star_index);
    matches
}

fn robust_sigma(residuals: &[f64]) -> f64 {
    if residuals.is_empty() {
        return 0.0;
    }
    let centre = exact_median_f64(residuals);
    let deviations: Vec<f64> = residuals.iter().map(|r| (r - centre).abs()).collect();
    let robust = exact_median_f64(&deviations) * MAD_TO_SIGMA;
    if robust > 0.0 {
        return robust;
    }
    if residuals.len() < 2 {
        return 0.0;
    }
    let mean = residuals.iter().sum::<f64>() / residuals.len() as f64;
    let var = residuals.iter().map(|r| (r - mean).powi(2)).sum::<f64>() / (residuals.len() - 1) as f64;
    var.sqrt()
}

fn root_mean_square(residuals: &[f64]) -> f64 {
    if residuals.is_empty() {
        return 0.0;
    }
    (residuals.iter().map(|r| r * r).sum::<f64>() / residuals.len() as f64).sqrt()
}

fn linear_fit(points: &[(f64, f64)]) -> Option<(f64, f64)> {
    let n = points.len() as f64;
    let sx: f64 = points.iter().map(|(_, x)| x).sum();
    let sy: f64 = points.iter().map(|(y, _)| y).sum();
    let sxx: f64 = points.iter().map(|(_, x)| x * x).sum();
    let sxy: f64 = points.iter().map(|(y, x)| x * y).sum();
    let det = n * sxx - sx * sx;
    if !(det > DEGENERATE_COLOUR_SPREAD * (n * sxx).abs().max(f64::MIN_POSITIVE)) {
        return None;
    }
    let slope = (n * sxy - sx * sy) / det;
    let intercept = (sy - slope * sx) / n;
    Some((intercept, slope))
}

fn kept_status(len: usize, kept: &[usize]) -> Vec<Option<ZeroPointStatus>> {
    let mut status = vec![Some(ZeroPointStatus::Clipped); len];
    for &i in kept {
        status[i] = Some(ZeroPointStatus::Used);
    }
    status
}

fn fit_with_colour(points: &[(f64, f64)], band: &str) -> Option<ZeroPointFit> {
    let mut kept: Vec<usize> = (0..points.len()).collect();
    let (mut zp, mut coeff) = linear_fit(points)?;
    for _ in 0..ZERO_POINT_CLIP_ITERATIONS {
        let residuals: Vec<f64> = kept.iter().map(|&i| points[i].0 - zp - coeff * points[i].1).collect();
        let sigma = robust_sigma(&residuals);
        if sigma <= SIGMA_FLOOR_MAG {
            break;
        }
        let limit = ZERO_POINT_CLIP_SIGMA * sigma;
        let filtered: Vec<usize> = kept
            .iter()
            .zip(&residuals)
            .filter(|(_, r)| r.abs() <= limit)
            .map(|(i, _)| *i)
            .collect();
        if filtered.len() == kept.len() || filtered.len() < MIN_FIT_SAMPLES_WITH_COLOUR {
            break;
        }
        let survivors: Vec<(f64, f64)> = filtered.iter().map(|&i| points[i]).collect();
        let Some((next_zp, next_coeff)) = linear_fit(&survivors) else {
            break;
        };
        kept = filtered;
        zp = next_zp;
        coeff = next_coeff;
    }
    let n = kept.len() as f64;
    let residuals: Vec<f64> = kept.iter().map(|&i| points[i].0 - zp - coeff * points[i].1).collect();
    let rms = root_mean_square(&residuals);
    let mean_colour = kept.iter().map(|&i| points[i].1).sum::<f64>() / n;
    let colour_spread: f64 = kept.iter().map(|&i| (points[i].1 - mean_colour).powi(2)).sum();
    let zp_err = (kept.len() > 2)
        .then(|| rms * (n / (n - 2.0)).sqrt() * (1.0 / n + mean_colour * mean_colour / colour_spread).sqrt());
    Some(ZeroPointFit {
        zp,
        zp_err,
        colour_coeff: Some(coeff),
        rms,
        n_used: kept.len(),
        n_rejected: points.len() - kept.len(),
        n_without_colour: 0,
        band: band.to_string(),
        colour_term_used: true,
        sample_status: kept_status(points.len(), &kept),
    })
}

fn fit_median(diffs: &[f64], band: &str) -> Option<ZeroPointFit> {
    if diffs.is_empty() {
        return None;
    }
    let mut kept: Vec<usize> = (0..diffs.len()).collect();
    let mut zp = exact_median_f64(diffs);
    for _ in 0..ZERO_POINT_CLIP_ITERATIONS {
        let residuals: Vec<f64> = kept.iter().map(|&i| diffs[i] - zp).collect();
        let sigma = robust_sigma(&residuals);
        if sigma <= SIGMA_FLOOR_MAG {
            break;
        }
        let limit = ZERO_POINT_CLIP_SIGMA * sigma;
        let before = kept.len();
        kept.retain(|&i| (diffs[i] - zp).abs() <= limit);
        if kept.len() == before {
            break;
        }
        let survivors: Vec<f64> = kept.iter().map(|&i| diffs[i]).collect();
        zp = exact_median_f64(&survivors);
    }
    let residuals: Vec<f64> = kept.iter().map(|&i| diffs[i] - zp).collect();
    let rms = root_mean_square(&residuals);
    let median_over_mean_error = std::f64::consts::FRAC_PI_2.sqrt();
    let zp_err = (kept.len() > 1).then(|| median_over_mean_error * rms / (kept.len() as f64 - 1.0).sqrt());
    Some(ZeroPointFit {
        zp,
        zp_err,
        colour_coeff: None,
        rms,
        n_used: kept.len(),
        n_rejected: diffs.len() - kept.len(),
        n_without_colour: 0,
        band: band.to_string(),
        colour_term_used: false,
        sample_status: kept_status(diffs.len(), &kept),
    })
}

pub fn fit_zero_point(
    mag_inst: &[f64],
    cat_mag: &[f64],
    colour: &[Option<f64>],
    use_colour_term: bool,
    band: &str,
) -> Option<ZeroPointFit> {
    let n = mag_inst.len().min(cat_mag.len());
    let samples: Vec<(usize, f64, Option<f64>)> = (0..n)
        .filter_map(|i| {
            let diff = cat_mag[i] - mag_inst[i];
            diff.is_finite()
                .then(|| (i, diff, colour.get(i).copied().flatten().filter(|c| c.is_finite())))
        })
        .collect();
    let mut status = vec![None; n];
    if use_colour_term {
        let with_colour: Vec<(usize, f64, f64)> = samples.iter().filter_map(|(i, d, c)| c.map(|c| (*i, *d, c))).collect();
        if with_colour.len() >= MIN_FIT_SAMPLES_WITH_COLOUR {
            let points: Vec<(f64, f64)> = with_colour.iter().map(|(_, d, c)| (*d, *c)).collect();
            if let Some(mut fit) = fit_with_colour(&points, band) {
                fit.n_without_colour = samples.len() - with_colour.len();
                for (i, _, c) in &samples {
                    status[*i] = c.is_none().then_some(ZeroPointStatus::NoColour);
                }
                for ((i, _, _), fitted) in with_colour.iter().zip(&fit.sample_status) {
                    status[*i] = *fitted;
                }
                fit.sample_status = status;
                return Some(fit);
            }
        }
    }
    let diffs: Vec<f64> = samples.iter().map(|(_, d, _)| *d).collect();
    let mut fit = fit_median(&diffs, band)?;
    for ((i, _, _), fitted) in samples.iter().zip(&fit.sample_status) {
        status[*i] = *fitted;
    }
    fit.sample_status = status;
    Some(fit)
}

pub type CatalogCacheKey = (i64, i64, i64, Option<i64>, usize);

type ConeEntries<T> = Mutex<Vec<(CatalogCacheKey, Arc<Vec<T>>)>>;

static CATALOG_CACHE: LazyLock<ConeEntries<CatalogRow>> = LazyLock::new(|| Mutex::new(Vec::new()));
static TIE_CACHE: LazyLock<ConeEntries<GaiaRow>> = LazyLock::new(|| Mutex::new(Vec::new()));
static TIE_IN_FLIGHT: LazyLock<(Mutex<Vec<CatalogCacheKey>>, Condvar)> = LazyLock::new(|| (Mutex::new(Vec::new()), Condvar::new()));

struct TieFlight(CatalogCacheKey);

impl TieFlight {
    fn claim(key: CatalogCacheKey) -> Self {
        let (keys, landed) = &*TIE_IN_FLIGHT;
        let mut held = keys.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        while held.contains(&key) {
            held = landed.wait(held).unwrap_or_else(|poisoned| poisoned.into_inner());
        }
        held.push(key);
        Self(key)
    }
}

impl Drop for TieFlight {
    fn drop(&mut self) {
        let (keys, landed) = &*TIE_IN_FLIGHT;
        keys.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).retain(|key| *key != self.0);
        landed.notify_all();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConeKind {
    Photometric,
    Tie,
}

type AnsweringHosts = Mutex<Vec<((ConeKind, CatalogCacheKey), String)>>;

static ANSWERING_HOSTS: LazyLock<AnsweringHosts> = LazyLock::new(|| Mutex::new(Vec::new()));

pub fn note_answering_host(kind: ConeKind, q: &ConeQuery, host: &str) {
    let key = (kind, catalog_cache_key(q));
    let mut hosts = ANSWERING_HOSTS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    hosts.retain(|(known, _)| *known != key);
    while hosts.len() >= ANSWERING_HOSTS_CAPACITY {
        hosts.remove(0);
    }
    hosts.push((key, host.to_string()));
}

fn forget_answering_host(kind: ConeKind, q: &ConeQuery) {
    let key = (kind, catalog_cache_key(q));
    ANSWERING_HOSTS.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).retain(|(known, _)| *known != key);
}

pub fn answering_host(kind: ConeKind, q: &ConeQuery) -> Option<String> {
    let key = (kind, catalog_cache_key(q));
    let hosts = ANSWERING_HOSTS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    hosts.iter().find(|(known, _)| *known == key).map(|(_, host)| host.clone())
}

pub fn is_vizier_mirror(host: &str) -> bool {
    host.eq_ignore_ascii_case(VIZIER_MIRROR_HOST)
}


fn quantize(value: f64, quantum: f64) -> i64 {
    (value / quantum).round() as i64
}

pub fn catalog_cache_key(q: &ConeQuery) -> CatalogCacheKey {
    (
        quantize(q.ra, CACHE_POSITION_QUANTUM_DEG),
        quantize(q.dec, CACHE_POSITION_QUANTUM_DEG),
        quantize(q.radius_deg, CACHE_POSITION_QUANTUM_DEG),
        q.mag_limit.filter(|m| m.is_finite()).map(|m| quantize(m, CACHE_MAG_QUANTUM)),
        q.max_rows,
    )
}

fn remembered<T>(cache: &ConeEntries<T>, key: &CatalogCacheKey) -> Option<Arc<Vec<T>>> {
    let mut cache = cache.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let pos = cache.iter().position(|(k, _)| k == key)?;
    let entry = cache.remove(pos);
    let rows = Arc::clone(&entry.1);
    cache.push(entry);
    Some(rows)
}

fn remember<T>(cache: &ConeEntries<T>, capacity: usize, key: CatalogCacheKey, rows: Vec<T>) -> Arc<Vec<T>> {
    let rows = Arc::new(rows);
    let mut cache = cache.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    cache.retain(|(k, _)| *k != key);
    while cache.len() >= capacity {
        cache.remove(0);
    }
    cache.push((key, Arc::clone(&rows)));
    rows
}

fn cached_rows(key: &CatalogCacheKey) -> Option<Arc<Vec<CatalogRow>>> {
    remembered(&CATALOG_CACHE, key)
}

#[cfg(not(test))]
const CATALOG_MEMORY_CAPACITY: usize = CATALOG_CACHE_CAPACITY;

#[cfg(test)]
const CATALOG_MEMORY_CAPACITY: usize = usize::MAX;

fn store_rows(key: CatalogCacheKey, rows: Vec<CatalogRow>) -> Arc<Vec<CatalogRow>> {
    remember(&CATALOG_CACHE, CATALOG_MEMORY_CAPACITY, key, rows)
}

fn now_unix_s() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

pub fn query_gaia_tie_cached_in<F>(dir: Option<&Path>, q: &ConeQuery, fetch: F) -> Result<TieHit, String>
where
    F: FnOnce(&ConeQuery) -> Result<String, String>,
{
    let key = catalog_cache_key(q);
    if let Some(rows) = remembered(&TIE_CACHE, &key) {
        return Ok(TieHit { rows, source: CatalogSource::Memory });
    }
    let _flight = TieFlight::claim(key);
    if let Some(rows) = remembered(&TIE_CACHE, &key) {
        return Ok(TieHit { rows, source: CatalogSource::Memory });
    }
    if let Some((rows, host)) = dir.and_then(|d| catalog_disk::load_tie_answered(d, &key, parse_gaia_tie_tsv)) {
        if let Some(host) = host {
            note_answering_host(ConeKind::Tie, q, &host);
        }
        return Ok(TieHit { rows: remember(&TIE_CACHE, TIE_CACHE_CAPACITY, key, rows), source: CatalogSource::Disk });
    }
    forget_answering_host(ConeKind::Tie, q);
    let tsv = fetch(q)?;
    let rows = parse_gaia_tie_tsv(&tsv)?;
    if rows.is_empty() {
        return Ok(TieHit { rows: Arc::new(rows), source: CatalogSource::Network });
    }
    if let Some(d) = dir {
        let host = answering_host(ConeKind::Tie, q);
        if let Err(e) = catalog_disk::store_tie_answered(d, &key, q, &tsv, now_unix_s(), host.as_deref()) {
            log::warn!("catalog cache: could not store {} in {} ({})", catalog_disk::tie_file_name(&key), d.display(), e);
        }
    }
    Ok(TieHit { rows: remember(&TIE_CACHE, TIE_CACHE_CAPACITY, key, rows), source: CatalogSource::Network })
}

#[cfg(test)]
pub fn forget_tie_cone(q: &ConeQuery) {
    let key = catalog_cache_key(q);
    TIE_CACHE.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).retain(|(known, _)| *known != key);
}

pub fn query_gaia_cached_in<F>(dir: Option<&Path>, q: &ConeQuery, fetch: F) -> Result<CatalogHit, String>
where
    F: FnOnce(&ConeQuery) -> Result<Vec<CatalogRow>, String>,
{
    let key = catalog_cache_key(q);
    if let Some(rows) = cached_rows(&key) {
        return Ok(CatalogHit { rows, source: CatalogSource::Memory });
    }
    if let Some(entry) = dir.and_then(|d| catalog_disk::load(d, &key)) {
        if let Some(host) = &entry.host {
            note_answering_host(ConeKind::Photometric, q, host);
        }
        return Ok(CatalogHit { rows: store_rows(key, entry.rows), source: CatalogSource::Disk });
    }
    forget_answering_host(ConeKind::Photometric, q);
    let rows = fetch(q)?;
    if rows.is_empty() {
        return Ok(CatalogHit { rows: Arc::new(rows), source: CatalogSource::Network });
    }
    if let Some(d) = dir {
        let host = answering_host(ConeKind::Photometric, q);
        if let Err(e) = catalog_disk::store_answered(d, &key, q, &rows, now_unix_s(), host.as_deref()) {
            log::warn!("catalog cache: could not store {} in {} ({})", catalog_disk::file_name(&key), d.display(), e);
        }
    }
    Ok(CatalogHit { rows: store_rows(key, rows), source: CatalogSource::Network })
}

pub fn query_gaia_cached_with<F>(q: &ConeQuery, fetch: F) -> Result<CatalogHit, String>
where
    F: FnOnce(&ConeQuery) -> Result<Vec<CatalogRow>, String>,
{
    query_gaia_cached_in(None, q, fetch)
}

pub fn query_gaia_cached(q: &ConeQuery) -> Result<CatalogHit, String> {
    query_gaia_cached_in(catalog_disk::cache_dir(), q, query_gaia)
}

pub fn spcc_cone_query(ra: f64, dec: f64, radius_deg: f64) -> ConeQuery {
    ConeQuery {
        ra,
        dec,
        radius_deg: radius_deg.clamp(SPCC_MIN_CONE_RADIUS_DEG, MAX_CONE_RADIUS_DEG),
        mag_limit: Some(SPCC_GAIA_MAG_LIMIT),
        max_rows: SPCC_GAIA_MAX_ROWS,
    }
}

pub fn solver_cone_query(ra: f64, dec: f64, radius_deg: f64, max_rows: usize) -> ConeQuery {
    ConeQuery {
        ra,
        dec,
        radius_deg: radius_deg.clamp(MIN_CONE_RADIUS_DEG, MAX_CONE_RADIUS_DEG),
        mag_limit: Some(GAIA_MATCH_MAG_LIMIT),
        max_rows: max_rows.max(1),
    }
}

pub fn gaia_cone_stars_cached(ra: f64, dec: f64, radius_deg: f64) -> Result<CatalogHit, String> {
    query_gaia_cached(&spcc_cone_query(ra, dec, radius_deg))
}

static VIZIER_URL: OnceLock<String> = OnceLock::new();

pub fn init_vizier_url_from_env() {
    VIZIER_URL.get_or_init(|| {
        std::env::var(ENV_VIZIER_URL)
            .ok()
            .map(|url| url.trim().to_string())
            .filter(|url| !url.is_empty())
            .unwrap_or_else(|| VIZIER_ASU_TSV_URL.to_string())
    });
}

pub fn vizier_url() -> &'static str {
    VIZIER_URL.get().map_or(VIZIER_ASU_TSV_URL, String::as_str)
}

pub fn vizier_query_params(q: &ConeQuery) -> Vec<(&'static str, String)> {
    vizier_cone_params(q, GAIA_TSV_COLUMNS)
}

pub fn vizier_cone_params(q: &ConeQuery, columns: &str) -> Vec<(&'static str, String)> {
    let radius = q.radius_deg.clamp(MIN_CONE_RADIUS_DEG, MAX_CONE_RADIUS_DEG);
    let mut params = vec![
        ("-source", GAIA_VIZIER_TABLE.to_string()),
        ("-c", format!("{:.6} {:+.6}", q.ra, q.dec)),
        ("-c.r", format!("{:.4}", radius)),
        ("-c.u", "deg".to_string()),
        ("-out", columns.to_string()),
        ("-out.max", q.max_rows.max(1).to_string()),
        ("-sort", "Gmag".to_string()),
    ];
    if let Some(limit) = q.mag_limit.filter(|m| m.is_finite()) {
        params.push(("Gmag", format!("<{:.2}", limit)));
    }
    params
}

#[cfg(not(feature = "vizier"))]
pub fn query_gaia(_q: &ConeQuery) -> Result<Vec<CatalogRow>, String> {
    Err("Gaia DR3 query requires the 'vizier' feature".into())
}

#[cfg(feature = "vizier")]
pub fn query_gaia(q: &ConeQuery) -> Result<Vec<CatalogRow>, String> {
    let answer = vizier_tsv_first_answer(&vizier_urls(), q, GAIA_TSV_COLUMNS, VIZIER_TIMEOUT_SECS)?;
    let rows = gaia_rows_of(&answer.body, q)?;
    note_answering_host(ConeKind::Photometric, q, &answer.host);
    Ok(rows)
}

#[cfg(not(feature = "vizier"))]
pub fn query_gaia_tie_tsv(_q: &ConeQuery) -> Result<String, String> {
    Err("Gaia DR3 query requires the 'vizier' feature".into())
}

#[cfg(feature = "vizier")]
pub fn query_gaia_tie_tsv(q: &ConeQuery) -> Result<String, String> {
    let answer = vizier_tsv_first_answer(&vizier_urls(), q, GAIA_TIE_TSV_COLUMNS, VIZIER_TIE_TIMEOUT_SECS)?;
    note_answering_host(ConeKind::Tie, q, &answer.host);
    Ok(answer.body)
}

#[cfg(feature = "vizier")]
pub const VIZIER_CONNECT_TIMEOUT_SECS: u64 = 20;

#[cfg(feature = "vizier")]
const VIZIER_REDIRECT: RedirectRule = RedirectRule::https(&["vizier.cds.unistra.fr", VIZIER_MIRROR_HOST]);

#[cfg(feature = "vizier")]
const VIZIER_BODY_BASE_BYTES: u64 = 256 * 1024;

#[cfg(feature = "vizier")]
const VIZIER_BYTES_PER_ROW: u64 = 1024;

#[cfg(feature = "vizier")]
const VIZIER_READ_BLOCK_BYTES: usize = 64 * 1024;

#[cfg(feature = "vizier")]
fn vizier_body_cap(max_rows: usize) -> u64 {
    VIZIER_BODY_BASE_BYTES.saturating_add((max_rows.max(1) as u64).saturating_mul(VIZIER_BYTES_PER_ROW))
}

#[cfg(feature = "vizier")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum VizierFault {
    Net(NetKind),
    Status(u16),
}

#[cfg(feature = "vizier")]
fn vizier_connect_timeout_secs(timeout_secs: u64) -> u64 {
    VIZIER_CONNECT_TIMEOUT_SECS.min(timeout_secs)
}

#[cfg(feature = "vizier")]
pub(crate) fn vizier_failure_text(fault: VizierFault, host: &str, timeout_secs: u64) -> String {
    match fault {
        VizierFault::Net(NetKind::Timeout) => format!(
            "VizieR ({host}) did not finish answering within {timeout_secs} s; it is slow or busy right now, {}",
            net_advice(NetKind::Timeout)
        ),
        VizierFault::Net(NetKind::ConnectTimeout) => format!(
            "VizieR ({host}) did not accept the connection within {} s; {}",
            vizier_connect_timeout_secs(timeout_secs),
            net_advice(NetKind::ConnectTimeout)
        ),
        VizierFault::Net(kind) => format!("VizieR ({host}) {}; {}", net_predicate(kind), net_advice(kind)),
        VizierFault::Status(code) => status_failure_text(code, &format!("VizieR ({host})")),
    }
}

#[cfg(feature = "vizier")]
pub fn vizier_timeout_text(timeout_secs: u64) -> String {
    let host = reqwest::Url::parse(vizier_url()).map_or_else(|_| vizier_url().to_string(), |url| host_and_port(&url));
    vizier_failure_text(VizierFault::Net(NetKind::Timeout), &host, timeout_secs)
}

#[cfg(not(feature = "vizier"))]
pub fn vizier_timeout_text(timeout_secs: u64) -> String {
    format!("VizieR did not finish answering within {timeout_secs} s")
}

#[cfg(all(test, feature = "vizier"))]
fn query_gaia_from(url: &str, q: &ConeQuery) -> Result<Vec<CatalogRow>, String> {
    let body = vizier_tsv_from(url, q, GAIA_TSV_COLUMNS, VIZIER_TIMEOUT_SECS)?;
    gaia_rows_of(&body, q)
}

#[cfg(feature = "vizier")]
fn gaia_rows_of(body: &str, q: &ConeQuery) -> Result<Vec<CatalogRow>, String> {
    let rows = parse_gaia_tsv(body)?;
    log::info!(
        "Gaia DR3 via VizieR: {} rows within {:.3} deg of ({:.4}, {:+.4})",
        rows.len(),
        q.radius_deg,
        q.ra,
        q.dec
    );
    Ok(rows)
}

#[cfg(feature = "vizier")]
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct VizierAnswer {
    pub body: String,
    pub host: String,
}

#[cfg(feature = "vizier")]
struct VizierFailure {
    text: String,
    another_host_may_answer: bool,
}

#[cfg(feature = "vizier")]
impl VizierFailure {
    fn after_contact(text: String) -> Self {
        Self { text, another_host_may_answer: false }
    }

    fn of(fault: VizierFault, host: &str, timeout_secs: u64) -> Self {
        let another_host_may_answer = matches!(
            fault,
            VizierFault::Status(_)
                | VizierFault::Net(NetKind::Refused | NetKind::Unresolved | NetKind::ConnectTimeout | NetKind::Unreachable)
        );
        Self { text: vizier_failure_text(fault, host, timeout_secs), another_host_may_answer }
    }

    fn web_page(host: &str) -> Self {
        Self {
            text: format!("VizieR ({host}) answered with a web page instead of the star list; try again in a few minutes"),
            another_host_may_answer: true,
        }
    }
}

#[cfg(feature = "vizier")]
fn is_web_page(body: &[u8]) -> bool {
    body.iter().find(|byte| !byte.is_ascii_whitespace()) == Some(&b'<')
}

#[cfg(all(test, feature = "vizier"))]
fn vizier_tsv_from(url: &str, q: &ConeQuery, columns: &str, timeout_secs: u64) -> Result<String, String> {
    vizier_tsv_attempt(url, q, columns, timeout_secs).map(|answer| answer.body).map_err(|failure| failure.text)
}

#[cfg(feature = "vizier")]
pub(crate) fn vizier_tsv_first_answer(urls: &[&str], q: &ConeQuery, columns: &str, timeout_secs: u64) -> Result<VizierAnswer, String> {
    let mut failed: Option<String> = None;
    for url in urls {
        match vizier_tsv_attempt(url, q, columns, timeout_secs) {
            Ok(answer) => {
                if let Some(first) = &failed {
                    log::warn!("{first}; the mirror {} answered instead", answer.host);
                }
                return Ok(answer);
            }
            Err(failure) => {
                let text = match failed.take() {
                    Some(first) => format!("{first}; the mirror was tried too: {}", failure.text),
                    None => failure.text,
                };
                if !failure.another_host_may_answer {
                    return Err(text);
                }
                failed = Some(text);
            }
        }
    }
    Err(failed.unwrap_or_else(|| "no VizieR address is configured".to_string()))
}

#[cfg(feature = "vizier")]
fn vizier_urls() -> Vec<&'static str> {
    let primary = vizier_url();
    if primary == VIZIER_ASU_TSV_URL {
        vec![primary, VIZIER_MIRROR_ASU_TSV_URL]
    } else {
        vec![primary]
    }
}

#[cfg(feature = "vizier")]
fn vizier_tsv_attempt(url: &str, q: &ConeQuery, columns: &str, timeout_secs: u64) -> Result<VizierAnswer, VizierFailure> {
    use std::io::Read;

    let target = reqwest::Url::parse(url)
        .map_err(|e| VizierFailure::after_contact(format!("the VizieR address {url} is not usable ({e})")))?;
    let host = host_and_port(&target);
    let timeout = std::time::Duration::from_secs(timeout_secs);
    let client = reqwest::blocking::Client::builder()
        .timeout(timeout)
        .connect_timeout(std::time::Duration::from_secs(vizier_connect_timeout_secs(timeout_secs)))
        .user_agent(concat!("AstroBurst/", env!("CARGO_PKG_VERSION")))
        .redirect(VIZIER_REDIRECT.policy())
        .build()
        .map_err(|e| VizierFailure::after_contact(format!("HTTP client init failed: {}", e)))?;
    let failed = |error: reqwest::Error| VizierFailure::of(VizierFault::Net(net_kind(&error)), &host, timeout_secs);

    let params = vizier_cone_params(q, columns);
    let mut response = client.get(target).query(&params).send().map_err(failed)?;

    let status = response.status();
    if !status.is_success() {
        return Err(VizierFailure::of(VizierFault::Status(status.as_u16()), &host, timeout_secs));
    }

    let cap = vizier_body_cap(q.max_rows);
    let too_large = || {
        VizierFailure::after_contact(format!(
            "VizieR ({host}) sent more than {cap} bytes for a cone of at most {} stars; try again in a few minutes",
            q.max_rows.max(1)
        ))
    };
    if response.content_length().is_some_and(|len| len > cap) {
        return Err(too_large());
    }
    let unread = |error: std::io::Error| {
        let kind = error
            .get_ref()
            .and_then(|inner| inner.downcast_ref::<reqwest::Error>())
            .map_or(NetKind::CutOff, net_kind);
        VizierFailure::after_contact(vizier_failure_text(VizierFault::Net(kind), &host, timeout_secs))
    };
    let reading = std::time::Instant::now();
    let mut body = Vec::new();
    let mut block = vec![0u8; VIZIER_READ_BLOCK_BYTES];
    loop {
        let read = response.read(&mut block).map_err(unread)?;
        if read == 0 {
            break;
        }
        body.extend_from_slice(block.get(..read).unwrap_or_default());
        if body.len() as u64 > cap {
            return Err(too_large());
        }
        if reading.elapsed() > timeout {
            return Err(VizierFailure::of(VizierFault::Net(NetKind::Timeout), &host, timeout_secs));
        }
    }
    if is_web_page(&body) {
        return Err(VizierFailure::web_page(&host));
    }
    Ok(VizierAnswer { body: String::from_utf8_lossy(&body).into_owned(), host })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::astrometry::time::jd_from_mjd;

    fn row(id: &str, ra: f64, dec: f64) -> CatalogRow {
        CatalogRow {
            id: id.to_string(),
            ra,
            dec,
            ra_epoch: ra,
            dec_epoch: dec,
            pm_ra_masyr: None,
            pm_dec_masyr: None,
            g: None,
            bp: None,
            rp: None,
            bp_rp: None,
            parallax_mas: None,
            teff_k: None,
        }
    }

    fn header(pairs: &[(&str, &str)]) -> HduHeader {
        let mut h = HduHeader::empty();
        for (k, v) in pairs {
            h.set(k, v.to_string());
        }
        h
    }

    const ASU_TSV: &str = "#\n#   VizieR Astronomical Server vizier.cds.unistra.fr\n#INFO votable-version=1.99+ (14-Oct-2013)\n\
Gmag\tRA_ICRS\tDE_ICRS\tSource\tpmRA\tpmDE\tPlx\tBPmag\tRPmag\tBP-RP\n\
mag\tdeg\tdeg\t\tmas/yr\tmas/yr\tmas\tmag\tmag\tmag\n\
------\t------------\t------------\t-------------------\t--------\t--------\t-------\t------\t------\t------\n\
8.512\t83.633083\t22.014472\t3403818172572314624\t1.20\t-3.40\t2.50\t8.90\t7.95\t0.950\n\
12.100\t83.700000\t22.100000\t3403818172572314625\t\t\t\t12.60\t11.40\t\n\
15.000\t84.000000\t21.900000\t\t-5.5\t7.25\t\t\t\t\n";

    #[test]
    fn parse_gaia_tsv_maps_columns_by_name_and_tolerates_blank_cells() {
        let rows = parse_gaia_tsv(ASU_TSV).unwrap();
        assert_eq!(rows.len(), 3);

        let full = &rows[0];
        assert_eq!(full.id, "3403818172572314624");
        assert!((full.ra - 83.633083).abs() < 1e-9);
        assert!((full.dec - 22.014472).abs() < 1e-9);
        assert_eq!(full.ra_epoch, full.ra);
        assert_eq!(full.dec_epoch, full.dec);
        assert_eq!(full.pm_ra_masyr, Some(1.20));
        assert_eq!(full.pm_dec_masyr, Some(-3.40));
        assert_eq!(full.parallax_mas, Some(2.50));
        assert_eq!(full.g, Some(8.512));
        assert_eq!(full.bp, Some(8.90));
        assert_eq!(full.rp, Some(7.95));
        assert_eq!(full.bp_rp, Some(0.950));

        let no_pm = &rows[1];
        assert_eq!(no_pm.pm_ra_masyr, None);
        assert_eq!(no_pm.pm_dec_masyr, None);
        assert_eq!(no_pm.parallax_mas, None);
        assert_eq!(no_pm.g, Some(12.1));
        let derived = no_pm.bp_rp.expect("BP-RP derived from BPmag and RPmag when the column is blank");
        assert!((derived - 1.2).abs() < 1e-9);

        let no_id = &rows[2];
        assert!(!no_id.id.is_empty(), "blank Source must still give a usable id");
        assert_eq!(no_id.pm_ra_masyr, Some(-5.5));
        assert_eq!(no_id.pm_dec_masyr, Some(7.25));
        assert_eq!(no_id.bp_rp, None);
        assert_eq!(no_id.bp, None);
    }

    #[test]
    fn parse_gaia_tsv_requires_position_columns_in_the_header_line() {
        let err = parse_gaia_tsv("RA_ICRS\tGmag\n---\t---\n83.6\t8.5\n").unwrap_err();
        assert!(err.contains("DE_ICRS"), "{err}");
    }

    #[test]
    fn parse_gaia_tsv_returns_no_rows_for_a_body_without_a_table() {
        assert_eq!(parse_gaia_tsv("").unwrap(), Vec::<CatalogRow>::new());
        assert_eq!(parse_gaia_tsv("   \n\r\n\t\n").unwrap(), Vec::<CatalogRow>::new());
        let comments_only = "#\n#   VizieR Astronomical Server vizier.cds.unistra.fr\n#INFO status=OK\n#INFO -out.max=5000\n\n#END#\n";
        assert_eq!(parse_gaia_tsv(comments_only).unwrap(), Vec::<CatalogRow>::new());
    }

    #[test]
    fn parse_gaia_tsv_rejects_data_rows_without_a_header_line() {
        let err = parse_gaia_tsv("#INFO status=OK\n83.633083\t22.014472\t8.512\n").unwrap_err();
        assert!(err.contains("RA_ICRS"), "{err}");
        assert!(parse_gaia_tsv("83.6\t22.0\n84.0\t21.9\n").is_err());
    }

    #[test]
    fn parse_gaia_tsv_skips_out_of_range_and_unparsable_rows() {
        let body = "RA_ICRS\tDE_ICRS\tGmag\n---\t---\t---\n400.0\t22.0\t8.0\n83.6\t95.0\t8.0\nabc\t22.0\t8.0\n83.6\t22.0\tnot-a-mag\n";
        let rows = parse_gaia_tsv(body).unwrap();
        assert_eq!(rows.len(), 1);
        assert!((rows[0].ra - 83.6).abs() < 1e-9);
        assert_eq!(rows[0].g, None);
    }

    #[test]
    fn parse_gaia_tsv_reads_the_spcc_cone_layout_and_keeps_rows_without_a_colour() {
        let body = "#INFO VizieR result\n#Column list\nRA_ICRS\tDE_ICRS\tBP-RP\tGmag\ndeg\tdeg\tmag\tmag\n---------\t---------\t------\t----\n83.633083\t22.014472\t0.650\t8.5\n83.700000\t22.100000\t\t9.0\n84.000000\t21.900000\t1.234\t10.2\n";
        let rows = parse_gaia_tsv(body).unwrap();
        assert_eq!(rows.len(), 3, "the units and rule lines are skipped, every data row is kept");
        assert!((rows[0].ra - 83.633083).abs() < 1e-9);
        assert!((rows[0].dec - 22.014472).abs() < 1e-9);
        let colour = rows[0].bp_rp.expect("BP-RP read from the column");
        assert!((colour - 0.650).abs() < 1e-9);
        assert_eq!(rows[0].g, Some(8.5));
        assert_eq!(rows[1].bp_rp, None, "a blank BP-RP without BPmag/RPmag columns stays uncoloured");
        assert_eq!(rows[1].g, Some(9.0));
        let colour = rows[2].bp_rp.expect("BP-RP read from the column");
        assert!((colour - 1.234).abs() < 1e-9);
        assert_eq!(rows[2].g, Some(10.2));

        let no_colour = parse_gaia_tsv("RA_ICRS\tDE_ICRS\tGmag\ndeg\tdeg\tmag\n----\t----\t----\n83.6\t22.0\t8.5\n").unwrap();
        assert_eq!(no_colour.len(), 1);
        assert_eq!((no_colour[0].bp_rp, no_colour[0].bp, no_colour[0].rp), (None, None, None));
        assert_eq!(no_colour[0].g, Some(8.5));
    }

    #[test]
    fn propagate_epoch_moves_a_100_mas_per_year_star_by_one_arcsecond_over_ten_years() {
        let mut along_ra = row("ra", 150.0, 60.0);
        along_ra.pm_ra_masyr = Some(100.0);
        along_ra.pm_dec_masyr = Some(0.0);
        let mut along_dec = row("dec", 150.0, 60.0);
        along_dec.pm_ra_masyr = Some(0.0);
        along_dec.pm_dec_masyr = Some(100.0);
        let fixed = row("fixed", 150.0, 60.0);
        let mut rows = vec![along_ra, along_dec, fixed];

        propagate_epoch(&mut rows, GAIA_REFERENCE_EPOCH_YEAR + 10.0);

        let moved = angular_separation(150.0, 60.0, rows[0].ra_epoch, rows[0].dec_epoch) * 3600.0;
        assert!((moved - 1.0).abs() < 1e-6, "sky motion along RA: {moved} arcsec");
        assert!(rows[0].ra_epoch > 150.0, "positive pmRA increases RA");
        assert!((rows[0].ra_epoch - 150.0) * 3600.0 > 1.9, "RA coordinate change carries the 1/cos(dec) factor");
        assert_eq!(rows[0].ra, 150.0, "catalog-epoch position is kept");

        let d_dec = (rows[1].dec_epoch - 60.0) * 3600.0;
        assert!((d_dec - 1.0).abs() < 1e-9, "dec motion: {d_dec} arcsec");
        assert_eq!(rows[1].ra_epoch, 150.0);

        assert_eq!(rows[2].ra_epoch, 150.0);
        assert_eq!(rows[2].dec_epoch, 60.0);

        propagate_epoch(&mut rows, GAIA_REFERENCE_EPOCH_YEAR);
        assert_eq!(rows[0].ra_epoch, 150.0);
        assert_eq!(rows[1].dec_epoch, 60.0);
    }

    #[test]
    fn propagate_epoch_from_counts_the_years_from_the_epoch_of_the_catalogue() {
        let mut star = row("star", 10.0, 0.0);
        star.pm_ra_masyr = Some(100.0);
        star.pm_dec_masyr = Some(-50.0);
        let mut rows = vec![star, row("fixed", 10.0, 0.0)];

        propagate_epoch_from(&mut rows, 2000.0, 2010.0);

        let d_ra_mas = (rows[0].ra_epoch - 10.0) * 3_600_000.0;
        let d_dec_mas = rows[0].dec_epoch * 3_600_000.0;
        assert!(
            (d_ra_mas - 1000.0).abs() < 1e-6 && (d_dec_mas + 500.0).abs() < 1e-6,
            "10 years at (+100, -50) mas/yr from a J2000.0 catalogue is (+1000, -500) mas, got ({d_ra_mas}, {d_dec_mas}) mas"
        );
        assert_eq!((rows[0].ra, rows[0].dec), (10.0, 0.0), "the catalogue position is kept");
        assert_eq!((rows[1].ra_epoch, rows[1].dec_epoch), (10.0, 0.0));

        propagate_epoch_from(&mut rows, 2000.0, 2000.0);
        assert_eq!((rows[0].ra_epoch, rows[0].dec_epoch), (10.0, 0.0));

        let mut gaia = vec![rows[0].clone()];
        let mut same = vec![rows[0].clone()];
        propagate_epoch(&mut gaia, 2026.5);
        propagate_epoch_from(&mut same, GAIA_REFERENCE_EPOCH_YEAR, 2026.5);
        assert_eq!((gaia[0].ra_epoch.to_bits(), gaia[0].dec_epoch.to_bits()), (same[0].ra_epoch.to_bits(), same[0].dec_epoch.to_bits()));
    }

    #[test]
    fn observation_epoch_year_reads_date_obs_and_mjd_cards() {
        let march = header(&[("DATE-OBS", "'2026-03-21'")]);
        let year = observation_epoch_year(&march).unwrap();
        assert!((year - 2026.22).abs() < 0.01, "{year}");

        let mjd = header(&[("MJD-AVG", "60000.0"), ("DATE-OBS", "'2000-01-01'")]);
        let expected = julian_epoch_year(jd_from_mjd(60000.0));
        assert_eq!(observation_epoch_year(&mjd).unwrap(), expected);
        assert!((expected - 2023.149).abs() < 0.001);

        assert_eq!(julian_epoch_year(JD_J2000), 2000.0);
        assert!(observation_epoch_year(&header(&[("OBJECT", "'M42'")])).is_none());
    }

    #[test]
    fn cross_match_is_one_to_one_and_honours_the_radius() {
        let arcsec = 1.0 / 3600.0;
        let row_b = row("B", 150.0, 2.0 + 3.6 * arcsec);
        let row_a = row("A", 150.0, 2.0);
        let row_far = row("far", 151.0, 2.0);
        let rows = vec![row_far, row_b, row_a];
        let cos_dec = 2.0f64.to_radians().cos();
        let stars = vec![
            (150.0 + 0.3 * arcsec / cos_dec, 2.0),
            (150.0 + 0.6 * arcsec / cos_dec, 2.0),
            (150.0, 2.0 + 3.6 * arcsec + 0.5 * arcsec),
            (152.0, 2.0),
        ];

        let matches = cross_match(&stars, &rows, 2.0);
        assert_eq!(matches.len(), 2, "{matches:?}");
        let first = &matches[0];
        assert_eq!((first.star_index, first.row_index), (0, 2));
        assert!((first.sep_arcsec - 0.3).abs() < 1e-6, "{first:?}");
        assert!((first.d_ra_arcsec - 0.3).abs() < 1e-6, "{first:?}");
        assert!(first.d_dec_arcsec.abs() < 1e-6, "{first:?}");
        let second = &matches[1];
        assert_eq!((second.star_index, second.row_index), (2, 1));
        assert!((second.sep_arcsec - 0.5).abs() < 1e-6);
        assert!((second.d_dec_arcsec - 0.5).abs() < 1e-6);
        assert!(second.d_ra_arcsec.abs() < 1e-6);
        assert!(matches.iter().all(|m| m.star_index != 1), "the farther claimant of row A is dropped");

        let wide = cross_match(&stars, &rows, 5.0);
        assert_eq!(wide.len(), 2);
        assert!(wide.iter().all(|m| m.star_index != 1), "a loser is not reassigned to a farther row");

        let tight = cross_match(&stars, &rows, 0.4);
        assert_eq!(tight.len(), 1);
        assert_eq!(tight[0].star_index, 0);

        assert!(cross_match(&stars, &[], 2.0).is_empty());
        assert!(cross_match(&[], &rows, 2.0).is_empty());
        assert!(cross_match(&stars, &rows, 0.0).is_empty());
    }

    fn synthetic_photometry(n: usize) -> (Vec<f64>, Vec<f64>, Vec<Option<f64>>) {
        let mut inst = Vec::with_capacity(n);
        let mut cat = Vec::with_capacity(n);
        let mut colour = Vec::with_capacity(n);
        for i in 0..n {
            let c = 0.2 + 0.1 * i as f64;
            let catalog_mag = 12.0 + 0.3 * i as f64;
            let noise = if i % 2 == 0 { 0.004 } else { -0.004 };
            let mut instrumental = catalog_mag - 25.0 - 0.1 * c + noise;
            if i == 7 {
                instrumental += 5.0;
            }
            inst.push(instrumental);
            cat.push(catalog_mag);
            colour.push(Some(c));
        }
        (inst, cat, colour)
    }

    #[test]
    fn fit_zero_point_recovers_zp_and_colour_coefficient_with_the_outlier_rejected() {
        let (inst, cat, colour) = synthetic_photometry(20);
        let fit = fit_zero_point(&inst, &cat, &colour, true, "G").unwrap();
        assert!((fit.zp - 25.0).abs() < 0.02, "{fit:?}");
        let coeff = fit.colour_coeff.unwrap();
        assert!((coeff - 0.1).abs() < 0.02, "{fit:?}");
        assert_eq!(fit.n_used, 19);
        assert_eq!(fit.n_rejected, 1);
        assert_eq!(fit.n_without_colour, 0);
        assert!(fit.colour_term_used);
        assert_eq!(fit.band, "G");
        assert!(fit.rms > 0.0 && fit.rms < 0.01, "{fit:?}");
        let colours: Vec<f64> = colour.iter().enumerate().filter(|(i, _)| *i != 7).filter_map(|(_, c)| *c).collect();
        let mean_colour = colours.iter().sum::<f64>() / 19.0;
        let colour_spread: f64 = colours.iter().map(|c| (c - mean_colour).powi(2)).sum();
        let intercept_error = fit.rms * (19f64 / 17.0).sqrt() * (1.0 / 19.0 + mean_colour * mean_colour / colour_spread).sqrt();
        assert!((fit.zp_err.unwrap() - intercept_error).abs() < 1e-12, "{fit:?}");
    }

    #[test]
    fn fit_zero_point_counts_matches_dropped_for_a_missing_colour() {
        let (inst, cat, mut colour) = synthetic_photometry(20);
        for (i, c) in colour.iter_mut().enumerate() {
            if !(4..16).contains(&i) {
                *c = None;
            }
        }
        assert_eq!(colour.iter().filter(|c| c.is_none()).count(), 8);

        let fit = fit_zero_point(&inst, &cat, &colour, true, "G").unwrap();
        assert!(fit.colour_term_used);
        assert_eq!(fit.n_without_colour, 8);
        assert_eq!(fit.n_used, 11, "{fit:?}");
        assert_eq!(fit.n_rejected, 1, "{fit:?}");
        assert_eq!(fit.n_used + fit.n_rejected + fit.n_without_colour, 20);
        assert!((fit.zp - 25.0).abs() < 0.02, "{fit:?}");
        assert!((fit.colour_coeff.unwrap() - 0.1).abs() < 0.02, "{fit:?}");

        let median = fit_zero_point(&inst, &cat, &colour, false, "G").unwrap();
        assert!(!median.colour_term_used);
        assert_eq!(median.n_without_colour, 0, "the median fit uses every match");
        assert_eq!(median.n_used + median.n_rejected, 20);

        let too_few: Vec<Option<f64>> = colour.iter().enumerate().map(|(i, c)| if i < 2 { *c } else { None }).collect();
        let fallback = fit_zero_point(&inst, &cat, &too_few, true, "G").unwrap();
        assert!(!fallback.colour_term_used);
        assert_eq!(fallback.n_without_colour, 0, "the fallback median fit drops nothing");
    }

    #[test]
    fn fit_zero_point_without_colour_term_is_a_sigma_clipped_median() {
        let (inst, cat, colour) = synthetic_photometry(20);
        let fit = fit_zero_point(&inst, &cat, &colour, false, "BP").unwrap();
        assert_eq!(fit.colour_coeff, None);
        assert!(!fit.colour_term_used);
        assert_eq!(fit.band, "BP");
        assert_eq!(fit.n_rejected, 1);
        assert_eq!(fit.n_used, 19);
        assert!((fit.zp - 25.115).abs() < 0.08, "{fit:?}");
        assert!(fit.rms < 0.1, "{fit:?}");

        let no_colour = vec![None; inst.len()];
        let fallback = fit_zero_point(&inst, &cat, &no_colour, true, "G").unwrap();
        assert!(!fallback.colour_term_used, "colour term requested but no colours: falls back");
        assert_eq!(fallback.colour_coeff, None);
        assert_eq!(fallback.n_rejected, 1);

        assert!(fit_zero_point(&[], &[], &[], true, "G").is_none());
        let single = fit_zero_point(&[-13.0], &[12.0], &[None], false, "RP").unwrap();
        assert_eq!(single.zp, 25.0);
        assert_eq!(single.n_used, 1);
        assert_eq!(single.n_rejected, 0);
    }

    fn serialised_zp_err(fit: &ZeroPointFit) -> Option<f64> {
        serde_json::to_value(fit).unwrap()["zp_err"].as_f64()
    }

    #[test]
    fn the_colour_term_zero_point_error_is_the_standard_error_of_the_intercept_at_colour_zero() {
        const SCIPY_INTERCEPT_STDERR: f64 = 2.131670976510981e-3;
        let (inst, cat, colour) = synthetic_photometry(20);
        let fit = fit_zero_point(&inst, &cat, &colour, true, "G").unwrap();
        assert_eq!(fit.n_used, 19);
        let reported = serialised_zp_err(&fit).unwrap();
        let at_mean_colour = fit.rms / 19f64.sqrt();
        assert!(
            (reported - SCIPY_INTERCEPT_STDERR).abs() < 1e-12,
            "zp_err {reported:e} must be the standard error {SCIPY_INTERCEPT_STDERR:e} of the intercept at BP-RP = 0 (scipy.stats.linregress intercept_stderr); rms / sqrt(n) = {at_mean_colour:e} is the error of the line at the mean colour"
        );
        assert!(reported > 2.3 * at_mean_colour, "colour zero lies two standard deviations outside this sample: {reported:e} vs {at_mean_colour:e}");
    }

    #[test]
    fn the_median_zero_point_error_is_the_standard_error_of_a_median() {
        const NUMPY_MEDIAN_ERROR: f64 = 1.756261963787168e-2;
        let (inst, cat, colour) = synthetic_photometry(20);
        let fit = fit_zero_point(&inst, &cat, &colour, false, "G").unwrap();
        assert_eq!(fit.n_used, 19);
        let reported = serialised_zp_err(&fit).unwrap();
        assert!(
            (reported - NUMPY_MEDIAN_ERROR).abs() < 1e-12,
            "zp_err {reported:e} must be sqrt(pi/2) * s / sqrt(n) = {NUMPY_MEDIAN_ERROR:e} with s on n - 1 degrees of freedom; rms / sqrt(n) = {:e} is the error of a mean",
            fit.rms / 19f64.sqrt()
        );

        let pair = fit_zero_point(&[-13.0, -13.2], &[12.0, 12.0], &[None, None], false, "G").unwrap();
        assert!((pair.zp - 25.1).abs() < 1e-12, "{pair:?}");
        let pair_error = serialised_zp_err(&pair).unwrap();
        assert!((pair_error - 0.1 * std::f64::consts::FRAC_PI_2.sqrt()).abs() < 1e-12, "{pair_error:e}");

        let single = fit_zero_point(&[-13.0], &[12.0], &[None], false, "RP").unwrap();
        assert_eq!(single.n_used, 1);
        assert_eq!(serialised_zp_err(&single), None, "one star carries no scatter: its zero point has no error estimate, not an error of 0");
    }

    #[test]
    fn fit_zero_point_tells_how_each_sample_entered_the_fit() {
        let (inst, mut cat, mut colour) = synthetic_photometry(20);
        colour[2] = None;
        colour[11] = Some(f64::NAN);
        cat[15] = f64::NAN;
        let count = |fit: &ZeroPointFit, wanted: ZeroPointStatus| fit.sample_status.iter().filter(|s| **s == Some(wanted)).count();

        let fit = fit_zero_point(&inst, &cat, &colour, true, "G").unwrap();
        assert!(fit.colour_term_used);
        assert_eq!(fit.sample_status.len(), 20);
        for (i, status) in fit.sample_status.iter().enumerate() {
            let expected = match i {
                15 => None,
                2 | 11 => Some(ZeroPointStatus::NoColour),
                7 => Some(ZeroPointStatus::Clipped),
                _ => Some(ZeroPointStatus::Used),
            };
            assert_eq!(*status, expected, "sample {i} of the colour fit");
        }
        assert_eq!(
            (count(&fit, ZeroPointStatus::Used), count(&fit, ZeroPointStatus::Clipped), count(&fit, ZeroPointStatus::NoColour)),
            (fit.n_used, fit.n_rejected, fit.n_without_colour)
        );
        assert_eq!((fit.n_used, fit.n_rejected, fit.n_without_colour), (16, 1, 2));

        let median = fit_zero_point(&inst, &cat, &colour, false, "G").unwrap();
        for (i, status) in median.sample_status.iter().enumerate() {
            let expected = match i {
                15 => None,
                7 => Some(ZeroPointStatus::Clipped),
                _ => Some(ZeroPointStatus::Used),
            };
            assert_eq!(*status, expected, "sample {i} of the median fit");
        }
        assert_eq!((count(&median, ZeroPointStatus::Used), count(&median, ZeroPointStatus::Clipped)), (median.n_used, median.n_rejected));

        let too_few: Vec<Option<f64>> = colour.iter().enumerate().map(|(i, c)| if i < 2 { *c } else { None }).collect();
        let fallback = fit_zero_point(&inst, &cat, &too_few, true, "G").unwrap();
        assert!(!fallback.colour_term_used);
        assert_eq!(fallback.sample_status, median.sample_status, "the fallback median fit leaves no sample out for its colour");

        let serialised = serde_json::to_value(&fit).unwrap();
        assert!(serialised.get("sample_status").is_none(), "the status travels with each match, not inside zero_point: {serialised}");
        let names: Vec<serde_json::Value> = [ZeroPointStatus::Used, ZeroPointStatus::Clipped, ZeroPointStatus::Saturated, ZeroPointStatus::NoColour]
            .iter()
            .map(|s| serde_json::to_value(s).unwrap())
            .collect();
        assert_eq!(names, ["used", "clipped", "saturated", "no_colour"]);
    }

    #[test]
    fn the_clipped_set_is_the_one_of_the_fit_and_not_three_times_the_final_rms() {
        let fit_of = |residuals: &[f64]| {
            let inst: Vec<f64> = residuals.iter().map(|r| -13.0 - r).collect();
            fit_zero_point(&inst, &vec![12.0; residuals.len()], &vec![None; residuals.len()], false, "G").unwrap()
        };
        let pairs = |value: f64, count: usize| (0..count).flat_map(move |_| [value, -value]);

        let heavy_tails: Vec<f64> = [0.046, -0.046, 0.0].into_iter().chain(pairs(0.01, 10)).chain(pairs(0.04, 4)).collect();
        let fit = fit_of(&heavy_tails);
        assert_eq!((fit.n_used, fit.n_rejected), (29, 2), "{fit:?}");
        assert!((fit.zp - 25.0).abs() < 1e-12, "{fit:?}");
        assert!(0.046 < 3.0 * fit.rms, "both clipped stars lie inside three times the final rms {}", fit.rms);
        assert_eq!(fit.sample_status[..2], [Some(ZeroPointStatus::Clipped); 2]);
        assert!(fit.sample_status[2..].iter().all(|s| *s == Some(ZeroPointStatus::Used)), "{:?}", fit.sample_status);

        let two_valued: Vec<f64> = [0.085, -0.085, 0.0].into_iter().chain(pairs(0.02, 30)).collect();
        let fit = fit_of(&two_valued);
        assert_eq!((fit.n_used, fit.n_rejected), (63, 0), "{fit:?}");
        assert!(0.085 > 3.0 * fit.rms, "two kept stars lie outside three times the final rms {}", fit.rms);
        assert!(fit.sample_status.iter().all(|s| *s == Some(ZeroPointStatus::Used)), "{:?}", fit.sample_status);
    }

    #[test]
    fn catalog_cache_key_quantizes_position_and_a_hit_skips_the_fetch() {
        let base = ConeQuery::new(359.123456, -89.5, 0.25);
        let nudged = ConeQuery::new(359.123496, -89.50004, 0.25);
        assert_eq!(catalog_cache_key(&base), catalog_cache_key(&nudged));
        let other_radius = ConeQuery { radius_deg: 0.3, ..base.clone() };
        assert_ne!(catalog_cache_key(&base), catalog_cache_key(&other_radius));
        let with_limit = ConeQuery { mag_limit: Some(18.0), ..base.clone() };
        assert_ne!(catalog_cache_key(&base), catalog_cache_key(&with_limit));
        let same_limit = ConeQuery { mag_limit: Some(18.004), ..base.clone() };
        assert_eq!(catalog_cache_key(&with_limit), catalog_cache_key(&same_limit));
        let more_rows = ConeQuery { max_rows: 10, ..base.clone() };
        assert_ne!(catalog_cache_key(&base), catalog_cache_key(&more_rows));

        let probe = ConeQuery::new(359.987654, -89.987, 0.0123);
        let fetches = std::cell::Cell::new(0usize);
        let fetch = |q: &ConeQuery| {
            fetches.set(fetches.get() + 1);
            Ok(vec![row("fetched", q.ra, q.dec)])
        };
        let first = query_gaia_cached_with(&probe, fetch).unwrap();
        assert_eq!(fetches.get(), 1);
        assert_eq!(first.rows.len(), 1);
        assert_eq!(first.source, CatalogSource::Network);
        let second = query_gaia_cached_with(&probe, |_| Err("must not be called".to_string())).unwrap();
        assert_eq!(fetches.get(), 1);
        assert!(Arc::ptr_eq(&first.rows, &second.rows));
        assert_eq!(second.source, CatalogSource::Memory);

        let failing = ConeQuery::new(359.5, -89.9, 0.0111);
        let err = query_gaia_cached_with(&failing, |_| Err("offline".to_string())).unwrap_err();
        assert_eq!(err, "offline");
        let retried = query_gaia_cached_with(&failing, |_| Ok(vec![])).unwrap();
        assert!(retried.rows.is_empty(), "a failed fetch is not cached");
    }

    #[test]
    fn a_cone_primed_by_a_test_stays_in_memory_after_more_cones_than_the_cache_capacity() {
        let primed = ConeQuery::new(12.345678, -77.7, 0.0177);
        query_gaia_cached_with(&primed, |q| Ok(vec![row("primed", q.ra, q.dec)])).unwrap();
        for i in 0..=CATALOG_CACHE_CAPACITY {
            let other = ConeQuery::new(13.0 + i as f64 * 0.01, -77.7, 0.0177);
            query_gaia_cached_with(&other, |q| Ok(vec![row("other", q.ra, q.dec)])).unwrap();
        }

        let again = query_gaia_cached_with(&primed, |_| Err("the primed cone was evicted and asked the network".to_string()))
            .unwrap_or_else(|e| panic!("{e}"));

        assert_eq!(again.source, CatalogSource::Memory);
        assert_eq!(again.rows[0].id, "primed");
    }

    fn disk_query(ra: f64, dec: f64) -> ConeQuery {
        ConeQuery {
            ra,
            dec,
            radius_deg: 0.02,
            mag_limit: Some(17.0),
            max_rows: 500,
        }
    }

    #[test]
    fn a_disk_entry_skips_the_fetch() {
        let dir = tempfile::tempdir().unwrap();
        let q = disk_query(200.0, -30.0);
        let rows = vec![row("d1", 200.0, -30.0), row("d2", 200.001, -30.001)];
        let first = query_gaia_cached_in(Some(dir.path()), &q, |_| Ok(rows.clone())).unwrap();
        assert_eq!(first.source, CatalogSource::Network);
        assert_eq!(first.source_name(), "network");
        assert_eq!(*first.rows, rows);
        let file = dir.path().join(catalog_disk::file_name(&catalog_cache_key(&q)));
        assert!(file.is_file(), "a network fetch is written to {}", file.display());

        let on_disk = disk_query(200.5, -30.0);
        let on_disk_key = catalog_cache_key(&on_disk);
        assert!(cached_rows(&on_disk_key).is_none(), "the second cone was never in memory");
        catalog_disk::store(dir.path(), &on_disk_key, &on_disk, &rows, 1).unwrap();
        let hit = query_gaia_cached_in(Some(dir.path()), &on_disk, |_| panic!("fetch must not run")).unwrap();
        assert_eq!(hit.source, CatalogSource::Disk);
        assert_eq!(hit.source_name(), "disk");
        assert_eq!(*hit.rows, rows);

        let again = query_gaia_cached_in(Some(dir.path()), &on_disk, |_| panic!("fetch must not run")).unwrap();
        assert_eq!(again.source, CatalogSource::Memory);
        assert_eq!(again.source_name(), "memory");
        assert!(Arc::ptr_eq(&hit.rows, &again.rows), "a disk hit is loaded into the memory tier");
    }

    #[test]
    fn empty_results_are_not_written_to_disk() {
        let dir = tempfile::tempdir().unwrap();
        let q = disk_query(201.0, -31.0);
        let fetches = std::cell::Cell::new(0usize);
        let first = query_gaia_cached_in(Some(dir.path()), &q, |_| {
            fetches.set(fetches.get() + 1);
            Ok(vec![])
        })
        .unwrap();
        assert_eq!(first.source, CatalogSource::Network);
        assert!(first.rows.is_empty());
        let key = catalog_cache_key(&q);
        assert!(catalog_disk::load(dir.path(), &key).is_none());
        assert!(!dir.path().join(catalog_disk::file_name(&key)).exists());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);

        let second = query_gaia_cached_in(Some(dir.path()), &q, |_| {
            fetches.set(fetches.get() + 1);
            Ok(vec![])
        })
        .unwrap();
        assert_eq!(second.source, CatalogSource::Network, "an empty answer is not remembered either");
        assert!(second.rows.is_empty());
        assert_eq!(fetches.get(), 2);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    const VIZIER_ERROR_TSV: &str = "#\n#   VizieR Astronomical Server vizier.cds.unistra.fr\n#INFO\trequest=https://vizier.cds.unistra.fr/viz-bin/asu-tsv?-source=I%2f355%2fnope&-c=83.633083+%2b22.014472&-c.r=0.0100&-c.u=deg\n#INFO\tError=Table 'nope' does not exist in catalog: I/355\n";

    const EMPTY_CONE_TSV: &str = "#\n#   VizieR Astronomical Server vizier.cds.unistra.fr\n#INFO\tstatus=OK\n#RESOURCE=yCat_1355\n#Name: I/355\n#Table\tI_355_gaiadr3:\n#Name: I/355/gaiadr3\n#Column\tSource\t(I19)\tUnique source identifier\n#Column\tRA_ICRS\t(F15.11)\tRight ascension (ICRS) at Ep=2016.0\n#Column\tDE_ICRS\t(F15.11)\tDeclination (ICRS) at Ep=2016.0\n";

    #[test]
    fn a_vizier_error_answered_with_http_200_is_an_error_not_an_empty_cone() {
        let photometric = parse_gaia_tsv(VIZIER_ERROR_TSV).unwrap_err();
        let tie = parse_gaia_tie_tsv(VIZIER_ERROR_TSV).unwrap_err();
        for error in [photometric, tie] {
            assert_eq!(
                error,
                "VizieR answered with an error instead of the star list: Table 'nope' does not exist in catalog: I/355; try again in a few minutes"
            );
        }
        assert_eq!(parse_gaia_tsv(EMPTY_CONE_TSV).unwrap(), Vec::<CatalogRow>::new(), "a real empty cone stays empty");
        assert!(parse_gaia_tie_tsv(EMPTY_CONE_TSV).unwrap().is_empty());
    }

    #[test]
    fn an_empty_answer_is_not_remembered_so_the_next_query_asks_vizier_again() {
        let q = disk_query(203.0, -33.5);
        let fetches = std::cell::Cell::new(0usize);
        let empty = |_: &ConeQuery| {
            fetches.set(fetches.get() + 1);
            Ok(Vec::new())
        };
        query_gaia_cached_in(None, &q, empty).unwrap();
        let again = query_gaia_cached_in(None, &q, empty).unwrap();
        assert_eq!(fetches.get(), 2, "the second query must reach VizieR");
        assert_eq!(again.source, CatalogSource::Network);
        assert!(again.rows.is_empty());

        let tie = ConeQuery { mag_limit: Some(21.0), max_rows: 321, ..ConeQuery::new(204.0, -34.5, 0.03) };
        let tie_fetches = std::cell::Cell::new(0usize);
        let empty_tie = |_: &ConeQuery| {
            tie_fetches.set(tie_fetches.get() + 1);
            Ok(EMPTY_CONE_TSV.to_string())
        };
        query_gaia_tie_cached_in(None, &tie, empty_tie).unwrap();
        let again = query_gaia_tie_cached_in(None, &tie, empty_tie).unwrap();
        assert_eq!(tie_fetches.get(), 2, "the second tie cone must reach VizieR");
        assert_eq!(again.source, CatalogSource::Network);
        assert!(again.rows.is_empty());
    }

    #[cfg(feature = "vizier")]
    #[test]
    fn vizier_does_not_follow_a_redirect_to_another_host_or_to_plain_http() {
        use crate::infra::net::test_server::{serve, Resource};
        use std::io::{Read, Write};
        let elsewhere = serve(Resource::new(TIE_TSV.as_bytes().to_vec()));
        let location = format!("{}/viz-bin/asu-tsv", elsewhere.base);
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut chunk = [0u8; 1024];
            while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => request.extend_from_slice(&chunk[..n]),
                }
            }
            let reply = format!("HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            let _ = stream.write_all(reply.as_bytes());
        });
        let q = ConeQuery { mag_limit: Some(21.0), max_rows: 200, ..ConeQuery::new(80.1, -69.5, 0.03) };

        let err = vizier_tsv_from(&format!("http://127.0.0.1:{port}/viz-bin/asu-tsv"), &q, GAIA_TIE_TSV_COLUMNS, 5).unwrap_err();

        assert_eq!(
            err,
            format!("VizieR (127.0.0.1:{port}) redirected the request to an address that is not allowed; try again in a few minutes")
        );
        assert!(elsewhere.requests().is_empty(), "the redirect target was asked: {:?}", elsewhere.requests());
        assert_eq!(
            reqwest::Url::parse(VIZIER_ASU_TSV_URL).unwrap().host_str(),
            VIZIER_REDIRECT.hosts.first().copied(),
            "VizieR may redirect within its own host"
        );
    }

    #[cfg(feature = "vizier")]
    #[test]
    fn vizier_refuses_a_body_far_larger_than_the_rows_it_asked_for() {
        use crate::infra::net::test_server::{serve, Resource};
        let padding = "#INFO\tpadding line of an answer that never ends\n".repeat(20_000);
        let server = serve(Resource::new(padding.into_bytes()));
        let q = ConeQuery { mag_limit: Some(21.0), max_rows: 10, ..ConeQuery::new(80.1, -69.5, 0.03) };

        let err = match vizier_tsv_from(&format!("{}/viz-bin/asu-tsv", server.base), &q, GAIA_TIE_TSV_COLUMNS, 5) {
            Ok(body) => panic!("a {} byte answer was read in full for a cone of at most 10 stars", body.len()),
            Err(err) => err,
        };

        let host = server.base.trim_start_matches("http://").to_string();
        assert_eq!(
            err,
            format!("VizieR ({host}) sent more than {} bytes for a cone of at most 10 stars; try again in a few minutes", vizier_body_cap(10))
        );
    }

    #[test]
    fn a_network_failure_is_an_error_when_nothing_is_cached() {
        let q = disk_query(202.0, -32.0);
        let err = query_gaia_cached_in(None, &q, |_| Err("VizieR request failed: offline".to_string())).unwrap_err();
        assert_eq!(err, "VizieR request failed: offline");

        let dir = tempfile::tempdir().unwrap();
        let err = query_gaia_cached_in(Some(dir.path()), &q, |_| Err("VizieR request failed: offline".to_string()))
            .unwrap_err();
        assert_eq!(err, "VizieR request failed: offline");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0, "a failure leaves no file behind");
    }

    #[cfg(feature = "vizier")]
    #[test]
    fn a_vizier_that_hangs_up_is_named_by_its_host_without_the_request_url() {
        use std::io::Read;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut chunk = [0u8; 1024];
            while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = stream.read(&mut chunk).unwrap();
                if n == 0 {
                    break;
                }
                request.extend_from_slice(&chunk[..n]);
            }
            String::from_utf8_lossy(&request).into_owned()
        });
        let q = ConeQuery {
            ra: 117.182536,
            dec: 51.011914,
            radius_deg: 1.3756,
            mag_limit: Some(17.0),
            max_rows: 9447,
        };

        let err =
            query_gaia_from(&format!("http://127.0.0.1:{port}/viz-bin/asu-tsv"), &q).unwrap_err();

        let request = server.join().unwrap();
        assert!(
            request.starts_with("GET /viz-bin/asu-tsv?-source=I%2F355%2Fgaiadr3"),
            "{request}"
        );
        assert_eq!(
            err,
            format!("VizieR (127.0.0.1:{port}) closed the connection without answering; try again in a few minutes")
        );
    }

    #[cfg(feature = "vizier")]
    #[test]
    fn a_vizier_timeout_names_vizier_the_seconds_and_what_to_do() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut chunk = [0u8; 1024];
            while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => request.extend_from_slice(&chunk[..n]),
                }
            }
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/tab-separated-values\r\nContent-Length: 1000\r\nConnection: close\r\n\r\n#");
            std::thread::sleep(std::time::Duration::from_secs(3));
        });
        let q = ConeQuery { mag_limit: Some(21.0), max_rows: 200, ..ConeQuery::new(80.1, -69.5, 0.03) };
        let started = std::time::Instant::now();

        let err = vizier_tsv_from(&format!("http://127.0.0.1:{port}/viz-bin/asu-tsv"), &q, GAIA_TIE_TSV_COLUMNS, 1).unwrap_err();

        assert_eq!(
            err,
            format!("VizieR (127.0.0.1:{port}) did not finish answering within 1 s; it is slow or busy right now, try again in a few minutes")
        );
        assert!(started.elapsed() < std::time::Duration::from_millis(2500), "{:?}", started.elapsed());
    }

    #[cfg(feature = "vizier")]
    #[test]
    fn a_vizier_that_will_not_connect_or_answers_an_error_status_is_worded_with_its_limit_or_code() {
        assert_eq!(
            vizier_failure_text(VizierFault::Net(NetKind::ConnectTimeout), "vizier.cds.unistra.fr", VIZIER_TIE_TIMEOUT_SECS),
            "VizieR (vizier.cds.unistra.fr) did not accept the connection within 20 s; check the internet connection or a firewall, then try again"
        );
        assert_eq!(
            vizier_failure_text(VizierFault::Net(NetKind::ConnectTimeout), "vizier.cds.unistra.fr", 5),
            "VizieR (vizier.cds.unistra.fr) did not accept the connection within 5 s; check the internet connection or a firewall, then try again"
        );
        assert_eq!(
            vizier_failure_text(VizierFault::Status(503), "vizier.cds.unistra.fr", VIZIER_TIE_TIMEOUT_SECS),
            "VizieR (vizier.cds.unistra.fr) answered HTTP 503; try again in a few minutes"
        );
        assert_eq!(
            vizier_failure_text(VizierFault::Net(NetKind::Timeout), "vizier.cds.unistra.fr", VIZIER_TIE_TIMEOUT_SECS),
            "VizieR (vizier.cds.unistra.fr) did not finish answering within 150 s; it is slow or busy right now, try again in a few minutes"
        );
    }

    #[cfg(feature = "vizier")]
    #[test]
    fn a_refused_vizier_is_named_without_the_os_message() {
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let q = ConeQuery { mag_limit: Some(21.0), max_rows: 200, ..ConeQuery::new(80.1, -69.5, 0.03) };

        let err = vizier_tsv_from(&format!("http://127.0.0.1:{port}/viz-bin/asu-tsv"), &q, GAIA_TIE_TSV_COLUMNS, VIZIER_TIE_TIMEOUT_SECS)
            .unwrap_err();

        assert_eq!(
            err,
            format!("VizieR (127.0.0.1:{port}) refused the connection; check the internet connection or a firewall, then try again")
        );
        assert!(!err.contains("os error"), "{err}");
    }

    #[test]
    fn the_vizier_url_falls_back_to_the_constant() {
        assert_eq!(vizier_url(), VIZIER_ASU_TSV_URL);
        assert_eq!(ENV_VIZIER_URL, "ASTROBURST_VIZIER_URL");
    }

    #[test]
    fn the_spcc_cone_uses_the_g17_limit_and_a_one_hundredth_degree_floor() {
        let q = spcc_cone_query(203.0, -33.0, 0.002);
        assert_eq!(q.ra, 203.0);
        assert_eq!(q.dec, -33.0);
        assert_eq!(q.radius_deg, SPCC_MIN_CONE_RADIUS_DEG);
        assert_eq!(q.mag_limit, Some(SPCC_GAIA_MAG_LIMIT));
        assert_eq!(q.max_rows, SPCC_GAIA_MAX_ROWS);
        assert_eq!(spcc_cone_query(203.0, -33.0, 0.25).radius_deg, 0.25);
        assert_eq!(spcc_cone_query(203.0, -33.0, 9.0).radius_deg, MAX_CONE_RADIUS_DEG);
        assert_eq!((SPCC_GAIA_MAG_LIMIT, SPCC_GAIA_MAX_ROWS), (GAIA_MATCH_MAG_LIMIT, GAIA_MATCH_FALLBACK_ROWS));
    }

    #[test]
    fn the_solver_cone_clamps_its_radius_to_the_vizier_range_and_keeps_the_match_limit() {
        let q = solver_cone_query(83.82, -5.39, 0.8, 8476);
        assert_eq!((q.ra, q.dec, q.radius_deg, q.max_rows), (83.82, -5.39, 0.8, 8476));
        assert_eq!(q.mag_limit, Some(GAIA_MATCH_MAG_LIMIT));
        assert_eq!(solver_cone_query(0.0, 0.0, 12.0, 10).radius_deg, MAX_CONE_RADIUS_DEG);
        assert_eq!(solver_cone_query(0.0, 0.0, 0.0, 10).radius_deg, MIN_CONE_RADIUS_DEG);
        assert_eq!(solver_cone_query(0.0, 0.0, 1.0, 0).max_rows, 1);
    }

    #[test]
    fn vizier_query_params_carry_the_mag_limit_and_row_cap() {
        let q = ConeQuery { mag_limit: Some(17.5), max_rows: 1234, ..ConeQuery::new(83.633, 22.014, 0.5) };
        let params = vizier_query_params(&q);
        let get = |k: &str| params.iter().find(|(key, _)| *key == k).map(|(_, v)| v.as_str());
        assert_eq!(get("-source"), Some(GAIA_VIZIER_TABLE));
        assert_eq!(get("-out"), Some(GAIA_TSV_COLUMNS));
        assert_eq!(get("-out.max"), Some("1234"));
        assert_eq!(get("-c.u"), Some("deg"));
        assert_eq!(get("-c.r"), Some("0.5000"));
        assert_eq!(get("-c"), Some("83.633000 +22.014000"));
        assert_eq!(get("Gmag"), Some("<17.50"));

        let open = ConeQuery::new(10.0, -5.0, 9.0);
        let params = vizier_query_params(&open);
        assert!(params.iter().all(|(k, _)| *k != "Gmag"));
        assert_eq!(params.iter().find(|(k, _)| *k == "-c.r").unwrap().1, "5.0000");
    }

    const TIE_TSV: &str = "#\n#   synthetic cone in the VizieR asu-tsv layout\n\
Source\tRA_ICRS\tDE_ICRS\te_RA_ICRS\te_DE_ICRS\tpmRA\te_pmRA\tpmDE\te_pmDE\tPlx\te_Plx\tRApmRAcor\tDEpmDEcor\tRUWE\tsepsi\tSolved\tDup\tIPDfmp\tGmag\tBP-RP\n\
 \tdeg\tdeg\tmas\tmas\tmas/yr\tmas/yr\tmas/yr\tmas/yr\tmas\tmas\t \t \t \t \t \t \t \tmag\tmag\n\
----\t------\t------\t----\t----\t----\t----\t----\t----\t----\t----\t----\t----\t----\t----\t--\t-\t---\t----\t----\n\
1001\t080.10000000000\t-69.50000000000\t 0.2500\t 0.2400\t    1.500\t 0.300\t    1.700\t 0.350\t   0.9000\t 0.2800\t-0.0100\t-0.4500\t  1.200\t 6.000e+00\t95\t0\t  0\t19.000000\t\n\
1002\t080.20000000000\t-69.60000000000\t 0.1000\t 0.1000\t\t\t\t\t\t\t\t\t  0.950\t 0.000e+00\t3\t1\t 12\t17.500000\t 1.200000\n\
not a row\n";

    #[test]
    fn the_tie_cone_parses_every_quality_column_and_leaves_blank_cells_empty() {
        let rows = parse_gaia_tie_tsv(TIE_TSV).unwrap();
        assert_eq!(rows.len(), 2);
        let full = &rows[0];
        assert_eq!(full.id, "1001");
        assert_eq!((full.ra_deg, full.dec_deg), (80.1, -69.5));
        assert_eq!((full.e_ra_mas, full.e_dec_mas), (Some(0.25), Some(0.24)));
        assert_eq!((full.pm_ra_masyr, full.pm_dec_masyr), (Some(1.5), Some(1.7)));
        assert_eq!((full.e_pm_ra_masyr, full.e_pm_dec_masyr), (Some(0.3), Some(0.35)));
        assert_eq!((full.parallax_mas, full.e_parallax_mas), (Some(0.9), Some(0.28)));
        assert_eq!((full.ra_pm_ra_corr, full.dec_pm_dec_corr), (Some(-0.01), Some(-0.45)));
        assert_eq!((full.ruwe, full.sepsi), (Some(1.2), Some(6.0)));
        assert_eq!((full.solved, full.dup, full.ipd_frac_multi_peak), (Some(95), Some(false), Some(0.0)));
        assert_eq!((full.g, full.bp_rp), (Some(19.0), None));
        let two_parameter = &rows[1];
        assert_eq!((two_parameter.pm_ra_masyr, two_parameter.e_pm_dec_masyr, two_parameter.parallax_mas), (None, None, None));
        assert_eq!((two_parameter.solved, two_parameter.dup, two_parameter.ipd_frac_multi_peak), (Some(3), Some(true), Some(12.0)));
        assert_eq!(two_parameter.bp_rp, Some(1.2));
    }

    #[test]
    fn the_tie_cone_refuses_a_table_without_positions() {
        let err = parse_gaia_tie_tsv("Source\tGmag\n1\t12.0\n").unwrap_err();
        assert_eq!(err, "VizieR header line has no RA_ICRS column");
    }

    #[test]
    fn the_tie_cone_asks_vizier_for_the_quality_columns() {
        let q = ConeQuery { mag_limit: Some(21.0), max_rows: 1709, ..ConeQuery::new(80.657, -69.518, 0.029) };
        let params = vizier_cone_params(&q, GAIA_TIE_TSV_COLUMNS);
        let get = |k: &str| params.iter().find(|(key, _)| *key == k).map(|(_, v)| v.as_str());
        assert_eq!(get("-out"), Some(GAIA_TIE_TSV_COLUMNS));
        assert_eq!(get("-sort"), Some("Gmag"));
        assert_eq!(get("-out.max"), Some("1709"));
        assert_eq!(get("Gmag"), Some("<21.00"));
        for column in ["e_RA_ICRS", "e_pmRA", "e_pmDE", "e_Plx", "RUWE", "sepsi", "Solved", "Dup", "IPDfmp", "RApmRAcor", "DEpmDEcor"] {
            assert!(GAIA_TIE_TSV_COLUMNS.split(',').any(|c| c == column), "{column} missing");
        }
        assert_eq!(vizier_query_params(&q), vizier_cone_params(&q, GAIA_TSV_COLUMNS));
    }

    #[cfg(feature = "vizier")]
    #[test]
    fn the_tie_cone_returns_the_vizier_body_for_the_disk_cache() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut chunk = [0u8; 1024];
            while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = stream.read(&mut chunk).unwrap();
                if n == 0 {
                    break;
                }
                request.extend_from_slice(&chunk[..n]);
            }
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/tab-separated-values\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                TIE_TSV.len(),
                TIE_TSV
            );
            stream.write_all(reply.as_bytes()).unwrap();
            String::from_utf8_lossy(&request).into_owned()
        });
        let q = ConeQuery { mag_limit: Some(21.0), max_rows: 200, ..ConeQuery::new(80.1, -69.5, 0.03) };

        let body =
            vizier_tsv_from(&format!("http://127.0.0.1:{port}/viz-bin/asu-tsv"), &q, GAIA_TIE_TSV_COLUMNS, VIZIER_TIE_TIMEOUT_SECS).unwrap();

        let request = server.join().unwrap();
        assert!(request.contains("RUWE"), "{request}");
        assert!(request.contains("IPDfmp"), "{request}");
        assert_eq!(body, TIE_TSV);
    }

    #[cfg(feature = "vizier")]
    fn refused_vizier() -> (String, String) {
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        (format!("http://127.0.0.1:{port}/viz-bin/asu-tsv"), format!("127.0.0.1:{port}"))
    }

    #[cfg(feature = "vizier")]
    #[test]
    fn a_vizier_that_cannot_be_reached_is_retried_once_on_the_mirror_and_the_answer_names_its_host() {
        use crate::infra::net::test_server::{serve, Resource};
        let (dead, _) = refused_vizier();
        let mirror = serve(Resource::new(TIE_TSV.as_bytes().to_vec()));
        let mirror_url = format!("{}/viz-bin/asu-tsv", mirror.base);
        let mirror_host = mirror.base.trim_start_matches("http://").to_string();
        let q = ConeQuery { mag_limit: Some(21.0), max_rows: 200, ..ConeQuery::new(80.1, -69.5, 0.03) };

        let answer = vizier_tsv_first_answer(&[&dead, &mirror_url], &q, GAIA_TIE_TSV_COLUMNS, 5)
            .unwrap_or_else(|e| panic!("the mirror was not asked after a refused connection: {e}"));

        assert_eq!(answer, VizierAnswer { body: TIE_TSV.to_string(), host: mirror_host.clone() });
        assert_eq!(mirror.requests().len(), 1, "the mirror is asked once");
        let requests = mirror.requests();
        let target = &requests[0].target;
        assert!(target.starts_with("/viz-bin/asu-tsv?-source=I%2F355%2Fgaiadr3") && target.contains("RUWE"), "the same request goes to the mirror: {target}");

        let direct = vizier_tsv_first_answer(&[&mirror_url, &dead], &q, GAIA_TIE_TSV_COLUMNS, 5).unwrap();
        assert_eq!(direct.host, mirror_host, "a host that answers at once is the host named");
        assert_eq!(mirror.requests().len(), 2);
    }

    #[cfg(feature = "vizier")]
    const CDS_PAGE_UNAVAILABLE: &str = "<!DOCTYPE html>\n<html lang=\"en\"><head><title>Page unavailable</title></head><body><h1>Page unavailable</h1></body></html>\n";

    #[cfg(feature = "vizier")]
    #[test]
    fn an_error_status_from_the_first_address_sends_the_request_to_the_mirror_and_the_mirror_is_named() {
        use crate::infra::net::test_server::{serve, Resource};
        let q = ConeQuery { mag_limit: Some(21.0), max_rows: 200, ..ConeQuery::new(80.1, -69.5, 0.03) };
        for status in [404, 503, 429, 500] {
            let failing = serve(Resource::new(CDS_PAGE_UNAVAILABLE.as_bytes().to_vec()).status(status));
            let mirror = serve(Resource::new(TIE_TSV.as_bytes().to_vec()));
            let mirror_host = mirror.base.trim_start_matches("http://").to_string();
            let urls = [format!("{}/viz-bin/asu-tsv", failing.base), format!("{}/viz-bin/asu-tsv", mirror.base)];

            let answer = vizier_tsv_first_answer(&[&urls[0], &urls[1]], &q, GAIA_TIE_TSV_COLUMNS, 5)
                .unwrap_or_else(|e| panic!("the mirror was not asked after HTTP {status}: {e}"));

            assert_eq!(answer, VizierAnswer { body: TIE_TSV.to_string(), host: mirror_host }, "HTTP {status}");
            assert_eq!(failing.requests().len(), 1, "HTTP {status}: the first address is asked once");
            assert_eq!(mirror.requests().len(), 1, "HTTP {status}: the mirror is asked once");
        }
    }

    #[cfg(feature = "vizier")]
    #[test]
    fn a_web_page_answered_with_http_200_is_not_a_star_list_and_the_mirror_is_asked() {
        use crate::infra::net::test_server::{serve, Resource};
        let page = serve(Resource::new(format!("\r\n  {CDS_PAGE_UNAVAILABLE}").into_bytes()));
        let page_host = page.base.trim_start_matches("http://").to_string();
        let mirror = serve(Resource::new(TIE_TSV.as_bytes().to_vec()));
        let mirror_host = mirror.base.trim_start_matches("http://").to_string();
        let q = ConeQuery { mag_limit: Some(21.0), max_rows: 200, ..ConeQuery::new(80.1, -69.5, 0.03) };
        let urls = [format!("{}/viz-bin/asu-tsv", page.base), format!("{}/viz-bin/asu-tsv", mirror.base)];

        let answer = vizier_tsv_first_answer(&[&urls[0], &urls[1]], &q, GAIA_TIE_TSV_COLUMNS, 5)
            .unwrap_or_else(|e| panic!("the mirror was not asked after a web page: {e}"));
        assert_eq!(answer, VizierAnswer { body: TIE_TSV.to_string(), host: mirror_host });

        let err = vizier_tsv_from(&urls[0], &q, GAIA_TIE_TSV_COLUMNS, 5).unwrap_err();
        assert_eq!(err, format!("VizieR ({page_host}) answered with a web page instead of the star list; try again in a few minutes"));
    }

    #[cfg(feature = "vizier")]
    #[test]
    fn when_both_addresses_answer_an_error_status_the_error_keeps_both_texts() {
        use crate::infra::net::test_server::{serve, Resource};
        let first = serve(Resource::new(CDS_PAGE_UNAVAILABLE.as_bytes().to_vec()).status(404));
        let first_host = first.base.trim_start_matches("http://").to_string();
        let second = serve(Resource::new(b"busy".to_vec()).status(503));
        let second_host = second.base.trim_start_matches("http://").to_string();
        let q = ConeQuery { mag_limit: Some(21.0), max_rows: 200, ..ConeQuery::new(80.1, -69.5, 0.03) };
        let urls = [format!("{}/viz-bin/asu-tsv", first.base), format!("{}/viz-bin/asu-tsv", second.base)];

        let err = vizier_tsv_first_answer(&[&urls[0], &urls[1]], &q, GAIA_TIE_TSV_COLUMNS, 5).unwrap_err();

        assert_eq!(
            err,
            format!(
                "VizieR ({first_host}) answered HTTP 404; try again in a few minutes; the mirror was tried too: VizieR ({second_host}) answered HTTP 503; try again in a few minutes"
            )
        );

        let (refused, refused_host) = refused_vizier();
        let err = vizier_tsv_first_answer(&[&urls[0], &refused], &q, GAIA_TIE_TSV_COLUMNS, 5).unwrap_err();
        assert_eq!(
            err,
            format!(
                "VizieR ({first_host}) answered HTTP 404; try again in a few minutes; the mirror was tried too: VizieR ({refused_host}) refused the connection; check the internet connection or a firewall, then try again"
            )
        );
    }

    #[cfg(feature = "vizier")]
    #[test]
    fn a_vizier_error_report_or_an_empty_cone_from_the_first_address_is_final() {
        use crate::infra::net::test_server::{serve, Resource};
        let q = ConeQuery { mag_limit: Some(21.0), max_rows: 200, ..ConeQuery::new(80.1, -69.5, 0.03) };
        for body in [VIZIER_ERROR_TSV, EMPTY_CONE_TSV, TIE_TSV] {
            let first = serve(Resource::new(body.as_bytes().to_vec()));
            let first_host = first.base.trim_start_matches("http://").to_string();
            let mirror = serve(Resource::new(TIE_TSV.as_bytes().to_vec()));
            let urls = [format!("{}/viz-bin/asu-tsv", first.base), format!("{}/viz-bin/asu-tsv", mirror.base)];

            let answer = vizier_tsv_first_answer(&[&urls[0], &urls[1]], &q, GAIA_TIE_TSV_COLUMNS, 5).unwrap();

            assert_eq!(answer, VizierAnswer { body: body.to_string(), host: first_host });
            assert!(mirror.requests().is_empty(), "a VizieR answer is final: {body}");
        }
        assert!(parse_gaia_tie_tsv(VIZIER_ERROR_TSV).is_err());
    }

    #[cfg(feature = "vizier")]
    #[test]
    fn when_the_mirror_cannot_be_reached_either_the_error_names_both_hosts() {
        let (first, first_host) = refused_vizier();
        let (second, second_host) = refused_vizier();
        let q = ConeQuery { mag_limit: Some(21.0), max_rows: 200, ..ConeQuery::new(80.1, -69.5, 0.03) };

        let err = vizier_tsv_first_answer(&[&first, &second], &q, GAIA_TIE_TSV_COLUMNS, 5).unwrap_err();

        let advice = "check the internet connection or a firewall, then try again";
        assert_eq!(
            err,
            format!("VizieR ({first_host}) refused the connection; {advice}; the mirror was tried too: VizieR ({second_host}) refused the connection; {advice}")
        );
    }

    #[cfg(feature = "vizier")]
    #[test]
    fn the_default_address_has_the_harvard_mirror_behind_it_and_may_redirect_within_either_host() {
        assert_eq!(vizier_urls(), [VIZIER_ASU_TSV_URL, VIZIER_MIRROR_ASU_TSV_URL]);
        assert_eq!(reqwest::Url::parse(VIZIER_MIRROR_ASU_TSV_URL).unwrap().host_str(), Some(VIZIER_MIRROR_HOST));
        assert_eq!(
            reqwest::Url::parse(VIZIER_MIRROR_ASU_TSV_URL).unwrap().path(),
            reqwest::Url::parse(VIZIER_ASU_TSV_URL).unwrap().path(),
            "the mirror has the same interface"
        );
        assert!(VIZIER_REDIRECT.hosts.contains(&VIZIER_MIRROR_HOST), "{:?}", VIZIER_REDIRECT.hosts);
        assert!(is_vizier_mirror("vizier.cfa.harvard.edu") && !is_vizier_mirror("vizier.cds.unistra.fr"));
    }

    #[test]
    fn the_host_that_answered_a_cone_is_remembered_in_memory_and_with_the_disk_cache() {
        let dir = tempfile::tempdir().unwrap();
        let q = ConeQuery { ra: 211.2345, dec: -17.6543, radius_deg: 0.02, mag_limit: Some(21.0), max_rows: 321 };
        let fetch = |q: &ConeQuery| {
            note_answering_host(ConeKind::Tie, q, VIZIER_MIRROR_HOST);
            Ok(TIE_TSV.to_string())
        };
        let first = query_gaia_tie_cached_in(Some(dir.path()), &q, fetch).unwrap();
        assert_eq!(first.source, CatalogSource::Network);
        assert_eq!(answering_host(ConeKind::Tie, &q).as_deref(), Some(VIZIER_MIRROR_HOST));
        assert_eq!(answering_host(ConeKind::Photometric, &q), None, "a tie cone says nothing about the photometric cone of the same field");

        forget_tie_cone(&q);
        forget_answering_host(ConeKind::Tie, &q);
        let again = query_gaia_tie_cached_in(Some(dir.path()), &q, |_| Err("the disk cache holds this cone".to_string())).unwrap();
        assert_eq!(again.source, CatalogSource::Disk);
        assert_eq!(answering_host(ConeKind::Tie, &q).as_deref(), Some(VIZIER_MIRROR_HOST), "the cached cone still names the host that answered");

        let rows_dir = tempfile::tempdir().unwrap();
        let rows_query = ConeQuery { ra: 212.3456, dec: -18.7654, radius_deg: 0.02, mag_limit: Some(17.0), max_rows: 123 };
        let stars = parse_gaia_tsv(ASU_TSV).unwrap();
        assert!(!stars.is_empty());
        let fetched = query_gaia_cached_in(Some(rows_dir.path()), &rows_query, |q| {
            note_answering_host(ConeKind::Photometric, q, VIZIER_MIRROR_HOST);
            Ok(stars.clone())
        })
        .unwrap();
        assert_eq!(fetched.source, CatalogSource::Network);
        let stored = catalog_disk::load(rows_dir.path(), &catalog_cache_key(&rows_query)).expect("the cone is on disk");
        assert_eq!(stored.host.as_deref(), Some(VIZIER_MIRROR_HOST));
    }
}
