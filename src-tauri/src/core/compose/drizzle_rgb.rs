use ndarray::{Array2, Zip, s};

use crate::core::alignment::pair::{align_pair_recorded, log_alignment, AlignReference};
use crate::core::compose::white_balance;
use crate::core::imaging::scnr;
use crate::core::imaging::stats;
use crate::types::image::{StfParams, AutoStfConfig};
use crate::core::imaging::stf;
pub use crate::types::compose::{
    WhiteBalance, ChannelStats, DrizzleRgbConfig, DrizzleRgbResult,
};

pub struct DrizzleRgbChannels {
    pub r: Option<Array2<f32>>,
    pub g: Option<Array2<f32>>,
    pub b: Option<Array2<f32>>,
    pub frame_count_r: usize,
    pub frame_count_g: usize,
    pub frame_count_b: usize,
    pub rejected_pixels: u64,
    pub input_dims: (usize, usize),
    pub scale: f64,
    pub planes: [Option<ProductPlanes>; 3],
}

pub struct RgbProductPlanes {
    pub error: Option<[Array2<f32>; 3]>,
    pub weight: [Array2<f32>; 3],
    pub weight_kinds: [Option<WeightKind>; 3],
}

pub struct ProcessedDrizzleRgb {
    pub r_stretched: Array2<f32>,
    pub g_stretched: Array2<f32>,
    pub b_stretched: Array2<f32>,
    pub r_wb: Array2<f32>,
    pub g_wb: Array2<f32>,
    pub b_wb: Array2<f32>,
    pub output_dims: (usize, usize),
    pub stf_r: StfParams,
    pub stf_g: StfParams,
    pub stf_b: StfParams,
    pub stats_r: ChannelStats,
    pub stats_g: ChannelStats,
    pub stats_b: ChannelStats,
    pub scnr_applied: bool,
    pub warnings: Vec<String>,
    pub planes: Option<RgbProductPlanes>,
    pub plane_notes: Vec<String>,
}

const CHANNEL_LABELS: [&str; 3] = ["R", "G", "B"];

pub const WEIGHT_KIND_SYNTHESISED: &str = "synthesised";
pub const W_RGB_NO_PLANES: &str = "No ERR or WHT extension was written: the frames of channel(s) {list} have no data quality, error or weight planes.";
pub const W_RGB_NO_ERROR: &str = "No ERR extension was written: channel(s) {list} have no error plane.";

struct ChannelCompanions {
    error: Option<Array2<f32>>,
    weight: Array2<f32>,
    kind: Option<WeightKind>,
}

fn rgb_product_planes(
    mut companions: [Option<ChannelCompanions>; 3],
    missing: Option<usize>,
    factors: [f64; 3],
    dims: (usize, usize),
) -> (Option<RgbProductPlanes>, Vec<String>) {
    let drizzled: Vec<usize> = (0..CHANNEL_LABELS.len()).filter(|&idx| Some(idx) != missing).collect();
    let labels = |wanted: &dyn Fn(Option<&ChannelCompanions>) -> bool| -> Vec<&'static str> {
        drizzled.iter().filter(|&&idx| wanted(companions[idx].as_ref())).map(|&idx| CHANNEL_LABELS[idx]).collect()
    };
    let without_planes = labels(&|channel| channel.is_none());
    if without_planes.len() == drizzled.len() {
        return (None, Vec::new());
    }
    if !without_planes.is_empty() {
        return (None, vec![W_RGB_NO_PLANES.replace("{list}", &without_planes.join(", "))]);
    }
    let without_error = labels(&|channel| channel.is_some_and(|planes| planes.error.is_none()));
    let propagate = without_error.is_empty();
    let notes: Vec<String> =
        if propagate { Vec::new() } else { vec![W_RGB_NO_ERROR.replace("{list}", &without_error.join(", "))] };
    if let Some(idx) = missing {
        let sources: Vec<&Array2<f32>> = drizzled
            .iter()
            .filter_map(|&source| companions[source].as_ref().and_then(|planes| planes.error.as_ref()))
            .collect();
        let error = match sources.as_slice() {
            [first, second] if propagate => {
                let mut combined = Array2::<f32>::zeros(dims);
                Zip::from(&mut combined)
                    .and(*first)
                    .and(*second)
                    .par_for_each(|out, &a, &b| *out = (0.5 * (a as f64).hypot(b as f64)) as f32);
                Some(combined)
            }
            _ => None,
        };
        companions[idx] = Some(ChannelCompanions { error, weight: Array2::zeros(dims), kind: None });
    }
    let mut errors: Vec<Array2<f32>> = Vec::with_capacity(CHANNEL_LABELS.len());
    let mut weights: Vec<Array2<f32>> = Vec::with_capacity(CHANNEL_LABELS.len());
    let mut weight_kinds = [None; 3];
    for (idx, channel) in companions.into_iter().enumerate() {
        let Some(channel) = channel else {
            return (None, notes);
        };
        let factor = factors[idx];
        weight_kinds[idx] = channel.kind;
        if let Some(error) = channel.error.filter(|_| propagate) {
            errors.push(error.mapv(|value| value * factor.abs() as f32));
        }
        let inverse_variance = channel.kind.is_some_and(WeightKind::is_inverse_variance);
        weights.push(if inverse_variance {
            channel.weight.mapv(|value| (value as f64 / (factor * factor)) as f32)
        } else {
            channel.weight
        });
    }
    let Ok(weight) = <[Array2<f32>; 3]>::try_from(weights) else {
        return (None, notes);
    };
    (Some(RgbProductPlanes { error: <[Array2<f32>; 3]>::try_from(errors).ok(), weight, weight_kinds }), notes)
}

fn rgb_planes_summary(
    channels: &[Option<ProductPlanes>; 3],
    written: Option<&RgbProductPlanes>,
) -> Option<CompanionPlanesSummary> {
    let present: Vec<&ProductPlanes> = channels.iter().flatten().collect();
    let first = present.first()?;
    let one_kind = present.iter().all(|planes| planes.weight_kind == first.weight_kind);
    Some(CompanionPlanesSummary {
        error_extension: written.and_then(|planes| planes.error.as_ref()).map(|_| PRODUCT_ERROR_EXTNAME),
        weight_extension: written.map(|_| PRODUCT_WEIGHT_EXTNAME),
        weight_kind: if one_kind { first.weight_kind.name() } else { WEIGHT_KIND_MIXED },
        dq_frames: present.iter().map(|planes| planes.dq_frames).sum(),
        error_frames: present.iter().map(|planes| planes.error_frames).sum(),
        weight_frames: present.iter().map(|planes| planes.weight_frames).sum(),
        excluded_pixels: present.iter().map(|planes| planes.excluded_pixels).sum(),
    })
}

fn channel_warnings(results: [Option<&DrizzleResult>; 3]) -> Vec<String> {
    CHANNEL_LABELS
        .iter()
        .zip(results)
        .flat_map(|(label, result)| {
            result
                .into_iter()
                .flat_map(move |r| r.warnings.iter().map(move |w| format!("channel {label}: {w}")))
        })
        .collect()
}

fn mean_of(a: &Array2<f32>, b: &Array2<f32>) -> Array2<f32> {
    let mut out = Array2::<f32>::zeros(a.raw_dim());
    Zip::from(&mut out)
        .and(a)
        .and(b)
        .par_for_each(|o, &av, &bv| *o = (av + bv) * 0.5);
    out
}

pub fn process_drizzle_rgb(
    channels: &DrizzleRgbChannels,
    config: &DrizzleRgbConfig,
) -> Result<ProcessedDrizzleRgb> {
    let dims: Vec<(usize, usize)> = [&channels.r, &channels.g, &channels.b]
        .iter()
        .filter_map(|r| r.as_ref().map(|img| img.dim()))
        .collect();

    if dims.len() < 2 {
        bail!(
            "RGB drizzle needs at least 2 stacked channels, got {} (R: {} frame(s), G: {} frame(s), B: {} frame(s)); a channel with fewer than 2 frames is dropped before this point",
            dims.len(),
            channels.frame_count_r,
            channels.frame_count_g,
            channels.frame_count_b
        );
    }

    let out_rows = dims.iter().map(|d| d.0).min().unwrap_or(0);
    let out_cols = dims.iter().map(|d| d.1).min().unwrap_or(0);

    if out_rows == 0 || out_cols == 0 {
        bail!("RGB drizzle received an empty channel image ({}x{})", out_rows, out_cols);
    }

    let crop = |img: &Array2<f32>| -> Array2<f32> {
        let (r, c) = img.dim();
        if r == out_rows && c == out_cols {
            img.clone()
        } else {
            img.slice(s![..out_rows, ..out_cols]).to_owned()
        }
    };

    let mut planes: [Option<Array2<f32>>; 3] = [
        channels.r.as_ref().map(|img| crop(img)),
        channels.g.as_ref().map(|img| crop(img)),
        channels.b.as_ref().map(|img| crop(img)),
    ];
    let mut companions: [Option<ChannelCompanions>; 3] = [0, 1, 2].map(|idx| {
        channels.planes[idx].as_ref().map(|product| ChannelCompanions {
            error: product.error.as_ref().map(|plane| crop(plane)),
            weight: crop(&product.weight),
            kind: Some(product.weight_kind),
        })
    });

    let mut warnings = Vec::new();
    if config.align {
        let reference_idx = planes.iter().position(|p| p.is_some()).unwrap_or(0);
        let reference = planes[reference_idx].clone();
        if let Some(reference) = reference {
            let ref_label = CHANNEL_LABELS[reference_idx];
            let align_reference = AlignReference::new(&reference);
            for idx in (reference_idx + 1)..planes.len() {
                if let Some(img) = planes[idx].as_mut() {
                    let label = CHANNEL_LABELS[idx];
                    let outcome = align_pair_recorded(&align_reference, img, config.align_method, out_rows, out_cols);
                    if let Ok((res, _)) = &outcome {
                        log_alignment(label, config.align_method, res);
                    }
                    match outcome {
                        Ok((res, transform)) if res.registered => {
                            if let Some(reason) = res.rejection.as_deref() {
                                warnings.push(format!(
                                    "channel {label} was registered to channel {ref_label} on a {} shift (confidence {:.2}) after its star match was refused: {reason}",
                                    res.method_used, res.confidence
                                ));
                            }
                            if let Some(channel) = companions[idx].as_mut() {
                                channel.error = channel
                                    .error
                                    .take()
                                    .map(|sigma| resampled_sigma(img, &sigma, &transform, out_rows, out_cols));
                                channel.weight = resampled_weight(&channel.weight, &res.aligned, &transform);
                            }
                            *img = res.aligned;
                        }
                        Ok((res, _)) => warnings.push(format!(
                            "channel {label} could not be registered to channel {ref_label} ({}, confidence {:.2}{}); it is combined without registration",
                            res.method_used,
                            res.confidence,
                            res.rejection.as_deref().map(|reason| format!(": {reason}")).unwrap_or_default()
                        )),
                        Err(e) => warnings.push(format!(
                            "channel {label} registration to channel {ref_label} failed ({e:#}); it is combined without registration"
                        )),
                    }
                }
            }
        }
    }
    for w in &warnings {
        log::warn!("Drizzle RGB: {}", w);
    }

    let missing = planes.iter().position(|plane| plane.is_none());
    let [r_plane, g_plane, b_plane] = planes;
    let (r_img, g_img, b_img) = match (r_plane, g_plane, b_plane) {
        (Some(r), Some(g), Some(b)) => (r, g, b),
        (None, Some(g), Some(b)) => {
            log::warn!("Drizzle RGB: no R channel, synthesising it as the mean of G and B");
            (mean_of(&g, &b), g, b)
        }
        (Some(r), None, Some(b)) => {
            log::warn!("Drizzle RGB: no G channel, synthesising it as the mean of R and B");
            let g = mean_of(&r, &b);
            (r, g, b)
        }
        (Some(r), Some(g), None) => {
            log::warn!("Drizzle RGB: no B channel, synthesising it as the mean of R and G");
            let b = mean_of(&r, &g);
            (r, g, b)
        }
        _ => bail!("RGB drizzle needs at least 2 stacked channels"),
    };

    let sr_full = stats::compute_image_stats(&r_img);
    let sg_full = stats::compute_image_stats(&g_img);
    let sb_full = stats::compute_image_stats(&b_img);

    let stats_r_raw = ChannelStats::from(&sr_full);
    let stats_g_raw = ChannelStats::from(&sg_full);
    let stats_b_raw = ChannelStats::from(&sb_full);

    let (wb_r, wb_g, wb_b) = match &config.white_balance {
        WhiteBalance::Auto => white_balance::select_auto_white_balance(
            [&r_img, &g_img, &b_img],
            [&sr_full, &sg_full, &sb_full],
        )?,
        WhiteBalance::Manual(r, g, b) => (
            white_balance::validate_wb_factor(white_balance::WbChannel::R, *r)?,
            white_balance::validate_wb_factor(white_balance::WbChannel::G, *g)?,
            white_balance::validate_wb_factor(white_balance::WbChannel::B, *b)?,
        ),
        WhiteBalance::None => (1.0, 1.0, 1.0),
    };

    let r_wb = r_img.mapv(|v| v * wb_r as f32);
    let g_wb = g_img.mapv(|v| v * wb_g as f32);
    let b_wb = b_img.mapv(|v| v * wb_b as f32);
    let (product_planes, plane_notes) = rgb_product_planes(companions, missing, [wb_r, wb_g, wb_b], (out_rows, out_cols));

    let stf_cfg = AutoStfConfig::default();

    let (stf_r, stf_g, stf_b, st_r, st_g, st_b) = if config.auto_stretch {
        if config.linked_stf {
            let sr = stats::compute_image_stats(&r_wb);
            let sg = stats::compute_image_stats(&g_wb);
            let sb = stats::compute_image_stats(&b_wb);
            let combined = stats::combine_channel_stats(&sr, &sg, &sb);
            let params = stf::auto_stf(&combined, &stf_cfg);
            (params, params, params, combined.clone(), combined.clone(), combined)
        } else {
            let (sr, _) = stf::analyze(&r_wb);
            let (sg, _) = stf::analyze(&g_wb);
            let (sb, _) = stf::analyze(&b_wb);
            let pr = stf::auto_stf(&sr, &stf_cfg);
            let pg = stf::auto_stf(&sg, &stf_cfg);
            let pb = stf::auto_stf(&sb, &stf_cfg);
            (pr, pg, pb, sr, sg, sb)
        }
    } else {
        let sr = stats::compute_image_stats(&r_wb);
        let sg = stats::compute_image_stats(&g_wb);
        let sb = stats::compute_image_stats(&b_wb);
        let default_stf = StfParams {
            shadow: 0.0,
            midtone: 0.5,
            highlight: 1.0,
        };
        (default_stf, default_stf, default_stf, sr, sg, sb)
    };

    let mut r_stretched = stf::apply_stf_f32(&r_wb, &stf_r, &st_r);
    let mut g_stretched = stf::apply_stf_f32(&g_wb, &stf_g, &st_g);
    let mut b_stretched = stf::apply_stf_f32(&b_wb, &stf_b, &st_b);

    let scnr_applied = if let Some(ref scnr_cfg) = config.scnr {
        scnr::apply_scnr_inplace(&mut r_stretched, &mut g_stretched, &mut b_stretched, scnr_cfg);
        true
    } else {
        false
    };

    Ok(ProcessedDrizzleRgb {
        r_stretched,
        g_stretched,
        b_stretched,
        r_wb,
        g_wb,
        b_wb,
        output_dims: (out_rows, out_cols),
        stf_r,
        stf_g,
        stf_b,
        stats_r: stats_r_raw,
        stats_g: stats_g_raw,
        stats_b: stats_b_raw,
        scnr_applied,
        warnings,
        planes: product_planes,
        plane_notes,
    })
}

use anyhow::{bail, Result};
use image::RgbImage;
use rayon::prelude::*;

use crate::core::stacking::calibration::drizzle_frames_staged;
use crate::core::stacking::cfa_guard::{refuse_cfa_frames, CfaStep};
use crate::core::stacking::memory::{drizzle_channels_memory_check, effective_memory, MemoryInfo};
use crate::core::stacking::{
    never_cancelled, no_stage, stop_if_cancelled, CancelCheck, StageCallback, STAGE_LOW_MEMORY,
};
use crate::core::stacking::planes::{resampled_sigma, resampled_weight};
use crate::infra::fits::writer as fits_writer;
use crate::types::header::HduHeader;
use crate::types::stacking::{
    CompanionPlanesSummary, DrizzleConfig, DrizzleResult, ProductPlanes, WeightKind, PRODUCT_ERROR_EXTNAME,
    PRODUCT_WEIGHT_EXTNAME, WEIGHT_KIND_CARD, WEIGHT_KIND_MIXED,
};

fn drizzle_channel(
    paths: &[String],
    config: &DrizzleConfig,
    cancelled: CancelCheck,
    on_stage: StageCallback,
) -> Result<DrizzleResult> {
    drizzle_frames_staged(paths, config, cancelled, on_stage)
}

pub fn drizzle_rgb(
    r_paths: Option<&[String]>,
    g_paths: Option<&[String]>,
    b_paths: Option<&[String]>,
    output_png: &str,
    output_fits: Option<&str>,
    config: &crate::types::compose::DrizzleRgbConfig,
) -> Result<crate::types::compose::DrizzleRgbResult> {
    drizzle_rgb_with(
        r_paths,
        g_paths,
        b_paths,
        output_png,
        output_fits,
        config,
        &never_cancelled,
        &no_stage,
        effective_memory(),
    )
}

#[allow(clippy::too_many_arguments)]
pub fn drizzle_rgb_with(
    r_paths: Option<&[String]>,
    g_paths: Option<&[String]>,
    b_paths: Option<&[String]>,
    output_png: &str,
    output_fits: Option<&str>,
    config: &crate::types::compose::DrizzleRgbConfig,
    cancelled: CancelCheck,
    on_stage: StageCallback,
    info: Option<MemoryInfo>,
) -> Result<crate::types::compose::DrizzleRgbResult> {
    let channel_count = [r_paths.is_some(), g_paths.is_some(), b_paths.is_some()]
        .iter()
        .filter(|&&b| b)
        .count();
    if channel_count < 2 {
        bail!("Need at least 2 channels for RGB drizzle (got {})", channel_count);
    }

    for (name, paths) in [("R", r_paths), ("G", g_paths), ("B", b_paths)] {
        if let Some(p) = paths {
            if p.len() < 2 {
                bail!(
                    "Channel {} has {} frame(s); drizzle needs at least 2 per channel",
                    name,
                    p.len()
                );
            }
        }
    }

    let lights: Vec<String> = [r_paths, g_paths, b_paths]
        .into_iter()
        .flatten()
        .flat_map(|p| p.iter().cloned())
        .collect();
    refuse_cfa_frames(&lights, CfaStep::Drizzle)?;

    let present: Vec<&[String]> = [r_paths, g_paths, b_paths].into_iter().flatten().collect();
    let memory_warning = drizzle_channels_memory_check(&present, &config.drizzle, info)?;
    if memory_warning.is_some() {
        on_stage(STAGE_LOW_MEMORY);
    }

    let (r_result, (g_result, b_result)) = rayon::join(
        || {
            r_paths
                .filter(|p| p.len() >= 2)
                .map(|p| drizzle_channel(p, &config.drizzle, cancelled, on_stage))
                .transpose()
        },
        || {
            rayon::join(
                || {
                    g_paths
                        .filter(|p| p.len() >= 2)
                        .map(|p| drizzle_channel(p, &config.drizzle, cancelled, on_stage))
                        .transpose()
                },
                || {
                    b_paths
                        .filter(|p| p.len() >= 2)
                        .map(|p| drizzle_channel(p, &config.drizzle, cancelled, on_stage))
                        .transpose()
                },
            )
        },
    );
    let mut r_result = r_result?;
    let mut g_result = g_result?;
    let mut b_result = b_result?;
    stop_if_cancelled(cancelled)?;
    let channel_planes = [r_result.as_mut(), g_result.as_mut(), b_result.as_mut()]
        .map(|result| result.and_then(|result| result.planes.take()));

    if r_result.is_none() && g_result.is_none() && b_result.is_none() {
        bail!("All channels failed or have fewer than 2 frames");
    }

    let ref_result = r_result
        .as_ref()
        .or(g_result.as_ref())
        .or(b_result.as_ref())
        .unwrap();
    let input_dims = ref_result.input_dims;
    let scale = ref_result.output_scale;

    let channels = DrizzleRgbChannels {
        r: r_result.as_ref().map(|r| r.image.clone()),
        g: g_result.as_ref().map(|r| r.image.clone()),
        b: b_result.as_ref().map(|r| r.image.clone()),
        frame_count_r: r_result.as_ref().map(|r| r.frame_count).unwrap_or(0),
        frame_count_g: g_result.as_ref().map(|r| r.frame_count).unwrap_or(0),
        frame_count_b: b_result.as_ref().map(|r| r.frame_count).unwrap_or(0),
        rejected_pixels: r_result.as_ref().map(|r| r.rejected_pixels).unwrap_or(0)
            + g_result.as_ref().map(|r| r.rejected_pixels).unwrap_or(0)
            + b_result.as_ref().map(|r| r.rejected_pixels).unwrap_or(0),
        input_dims,
        scale,
        planes: channel_planes,
    };

    let processed = process_drizzle_rgb(&channels, config)?;
    let (out_rows, out_cols) = processed.output_dims;
    let mut warnings = channel_warnings([r_result.as_ref(), g_result.as_ref(), b_result.as_ref()]);
    warnings.extend(processed.warnings.iter().cloned());
    warnings.extend(memory_warning);

    let mut pixels = vec![0u8; out_rows * out_cols * 3];
    pixels
        .par_chunks_mut(out_cols * 3)
        .enumerate()
        .for_each(|(y, row_buf)| {
            let r_slice = processed.r_stretched.as_slice().unwrap();
            let g_slice = processed.g_stretched.as_slice().unwrap();
            let b_slice = processed.b_stretched.as_slice().unwrap();
            let base = y * out_cols;
            for x in 0..out_cols {
                let i = base + x;
                let o = x * 3;
                row_buf[o] = (r_slice[i].clamp(0.0, 1.0) * 255.0).round() as u8;
                row_buf[o + 1] = (g_slice[i].clamp(0.0, 1.0) * 255.0).round() as u8;
                row_buf[o + 2] = (b_slice[i].clamp(0.0, 1.0) * 255.0).round() as u8;
            }
        });

    let img = RgbImage::from_raw(out_cols as u32, out_rows as u32, pixels)
        .ok_or_else(|| anyhow::anyhow!("Failed to create RGB image buffer"))?;
    img.save(output_png)
        .map_err(|e| anyhow::anyhow!("Failed to save RGB PNG: {}", e))?;

    let written_planes = processed.planes.as_ref().filter(|_| output_fits.is_some());
    let fits_path = if let Some(fits_out) = output_fits {
        match written_planes {
            Some(planes) => {
                let mut weight_header = HduHeader::empty();
                for (idx, kind) in planes.weight_kinds.iter().enumerate() {
                    let name = kind.map_or(WEIGHT_KIND_SYNTHESISED, WeightKind::name);
                    weight_header.set(&format!("{WEIGHT_KIND_CARD}{}", idx + 1), name.to_string());
                }
                let mut extensions = Vec::with_capacity(2);
                if let Some(error) = planes.error.as_ref() {
                    extensions.push(fits_writer::ImageHdu {
                        data: fits_writer::HduData::F32Cube(error),
                        header: None,
                        extname: PRODUCT_ERROR_EXTNAME,
                        extver: 1,
                    });
                }
                extensions.push(fits_writer::ImageHdu {
                    data: fits_writer::HduData::F32Cube(&planes.weight),
                    header: Some(&weight_header),
                    extname: PRODUCT_WEIGHT_EXTNAME,
                    extver: 1,
                });
                fits_writer::write_fits_rgb_with_extensions(
                    fits_out,
                    &processed.r_wb,
                    &processed.g_wb,
                    &processed.b_wb,
                    None,
                    &extensions,
                )?;
            }
            None => fits_writer::write_fits_rgb(fits_out, &processed.r_wb, &processed.g_wb, &processed.b_wb, None)?,
        }
        warnings.extend(processed.plane_notes.iter().cloned());
        Some(fits_out.to_string())
    } else {
        None
    };
    let companion_planes = rgb_planes_summary(&channels.planes, written_planes);

    Ok(crate::types::compose::DrizzleRgbResult {
        png_path: output_png.to_string(),
        fits_path,
        input_dims,
        output_dims: processed.output_dims,
        scale,
        frame_count_r: channels.frame_count_r,
        frame_count_g: channels.frame_count_g,
        frame_count_b: channels.frame_count_b,
        rejected_pixels: channels.rejected_pixels,
        stf_r: processed.stf_r,
        stf_g: processed.stf_g,
        stf_b: processed.stf_b,
        stats_r: processed.stats_r,
        stats_g: processed.stats_g,
        stats_b: processed.stats_b,
        scnr_applied: processed.scnr_applied,
        warnings,
        companion_planes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::compose::AlignMethod;
    use ndarray::arr2;

    fn config_without_stretch() -> DrizzleRgbConfig {
        DrizzleRgbConfig {
            white_balance: WhiteBalance::None,
            auto_stretch: false,
            align: false,
            align_method: AlignMethod::PhaseCorrelation,
            scnr: None,
            ..DrizzleRgbConfig::default()
        }
    }

    fn channels(
        r: Option<Array2<f32>>,
        g: Option<Array2<f32>>,
        b: Option<Array2<f32>>,
    ) -> DrizzleRgbChannels {
        let frames = |c: &Option<Array2<f32>>| if c.is_some() { 2 } else { 0 };
        let (frame_count_r, frame_count_g, frame_count_b) = (frames(&r), frames(&g), frames(&b));
        DrizzleRgbChannels {
            r,
            g,
            b,
            frame_count_r,
            frame_count_g,
            frame_count_b,
            rejected_pixels: 0,
            input_dims: (2, 2),
            scale: 2.0,
            planes: [None, None, None],
        }
    }

    #[test]
    fn missing_channel_is_synthesised_instead_of_zero_filled() {
        let g = arr2(&[[2.0f32, 2.0], [2.0, 2.0]]);
        let b = arr2(&[[4.0f32, 4.0], [4.0, 4.0]]);

        let processed =
            process_drizzle_rgb(&channels(None, Some(g), Some(b)), &config_without_stretch()).unwrap();

        assert_eq!(processed.r_wb, arr2(&[[3.0f32, 3.0], [3.0, 3.0]]));
        assert!(
            processed.r_wb.iter().all(|v| *v > 0.0),
            "the absent R channel must not come back as a black plane"
        );
    }

    #[test]
    fn a_manual_white_balance_factor_is_bounded_like_the_automatic_one() {
        let plane = arr2(&[[2.0f32, 2.0], [2.0, 2.0]]);
        let with_wb = |wb: WhiteBalance| DrizzleRgbConfig {
            white_balance: wb,
            ..config_without_stretch()
        };

        let err = match process_drizzle_rgb(
            &channels(Some(plane.clone()), Some(plane.clone()), Some(plane.clone())),
            &with_wb(WhiteBalance::Manual(1e10, 1.0, 1.0)),
        ) {
            Ok(_) => panic!("a manual gain of 1e10 must not reach the pixels"),
            Err(e) => e.to_string(),
        };
        assert!(err.contains("channel R"), "{}", err);
        assert!(err.contains("outside the usable range"), "{}", err);

        assert!(process_drizzle_rgb(
            &channels(Some(plane.clone()), Some(plane.clone()), Some(plane.clone())),
            &with_wb(WhiteBalance::Manual(1.0, f64::NAN, 1.0)),
        )
        .is_err());

        let ok = process_drizzle_rgb(
            &channels(Some(plane.clone()), Some(plane.clone()), Some(plane)),
            &with_wb(WhiteBalance::Manual(2.0, 1.0, 1.0)),
        )
        .unwrap();
        assert_eq!(ok.r_wb, arr2(&[[4.0f32, 4.0], [4.0, 4.0]]));
    }

    fn blobs(size: usize) -> Array2<f32> {
        Array2::from_shape_fn((size, size), |(y, x)| {
            let blob = |cy: f64, cx: f64| 1000.0 * (-((y as f64 - cy).powi(2) + (x as f64 - cx).powi(2)) / 4.0).exp();
            (10.0 + blob(10.0, 20.0) + blob(22.0, 8.0) + blob(25.0, 25.0)) as f32
        })
    }

    #[test]
    fn a_channel_that_cannot_be_registered_is_reported_instead_of_combined_silently() {
        let r = blobs(32);
        let g = Array2::from_elem((32, 32), 5.0f32);
        let config = DrizzleRgbConfig { align: true, ..config_without_stretch() };
        let processed = process_drizzle_rgb(&channels(Some(r.clone()), Some(g), Some(r)), &config).unwrap();
        assert_eq!(processed.warnings.len(), 1, "{:?}", processed.warnings);
        assert!(processed.warnings[0].contains("channel G could not be registered to channel R"), "{:?}", processed.warnings);

        let unaligned = process_drizzle_rgb(&channels(Some(blobs(32)), Some(blobs(32)), None), &config_without_stretch()).unwrap();
        assert!(unaligned.warnings.is_empty());
    }

    #[test]
    fn a_channel_star_match_refusal_reaches_the_channel_warning() {
        use crate::core::alignment::triangles::{a1_frame, a1_jittered_frame, a1_reference, FrameView, A1_SIZE, A1_STARS};
        let config = DrizzleRgbConfig { align: true, align_method: AlignMethod::Affine, ..config_without_stretch() };
        let processed = process_drizzle_rgb(
            &channels(
                Some(a1_reference(A1_SIZE, A1_STARS)),
                Some(a1_frame(A1_SIZE, A1_STARS, FrameView::Mirrored)),
                Some(a1_jittered_frame(A1_SIZE, A1_STARS, FrameView::Rotated(180.0), 1.2)),
            ),
            &config,
        )
        .unwrap();
        assert_eq!(processed.warnings.len(), 2, "{:?}", processed.warnings);
        assert!(
            processed.warnings[0].starts_with(
                "channel G could not be registered to channel R (identity, confidence 0.00: reflection (det=-1.000) rejected); it is combined without registration"
            ),
            "{:?}",
            processed.warnings
        );
        assert!(
            processed.warnings[1].starts_with("channel B was registered to channel R on a phase_correlation shift (confidence ")
                && processed.warnings[1].contains(") after its star match was refused: rotation "),
            "{:?}",
            processed.warnings
        );
    }

    fn drizzled(warnings: &[&str]) -> DrizzleResult {
        DrizzleResult {
            image: Array2::zeros((2, 2)),
            frame_count: 2,
            output_scale: 1.0,
            input_dims: (2, 2),
            output_dims: (2, 2),
            offsets: Vec::new(),
            rejected_pixels: 0,
            alignment: Vec::new(),
            warnings: warnings.iter().map(|w| w.to_string()).collect(),
            planes: None,
        }
    }

    #[test]
    fn per_channel_stack_warnings_are_kept_with_their_channel() {
        let r = drizzled(&["frame a.fits dropped: alignment failed"]);
        let b = drizzled(&["frame c.fits dropped: size mismatch", "frame d.fits dropped: unreadable"]);
        let warnings = channel_warnings([Some(&r), None, Some(&b)]);
        assert_eq!(
            warnings,
            vec![
                "channel R: frame a.fits dropped: alignment failed".to_string(),
                "channel B: frame c.fits dropped: size mismatch".to_string(),
                "channel B: frame d.fits dropped: unreadable".to_string(),
            ]
        );
    }

    fn write_channel(dir: &tempfile::TempDir, prefix: &str, level: f32) -> Vec<String> {
        (0..2)
            .map(|i| {
                let path = dir.path().join(format!("{prefix}{i}.fits")).to_str().unwrap().to_string();
                let frame = blobs(16).mapv(|v| v + level + i as f32);
                crate::infra::fits::writer::write_fits_mono(&path, &frame, None).unwrap();
                path
            })
            .collect()
    }

    fn rgb_config() -> DrizzleRgbConfig {
        DrizzleRgbConfig {
            drizzle: DrizzleConfig { align: false, scale: 2.0, ..DrizzleConfig::default() },
            ..config_without_stretch()
        }
    }

    #[test]
    fn drizzle_rgb_checks_the_sum_of_its_channels() {
        let dir = tempfile::tempdir().unwrap();
        let (r, g, b) = (write_channel(&dir, "r", 10.0), write_channel(&dir, "g", 20.0), write_channel(&dir, "b", 30.0));
        let png = dir.path().join("rgb.png").to_str().unwrap().to_string();
        let per_channel = crate::core::stacking::memory::drizzle_bytes(&[256, 256], false, 2.0);
        let sum = 3 * per_channel;
        let run = |info: MemoryInfo| {
            drizzle_rgb_with(Some(&r), Some(&g), Some(&b), &png, None, &rgb_config(), &never_cancelled, &no_stage, Some(info))
        };

        let below = MemoryInfo { physical_available: sum - 1, commit_available: sum - 1 };
        assert!(per_channel < below.commit_available, "each channel alone must fit");
        let refusal = run(below).unwrap_err().to_string();
        assert!(refusal.starts_with("Drizzling these 6 frames of 16x16 needs about"), "{refusal}");
        assert!(!std::path::Path::new(&png).exists(), "the PNG was written before the refusal");

        let tight = MemoryInfo { physical_available: sum - 1, commit_available: sum + 1 };
        let result = run(tight).unwrap();
        let paging: Vec<&String> = result.warnings.iter().filter(|w| w.contains("may page to disk")).collect();
        assert_eq!(paging.len(), 1, "{:?}", result.warnings);
        assert_eq!((result.frame_count_r, result.frame_count_g, result.frame_count_b), (2, 2, 2));
    }

    #[test]
    fn drizzle_rgb_stops_with_a_cancel_error_when_cancelled() {
        let dir = tempfile::tempdir().unwrap();
        let (r, g) = (write_channel(&dir, "r", 10.0), write_channel(&dir, "g", 20.0));
        let png = dir.path().join("rgb.png").to_str().unwrap().to_string();
        let stop = std::sync::atomic::AtomicBool::new(true);
        let cancelled = || stop.load(std::sync::atomic::Ordering::Relaxed);
        let err = drizzle_rgb_with(Some(&r), Some(&g), None, &png, None, &rgb_config(), &cancelled, &no_stage, None).unwrap_err();
        assert!(crate::core::stacking::is_cancellation(&err), "{err:#}");
        assert!(!std::path::Path::new(&png).exists());

        stop.store(false, std::sync::atomic::Ordering::Relaxed);
        assert!(drizzle_rgb_with(Some(&r), Some(&g), None, &png, None, &rgb_config(), &cancelled, &no_stage, None).is_ok());
    }

    #[test]
    fn low_memory_is_reported_as_a_stage_before_any_frame_loads() {
        let dir = tempfile::tempdir().unwrap();
        let (r, g) = (write_channel(&dir, "r", 10.0), write_channel(&dir, "g", 20.0));
        let png = dir.path().join("rgb.png").to_str().unwrap().to_string();
        let stages = std::sync::Mutex::new(Vec::<String>::new());
        let record = |stage: &str| stages.lock().unwrap().push(stage.to_string());
        let tight = MemoryInfo { physical_available: 1024, commit_available: u64::MAX };
        drizzle_rgb_with(Some(&r), Some(&g), None, &png, None, &rgb_config(), &never_cancelled, &record, Some(tight)).unwrap();
        let stages = stages.into_inner().unwrap();
        assert_eq!(stages.first().map(String::as_str), Some(crate::core::stacking::STAGE_LOW_MEMORY), "{stages:?}");
        assert_eq!(stages.iter().filter(|s| s.as_str() == crate::core::stacking::STAGE_LOW_MEMORY).count(), 1);
    }

    #[test]
    fn a_single_channel_is_rejected_instead_of_yielding_two_black_planes() {
        let g = arr2(&[[2.0f32, 2.0], [2.0, 2.0]]);

        let err = match process_drizzle_rgb(&channels(None, Some(g), None), &config_without_stretch()) {
            Ok(_) => panic!("a lone channel must be rejected, not padded with black planes"),
            Err(e) => e.to_string(),
        };

        assert!(err.contains("at least 2 stacked channels"), "{}", err);
        assert!(err.contains("frame(s)"), "{}", err);
    }
}
