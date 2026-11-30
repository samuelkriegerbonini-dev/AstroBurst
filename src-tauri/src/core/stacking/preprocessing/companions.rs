use crate::core::imaging::dq_flags::DqTable;
use crate::core::imaging::layer_roles::{sigma_with_no_data, LayerRole};
use crate::core::stacking::mosaic::dq_exclusion_of;
use crate::core::stacking::planes::FramePlanes;
use crate::infra::image_source::{load_plane, load_plane_header, resolve_plane, CompanionOrigin};
use crate::types::header::HduHeader;
use crate::types::image_ref::ImageRef;

pub const W_DQ_TABLE_UNKNOWN: &str = "Frame(s) {list} of {total}: the data quality plane has no known flag table (the header names neither JWST, Roman nor HST ACS or WFC3), so it excluded no pixel.";
pub const W_DQ_UNUSABLE: &str = "Frame(s) {list} of {total}: the data quality plane was not used, because it could not be read as whole numbers of the size of the frame.";
pub const W_ERROR_UNUSABLE: &str = "Frame(s) {list} of {total}: the error or weight plane was not used, because it could not be read at the size of the frame.";
pub const W_ERROR_ASSUMED: &str = "Frame(s) {list} of {total}: the file does not say what its weight or error plane holds, so a WEIGHT or WGT plane was taken as an inverse variance and a STAT plane as a variance; the weights and the ERR extension of the product rely on that.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompanionIssue {
    DqTableUnknown,
    DqUnusable,
    ErrorUnusable,
    ErrorAssumed,
}

impl CompanionIssue {
    const ALL: [CompanionIssue; 4] = [
        CompanionIssue::DqTableUnknown,
        CompanionIssue::DqUnusable,
        CompanionIssue::ErrorUnusable,
        CompanionIssue::ErrorAssumed,
    ];

    fn text(self) -> &'static str {
        match self {
            CompanionIssue::DqTableUnknown => W_DQ_TABLE_UNKNOWN,
            CompanionIssue::DqUnusable => W_DQ_UNUSABLE,
            CompanionIssue::ErrorUnusable => W_ERROR_UNUSABLE,
            CompanionIssue::ErrorAssumed => W_ERROR_ASSUMED,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct FrameCompanions {
    pub planes: FramePlanes,
    pub issues: Vec<CompanionIssue>,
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
    found
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CompanionKinds {
    pub sigma: bool,
    pub mask: bool,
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
    CompanionKinds {
        sigma: stored_error.is_some(),
        mask: companions.dq.is_some() || stored_error.is_some_and(|(_, choice)| choice.role == LayerRole::InverseVariance),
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
