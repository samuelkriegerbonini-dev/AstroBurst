use ndarray::Array2;

use crate::core::imaging::dq_flags::DqTable;
use crate::core::imaging::layer_roles::{sigma_with_no_data, LayerRole};
use crate::core::stacking::mosaic::dq_exclusion_of;
use crate::core::stacking::planes::FramePlanes;
use crate::infra::image_source::{list_planes, load_plane, load_plane_header, resolve_plane, CompanionOrigin, PlaneInfo};
use crate::types::header::HduHeader;
use crate::types::image_ref::{ImageRef, PlaneSelector};
use crate::types::stacking::{WeightKind, WEIGHT_KIND_CARD};

const DRIZZLE_WEIGHT_EXTNAME: &str = "WHT";
const DEFAULT_EXTVER: i64 = 1;
const RESAMPLE_WEIGHT_CARD: &str = "RESWHT";
const RESAMPLE_INVERSE_VARIANCE: &str = "ivm";
const RESAMPLE_EXPOSURE_TIME: &str = "exptime";

pub const W_DQ_TABLE_UNKNOWN: &str = "Frame(s) {list} of {total}: the data quality plane has no known flag table (the header names neither JWST, Roman nor HST ACS or WFC3), so it excluded no pixel.";
pub const W_DQ_UNUSABLE: &str = "Frame(s) {list} of {total}: the data quality plane was not used, because it could not be read as whole numbers of the size of the frame.";
pub const W_ERROR_UNUSABLE: &str = "Frame(s) {list} of {total}: the error or weight plane was not used, because it could not be read at the size of the frame.";
pub const W_ERROR_ASSUMED: &str = "Frame(s) {list} of {total}: the file does not say what its weight or error plane holds, so a WEIGHT or WGT plane was taken as an inverse variance and a STAT plane as a variance; the weights and the ERR extension of the product rely on that.";
pub const W_DRIZZLE_WEIGHT_UNUSED: &str = "Frame(s) {list} of {total}: the WHT plane was not used, because the frame has an inverse variance plane, which sets its weight.";
pub const W_WHT_ASSUMED: &str = "Frame(s) {list} of {total}: the file does not say what its WHT plane holds (no WHTTYPE or RESWHT card), so it was taken as a relative weight; the weights and the WHT extension of the product rely on that.";
pub const W_WHT_KIND_UNKNOWN: &str = "Frame(s) {list} of {total}: the WHTTYPE or RESWHT card of the WHT plane names a weight that is not known, so it was taken as a relative weight; the weights and the WHT extension of the product rely on that.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompanionIssue {
    DqTableUnknown,
    DqUnusable,
    ErrorUnusable,
    ErrorAssumed,
    DrizzleWeightUnused,
    DrizzleWeightAssumed,
    DrizzleWeightKindUnknown,
}

impl CompanionIssue {
    const ALL: [CompanionIssue; 7] = [
        CompanionIssue::DqTableUnknown,
        CompanionIssue::DqUnusable,
        CompanionIssue::ErrorUnusable,
        CompanionIssue::ErrorAssumed,
        CompanionIssue::DrizzleWeightUnused,
        CompanionIssue::DrizzleWeightAssumed,
        CompanionIssue::DrizzleWeightKindUnknown,
    ];

    fn text(self) -> &'static str {
        match self {
            CompanionIssue::DqTableUnknown => W_DQ_TABLE_UNKNOWN,
            CompanionIssue::DqUnusable => W_DQ_UNUSABLE,
            CompanionIssue::ErrorUnusable => W_ERROR_UNUSABLE,
            CompanionIssue::ErrorAssumed => W_ERROR_ASSUMED,
            CompanionIssue::DrizzleWeightUnused => W_DRIZZLE_WEIGHT_UNUSED,
            CompanionIssue::DrizzleWeightAssumed => W_WHT_ASSUMED,
            CompanionIssue::DrizzleWeightKindUnknown => W_WHT_KIND_UNKNOWN,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct FrameCompanions {
    pub planes: FramePlanes,
    pub issues: Vec<CompanionIssue>,
}

struct DrizzleWeight {
    plane: ImageRef,
    inverse_variance: bool,
    assumption: Option<CompanionIssue>,
}

pub fn load_frame_planes(path: &str, dims: (usize, usize)) -> FrameCompanions {
    let mut found = FrameCompanions::default();
    let reference = ImageRef::parse(path);
    let (companions, info) = match resolve_plane(&reference) {
        Ok(resolved) => resolved,
        Err(error) => {
            log::debug!("no companion planes resolved for {}: {error:#}", path);
            return found;
        }
    };
    if info.is_dq || info.is_err {
        return found;
    }
    if let Some(dq_ref) = companions.dq.as_ref() {
        let header = load_plane_header(&reference).unwrap_or_else(|_| HduHeader::empty());
        match dq_exclusion_of(dq_ref, &header, dims) {
            Some((_, DqTable::Unknown)) => found.issues.push(CompanionIssue::DqTableUnknown),
            Some((excluded, _)) => found.planes.excluded = Some(excluded),
            None => found.issues.push(CompanionIssue::DqUnusable),
        }
    }
    let stored_error = companions
        .err
        .as_ref()
        .zip(info.pairing.err.as_ref())
        .filter(|(_, choice)| choice.origin != CompanionOrigin::Recipe);
    if let Some((err_ref, choice)) = stored_error {
        let sigma = load_plane(err_ref)
            .map_err(|error| log::warn!("The error plane {} cannot be read: {error:#}", err_ref.cache_key()))
            .ok()
            .filter(|layer| layer.arr.dim() == dims)
            .and_then(|layer| sigma_with_no_data(choice.role, &layer.arr));
        match sigma {
            Some((sigma, _)) => {
                found.planes.sigma = Some(sigma);
                found.planes.sigma_is_weight = choice.role == LayerRole::InverseVariance;
                if choice.assumed {
                    found.issues.push(CompanionIssue::ErrorAssumed);
                }
            }
            None => found.issues.push(CompanionIssue::ErrorUnusable),
        }
    }
    let error_plane = stored_error.map(|(err_ref, _)| err_ref);
    let Some(weight) = drizzle_weight_of(&reference, &info, error_plane) else {
        return found;
    };
    if stored_error.is_some_and(|(_, choice)| choice.role == LayerRole::InverseVariance) {
        found.issues.push(CompanionIssue::DrizzleWeightUnused);
        return found;
    }
    let Some(values) = load_weight_plane(&weight.plane, dims) else {
        found.issues.push(CompanionIssue::ErrorUnusable);
        return found;
    };
    found.issues.extend(weight.assumption);
    if weight.inverse_variance && found.planes.sigma.is_none() {
        if let Some((sigma, _)) = sigma_with_no_data(LayerRole::InverseVariance, &values) {
            found.planes.sigma = Some(sigma);
            found.planes.sigma_is_weight = true;
        }
        return found;
    }
    found.planes.weight = Some(values);
    found.planes.weight_is_inverse_variance = weight.inverse_variance;
    found
}

fn load_weight_plane(plane: &ImageRef, dims: (usize, usize)) -> Option<Array2<f32>> {
    load_plane(plane)
        .map_err(|error| log::warn!("The WHT plane {} cannot be read: {error:#}", plane.cache_key()))
        .ok()
        .map(|layer| layer.arr)
        .filter(|values| values.dim() == dims)
}

fn drizzle_weight_of(reference: &ImageRef, info: &PlaneInfo, error_plane: Option<&ImageRef>) -> Option<DrizzleWeight> {
    let Ok((planes, false)) = list_planes(&reference.path) else {
        return None;
    };
    let hdu = planes.iter().find(|hdu| {
        hdu.has_data
            && hdu.extname.as_deref().is_some_and(|name| name.trim().eq_ignore_ascii_case(DRIZZLE_WEIGHT_EXTNAME))
            && hdu.extver.unwrap_or(DEFAULT_EXTVER) == info.extver.unwrap_or(DEFAULT_EXTVER)
            && info.kind != PlaneSelector::Hdu(hdu.index)
            && !error_plane.is_some_and(|plane| plane.path == reference.path && plane.plane == PlaneSelector::Hdu(hdu.index))
    })?;
    let plane = ImageRef::hdu(&reference.path, hdu.index);
    let header = load_plane_header(&plane).unwrap_or_else(|_| HduHeader::empty());
    let (inverse_variance, assumption) = drizzle_weight_meaning(&header);
    Some(DrizzleWeight { plane, inverse_variance, assumption })
}

fn drizzle_weight_meaning(header: &HduHeader) -> (bool, Option<CompanionIssue>) {
    if let Some(stated) = header.get(WEIGHT_KIND_CARD) {
        return match WeightKind::from_name(stated) {
            Some(kind) => (kind.is_inverse_variance(), None),
            None => (false, Some(CompanionIssue::DrizzleWeightKindUnknown)),
        };
    }
    let Some(resampled) = header.get(RESAMPLE_WEIGHT_CARD).map(str::trim) else {
        return (false, Some(CompanionIssue::DrizzleWeightAssumed));
    };
    if resampled.eq_ignore_ascii_case(RESAMPLE_INVERSE_VARIANCE) {
        (true, None)
    } else if resampled.eq_ignore_ascii_case(RESAMPLE_EXPOSURE_TIME) {
        (false, None)
    } else {
        (false, Some(CompanionIssue::DrizzleWeightKindUnknown))
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CompanionKinds {
    pub sigma: bool,
    pub mask: bool,
    pub weight: bool,
}

pub fn companion_kinds(path: &str) -> CompanionKinds {
    let reference = ImageRef::parse(path);
    let Ok((companions, info)) = resolve_plane(&reference) else {
        return CompanionKinds::default();
    };
    if info.is_dq || info.is_err {
        return CompanionKinds::default();
    }
    let stored_error = companions
        .err
        .as_ref()
        .zip(info.pairing.err.as_ref())
        .filter(|(_, choice)| choice.origin != CompanionOrigin::Recipe);
    let error_is_inverse_variance = stored_error.is_some_and(|(_, choice)| choice.role == LayerRole::InverseVariance);
    let weight = drizzle_weight_of(&reference, &info, stored_error.map(|(err_ref, _)| err_ref)).filter(|_| !error_is_inverse_variance);
    let weight_as_sigma = stored_error.is_none() && weight.as_ref().is_some_and(|weight| weight.inverse_variance);
    CompanionKinds {
        sigma: stored_error.is_some() || weight_as_sigma,
        mask: companions.dq.is_some() || error_is_inverse_variance || weight.is_some(),
        weight: weight.is_some() && !weight_as_sigma,
    }
}

pub fn issue_warnings(per_frame: &[Vec<CompanionIssue>]) -> Vec<String> {
    let total = per_frame.len().to_string();
    CompanionIssue::ALL
        .iter()
        .filter_map(|issue| {
            let frames: Vec<String> = per_frame
                .iter()
                .enumerate()
                .filter(|(_, issues)| issues.contains(issue))
                .map(|(i, _)| (i + 1).to_string())
                .collect();
            (!frames.is_empty()).then(|| issue.text().replace("{list}", &frames.join(", ")).replace("{total}", &total))
        })
        .inspect(|message| log::warn!("{}", message))
        .collect()
}
