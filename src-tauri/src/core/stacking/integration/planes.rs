use std::borrow::Cow;

use anyhow::{bail, Result};
use ndarray::Array2;
use rayon::prelude::*;

use crate::core::alignment::affine::AffineTransform;
use crate::core::imaging::sampling::bicubic_with_weights;
use crate::core::stacking::combine::FRAME_STATS_MAX_SAMPLES;
use crate::math::median::median_f32_mut;
use crate::types::stacking::{ProductPlanes, WeightKind};

pub const W_NO_ERROR_PLANE_MIXED: &str = "No ERR plane was produced: frame(s) {list} of {total} have no error plane, so the error of the pixels they contribute to is not known.";
pub const W_NO_ERROR_PLANE_COMBINE: &str = "No ERR plane was produced: errors are propagated through the mean combine only, and the combine is {combine}.";
pub const W_WEIGHT_PLANES_UNUSED_MIXED: &str = "The weight planes of frame(s) {with} were not used as weights: frame(s) {without} of {total} have none, so every frame keeps the weight it would have without them.";
pub const W_WEIGHT_PLANES_UNUSED_COMBINE: &str = "The weight planes of the frames were not used as weights: only the mean combine uses weights, and the combine is {combine}.";
pub const W_WEIGHT_PLANES_UNUSED_KINDS: &str = "The weight planes of the frames were not used as weights: frame(s) {ivar} of {total} carry an inverse variance and frame(s) {relative} a relative weight, which cannot be compared, so every frame keeps the weight it would have without them.";

#[derive(Debug, Clone, Default)]
pub struct FramePlanes {
    pub excluded: Option<Array2<u8>>,
    pub sigma: Option<Array2<f32>>,
    pub sigma_is_weight: bool,
    pub weight: Option<Array2<f32>>,
    pub weight_is_inverse_variance: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WeightSource {
    InverseVariance,
    Relative,
}

impl FramePlanes {
    pub fn is_empty(&self) -> bool {
        self.excluded.is_none() && self.sigma.is_none() && self.weight.is_none()
    }

    pub fn weight_source(&self) -> Option<WeightSource> {
        match (&self.weight, &self.sigma) {
            (Some(_), _) if self.weight_is_inverse_variance => Some(WeightSource::InverseVariance),
            (Some(_), _) => Some(WeightSource::Relative),
            (None, Some(_)) if self.sigma_is_weight => Some(WeightSource::InverseVariance),
            _ => None,
        }
    }
}

pub(crate) fn holds_no_data(weight: f32) -> bool {
    !(weight.is_finite() && weight > 0.0)
}

pub(crate) fn planes_in_use(planes: &[FramePlanes]) -> bool {
    planes.iter().any(|frame| !frame.is_empty())
}

pub(crate) fn check_planes(images: &[Array2<f32>], planes: &[FramePlanes]) -> Result<()> {
    if planes.is_empty() {
        return Ok(());
    }
    if planes.len() != images.len() {
        bail!(
            "{} sets of companion planes were given for {} frames; pass one set per frame",
            planes.len(),
            images.len()
        );
    }
    for (i, (image, frame)) in images.iter().zip(planes).enumerate() {
        let dims = image.dim();
        let other = [
            frame.excluded.as_ref().map(|plane| plane.dim()),
            frame.sigma.as_ref().map(|plane| plane.dim()),
            frame.weight.as_ref().map(|plane| plane.dim()),
        ]
        .into_iter()
        .flatten()
        .find(|plane| *plane != dims);
        if let Some((rows, cols)) = other {
            bail!(
                "A companion plane of frame {} is {}x{} while the frame is {}x{}",
                i + 1,
                cols,
                rows,
                dims.1,
                dims.0
            );
        }
    }
    Ok(())
}

pub(crate) fn without_excluded<'a>(image: &'a Array2<f32>, planes: Option<&FramePlanes>) -> (Cow<'a, Array2<f32>>, u64) {
    let Some(planes) = planes else {
        return (Cow::Borrowed(image), 0);
    };
    let weightless = planes.sigma.as_ref().filter(|_| planes.sigma_is_weight);
    if planes.excluded.is_none() && weightless.is_none() && planes.weight.is_none() {
        return (Cow::Borrowed(image), 0);
    }
    let mut blanked = image.clone();
    let mut count = 0u64;
    for ((y, x), value) in blanked.indexed_iter_mut() {
        let flagged = planes.excluded.as_ref().is_some_and(|excluded| excluded[[y, x]] != 0)
            || weightless.is_some_and(|sigma| !sigma[[y, x]].is_finite())
            || planes.weight.as_ref().is_some_and(|weight| holds_no_data(weight[[y, x]]));
        if flagged {
            count += u64::from(value.is_finite());
            *value = f32::NAN;
        }
    }
    (Cow::Owned(blanked), count)
}

pub(crate) fn cropped_plane(plane: &Array2<f32>, rows: usize, cols: usize) -> Cow<'_, Array2<f32>> {
    if plane.dim() == (rows, cols) && plane.is_standard_layout() {
        Cow::Borrowed(plane)
    } else {
        Cow::Owned(plane.slice(ndarray::s![..rows, ..cols]).to_owned())
    }
}

pub(crate) fn resampled_sigma(
    frame: &Array2<f32>,
    sigma: &Array2<f32>,
    to_frame: &AffineTransform,
    out_rows: usize,
    out_cols: usize,
) -> Array2<f32> {
    let (rows, cols) = frame.dim();
    let mut out = vec![f32::NAN; out_rows * out_cols];
    let frame = frame.as_standard_layout();
    let sigma = sigma.as_standard_layout();
    if let (Some(values), Some(errors), true) = (frame.as_slice(), sigma.as_slice(), rows > 0 && cols > 0 && out_cols > 0) {
        let (max_x, max_y) = (cols as f64 - 0.5, rows as f64 - 0.5);
        out.par_chunks_mut(out_cols).enumerate().for_each(|(y, row)| {
            for (x, slot) in row.iter_mut().enumerate() {
                let (sx, sy) = to_frame.map(x as f64, y as f64);
                if sx < -0.5 || sy < -0.5 || sx > max_x || sy > max_y {
                    continue;
                }
                let sampled = bicubic_with_weights(values, rows, cols, sy, sx);
                if sampled.value.is_finite() {
                    let variance: f64 = sampled.weights().map(|(index, weight)| (weight * errors[index] as f64).powi(2)).sum();
                    *slot = variance.sqrt() as f32;
                }
            }
        });
    }
    Array2::from_shape_vec((out_rows, out_cols), out).expect("one value per output pixel")
}

pub(crate) fn resampled_weight(weight: &Array2<f32>, aligned: &Array2<f32>, to_frame: &AffineTransform) -> Array2<f32> {
    let (rows, cols) = weight.dim();
    Array2::from_shape_fn(aligned.dim(), |(y, x)| {
        if !aligned[[y, x]].is_finite() {
            return 0.0;
        }
        let (sx, sy) = to_frame.map(x as f64, y as f64);
        let (nearest_x, nearest_y) = (sx.round(), sy.round());
        if nearest_x < 0.0 || nearest_y < 0.0 || nearest_x >= cols as f64 || nearest_y >= rows as f64 {
            0.0
        } else {
            weight[[nearest_y as usize, nearest_x as usize]]
        }
    })
}

pub(crate) fn typical_inverse_variance(sigma: &[f32], sigma_scale: f64) -> f64 {
    let stride = (sigma.len() / FRAME_STATS_MAX_SAMPLES).max(1);
    let mut weights: Vec<f32> = sigma
        .iter()
        .step_by(stride)
        .map(|&s| s as f64 * sigma_scale)
        .filter(|s| s.is_finite() && *s > 0.0)
        .map(|s| (1.0 / (s * s)) as f32)
        .filter(|w| w.is_finite() && *w > 0.0)
        .collect();
    if weights.is_empty() {
        return 1.0;
    }
    median_f32_mut(&mut weights) as f64
}

pub(crate) fn typical_weight(weight: &[f32], sigma_scale: f64) -> f64 {
    let stride = (weight.len() / FRAME_STATS_MAX_SAMPLES).max(1);
    let mut weights: Vec<f32> = weight
        .iter()
        .step_by(stride)
        .map(|&w| (w as f64 / (sigma_scale * sigma_scale)) as f32)
        .filter(|&w| !holds_no_data(w))
        .collect();
    if weights.is_empty() {
        return 1.0;
    }
    median_f32_mut(&mut weights) as f64
}

pub(crate) fn plane_weight(weight: f32, sigma_scale: f64, factor: f64, unit: f64) -> f64 {
    if holds_no_data(weight) {
        return 0.0;
    }
    let scaled = factor * weight as f64 / (sigma_scale * sigma_scale * unit);
    if scaled.is_finite() && scaled > 0.0 {
        scaled
    } else {
        0.0
    }
}

pub(crate) struct PlanePlan {
    pub propagate: bool,
    pub weighted: bool,
    pub relative: bool,
    pub dq_frames: usize,
    pub error_frames: usize,
    pub weight_frames: usize,
    pub warnings: Vec<String>,
}

fn frame_list(inputs: &[usize]) -> String {
    inputs.iter().map(|i| (i + 1).to_string()).collect::<Vec<_>>().join(", ")
}

pub(crate) fn plan_planes(planes: &[FramePlanes], members: &[usize], total: usize, other_combine: Option<&str>) -> PlanePlan {
    let of = |wanted: &dyn Fn(&FramePlanes) -> bool| -> Vec<usize> {
        members.iter().copied().filter(|&i| planes.get(i).is_some_and(wanted)).collect()
    };
    let with_sigma = of(&|frame| frame.sigma.is_some());
    let with_weight = of(&|frame| frame.weight_source().is_some());
    let with_inverse_variance = of(&|frame| frame.weight_source() == Some(WeightSource::InverseVariance));
    let with_relative = of(&|frame| frame.weight_source() == Some(WeightSource::Relative));
    let with_dq = of(&|frame| frame.excluded.is_some());
    let lacking = |having: &[usize]| -> Vec<usize> { members.iter().copied().filter(|i| !having.contains(i)).collect() };
    let mut warnings = Vec::new();
    let every_frame_has_sigma = with_sigma.len() == members.len();
    if !with_sigma.is_empty() && !every_frame_has_sigma {
        warnings.push(
            W_NO_ERROR_PLANE_MIXED
                .replace("{list}", &frame_list(&lacking(&with_sigma)))
                .replace("{total}", &total.to_string()),
        );
    }
    if every_frame_has_sigma {
        if let Some(combine) = other_combine {
            warnings.push(W_NO_ERROR_PLANE_COMBINE.replace("{combine}", combine));
        }
    }
    let every_frame_has_weight = !with_weight.is_empty() && with_weight.len() == members.len();
    if !with_weight.is_empty() && !every_frame_has_weight {
        warnings.push(
            W_WEIGHT_PLANES_UNUSED_MIXED
                .replace("{with}", &frame_list(&with_weight))
                .replace("{without}", &frame_list(&lacking(&with_weight)))
                .replace("{total}", &total.to_string()),
        );
    }
    let one_kind = with_inverse_variance.is_empty() || with_relative.is_empty();
    if every_frame_has_weight && !one_kind {
        warnings.push(
            W_WEIGHT_PLANES_UNUSED_KINDS
                .replace("{ivar}", &frame_list(&with_inverse_variance))
                .replace("{relative}", &frame_list(&with_relative))
                .replace("{total}", &total.to_string()),
        );
    }
    if every_frame_has_weight && one_kind {
        if let Some(combine) = other_combine {
            warnings.push(W_WEIGHT_PLANES_UNUSED_COMBINE.replace("{combine}", combine));
        }
    }
    for message in &warnings {
        log::warn!("{}", message);
    }
    let weighted = every_frame_has_weight && one_kind && other_combine.is_none();
    PlanePlan {
        propagate: every_frame_has_sigma && !with_sigma.is_empty() && other_combine.is_none(),
        weighted,
        relative: weighted && !with_relative.is_empty(),
        dq_frames: with_dq.len(),
        error_frames: with_sigma.len(),
        weight_frames: with_weight.len(),
        warnings,
    }
}

impl PlanePlan {
    pub(crate) fn product(
        &self,
        error: Option<Array2<f32>>,
        weight: Array2<f32>,
        weight_kind: WeightKind,
        excluded_pixels: u64,
    ) -> ProductPlanes {
        ProductPlanes {
            error: error.filter(|_| self.propagate),
            weight,
            weight_kind,
            dq_frames: self.dq_frames,
            error_frames: self.error_frames,
            weight_frames: self.weight_frames,
            excluded_pixels,
        }
    }
}
