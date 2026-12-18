use std::path::Path;
use std::sync::OnceLock;

use ndarray::Array2;
use serde_json::Value;

use super::{drizzle_json, save_drizzle, save_stack, stack_json};
use crate::core::compose::drizzle_rgb::{drizzle_rgb_with, process_drizzle_rgb, DrizzleRgbChannels};
use crate::core::imaging::stats::compute_image_stats;
use crate::core::stacking::calibration::{drizzle_from_paths, stack_from_paths};
use crate::core::stacking::companions::{W_DQ_TABLE_UNKNOWN, W_ERROR_ASSUMED, W_WHT_ASSUMED};
use crate::core::stacking::drizzle::drizzle_stack;
use crate::core::stacking::memory::{drizzle_memory_check, stack_memory_check, MemoryInfo};
use crate::core::stacking::planes::{W_NO_ERROR_PLANE_COMBINE, W_NO_ERROR_PLANE_MIXED, W_WEIGHT_PLANES_UNUSED_MIXED};
use crate::core::stacking::{never_cancelled, no_stage};
use crate::infra::fits::reader::{
    extract_header_by_index, extract_image_planes_by_index, list_extensions, load_fits_image,
};
use crate::infra::fits::writer::{write_fits_mono, write_mef_images, HduData, ImageHdu};
use crate::infra::image_source::resolve_plane;
use crate::types::compose::{AlignMethod, DrizzleRgbConfig, WhiteBalance};
use crate::types::header::HduHeader;
use crate::types::image_ref::ImageRef;
use crate::types::stacking::{
    AlignmentMethod, CombineMethod, CompanionPlanesSummary, DrizzleConfig, DrizzleKernel, DrizzleResult,
    FrameAlignment, NormalizationMethod, ProductPlanes, RejectionMethod, RejectionNormalization, StackConfig,
    StackResult, WeightKind,
};

const GOLDEN: &str = "tests/fixtures/stacking/stack_companion_planes_golden.json";
const BUNIT: &str = "MJy/sr";
const DO_NOT_USE: u64 = 1;
const ENVELOPE_FACTOR: f64 = 1.25;
const IMAGE_MARGIN_IN_ERR: f64 = 0.05;
const FLUX_TOLERANCE: f64 = 0.005;
const Z_TOLERANCE: f64 = 0.15;
const DRIZZLE_Z_AGREEMENT: f64 = 0.05;
const FWHM_TOLERANCE: f64 = 0.02;
const FWHM_AGREEMENT: f64 = 0.005;
const RESAMPLED_NOISE_MARGIN_IN_ERR: f64 = 0.2;
const REJECTED_SAMPLE_SIGMAS: f64 = 4.0;
const COMPANION_PLANES: &str = "companion_planes";
const WCS_CARDS: &[(&str, &str)] = &[
    ("CTYPE1", "RA---TAN"),
    ("CTYPE2", "DEC--TAN"),
    ("CRVAL1", "150.1"),
    ("CRVAL2", "2.2"),
    ("CRPIX1", "12.5"),
    ("CRPIX2", "12.5"),
    ("CD1_1", "-0.00001"),
    ("CD1_2", "0.0"),
    ("CD2_1", "0.0"),
    ("CD2_2", "0.00001"),
];

fn golden() -> &'static Value {
    static DOCUMENT: OnceLock<Value> = OnceLock::new();
    DOCUMENT.get_or_init(|| {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(GOLDEN);
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap()
    })
}

fn oracle() -> String {
    format!("{} ({})", golden()["generator"].as_str().unwrap(), golden()["tool"].as_str().unwrap())
}

fn number(value: &Value) -> f64 {
    value.as_f64().unwrap()
}

fn sky() -> f64 {
    number(&golden()["sky"])
}

fn slack() -> f64 {
    number(&golden()["registration_slack_px"])
}

fn case(tool: &str, name: &str) -> &'static Value {
    &golden()[tool][name]
}

fn side(case: &Value) -> usize {
    case["size"].as_u64().unwrap() as usize
}

fn out_side(case: &Value) -> usize {
    (side(case) as f64 * number(&case["scale"])).ceil() as usize
}

fn plane(values: &Value, side: usize) -> Array2<f32> {
    let values: Vec<f32> = values
        .as_array()
        .unwrap()
        .iter()
        .map(|value| value.as_f64().map_or(f32::NAN, |value| value as f32))
        .collect();
    Array2::from_shape_vec((side, side), values).unwrap()
}

fn shifts(case: &Value) -> Vec<(f64, f64)> {
    case["shifts"].as_array().unwrap().iter().map(|shift| (number(&shift[0]), number(&shift[1]))).collect()
}

fn indices(value: &Value) -> Vec<usize> {
    value.as_array().unwrap().iter().map(|index| index.as_u64().unwrap() as usize).collect()
}

fn entries(case: &Value, key: &str) -> Vec<(usize, usize, usize, u64, Option<f64>)> {
    case[key]
        .as_array()
        .map(|rows| {
            rows.iter()
                .map(|row| {
                    let at = |k: usize| row[k].as_u64().unwrap() as usize;
                    (at(0), at(1), at(2), row[3].as_u64().unwrap(), row[4].as_f64())
                })
                .collect()
        })
        .unwrap_or_default()
}

#[derive(Clone, Copy, PartialEq)]
enum Companions {
    ErrAndDq,
    InverseVariance,
    Without,
}

fn header(cards: &[(&str, &str)]) -> HduHeader {
    let mut header = HduHeader::empty();
    for (key, value) in cards {
        header.set(key, value.to_string());
    }
    header
}

type Flag = (usize, usize, usize, u64, Option<f64>);

#[derive(Default)]
struct FrameOptions<'a> {
    prefix: Option<&'a str>,
    observatory: Option<(&'a str, &'a str)>,
    flags: Option<Vec<Flag>>,
    science_cards: &'a [(&'a str, &'a str)],
    scaled: Option<(usize, f32)>,
    err_blank: Option<(usize, usize, usize)>,
    weight_extname: Option<&'a str>,
    drizzle_weight: bool,
}

fn write_frames(dir: &tempfile::TempDir, case: &Value, companions: Companions) -> Vec<String> {
    write_frames_with(dir, case, &FrameOptions::default(), |_| companions)
}

fn write_frames_with(
    dir: &tempfile::TempDir,
    case: &Value,
    options: &FrameOptions,
    companions_of: impl Fn(usize) -> Companions,
) -> Vec<String> {
    let n = side(case);
    let (telescope, instrument) =
        options.observatory.unwrap_or((case["telescope"].as_str().unwrap(), case["instrument"].as_str().unwrap()));
    let primary = header(&[("TELESCOP", telescope), ("INSTRUME", instrument)]);
    let mut science = header(&[("BUNIT", BUNIT), ("EXPTIME", "100")]);
    for (key, value) in options.science_cards {
        science.set(key, value.to_string());
    }
    let error = header(&[("BUNIT", BUNIT)]);
    let flags = options.flags.clone().unwrap_or_else(|| entries(case, "flags"));
    let zero_weight = entries(case, "zero_weight");
    let source = case["frames_from"].as_str().map_or(case, |name| &golden()["drizzle"][name]);
    let frames = source["sci"].as_array().unwrap();
    let prefix = options.prefix.unwrap_or("frame");
    (0..frames.len())
        .map(|i| {
            let path = dir.path().join(format!("{prefix}{i}.fits")).to_str().unwrap().replace('\\', "/");
            let factor = options.scaled.filter(|scaled| scaled.0 == i).map_or(1.0, |scaled| scaled.1);
            let mut sci = plane(&frames[i], n).mapv(|value| value * factor);
            match companions_of(i) {
                Companions::Without => {
                    let mut single = science.clone();
                    single.set("TELESCOP", telescope.to_string());
                    single.set("INSTRUME", instrument.to_string());
                    write_fits_mono(&path, &sci, Some(&single)).unwrap();
                }
                Companions::ErrAndDq => {
                    let mut err = plane(&source["err"][i], n).mapv(|value| value * factor);
                    if let Some((_, y, x)) = options.err_blank.filter(|blank| blank.0 == i) {
                        err[[y, x]] = f32::NAN;
                    }
                    let mut dq = Array2::<u32>::zeros((n, n));
                    for &(_, y, x, bits, value) in flags.iter().filter(|flag| flag.0 == i) {
                        dq[[y, x]] = bits as u32;
                        if let Some(value) = value {
                            sci[[y, x]] = value as f32;
                        }
                    }
                    let wht = Array2::<f32>::from_elem((n, n), 400.0);
                    let mut hdus = vec![
                        ImageHdu { data: HduData::F32(&sci), header: Some(&science), extname: "SCI", extver: 1 },
                        ImageHdu { data: HduData::F32(&err), header: Some(&error), extname: "ERR", extver: 1 },
                        ImageHdu { data: HduData::U32(&dq), header: None, extname: "DQ", extver: 1 },
                    ];
                    if options.drizzle_weight {
                        hdus.push(ImageHdu { data: HduData::F32(&wht), header: None, extname: "WHT", extver: 1 });
                    }
                    write_mef_images(&path, Some(&primary), &hdus).unwrap();
                }
                Companions::InverseVariance => {
                    let mut ivar = match case.get("ivar") {
                        Some(planes) => plane(&planes[i], n),
                        None => plane(&source["err"][i], n).mapv(|err| (1.0 / (err as f64 * err as f64)) as f32),
                    };
                    for &(_, y, x, _, value) in zero_weight.iter().filter(|entry| entry.0 == i) {
                        sci[[y, x]] = value.expect("a zero weight pixel carries a value") as f32;
                        ivar[[y, x]] = 0.0;
                    }
                    let wht = Array2::<f32>::from_elem((n, n), 400.0);
                    let mut hdus = vec![
                        ImageHdu { data: HduData::F32(&sci), header: Some(&science), extname: "SCI", extver: 1 },
                        ImageHdu { data: HduData::F32(&ivar), header: None, extname: options.weight_extname.unwrap_or("IVAR"), extver: 1 },
                    ];
                    if options.drizzle_weight {
                        hdus.push(ImageHdu { data: HduData::F32(&wht), header: None, extname: "WHT", extver: 1 });
                    }
                    write_mef_images(&path, Some(&primary), &hdus).unwrap();
                }
            }
            path
        })
        .collect()
}

fn output_dir(dir: &tempfile::TempDir) -> String {
    dir.path().to_str().unwrap().replace('\\', "/")
}

struct Stacked {
    result: StackResult,
    fits: String,
    _dir: tempfile::TempDir,
}

fn star_registered(case: &Value) -> bool {
    match case["alignment"].as_str() {
        Some("affine") => true,
        None => false,
        Some(other) => panic!("unknown alignment {other} in {}", oracle()),
    }
}

fn mean_config(align: bool, by_stars: bool) -> StackConfig {
    StackConfig {
        align,
        align_method: if by_stars { AlignMethod::Affine } else { AlignMethod::default() },
        rejection: RejectionMethod::None,
        normalization: NormalizationMethod::None,
        combine: CombineMethod::Mean,
        ..StackConfig::default()
    }
}

fn stacked(case: &Value, companions: Companions) -> Stacked {
    let dir = tempfile::tempdir().unwrap();
    let paths = write_frames(&dir, case, companions);
    let align = shifts(case).iter().any(|&(dx, dy)| dx != 0.0 || dy != 0.0);
    let config = mean_config(align, star_registered(case));
    let result = stack_from_paths(&paths, &config, None).unwrap();
    let saved = save_stack(&result, &paths, &output_dir(&dir), "stacked", &config).unwrap();
    Stacked { result, fits: saved.fits_path.expect("the stack writes a FITS product"), _dir: dir }
}

fn stacked_with(
    case: &Value,
    options: &FrameOptions,
    companions_of: impl Fn(usize) -> Companions,
    config: &StackConfig,
) -> Stacked {
    let dir = tempfile::tempdir().unwrap();
    let paths = write_frames_with(&dir, case, options, companions_of);
    let result = stack_from_paths(&paths, config, None).unwrap();
    let saved = save_stack(&result, &paths, &output_dir(&dir), "stacked", config).unwrap();
    Stacked { result, fits: saved.fits_path.expect("the stack writes a FITS product"), _dir: dir }
}

struct Drizzled {
    result: DrizzleResult,
    config: DrizzleConfig,
    paths: Vec<String>,
    fits: String,
    _dir: tempfile::TempDir,
}

fn drizzled_with(case: &Value, options: &FrameOptions, companions: Companions, config: DrizzleConfig) -> Drizzled {
    let dir = tempfile::tempdir().unwrap();
    let paths = write_frames_with(&dir, case, options, |_| companions);
    let result = drizzle_from_paths(&paths, &config, None).unwrap();
    let (_, fits) = save_drizzle(&result, &paths, &output_dir(&dir), "drizzled", &config).unwrap();
    Drizzled { result, config, paths, fits: fits.expect("the drizzle writes a FITS product"), _dir: dir }
}

fn drizzle_config(case: &Value) -> DrizzleConfig {
    assert_eq!(case["kernel"].as_str(), Some("square"));
    DrizzleConfig {
        scale: number(&case["scale"]),
        pixfrac: number(&case["pixfrac"]),
        kernel: DrizzleKernel::Square,
        align: true,
        alignment_method: if star_registered(case) { AlignmentMethod::Affine } else { AlignmentMethod::PhaseCorrelation },
        rejection: RejectionMethod::None,
        ..DrizzleConfig::default()
    }
}

fn drizzled(case: &Value, companions: Companions) -> Drizzled {
    let dir = tempfile::tempdir().unwrap();
    let paths = write_frames(&dir, case, companions);
    let config = drizzle_config(case);
    let result = drizzle_from_paths(&paths, &config, None).unwrap();
    let (_, fits) = save_drizzle(&result, &paths, &output_dir(&dir), "drizzled", &config).unwrap();
    Drizzled { result, config, paths, fits: fits.expect("the drizzle writes a FITS product"), _dir: dir }
}

struct WrittenHdu {
    index: usize,
    extname: Option<String>,
    header: HduHeader,
    data: Array2<f32>,
}

fn written(path: &str) -> Vec<WrittenHdu> {
    let file = std::fs::File::open(path).unwrap();
    list_extensions(&file)
        .unwrap()
        .into_iter()
        .filter(|info| info.has_data)
        .map(|info| WrittenHdu {
            index: info.index,
            extname: info.extname.as_deref().map(|name| name.trim().to_string()),
            header: extract_header_by_index(&file, info.index).unwrap(),
            data: load_fits_image(&format!("{path}#hdu={}", info.index)).unwrap(),
        })
        .collect()
}

fn names(hdus: &[WrittenHdu]) -> Vec<String> {
    hdus.iter()
        .map(|hdu| hdu.extname.clone().unwrap_or_else(|| if hdu.index == 0 { "PRIMARY".to_string() } else { format!("HDU {}", hdu.index) }))
        .collect()
}

fn extension<'a>(hdus: &'a [WrittenHdu], name: &str, path: &str) -> &'a WrittenHdu {
    hdus.iter()
        .find(|hdu| hdu.index > 0 && hdu.extname.as_deref() == Some(name))
        .unwrap_or_else(|| panic!("{path} holds the HDUs {:?}: it has no {name} image extension", names(hdus)))
}

fn text<'a>(header: &'a HduHeader, key: &str) -> Option<&'a str> {
    header.get(key).map(str::trim)
}

fn at(index: usize, cols: usize) -> (usize, usize) {
    (index / cols, index % cols)
}

fn assert_bits_equal(found: &Array2<f32>, expected: &Array2<f32>, what: &str) {
    assert_eq!(found.dim(), expected.dim(), "{what}");
    for ((p, f), e) in found.indexed_iter().zip(expected.iter()) {
        assert!(f.to_bits() == e.to_bits() || (f.is_nan() && e.is_nan()), "{what}: pixel {p:?} is {f}, expected {e}");
    }
}

fn assert_exact_planes(found: &Array2<f32>, expected: &Array2<f32>, what: &str) {
    assert_eq!(found.dim(), expected.dim(), "{what}: dimensions");
    for ((p, &f), &e) in found.indexed_iter().zip(expected.iter()) {
        if e.is_nan() {
            assert!(f.is_nan(), "{what}: pixel {p:?} is {f}, {} gives no value there", oracle());
            continue;
        }
        let tolerance = 2e-6 * (e as f64).abs() + 1e-4;
        assert!(
            ((f as f64) - (e as f64)).abs() <= tolerance,
            "{what}: pixel {p:?} is {f}, {} gives {e} (tolerance {tolerance})",
            oracle()
        );
    }
}

fn assert_registered_on(alignment: &[FrameAlignment], case: &Value) {
    let slack = slack();
    for (i, (record, (dx, dy))) in alignment.iter().zip(shifts(case)).enumerate().skip(1) {
        let terms = record.transform.unwrap_or_else(|| panic!("frame {} was not registered: {record:?}", i + 1));
        let linear = (terms[0] - 1.0).abs().max(terms[1].abs()).max(terms[3].abs()).max((terms[4] - 1.0).abs());
        assert!(
            record.included && linear <= 1e-3 && (terms[2] - dx).abs() <= slack && (terms[5] - dy).abs() <= slack,
            "frame {} was registered with the terms {terms:?} ({}); its known shift is ({dx}, {dy}) and {} holds its expected values for a registration within {slack} px",
            i + 1,
            record.method,
            oracle()
        );
    }
}

fn assert_flux_kept(image: &Array2<f32>, case: &Value, scale: f64, what: &str) {
    let left_out = indices(&case["flux_left_out"]);
    let values = image.as_slice().unwrap();
    let found: f64 = values
        .iter()
        .enumerate()
        .filter(|(k, value)| value.is_finite() && !left_out.contains(k))
        .map(|(_, &value)| value as f64 - sky())
        .sum::<f64>()
        / (scale * scale);
    let reference = number(&case["reference_flux"]);
    assert!(
        (found / reference - 1.0).abs() <= FLUX_TOLERANCE,
        "{what}: the product holds {found} above the sky outside the {} flagged pixels, the noiseless reference frame of {} holds {reference} (its own product holds {})",
        left_out.len(),
        oracle(),
        number(&case["oracle_flux"])
    );
}

fn background_z_rms(image: &Array2<f32>, err: &Array2<f32>, background: &[usize]) -> f64 {
    let image = image.as_slice().unwrap();
    let err = err.as_slice().unwrap();
    let sum: f64 = background
        .iter()
        .map(|&k| {
            let z = (image[k] as f64 - sky()) / err[k] as f64;
            z * z
        })
        .sum();
    (sum / background.len() as f64).sqrt()
}

fn envelope(case: &Value, key: &str) -> f64 {
    number(&case["registration_envelope"][key])
}

fn assert_drizzled_image_on(found: &Array2<f32>, case: &Value, pixels: &[usize], why: &str) {
    let n = out_side(case);
    let expected = plane(&case["expected"]["image"], n);
    let err = plane(&case["expected"]["err"], n);
    let factor = ENVELOPE_FACTOR * envelope(case, "image_over_err") + IMAGE_MARGIN_IN_ERR;
    for &k in pixels {
        let p = at(k, n);
        let (f, e) = (found[p] as f64, expected[p] as f64);
        let tolerance = factor * err[p] as f64;
        assert!(
            (f - e).abs() <= tolerance,
            "output pixel {p:?} {why} is {f}, {} gives {e} (tolerance {tolerance})",
            oracle()
        );
    }
}

fn assert_drizzled_planes(err: &Array2<f32>, wht: &Array2<f32>, case: &Value) {
    let n = out_side(case);
    let border = golden()["border_output_px"].as_u64().unwrap() as usize;
    let expected_err = plane(&case["expected"]["err"], n);
    let expected_wht = plane(&case["expected"]["wht"], n);
    let err_tolerance = ENVELOPE_FACTOR * envelope(case, "err_relative") + 1e-4;
    let wht_tolerance = ENVELOPE_FACTOR * envelope(case, "wht_relative") + 1e-4;
    assert_eq!(err.dim(), (n, n));
    assert_eq!(wht.dim(), (n, n));
    for y in border..n - border {
        for x in border..n - border {
            let (e_err, e_wht) = (expected_err[[y, x]] as f64, expected_wht[[y, x]] as f64);
            if !(e_wht > 0.0) {
                continue;
            }
            let (f_err, f_wht) = (err[[y, x]] as f64, wht[[y, x]] as f64);
            assert!(
                (f_err / e_err - 1.0).abs() <= err_tolerance,
                "ERR of output pixel ({y}, {x}) is {f_err}, {} gives {e_err} = sqrt(sum w^2 sigma^2) / sum w (relative tolerance {err_tolerance})",
                oracle()
            );
            assert!(
                (f_wht / e_wht - 1.0).abs() <= wht_tolerance,
                "WHT of output pixel ({y}, {x}) is {f_wht}, {} gives {e_wht} = sum w (relative tolerance {wht_tolerance})",
                oracle()
            );
        }
    }
}

fn assert_product_planes_pair(hdus: &[WrittenHdu], fits: &str, image: &Array2<f32>) {
    let primary = hdus.first().expect("the product has a primary HDU");
    assert_eq!(primary.index, 0);
    assert_bits_equal(&primary.data, image, "the primary HDU still holds the product image");
    let err = extension(hdus, "ERR", fits);
    let wht = extension(hdus, "WHT", fits);
    assert_eq!(err.data.dim(), image.dim(), "ERR extension of {fits}");
    assert_eq!(wht.data.dim(), image.dim(), "WHT extension of {fits}");
    assert_eq!(text(&err.header, "BUNIT"), Some(BUNIT), "the ERR extension is in the unit of the image");
    let (companions, _) = resolve_plane(&ImageRef::parse(fits)).unwrap();
    assert_eq!(
        companions.err,
        Some(ImageRef::hdu(fits, err.index)),
        "opening {fits} pairs its image with its ERR extension, not with {:?}",
        names(hdus)
    );
}

#[test]
fn stack_leaves_pixels_flagged_do_not_use_out_of_the_mean() {
    let case = case("stack", "err_and_dq");
    let n = side(case);
    let run = stacked(case, Companions::ErrAndDq);
    let expected = plane(&case["expected"]["image"], n);
    for (frame, y, x, bits, _) in entries(case, "flags") {
        let (f, e) = (run.result.image[[y, x]] as f64, expected[[y, x]] as f64);
        assert!(
            (f - e).abs() <= 2e-6 * e.abs() + 1e-4,
            "pixel ({y}, {x}) of the stack is {f}, {} gives {e}: frame {} has DQ {bits} there (DO_NOT_USE {})",
            oracle(),
            frame + 1,
            bits & DO_NOT_USE != 0
        );
    }
    assert_exact_planes(&run.result.image, &expected, "the stack of frames with DQ planes");
}

#[test]
fn stacked_fits_carries_err_and_wht_extensions_that_read_back() {
    let case = case("stack", "err_and_dq");
    let run = stacked(case, Companions::ErrAndDq);
    let hdus = written(&run.fits);
    assert_product_planes_pair(&hdus, &run.fits, &run.result.image);
}

#[test]
fn stacked_err_and_wht_are_the_propagated_error_and_the_frame_count_of_each_pixel() {
    let case = case("stack", "err_and_dq");
    let n = side(case);
    let run = stacked(case, Companions::ErrAndDq);
    let hdus = written(&run.fits);
    let err = extension(&hdus, "ERR", &run.fits);
    let wht = extension(&hdus, "WHT", &run.fits);
    assert_exact_planes(&err.data, &plane(&case["expected"]["err"], n), "ERR = sqrt(sum sigma_i^2) / n of the stack");
    assert_exact_planes(&wht.data, &plane(&case["expected"]["wht"], n), "WHT = frames that entered each pixel of the stack");
}

#[test]
fn stack_keeps_the_flux_of_every_star_of_frames_with_companion_planes() {
    let case = case("stack", "err_and_dq");
    let run = stacked(case, Companions::ErrAndDq);
    assert_flux_kept(&run.result.image, case, 1.0, "the stack of frames with ERR and DQ planes");
}

#[test]
fn stacked_err_predicts_the_scatter_of_the_product() {
    let case = case("stack", "err_and_dq");
    let run = stacked(case, Companions::ErrAndDq);
    let hdus = written(&run.fits);
    let err = extension(&hdus, "ERR", &run.fits);
    let background = indices(&case["background"]);
    let found = background_z_rms(&run.result.image, &err.data, &background);
    let expected = number(&case["background_z_rms"]);
    assert!(
        (found - expected).abs() <= 1e-3 && (found - 1.0).abs() <= Z_TOLERANCE,
        "the rms of (image - sky) / ERR over {} background pixels is {found}; {} gives {expected} for these frames",
        background.len(),
        oracle()
    );
}

#[test]
fn stack_of_frames_without_companion_planes_keeps_todays_numbers() {
    let case = case("stack", "err_and_dq");
    let n = side(case);
    let run = stacked(case, Companions::Without);
    assert_exact_planes(&run.result.image, &plane(&case["expected_without_companions"], n), "the stack of frames with no companion planes");
    let hdus = written(&run.fits);
    assert_eq!(names(&hdus), vec!["PRIMARY".to_string()], "a stack of frames with no companion planes writes the image only");
}

#[test]
fn stacked_err_follows_each_frame_through_the_alignment() {
    let case = case("stack", "dithered");
    let n = side(case);
    let run = stacked(case, Companions::ErrAndDq);
    assert_registered_on(&run.result.alignment, case);
    let expected = plane(&case["expected"]["image"], n);
    let expected_err = plane(&case["expected"]["err"], n);
    let expected_wht = plane(&case["expected"]["wht"], n);
    let slope = |plane: &Array2<f32>, y: usize, x: usize| -> Option<f64> {
        if y == 0 || x == 0 || y + 1 >= n || x + 1 >= n {
            return None;
        }
        let same_cover = [(y - 1, x), (y + 1, x), (y, x - 1), (y, x + 1)].iter().all(|&p| expected_wht[p] == expected_wht[[y, x]]);
        let dx = (plane[[y, x + 1]] as f64 - plane[[y, x - 1]] as f64) * 0.5;
        let dy = (plane[[y + 1, x]] as f64 - plane[[y - 1, x]] as f64) * 0.5;
        (same_cover && dx.is_finite() && dy.is_finite()).then(|| dx.abs() + dy.abs())
    };
    let shift_tolerance = 1.5 * slack();
    for y in 0..n {
        for x in 0..n {
            let Some(image_slope) = slope(&expected, y, x) else { continue };
            let (f, e, sigma) = (run.result.image[[y, x]] as f64, expected[[y, x]] as f64, expected_err[[y, x]] as f64);
            let tolerance = shift_tolerance * image_slope + 0.02 * sigma + 0.002 * (e - sky()).abs();
            assert!(
                (f - e).abs() <= tolerance,
                "pixel ({y}, {x}) of the aligned stack is {f}, {} gives {e} (tolerance {tolerance})",
                oracle()
            );
        }
    }
    let hdus = written(&run.fits);
    let err = extension(&hdus, "ERR", &run.fits);
    let wht = extension(&hdus, "WHT", &run.fits);
    for y in 0..n {
        for x in 0..n {
            let (f_wht, e_wht) = (wht.data[[y, x]], expected_wht[[y, x]]);
            assert_eq!(f_wht, e_wht, "WHT of pixel ({y}, {x}) of the aligned stack, {} gives the frames that cover it", oracle());
            let Some(err_slope) = slope(&expected_err, y, x) else { continue };
            let (f, e) = (err.data[[y, x]] as f64, expected_err[[y, x]] as f64);
            let tolerance = shift_tolerance * err_slope + 0.01 * e;
            assert!(
                (f - e).abs() <= tolerance,
                "ERR of pixel ({y}, {x}) of the aligned stack is {f}, {} gives {e} from the ERR of each frame at its aligned position (tolerance {tolerance})",
                oracle()
            );
        }
    }
}

#[test]
fn stack_of_frames_with_inverse_variance_planes_is_their_inverse_variance_weighted_mean() {
    let case = case("stack", "inverse_variance");
    let n = side(case);
    let run = stacked(case, Companions::InverseVariance);
    let expected = plane(&case["expected"]["image"], n);
    for (frame, y, x, _, value) in entries(case, "zero_weight") {
        let (f, e) = (run.result.image[[y, x]] as f64, expected[[y, x]] as f64);
        assert!(
            (f - e).abs() <= 2e-6 * e.abs() + 1e-4,
            "pixel ({y}, {x}) of the stack is {f}, {} gives {e}: frame {} holds {value:?} there with zero inverse variance",
            oracle(),
            frame + 1
        );
    }
    assert_exact_planes(&run.result.image, &expected, "sum(ivar v) / sum(ivar) of the stack");
    let hdus = written(&run.fits);
    let err = extension(&hdus, "ERR", &run.fits);
    let wht = extension(&hdus, "WHT", &run.fits);
    assert_exact_planes(&err.data, &plane(&case["expected"]["err"], n), "ERR = 1 / sqrt(sum ivar) of the stack");
    assert_exact_planes(&wht.data, &plane(&case["expected"]["wht"], n), "WHT = sum ivar of the stack");
}

#[test]
fn drizzle_leaves_pixels_flagged_do_not_use_out_of_the_drops() {
    let case = case("drizzle", "err_and_dq");
    let run = drizzled(case, Companions::ErrAndDq);
    assert_drizzled_image_on(&run.result.image, case, &indices(&case["flagged_drops"]), "under the drop of an input pixel flagged DO_NOT_USE");
    assert_registered_on(&run.result.alignment, case);
    assert_drizzled_image_on(&run.result.image, case, &indices(&case["background"]), "on the background");
}

#[test]
fn drizzled_fits_carries_err_and_wht_extensions_that_read_back() {
    let case = case("drizzle", "err_and_dq");
    let run = drizzled(case, Companions::ErrAndDq);
    let hdus = written(&run.fits);
    assert_product_planes_pair(&hdus, &run.fits, &run.result.image);
}

#[test]
fn drizzled_err_and_wht_are_propagated_through_the_drop_weights() {
    let case = case("drizzle", "err_and_dq");
    let run = drizzled(case, Companions::ErrAndDq);
    let hdus = written(&run.fits);
    let err = extension(&hdus, "ERR", &run.fits);
    let wht = extension(&hdus, "WHT", &run.fits);
    assert_registered_on(&run.result.alignment, case);
    assert_drizzled_planes(&err.data, &wht.data, case);
}

#[test]
fn drizzle_keeps_the_flux_of_every_star_of_frames_with_companion_planes() {
    let case = case("drizzle", "err_and_dq");
    let run = drizzled(case, Companions::ErrAndDq);
    assert_flux_kept(&run.result.image, case, number(&case["scale"]), "the drizzle of frames with ERR and DQ planes");
}

#[test]
fn drizzled_err_predicts_the_scatter_of_the_product() {
    let case = case("drizzle", "err_and_dq");
    let run = drizzled(case, Companions::ErrAndDq);
    let hdus = written(&run.fits);
    let err = extension(&hdus, "ERR", &run.fits);
    assert_registered_on(&run.result.alignment, case);
    let background = indices(&case["background"]);
    let found = background_z_rms(&run.result.image, &err.data, &background);
    let expected = number(&case["background_z_rms"]);
    assert!(
        (found - expected).abs() <= DRIZZLE_Z_AGREEMENT && (found - 1.0).abs() <= Z_TOLERANCE,
        "the rms of (image - sky) / ERR over {} background output pixels is {found}; {} gives {expected} for these frames",
        background.len(),
        oracle()
    );
}

#[test]
fn drizzle_of_frames_without_companion_planes_keeps_todays_numbers() {
    let case = case("drizzle", "err_and_dq");
    let run = drizzled(case, Companions::Without);
    assert_registered_on(&run.result.alignment, case);
    let frames: Vec<Array2<f32>> = run.paths.iter().map(|path| load_fits_image(path).unwrap()).collect();
    let in_memory = drizzle_stack(&frames, &run.config).unwrap();
    assert_bits_equal(&run.result.image, &in_memory.image, "the drizzle of the files and of the same frames in memory");
    assert_drizzled_image_on(&run.result.image, case, &indices(&case["background"]), "on the background");
    let hdus = written(&run.fits);
    assert_eq!(names(&hdus), vec!["PRIMARY".to_string()], "a drizzle of frames with no companion planes writes the image only");
}

#[test]
fn drizzle_of_frames_with_inverse_variance_planes_weights_every_drop_by_its_inverse_variance() {
    let case = case("drizzle", "inverse_variance");
    let run = drizzled(case, Companions::InverseVariance);
    assert_drizzled_image_on(&run.result.image, case, &indices(&case["flagged_drops"]), "under the drop of an input pixel with zero inverse variance");
    assert_registered_on(&run.result.alignment, case);
    assert_drizzled_image_on(&run.result.image, case, &indices(&case["background"]), "on the background");
    let hdus = written(&run.fits);
    let err = extension(&hdus, "ERR", &run.fits);
    let wht = extension(&hdus, "WHT", &run.fits);
    assert_drizzled_planes(&err.data, &wht.data, case);
}

fn assert_close(found: f64, expected: f64, what: &str) {
    assert!((found - expected).abs() <= 2e-6 * expected.abs() + 1e-4, "{what} is {found}, expected {expected}");
}

fn frame_planes(case: &Value, key: &str) -> Vec<Array2<f32>> {
    let n = side(case);
    case[key].as_array().unwrap().iter().map(|values| plane(values, n)).collect()
}

fn do_not_use_count(case: &Value) -> usize {
    entries(case, "flags").iter().filter(|flag| flag.3 & DO_NOT_USE != 0).count()
}

fn assert_planes_carry_the_wcs_of_the_image(hdus: &[WrittenHdu], fits: &str, weight_kind: &str) {
    let primary = &hdus.first().expect("the product has a primary HDU").header;
    let err = extension(hdus, "ERR", fits);
    let wht = extension(hdus, "WHT", fits);
    for (key, _) in WCS_CARDS {
        let expected = text(primary, key);
        assert!(expected.is_some(), "the image of {fits} has no {key}");
        assert_eq!(text(&err.header, key), expected, "{key} of the ERR extension of {fits}");
        assert_eq!(text(&wht.header, key), expected, "{key} of the WHT extension of {fits}");
    }
    assert_eq!(text(&wht.header, "WHTTYPE"), Some(weight_kind), "WHTTYPE of {fits} says what its weights count");
    assert_eq!(text(&wht.header, "BUNIT"), None, "the WHT extension of {fits} is not in the unit of the image");
}

#[test]
fn stacked_err_and_wht_carry_the_wcs_of_the_image_and_wht_says_what_it_counts() {
    let (counted, weighted) = (case("stack", "err_and_dq"), case("stack", "inverse_variance"));
    let options = FrameOptions { science_cards: WCS_CARDS, ..FrameOptions::default() };
    let config = mean_config(false, false);
    let run = stacked_with(counted, &options, |_| Companions::ErrAndDq, &config);
    assert_planes_carry_the_wcs_of_the_image(&written(&run.fits), &run.fits, "frames");
    assert_eq!(run.result.planes.as_ref().map(|planes| planes.weight_kind), Some(WeightKind::FrameCount));
    let run = stacked_with(weighted, &options, |_| Companions::InverseVariance, &config);
    assert_planes_carry_the_wcs_of_the_image(&written(&run.fits), &run.fits, "ivar");
    assert_eq!(run.result.planes.as_ref().map(|planes| planes.weight_kind), Some(WeightKind::InverseVariance));
}

#[test]
fn drizzled_err_and_wht_carry_the_wcs_of_the_image_and_wht_says_what_it_counts() {
    let (counted, weighted) = (case("drizzle", "err_and_dq"), case("drizzle", "inverse_variance"));
    let options = FrameOptions { science_cards: WCS_CARDS, ..FrameOptions::default() };
    let run = drizzled_with(counted, &options, Companions::ErrAndDq, drizzle_config(counted));
    assert_planes_carry_the_wcs_of_the_image(&written(&run.fits), &run.fits, "overlap");
    assert_eq!(run.result.planes.as_ref().map(|planes| planes.weight_kind), Some(WeightKind::Overlap));
    let run = drizzled_with(weighted, &options, Companions::InverseVariance, drizzle_config(weighted));
    assert_planes_carry_the_wcs_of_the_image(&written(&run.fits), &run.fits, "overlap_ivar");
    assert_eq!(run.result.planes.as_ref().map(|planes| planes.weight_kind), Some(WeightKind::OverlapInverseVariance));
}

#[test]
fn stack_result_names_the_companion_planes_of_the_product() {
    let (flagged, weighted) = (case("stack", "err_and_dq"), case("stack", "inverse_variance"));
    let json_of = |case: &Value, companions: Companions| {
        let dir = tempfile::tempdir().unwrap();
        let paths = write_frames(&dir, case, companions);
        let config = mean_config(false, false);
        let result = stack_from_paths(&paths, &config, None).unwrap();
        let saved = save_stack(&result, &paths, &output_dir(&dir), "stacked", &config).unwrap();
        let stats = compute_image_stats(&result.image);
        stack_json(&result, &config, &paths, saved, &stats, 1)
    };
    assert_eq!(
        json_of(flagged, Companions::ErrAndDq)[COMPANION_PLANES],
        serde_json::json!({
            "error_extension": "ERR",
            "weight_extension": "WHT",
            "weight_kind": "frames",
            "dq_frames": 4,
            "error_frames": 4,
            "weight_frames": 0,
            "excluded_pixels": do_not_use_count(flagged),
        }),
        "a stack of frames with ERR and DQ planes"
    );
    assert_eq!(
        json_of(weighted, Companions::InverseVariance)[COMPANION_PLANES],
        serde_json::json!({
            "error_extension": "ERR",
            "weight_extension": "WHT",
            "weight_kind": "ivar",
            "dq_frames": 0,
            "error_frames": 3,
            "weight_frames": 3,
            "excluded_pixels": entries(weighted, "zero_weight").len(),
        }),
        "a stack of frames with inverse variance planes"
    );
    assert_eq!(json_of(flagged, Companions::Without)[COMPANION_PLANES], Value::Null, "frames with no companion planes");
}

#[test]
fn drizzle_result_names_the_companion_planes_of_the_product() {
    let case = case("drizzle", "err_and_dq");
    let json_of = |companions: Companions| {
        let dir = tempfile::tempdir().unwrap();
        let paths = write_frames(&dir, case, companions);
        let config = drizzle_config(case);
        let result = drizzle_from_paths(&paths, &config, None).unwrap();
        let saved = save_drizzle(&result, &paths, &output_dir(&dir), "drizzled", &config).unwrap();
        let stats = compute_image_stats(&result.image);
        drizzle_json(&result, &paths, saved, &stats, 1)
    };
    assert_eq!(
        json_of(Companions::ErrAndDq)[COMPANION_PLANES],
        serde_json::json!({
            "error_extension": "ERR",
            "weight_extension": "WHT",
            "weight_kind": "overlap",
            "dq_frames": 4,
            "error_frames": 4,
            "weight_frames": 0,
            "excluded_pixels": do_not_use_count(case),
        }),
        "a drizzle of frames with ERR and DQ planes"
    );
    assert_eq!(json_of(Companions::Without)[COMPANION_PLANES], Value::Null, "frames with no companion planes");
}

#[test]
fn stack_with_min_max_rejection_propagates_err_and_wht_from_the_samples_it_keeps() {
    let case = case("stack", "rejection");
    let n = side(case);
    let config = StackConfig {
        rejection: RejectionMethod::MinMax,
        rejection_normalization: RejectionNormalization::None,
        minmax_low: case["minmax"][0].as_u64().unwrap() as usize,
        minmax_high: case["minmax"][1].as_u64().unwrap() as usize,
        ..mean_config(false, false)
    };
    let run = stacked_with(case, &FrameOptions::default(), |_| Companions::ErrAndDq, &config);
    assert_exact_planes(&run.result.image, &plane(&case["expected"]["image"], n), "the mean of the samples min/max rejection keeps");
    let hdus = written(&run.fits);
    let err = extension(&hdus, "ERR", &run.fits);
    let wht = extension(&hdus, "WHT", &run.fits);
    assert_exact_planes(&err.data, &plane(&case["expected"]["err"], n), "ERR = sqrt(sum of the kept sigma_i^2) / kept");
    assert_exact_planes(&wht.data, &plane(&case["expected"]["wht"], n), "WHT = samples kept in each pixel");
}

#[test]
fn stack_with_sigma_clipping_leaves_a_rejected_cosmic_ray_out_of_err_and_wht() {
    let case = case("stack", "rejection");
    let frames = case["sci"].as_array().unwrap().len();
    let hit = &case["cosmic_ray"];
    let p = (hit["y"].as_u64().unwrap() as usize, hit["x"].as_u64().unwrap() as usize);
    let config = StackConfig {
        rejection: RejectionMethod::SigmaClip,
        rejection_normalization: RejectionNormalization::None,
        sigma_low: 4.0,
        sigma_high: 4.0,
        rejection_maps: true,
        ..mean_config(false, false)
    };
    let run = stacked_with(case, &FrameOptions::default(), |_| Companions::ErrAndDq, &config);
    let hdus = written(&run.fits);
    let err = &extension(&hdus, "ERR", &run.fits).data;
    let wht = &extension(&hdus, "WHT", &run.fits).data;
    let source = format!("at the cosmic ray pixel {p:?}, by {}", oracle());
    assert_close(run.result.image[p] as f64, number(&hit["image_without_it"]), &format!("the image {source}"));
    assert_close(err[p] as f64, number(&hit["err_without_it"]), &format!("ERR {source}"));
    assert_close(wht[p] as f64, number(&hit["wht_without_it"]), &format!("WHT {source}"));
    let low = run.result.rejection_low.as_ref().expect("the run asked for rejection maps");
    let high = run.result.rejection_high.as_ref().expect("the run asked for rejection maps");
    for (q, &weight) in wht.indexed_iter() {
        assert_eq!(
            weight as usize + low[q] as usize + high[q] as usize,
            frames,
            "WHT of pixel {q:?} plus the samples rejected there is the number of frames"
        );
        assert!(err[q].is_finite() && err[q] > 0.0, "ERR of pixel {q:?} is {}", err[q]);
    }
}

#[test]
fn stacked_err_follows_each_frame_through_a_half_pixel_alignment() {
    let case = case("stack", "fractional");
    let n = side(case);
    let run = stacked(case, Companions::ErrAndDq);
    assert_registered_on(&run.result.alignment, case);
    let expected = plane(&case["expected"]["image"], n);
    let expected_err = plane(&case["expected"]["err"], n);
    let expected_wht = plane(&case["expected"]["wht"], n);
    let hdus = written(&run.fits);
    let err = extension(&hdus, "ERR", &run.fits);
    let wht = extension(&hdus, "WHT", &run.fits);
    let slope = |plane: &Array2<f32>, y: usize, x: usize| -> Option<f64> {
        let dx = (plane[[y, x + 1]] as f64 - plane[[y, x - 1]] as f64) * 0.5;
        let dy = (plane[[y + 1, x]] as f64 - plane[[y - 1, x]] as f64) * 0.5;
        (plane[[y, x]].is_finite() && dx.is_finite() && dy.is_finite()).then(|| dx.abs() + dy.abs())
    };
    let shift_tolerance = 1.5 * slack();
    let mut compared = 0;
    for y in 1..n - 1 {
        for x in 1..n - 1 {
            let (Some(image_slope), Some(err_slope)) = (slope(&expected, y, x), slope(&expected_err, y, x)) else { continue };
            let (e, e_err) = (expected[[y, x]] as f64, expected_err[[y, x]] as f64);
            let f = run.result.image[[y, x]] as f64;
            let tolerance = shift_tolerance * image_slope + RESAMPLED_NOISE_MARGIN_IN_ERR * e_err + 0.002 * (e - sky()).abs();
            assert!(
                (f - e).abs() <= tolerance,
                "pixel ({y}, {x}) of the stack aligned by half pixels is {f}, {} gives {e} (tolerance {tolerance})",
                oracle()
            );
            let f_err = err.data[[y, x]] as f64;
            let err_tolerance = shift_tolerance * err_slope + 0.01 * e_err;
            assert!(
                (f_err - e_err).abs() <= err_tolerance,
                "ERR of pixel ({y}, {x}) of the stack aligned by half pixels is {f_err}, {} gives {e_err} = sqrt(sum (k sigma)^2) / n through the cubic kernel (tolerance {err_tolerance})",
                oracle()
            );
            assert_eq!(wht.data[[y, x]], expected_wht[[y, x]], "WHT of pixel ({y}, {x}) of the stack aligned by half pixels");
            compared += 1;
        }
    }
    assert!(compared > n * n / 2, "only {compared} pixels of {} were compared", n * n);
    let background = indices(&case["background"]);
    let found = background_z_rms(&run.result.image, &err.data, &background);
    let predicted = number(&case["background_z_rms"]);
    assert!(
        (found - predicted).abs() <= DRIZZLE_Z_AGREEMENT && (found - 1.0).abs() <= Z_TOLERANCE,
        "the rms of (image - sky) / ERR over {} background pixels is {found}; {} gives {predicted} for these frames",
        background.len(),
        oracle()
    );
}

#[test]
fn stacked_err_is_scaled_by_the_normalization_applied_to_each_frame() {
    const BRIGHTER: (usize, f32) = (2, 2.0);
    let case = case("stack", "rejection");
    let n = side(case);
    let options = FrameOptions { scaled: Some(BRIGHTER), ..FrameOptions::default() };
    let config = StackConfig { normalization: NormalizationMethod::Multiplicative, ..mean_config(false, false) };
    let run = stacked_with(case, &options, |_| Companions::ErrAndDq, &config);
    let terms = &run.result.normalization_applied;
    let (offset, scale) = terms[BRIGHTER.0];
    assert!(
        offset == 0.0 && (scale * BRIGHTER.1 as f64 - 1.0).abs() <= 0.02,
        "frame {} is {} times brighter and was normalized with offset {offset} and scale {scale}",
        BRIGHTER.0 + 1,
        BRIGHTER.1
    );
    let (sci, sigma) = (frame_planes(case, "sci"), frame_planes(case, "err"));
    let count = sci.len() as f64;
    let hdus = written(&run.fits);
    let err = &extension(&hdus, "ERR", &run.fits).data;
    for y in 0..n {
        for x in 0..n {
            let (mut value, mut variance) = (0.0f64, 0.0f64);
            for (i, &(offset, scale)) in terms.iter().enumerate() {
                let factor = if i == BRIGHTER.0 { BRIGHTER.1 as f64 } else { 1.0 };
                value += sci[i][[y, x]] as f64 * factor * scale + offset;
                variance += (sigma[i][[y, x]] as f64 * factor * scale).powi(2);
            }
            let (e, e_err) = (value / count, variance.sqrt() / count);
            let (f, f_err) = (run.result.image[[y, x]] as f64, err[[y, x]] as f64);
            assert!((f - e).abs() <= 1e-5 * e.abs() + 1e-3, "pixel ({y}, {x}) of the normalized stack is {f}, mean(k_i v_i + z_i) is {e}");
            assert!(
                (f_err - e_err).abs() <= 1e-5 * e_err,
                "ERR of pixel ({y}, {x}) of the normalized stack is {f_err}, sqrt(sum (k_i sigma_i)^2) / n is {e_err}"
            );
        }
    }
}

#[test]
fn median_stack_of_frames_with_err_planes_writes_wht_only_and_says_why() {
    let case = case("stack", "err_and_dq");
    let n = side(case);
    let config = StackConfig { combine: CombineMethod::Median, ..mean_config(false, false) };
    let run = stacked_with(case, &FrameOptions::default(), |_| Companions::ErrAndDq, &config);
    let warning = W_NO_ERROR_PLANE_COMBINE.replace("{combine}", CombineMethod::Median.name());
    assert!(run.result.warnings.contains(&warning), "{:?}", run.result.warnings);
    let hdus = written(&run.fits);
    assert_eq!(names(&hdus), vec!["PRIMARY".to_string(), "WHT".to_string()], "errors are propagated through the mean only");
    let wht = extension(&hdus, "WHT", &run.fits);
    assert_exact_planes(&wht.data, &plane(&case["expected"]["wht"], n), "WHT = frames that entered each pixel of the median");
    let summary = run.result.planes.as_ref().expect("the frames carry companion planes").summary();
    assert_eq!((summary.error_extension, summary.weight_extension, summary.error_frames), (None, Some("WHT"), 4));
}

#[test]
fn stack_of_frames_where_only_some_carry_err_planes_writes_no_err_and_still_masks_by_dq() {
    let case = case("stack", "err_and_dq");
    let sci = frame_planes(case, "sci");
    let (frame, y, x, bits, _) = entries(case, "flags")[0];
    assert!(frame < 2 && bits & DO_NOT_USE != 0, "the first flag of the case is a DO_NOT_USE pixel of a frame that keeps its planes");
    let with_planes = |i: usize| if i < 2 { Companions::ErrAndDq } else { Companions::Without };
    let run = stacked_with(case, &FrameOptions::default(), with_planes, &mean_config(false, false));
    let warning = W_NO_ERROR_PLANE_MIXED.replace("{list}", "3, 4").replace("{total}", "4");
    assert!(run.result.warnings.contains(&warning), "{:?}", run.result.warnings);
    let hdus = written(&run.fits);
    assert_eq!(names(&hdus), vec!["PRIMARY".to_string(), "WHT".to_string()], "two of four frames have no error plane");
    let others = (0..sci.len()).filter(|&i| i != frame).map(|i| sci[i][[y, x]] as f64).sum::<f64>() / (sci.len() - 1) as f64;
    assert_close(run.result.image[[y, x]] as f64, others, &format!("pixel ({y}, {x}), flagged DO_NOT_USE in frame {}", frame + 1));
    let wht = extension(&hdus, "WHT", &run.fits);
    for (p, &weight) in wht.data.indexed_iter() {
        let entered = if p == (y, x) { sci.len() - 1 } else { sci.len() };
        assert_eq!(weight, entered as f32, "WHT of pixel {p:?}");
    }
    let summary = run.result.planes.as_ref().expect("two frames carry companion planes").summary();
    assert_eq!((summary.dq_frames, summary.error_frames, summary.excluded_pixels), (2, 2, 1));
}

#[test]
fn stack_of_frames_where_only_some_carry_inverse_variance_is_not_weighted_and_says_so() {
    let case = case("stack", "inverse_variance");
    let sci = frame_planes(case, "sci");
    let (frame, y, x, _, _) = entries(case, "zero_weight")[0];
    assert!(frame > 0, "the zero weight pixel of the case is in a frame that keeps its inverse variance plane");
    let with_planes = |i: usize| if i == 0 { Companions::Without } else { Companions::InverseVariance };
    let run = stacked_with(case, &FrameOptions::default(), with_planes, &mean_config(false, false));
    let unused = W_WEIGHT_PLANES_UNUSED_MIXED.replace("{with}", "2, 3").replace("{without}", "1").replace("{total}", "3");
    let no_error = W_NO_ERROR_PLANE_MIXED.replace("{list}", "1").replace("{total}", "3");
    assert!(run.result.warnings.contains(&unused) && run.result.warnings.contains(&no_error), "{:?}", run.result.warnings);
    for ((py, px), &found) in run.result.image.indexed_iter() {
        let used: Vec<f64> = (0..sci.len()).filter(|&i| (py, px) != (y, x) || i != frame).map(|i| sci[i][[py, px]] as f64).collect();
        let mean = used.iter().sum::<f64>() / used.len() as f64;
        assert_close(found as f64, mean, &format!("pixel ({py}, {px}) of the unweighted mean of {} frames", used.len()));
    }
    let planes = run.result.planes.as_ref().expect("two frames carry companion planes");
    assert_eq!((planes.weight_kind, planes.error.is_none(), planes.weight_frames), (WeightKind::FrameCount, true, 2));
    assert_eq!(names(&written(&run.fits)), vec!["PRIMARY".to_string(), "WHT".to_string()]);
}

#[test]
fn stack_reads_the_dq_table_of_the_observatory_of_the_frames() {
    let case = case("stack", "err_and_dq");
    let sci = frame_planes(case, "sci");
    let (frame, y, x, junk) = (1usize, 22usize, 3usize, 1.0e6f64);
    let others: f64 = (0..sci.len()).filter(|&i| i != frame).map(|i| sci[i][[y, x]] as f64).sum();
    let without_it = others / (sci.len() - 1) as f64;
    let with_it = (others + junk) / sci.len() as f64;
    for (telescope, instrument, bits, expected, excluded, why) in [
        ("HST", "ACS", 4096u64, without_it, 1u64, "HST flags a cosmic ray with 4096"),
        ("HST", "WFC3", 4, without_it, 1, "HST flags a bad detector pixel with 4"),
        ("ROMAN", "WFI", 1, without_it, 1, "Roman flags DO_NOT_USE with 1"),
        ("ROMAN", "WFI", 4, with_it, 0, "Roman flags a jump with 4, which is not DO_NOT_USE"),
        ("JWST", "NIRCAM", 4, with_it, 0, "JWST flags a jump with 4, which is not DO_NOT_USE"),
    ] {
        let options = FrameOptions {
            observatory: Some((telescope, instrument)),
            flags: Some(vec![(frame, y, x, bits, Some(junk))]),
            ..FrameOptions::default()
        };
        let run = stacked_with(case, &options, |_| Companions::ErrAndDq, &mean_config(false, false));
        let found = run.result.image[[y, x]] as f64;
        assert!(
            (found - expected).abs() <= 2e-6 * expected.abs() + 1e-4,
            "{telescope} {instrument}, DQ {bits} on a pixel of {junk}: the stack is {found}, expected {expected} ({why})"
        );
        let planes = run.result.planes.as_ref().expect("the frames carry companion planes");
        assert_eq!((planes.dq_frames, planes.excluded_pixels), (sci.len(), excluded), "{telescope} {instrument}, DQ {bits}: {why}");
    }
}

#[test]
fn a_dq_plane_with_no_known_flag_table_excludes_nothing_and_is_reported() {
    let case = case("stack", "err_and_dq");
    let sci = frame_planes(case, "sci");
    let (frame, y, x, junk) = (1usize, 22usize, 3usize, 1.0e6f64);
    let options = FrameOptions {
        observatory: Some(("Gemini", "GMOS")),
        flags: Some(vec![(frame, y, x, DO_NOT_USE, Some(junk))]),
        ..FrameOptions::default()
    };
    let run = stacked_with(case, &options, |_| Companions::ErrAndDq, &mean_config(false, false));
    let with_it = ((0..sci.len()).filter(|&i| i != frame).map(|i| sci[i][[y, x]] as f64).sum::<f64>() + junk) / sci.len() as f64;
    let found = run.result.image[[y, x]] as f64;
    assert!((found - with_it).abs() <= 2e-6 * with_it, "the stack is {found} at ({y}, {x}), the mean of every frame is {with_it}");
    let warning = W_DQ_TABLE_UNKNOWN.replace("{list}", "1, 2, 3, 4").replace("{total}", "4");
    assert!(run.result.warnings.contains(&warning), "{:?}", run.result.warnings);
    let planes = run.result.planes.as_ref().expect("the frames carry error planes");
    assert_eq!((planes.dq_frames, planes.error_frames, planes.excluded_pixels), (0, sci.len(), 0));
}

#[test]
fn err_is_unknown_where_a_frame_gives_a_value_without_an_error() {
    let case = case("stack", "err_and_dq");
    let sci = frame_planes(case, "sci");
    let blank = (0usize, 7usize, 9usize);
    let p = (blank.1, blank.2);
    let options = FrameOptions { err_blank: Some(blank), flags: Some(Vec::new()), ..FrameOptions::default() };
    let run = stacked_with(case, &options, |_| Companions::ErrAndDq, &mean_config(false, false));
    let mean = sci.iter().map(|frame| frame[p] as f64).sum::<f64>() / sci.len() as f64;
    assert_close(run.result.image[p] as f64, mean, &format!("pixel {p:?}, whose value is good in every frame"));
    let hdus = written(&run.fits);
    let err = extension(&hdus, "ERR", &run.fits);
    let wht = extension(&hdus, "WHT", &run.fits);
    let unknown: Vec<(usize, usize)> = err.data.indexed_iter().filter(|(_, value)| !value.is_finite()).map(|(q, _)| q).collect();
    assert_eq!(unknown, vec![p], "ERR is NaN only where frame {} has no error value", blank.0 + 1);
    assert_eq!(wht.data[p], sci.len() as f32, "every frame entered pixel {p:?}");
}

fn frame_weights(count: usize) -> Vec<f64> {
    (0..count).map(|i| 0.5 + 0.75 * i as f64).collect()
}

#[test]
fn stack_with_frame_weights_propagates_err_through_the_weighted_mean() {
    let case = case("stack", "rejection");
    let n = side(case);
    let (sci, sigma) = (frame_planes(case, "sci"), frame_planes(case, "err"));
    let weights = frame_weights(sci.len());
    let total: f64 = weights.iter().sum();
    let config = StackConfig { weights: Some(weights.clone()), ..mean_config(false, false) };
    let run = stacked_with(case, &FrameOptions::default(), |_| Companions::ErrAndDq, &config);
    let hdus = written(&run.fits);
    let err = extension(&hdus, "ERR", &run.fits);
    let wht = extension(&hdus, "WHT", &run.fits);
    for y in 0..n {
        for x in 0..n {
            let p = (y, x);
            let mean = weights.iter().zip(&sci).map(|(w, frame)| w * frame[p] as f64).sum::<f64>() / total;
            let error =
                weights.iter().zip(&sigma).map(|(w, frame)| (w * frame[p] as f64).powi(2)).sum::<f64>().sqrt() / total;
            assert_close(run.result.image[p] as f64, mean, &format!("pixel {p:?} of the weighted stack, sum(w v) / sum(w),"));
            assert_close(err.data[p] as f64, error, &format!("ERR of pixel {p:?} of the weighted stack, sqrt(sum (w sigma)^2) / sum(w),"));
            assert_close(wht.data[p] as f64, total, &format!("WHT of pixel {p:?} of the weighted stack, sum(w),"));
        }
    }
    assert_eq!(text(&wht.header, "WHTTYPE"), Some("weights"), "WHT of a stack with frame weights holds the sum of the weights");
}

#[test]
fn stack_with_frame_weights_and_inverse_variance_planes_weights_by_their_product_and_says_so() {
    let case = case("stack", "inverse_variance");
    let n = side(case);
    let (sci, ivar) = (frame_planes(case, "sci"), frame_planes(case, "ivar"));
    let zero_weight = entries(case, "zero_weight");
    let weights = frame_weights(sci.len());
    let config = StackConfig { weights: Some(weights.clone()), ..mean_config(false, false) };
    let run = stacked_with(case, &FrameOptions::default(), |_| Companions::InverseVariance, &config);
    let hdus = written(&run.fits);
    let err = extension(&hdus, "ERR", &run.fits);
    let wht = extension(&hdus, "WHT", &run.fits);
    for y in 0..n {
        for x in 0..n {
            let p = (y, x);
            let used: Vec<(f64, f64, f64)> = (0..sci.len())
                .filter(|&i| !zero_weight.iter().any(|entry| (entry.0, entry.1, entry.2) == (i, y, x)))
                .map(|i| (weights[i], ivar[i][p] as f64, sci[i][p] as f64))
                .collect();
            let total: f64 = used.iter().map(|(w, ivar, _)| w * ivar).sum();
            let mean = used.iter().map(|(w, ivar, value)| w * ivar * value).sum::<f64>() / total;
            let error = used.iter().map(|(w, ivar, _)| w * w * ivar).sum::<f64>().sqrt() / total;
            assert_close(run.result.image[p] as f64, mean, &format!("pixel {p:?}, sum(w ivar v) / sum(w ivar),"));
            assert_close(err.data[p] as f64, error, &format!("ERR of pixel {p:?}, sqrt(sum w^2 ivar) / sum(w ivar),"));
            assert_close(wht.data[p] as f64, total, &format!("WHT of pixel {p:?}, sum(w ivar),"));
        }
    }
    assert_eq!(
        text(&wht.header, "WHTTYPE"),
        Some("weights_ivar"),
        "WHT is the sum of frame weight times inverse variance, which is not a sum of inverse variances"
    );
    let summary = run.result.planes.as_ref().expect("the frames carry inverse variance planes").summary();
    assert_eq!(summary.weight_kind, "weights_ivar");
}

#[test]
fn a_weight_plane_taken_as_an_inverse_variance_by_assumption_is_reported() {
    let assumed = |total: usize| {
        let list = (1..=total).map(|i| i.to_string()).collect::<Vec<_>>().join(", ");
        W_ERROR_ASSUMED.replace("{list}", &list).replace("{total}", &total.to_string())
    };
    let config = mean_config(false, false);
    let stack_case = case("stack", "inverse_variance");
    let n = side(stack_case);
    let named = stacked_with(stack_case, &FrameOptions::default(), |_| Companions::InverseVariance, &config);
    assert!(!named.result.warnings.contains(&assumed(3)), "an IVAR extension says what it holds: {:?}", named.result.warnings);
    let options = FrameOptions { weight_extname: Some("WEIGHT"), ..FrameOptions::default() };
    let run = stacked_with(stack_case, &options, |_| Companions::InverseVariance, &config);
    assert_exact_planes(
        &run.result.image,
        &plane(&stack_case["expected"]["image"], n),
        "sum(w v) / sum(w) of frames whose weights are in a WEIGHT extension",
    );
    assert!(run.result.warnings.contains(&assumed(3)), "a stack of frames with WEIGHT extensions warned {:?}", run.result.warnings);
    let drizzle_case = case("drizzle", "inverse_variance");
    let run = drizzled_with(drizzle_case, &options, Companions::InverseVariance, drizzle_config(drizzle_case));
    assert!(
        run.result.warnings.contains(&assumed(run.paths.len())),
        "a drizzle of frames with WEIGHT extensions warned {:?}",
        run.result.warnings
    );
}

#[test]
fn a_wht_plane_that_says_nothing_of_its_meaning_is_used_as_a_relative_weight_and_the_result_says_so() {
    const UNIFORM_WHT: f32 = 400.0;
    let assumed = |total: usize| {
        let list = (1..=total).map(|i| i.to_string()).collect::<Vec<_>>().join(", ");
        W_WHT_ASSUMED.replace("{list}", &list).replace("{total}", &total.to_string())
    };
    let config = mean_config(false, false);
    let stack_case = case("stack", "err_and_dq");
    let n = side(stack_case);
    let total = frame_planes(stack_case, "sci").len();
    let plain = stacked_with(stack_case, &FrameOptions::default(), |_| Companions::ErrAndDq, &config);
    assert!(!plain.result.warnings.contains(&assumed(total)), "frames without WHT warned {:?}", plain.result.warnings);
    let options = FrameOptions { drizzle_weight: true, ..FrameOptions::default() };
    let run = stacked_with(stack_case, &options, |_| Companions::ErrAndDq, &config);
    assert_exact_planes(&run.result.image, &plane(&stack_case["expected"]["image"], n), "the stack of frames with an equal WHT everywhere");
    let hdus = written(&run.fits);
    assert_exact_planes(
        &extension(&hdus, "ERR", &run.fits).data,
        &plane(&stack_case["expected"]["err"], n),
        "ERR of the stack of frames with an equal WHT everywhere",
    );
    assert_exact_planes(
        &extension(&hdus, "WHT", &run.fits).data,
        &plane(&stack_case["expected"]["wht"], n).mapv(|frames| frames * UNIFORM_WHT),
        "WHT = sum of the WHT of the frames that entered each pixel",
    );
    let planes = run.result.planes.as_ref().expect("the frames carry error planes");
    assert_eq!((planes.error_frames, planes.weight_frames, planes.weight_kind.name()), (total, total, "relative"));
    assert!(run.result.warnings.contains(&assumed(total)), "a stack of frames with WHT planes warned {:?}", run.result.warnings);
    let drizzle_case = case("drizzle", "err_and_dq");
    let run = drizzled_with(drizzle_case, &options, Companions::ErrAndDq, drizzle_config(drizzle_case));
    assert!(
        run.result.warnings.contains(&assumed(run.paths.len())),
        "a drizzle of frames with WHT planes warned {:?}",
        run.result.warnings
    );
}

fn moment_fwhm(image: &Array2<f32>, centre: (f64, f64), half: i64) -> f64 {
    let (cx, cy) = (centre.0.round() as i64, centre.1.round() as i64);
    let pixels: Vec<(f64, f64, f64)> = (cy - half..=cy + half)
        .flat_map(|y| (cx - half..=cx + half).map(move |x| (x, y)))
        .map(|(x, y)| (x as f64, y as f64, image[[y as usize, x as usize]] as f64 - sky()))
        .collect();
    let total: f64 = pixels.iter().map(|&(_, _, flux)| flux).sum();
    let mx = pixels.iter().map(|&(x, _, flux)| flux * x).sum::<f64>() / total;
    let my = pixels.iter().map(|&(_, y, flux)| flux * y).sum::<f64>() / total;
    let second = pixels.iter().map(|&(x, y, flux)| flux * ((x - mx).powi(2) + (y - my).powi(2))).sum::<f64>() / total;
    2.0 * (2.0 * std::f64::consts::LN_2).sqrt() * (second / 2.0).sqrt()
}

#[test]
fn drizzled_stars_of_frames_with_companion_planes_keep_the_width_the_drop_model_predicts() {
    let case = case("drizzle", "err_and_dq");
    let run = drizzled(case, Companions::ErrAndDq);
    assert_registered_on(&run.result.alignment, case);
    let fwhm = &case["star_fwhm"];
    let predicted = number(&fwhm["predicted"]);
    let half = fwhm["box_half_width"].as_i64().unwrap();
    let centres = fwhm["centres"].as_array().unwrap();
    let measured = fwhm["measured"].as_array().unwrap();
    assert_eq!(centres.len(), measured.len());
    for (centre, measured) in centres.iter().zip(measured) {
        let centre = (number(&centre[0]), number(&centre[1]));
        let found = moment_fwhm(&run.result.image, centre, half);
        let on_the_oracle_product = number(measured);
        assert!(
            (found / predicted - 1.0).abs() <= FWHM_TOLERANCE && (found / on_the_oracle_product - 1.0).abs() <= FWHM_AGREEMENT,
            "the star at output pixel {centre:?} has FWHM {found}; the drop model predicts {predicted} and the product of {} measures {on_the_oracle_product}",
            oracle()
        );
    }
}

#[test]
fn stacked_stars_of_frames_with_companion_planes_keep_the_width_of_the_frames() {
    for name in ["dithered", "fractional"] {
        let case = case("stack", name);
        let run = stacked(case, Companions::ErrAndDq);
        assert_registered_on(&run.result.alignment, case);
        let fwhm = &case["star_fwhm"];
        let predicted = number(&fwhm["predicted"]);
        let half = fwhm["box_half_width"].as_i64().unwrap();
        let centres = fwhm["centres"].as_array().unwrap();
        let measured = fwhm["measured"].as_array().unwrap();
        assert_eq!(centres.len(), measured.len());
        for (centre, measured) in centres.iter().zip(measured) {
            let centre = (number(&centre[0]), number(&centre[1]));
            let found = moment_fwhm(&run.result.image, centre, half);
            let on_the_oracle_product = number(measured);
            assert!(
                (found / predicted - 1.0).abs() <= FWHM_TOLERANCE && (found / on_the_oracle_product - 1.0).abs() <= FWHM_AGREEMENT,
                "stack {name}: the star at pixel {centre:?} has FWHM {found}; the frames have {predicted} and the product of {} measures {on_the_oracle_product}",
                oracle()
            );
        }
    }
}

#[test]
fn drizzle_leaves_a_rejected_sample_out_of_err_and_wht() {
    let case = case("drizzle", "err_and_dq");
    let n = out_side(case);
    let hit = &case["rejected_sample"];
    let at_hit = |key: &str| hit[key].as_u64().unwrap() as usize;
    let options = FrameOptions {
        flags: Some(vec![(at_hit("frame"), at_hit("y"), at_hit("x"), 0, hit["value"].as_f64())]),
        ..FrameOptions::default()
    };
    let config = DrizzleConfig { rejection: RejectionMethod::SigmaClip, sigma_low: 4.0, sigma_high: 4.0, ..drizzle_config(case) };
    let run = drizzled_with(case, &options, Companions::ErrAndDq, config);
    assert_registered_on(&run.result.alignment, case);
    assert!(run.result.rejected_pixels >= 1, "the rejection removed {} samples", run.result.rejected_pixels);
    let hdus = written(&run.fits);
    let err = extension(&hdus, "ERR", &run.fits);
    let wht = extension(&hdus, "WHT", &run.fits);
    let slack_of = |key: &str| ENVELOPE_FACTOR * number(&hit["registration_envelope"][key]) + 1e-4;
    let pixels = indices(&hit["pixels"]);
    assert!(!pixels.is_empty());
    for (k, &pixel) in pixels.iter().enumerate() {
        let p = at(pixel, n);
        let listed = |key: &str| number(&hit[key][k]);
        let (e_image, e_err, e_wht) = (listed("image"), listed("err"), listed("wht"));
        let (frame_out_err, frame_out_wht) = (listed("err_without_frame"), listed("wht_without_frame"));
        let (f_image, f_err, f_wht) = (run.result.image[p] as f64, err.data[p] as f64, wht.data[p] as f64);
        assert!(
            f_wht <= e_wht * (1.0 + slack_of("wht_relative")) && f_wht >= frame_out_wht * (1.0 - slack_of("wht_relative")),
            "WHT of output pixel {p:?} under the rejected sample is {f_wht}; {} gives {e_wht} without that sample and {frame_out_wht} without its whole frame",
            oracle()
        );
        assert!(
            f_err >= e_err * (1.0 - slack_of("err_relative")) && f_err <= frame_out_err * (1.0 + slack_of("err_relative")),
            "ERR of output pixel {p:?} under the rejected sample is {f_err}; {} gives {e_err} without that sample and {frame_out_err} without its whole frame",
            oracle()
        );
        assert!(
            (f_image - e_image).abs() <= REJECTED_SAMPLE_SIGMAS * frame_out_err,
            "output pixel {p:?} under the rejected sample is {f_image}, {} gives {e_image} without it (ERR {frame_out_err})",
            oracle()
        );
    }
}

#[test]
fn drizzle_rgb_fits_carries_the_err_and_wht_of_every_channel() {
    const GREEN_FACTOR: f64 = 2.0;
    let case = case("drizzle", "err_and_dq");
    let dir = tempfile::tempdir().unwrap();
    let channel = |prefix: &str| {
        let options = FrameOptions { prefix: Some(prefix), ..FrameOptions::default() };
        write_frames_with(&dir, case, &options, |_| Companions::ErrAndDq)
    };
    let (r, g) = (channel("r"), channel("g"));
    let png = format!("{}/rgb.png", output_dir(&dir));
    let fits = format!("{}/rgb.fits", output_dir(&dir));
    let config = DrizzleRgbConfig {
        drizzle: drizzle_config(case),
        white_balance: WhiteBalance::Manual(1.0, GREEN_FACTOR, 1.0),
        auto_stretch: false,
        linked_stf: false,
        scnr: None,
        align: false,
        align_method: AlignMethod::PhaseCorrelation,
    };
    let result =
        drizzle_rgb_with(Some(&r), Some(&g), None, &png, Some(&fits), &config, &never_cancelled, &no_stage, None).unwrap();
    let file = std::fs::File::open(&fits).unwrap();
    let listed = list_extensions(&file).unwrap();
    let found: Vec<String> =
        listed.iter().map(|info| info.extname.clone().unwrap_or_else(|| format!("HDU {}", info.index))).collect();
    let index_of = |name: &str| {
        listed
            .iter()
            .find(|info| info.index > 0 && info.extname.as_deref().map(str::trim) == Some(name))
            .map(|info| info.index)
            .unwrap_or_else(|| panic!("{fits} holds the HDUs {found:?}: it has no {name} image extension"))
    };
    let err = extract_image_planes_by_index(&file, index_of("ERR")).unwrap();
    let wht = extract_image_planes_by_index(&file, index_of("WHT")).unwrap();
    assert_eq!((err.len(), wht.len()), (3, 3), "one ERR and one WHT plane for each channel");
    assert_drizzled_planes(&err[0], &wht[0], case);
    assert_drizzled_planes(&err[1].mapv(|value| value / GREEN_FACTOR as f32), &wht[1], case);
    assert_drizzled_planes(&err[2].mapv(|value| value * std::f32::consts::SQRT_2), &wht[0], case);
    assert!(wht[2].iter().all(|&weight| weight == 0.0), "no frame of the synthesised blue channel entered: its WHT is 0");
    let weight_header = extract_header_by_index(&file, index_of("WHT")).unwrap();
    assert_eq!(
        ["WHTTYPE1", "WHTTYPE2", "WHTTYPE3"].map(|key| text(&weight_header, key)),
        [Some("overlap"), Some("overlap"), Some("synthesised")]
    );
    assert_eq!(
        result.companion_planes,
        Some(CompanionPlanesSummary {
            error_extension: Some("ERR"),
            weight_extension: Some("WHT"),
            weight_kind: "overlap",
            dq_frames: 8,
            error_frames: 8,
            weight_frames: 0,
            excluded_pixels: 2 * do_not_use_count(case) as u64,
        })
    );
}

fn budget_between(science_only: u64, with_planes: u64) -> Option<MemoryInfo> {
    Some(MemoryInfo { physical_available: 1 << 40, commit_available: (science_only + with_planes) / 2 })
}

#[test]
fn stack_memory_estimate_counts_the_companion_planes_of_the_frames() {
    let case = case("stack", "err_and_dq");
    let (frames, pixels) = (case["sci"].as_array().unwrap().len() as u64, (side(case) * side(case)) as u64);
    let science_only = 4 * (frames * pixels + 4 * pixels);
    let sigma_planes = 4 * frames * pixels;
    let masks_and_blanked_copies = 5 * frames * pixels;
    let product_planes = 4 * 3 * pixels;
    let with_planes = science_only + sigma_planes + masks_and_blanked_copies + product_planes;
    let info = budget_between(science_only, with_planes);
    let config = mean_config(false, false);
    let dir = tempfile::tempdir().unwrap();
    let plain = write_frames_with(&dir, case, &FrameOptions { prefix: Some("plain"), ..FrameOptions::default() }, |_| Companions::Without);
    let with_companions = write_frames(&dir, case, Companions::ErrAndDq);
    assert_eq!(stack_memory_check(&plain, &config, info).unwrap(), None, "{science_only} bytes fit the budget");
    let refusal = stack_memory_check(&with_companions, &config, info)
        .expect_err("frames with ERR and DQ planes need the bytes of those planes too")
        .to_string();
    assert!(refusal.contains("needs about"), "{refusal}");
}

#[test]
fn drizzle_memory_estimate_counts_the_companion_planes_of_the_frames() {
    let case = case("drizzle", "err_and_dq");
    let config = drizzle_config(case);
    let (frames, pixels) = (case["sci"].as_array().unwrap().len() as u64, (side(case) * side(case)) as u64);
    let output_pixels = pixels * (config.scale * config.scale).ceil() as u64;
    let science_only = 4 * (2 * frames * pixels + 5 * output_pixels + pixels);
    let sigma_planes = 4 * frames * pixels;
    let masks_and_blanked_copies = 5 * frames * pixels;
    let product_planes = 4 * 4 * output_pixels;
    let with_planes = science_only + sigma_planes + masks_and_blanked_copies + product_planes;
    let info = budget_between(science_only, with_planes);
    let dir = tempfile::tempdir().unwrap();
    let plain = write_frames_with(&dir, case, &FrameOptions { prefix: Some("plain"), ..FrameOptions::default() }, |_| Companions::Without);
    let with_companions = write_frames(&dir, case, Companions::ErrAndDq);
    assert_eq!(drizzle_memory_check(&plain, &config, info).unwrap(), None, "{science_only} bytes fit the budget");
    let refusal = drizzle_memory_check(&with_companions, &config, info)
        .expect_err("frames with ERR and DQ planes need the bytes of those planes too")
        .to_string();
    assert!(refusal.contains("needs about"), "{refusal}");
}

#[test]
fn drizzle_rgb_resamples_the_planes_of_a_channel_it_registers_on_another() {
    const SIGMA: f32 = 2.0;
    const WEIGHT: f32 = 3.0;
    const HALF_PIXEL_NOISE_FACTOR: f64 = 164.0 / 256.0;
    let case = case("stack", "fractional");
    let n = side(case);
    let frames = frame_planes(case, "sci");
    assert_eq!(shifts(case)[1], (0.5, 0.5), "frame 2 of the case is half a pixel away in both axes");
    let flat = |value: f32| Array2::from_elem((n, n), value);
    let planes = || {
        Some(ProductPlanes {
            error: Some(flat(SIGMA)),
            weight: flat(WEIGHT),
            weight_kind: WeightKind::Overlap,
            dq_frames: 0,
            error_frames: 2,
            weight_frames: 0,
            excluded_pixels: 0,
        })
    };
    let channels = DrizzleRgbChannels {
        r: Some(frames[0].clone()),
        g: Some(frames[1].clone()),
        b: None,
        frame_count_r: 2,
        frame_count_g: 2,
        frame_count_b: 0,
        rejected_pixels: 0,
        input_dims: (n, n),
        scale: 1.0,
        planes: [planes(), planes(), None],
    };
    let config = DrizzleRgbConfig {
        white_balance: WhiteBalance::None,
        auto_stretch: false,
        align: true,
        align_method: AlignMethod::Affine,
        ..DrizzleRgbConfig::default()
    };
    let processed = process_drizzle_rgb(&channels, &config).unwrap();
    assert!(processed.warnings.is_empty(), "{:?}", processed.warnings);
    let planes = processed.planes.expect("both drizzled channels carry planes");
    let error = planes.error.expect("both drizzled channels carry an error plane");
    let border = golden()["border_output_px"].as_u64().unwrap() as usize;
    let resampled = HALF_PIXEL_NOISE_FACTOR * SIGMA as f64;
    let synthesised = 0.5 * ((SIGMA as f64).powi(2) + resampled.powi(2)).sqrt();
    for y in border..n - border {
        for x in border..n - border {
            assert_eq!(error[0][[y, x]], SIGMA, "the red channel is the reference and is not resampled");
            let (green, blue) = (error[1][[y, x]] as f64, error[2][[y, x]] as f64);
            assert!(
                (green / resampled - 1.0).abs() <= 0.02,
                "ERR of the green channel at ({y}, {x}) is {green}; a flat error of {SIGMA} moved by half a pixel in both axes through the cubic kernel is (164 / 256) sigma = {resampled}"
            );
            assert!(
                (blue / synthesised - 1.0).abs() <= 0.02,
                "ERR of the synthesised blue channel at ({y}, {x}) is {blue}; the mean of red and green has sqrt(e_r^2 + e_g^2) / 2 = {synthesised}"
            );
            assert_eq!(planes.weight[1][[y, x]], WEIGHT, "WHT of the green channel at ({y}, {x}) follows the channel");
            assert_eq!(planes.weight[2][[y, x]], 0.0, "no frame entered the synthesised blue channel");
        }
    }
    assert_eq!(planes.weight_kinds, [Some(WeightKind::Overlap), Some(WeightKind::Overlap), None]);
}

#[test]
fn drizzle_rgb_of_frames_without_companion_planes_writes_the_colour_cube_only() {
    let case = case("drizzle", "err_and_dq");
    let dir = tempfile::tempdir().unwrap();
    let channel = |prefix: &str| {
        let options = FrameOptions { prefix: Some(prefix), ..FrameOptions::default() };
        write_frames_with(&dir, case, &options, |_| Companions::Without)
    };
    let (r, g) = (channel("r"), channel("g"));
    let png = format!("{}/rgb.png", output_dir(&dir));
    let fits = format!("{}/rgb.fits", output_dir(&dir));
    let config = DrizzleRgbConfig {
        drizzle: drizzle_config(case),
        white_balance: WhiteBalance::None,
        auto_stretch: false,
        align: false,
        ..DrizzleRgbConfig::default()
    };
    let result =
        drizzle_rgb_with(Some(&r), Some(&g), None, &png, Some(&fits), &config, &never_cancelled, &no_stage, None).unwrap();
    let file = std::fs::File::open(&fits).unwrap();
    let with_data: Vec<usize> = list_extensions(&file).unwrap().into_iter().filter(|info| info.has_data).map(|info| info.index).collect();
    assert_eq!(with_data, vec![0], "an RGB drizzle of frames with no companion planes writes the colour cube only");
    assert_eq!(result.companion_planes, None);
}

#[path = "wht_planes_tests.rs"]
mod wht_planes;
