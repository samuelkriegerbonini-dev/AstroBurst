use super::*;
use crate::core::stacking::companions::{companion_kinds, CompanionKinds, W_DRIZZLE_WEIGHT_UNUSED, W_WHT_ASSUMED, W_WHT_KIND_UNKNOWN};
use crate::core::stacking::planes::W_WEIGHT_PLANES_UNUSED_KINDS;
use crate::types::image_ref::PlaneSelector;

const WHT_GOLDEN: &str = "tests/fixtures/stacking/stack_wht_planes_golden.json";

fn wht_golden() -> &'static Value {
    static DOCUMENT: OnceLock<Value> = OnceLock::new();
    DOCUMENT.get_or_init(|| {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(WHT_GOLDEN);
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap()
    })
}

fn wht_case(tool: &str, name: &str) -> &'static Value {
    &wht_golden()[tool][name]
}

fn no_data(case: &Value) -> Vec<(usize, usize, usize, f32)> {
    case["no_data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            let at = |k: usize| row[k].as_u64().unwrap() as usize;
            (at(0), at(1), at(2), row[3].as_f64().map_or(f32::NAN, |weight| weight as f32))
        })
        .collect()
}

#[derive(Clone, Copy, Debug)]
enum Meaning {
    Unstated,
    WhtType(&'static str),
    Resample(&'static str),
}

struct WhtFrames {
    meaning: Meaning,
    with_err: bool,
    prefix: &'static str,
}

impl WhtFrames {
    fn of(meaning: Meaning, with_err: bool) -> Self {
        Self { meaning, with_err, prefix: "frame" }
    }
}

fn write_wht_frames(dir: &tempfile::TempDir, case: &Value, frames: &WhtFrames, frame_range: std::ops::Range<usize>) -> Vec<String> {
    let n = side(case);
    let junk = number(&wht_golden()["junk"]) as f32;
    let source = case["frames_from"].as_str().map_or(case, |name| &golden()["drizzle"][name]);
    let mut primary = header(&[("TELESCOP", case["telescope"].as_str().unwrap()), ("INSTRUME", case["instrument"].as_str().unwrap())]);
    let mut weight_header = HduHeader::empty();
    match frames.meaning {
        Meaning::Unstated => {}
        Meaning::WhtType(kind) => weight_header.set("WHTTYPE", kind.to_string()),
        Meaning::Resample(kind) => primary.set("RESWHT", kind.to_string()),
    }
    let science = header(&[("BUNIT", BUNIT), ("EXPTIME", "100")]);
    let error = header(&[("BUNIT", BUNIT)]);
    let missing = no_data(case);
    frame_range
        .map(|i| {
            let path = dir.path().join(format!("{}{i}.fits", frames.prefix)).to_str().unwrap().replace('\\', "/");
            let mut sci = plane(&source["sci"][i], n);
            let err = plane(&source["err"][i], n);
            let mut wht = plane(&case["wht"][i], n);
            for &(_, y, x, weight) in missing.iter().filter(|entry| entry.0 == i) {
                sci[[y, x]] = junk;
                wht[[y, x]] = weight;
            }
            let mut hdus = vec![ImageHdu { data: HduData::F32(&sci), header: Some(&science), extname: "SCI", extver: 1 }];
            if frames.with_err {
                hdus.push(ImageHdu { data: HduData::F32(&err), header: Some(&error), extname: "ERR", extver: 1 });
            }
            let carries_whttype = matches!(frames.meaning, Meaning::WhtType(_));
            hdus.push(ImageHdu {
                data: HduData::F32(&wht),
                header: carries_whttype.then_some(&weight_header),
                extname: "WHT",
                extver: 1,
            });
            write_mef_images(&path, Some(&primary), &hdus).unwrap();
            path
        })
        .collect()
}

fn frame_count(case: &Value) -> usize {
    case["wht"].as_array().unwrap().len()
}

fn every_frame(warning: &str, total: usize) -> String {
    let list = (1..=total).map(|i| i.to_string()).collect::<Vec<_>>().join(", ");
    warning.replace("{list}", &list).replace("{total}", &total.to_string())
}

fn stack_wht(case: &Value, frames: &WhtFrames, config: &StackConfig) -> Stacked {
    let dir = tempfile::tempdir().unwrap();
    let paths = write_wht_frames(&dir, case, frames, 0..frame_count(case));
    let result = stack_from_paths(&paths, config, None).unwrap();
    let saved = save_stack(&result, &paths, &output_dir(&dir), "stacked", config).unwrap();
    Stacked { result, fits: saved.fits_path.expect("the stack writes a FITS product"), _dir: dir }
}

fn drizzle_wht(case: &Value, frames: &WhtFrames) -> Drizzled {
    let dir = tempfile::tempdir().unwrap();
    let paths = write_wht_frames(&dir, case, frames, 0..frame_count(case));
    let config = drizzle_config(case);
    let result = drizzle_from_paths(&paths, &config, None).unwrap();
    let (_, fits) = save_drizzle(&result, &paths, &output_dir(&dir), "drizzled", &config).unwrap();
    Drizzled { result, config, paths, fits: fits.expect("the drizzle writes a FITS product"), _dir: dir }
}

fn product_planes(fits: &str) -> (Array2<f32>, Array2<f32>, HduHeader) {
    let hdus = written(fits);
    let err = extension(&hdus, "ERR", fits).data.clone();
    let wht = extension(&hdus, "WHT", fits);
    (err, wht.data.clone(), wht.header.clone())
}

fn assert_stack_matches(run: &Stacked, expected: &Value, n: usize, what: &str) {
    let (err, wht, _) = product_planes(&run.fits);
    assert_exact_planes(&run.result.image, &plane(&expected["image"], n), &format!("{what}: the image"));
    assert_exact_planes(&err, &plane(&expected["err"], n), &format!("{what}: ERR"));
    assert_exact_planes(&wht, &plane(&expected["wht"], n), &format!("{what}: WHT"));
}

#[test]
fn stack_weights_the_mean_by_a_wht_plane_that_states_no_inverse_variance() {
    let case = wht_case("stack", "wht_relative");
    let (n, total) = (side(case), frame_count(case));
    let config = mean_config(false, false);
    for (meaning, warning) in [
        (Meaning::Unstated, Some(W_WHT_ASSUMED)),
        (Meaning::WhtType("frames"), None),
        (Meaning::WhtType("weights_ivar"), None),
        (Meaning::WhtType("overlap"), None),
        (Meaning::WhtType("relative"), None),
        (Meaning::Resample("exptime"), None),
        (Meaning::Resample(" EXPTIME "), None),
        (Meaning::WhtType("counts"), Some(W_WHT_KIND_UNKNOWN)),
        (Meaning::Resample("ivm-sky"), Some(W_WHT_KIND_UNKNOWN)),
    ] {
        let what = format!("frames with ERR and a WHT plane, {meaning:?}");
        let run = stack_wht(case, &WhtFrames::of(meaning, true), &config);
        assert_stack_matches(&run, &case["expected"], n, &format!("{what}, sum(W v) / sum(W)"));
        let (_, _, wht_header) = product_planes(&run.fits);
        assert_eq!(text(&wht_header, "WHTTYPE"), Some("relative"), "{what}: WHT of the product is the sum of relative weights");
        let summary = run.result.planes.as_ref().expect("the frames carry companion planes").summary();
        assert_eq!(
            (summary.weight_kind, summary.error_frames, summary.weight_frames, summary.excluded_pixels),
            ("relative", total, total, no_data(case).len() as u64),
            "{what}"
        );
        let assumed = [W_WHT_ASSUMED, W_WHT_KIND_UNKNOWN].map(|text| every_frame(text, total));
        for (text, message) in [W_WHT_ASSUMED, W_WHT_KIND_UNKNOWN].iter().zip(&assumed) {
            assert_eq!(
                run.result.warnings.contains(message),
                warning == Some(*text),
                "{what}: warnings {:?}",
                run.result.warnings
            );
        }
        assert!(!run.result.warnings.contains(&every_frame(W_DRIZZLE_WEIGHT_UNUSED, total)), "{what}: {:?}", run.result.warnings);
    }
}

#[test]
fn a_pixel_of_zero_negative_or_missing_wht_is_left_out_of_the_stack() {
    let case = wht_case("stack", "wht_relative");
    let n = side(case);
    let junk = number(&wht_golden()["junk"]);
    let expected = plane(&case["expected"]["image"], n);
    let run = stack_wht(case, &WhtFrames::of(Meaning::WhtType("frames"), true), &mean_config(false, false));
    for (frame, y, x, weight) in no_data(case) {
        let (found, wanted) = (run.result.image[[y, x]] as f64, expected[[y, x]] as f64);
        assert!(
            (found - wanted).abs() <= 2e-6 * wanted.abs() + 1e-4,
            "pixel ({y}, {x}) of the stack is {found}, {} gives {wanted}: frame {} holds {junk} there with WHT {weight}",
            WHT_GOLDEN,
            frame + 1
        );
    }
}

#[test]
fn stack_of_frames_whose_wht_is_an_inverse_variance_is_their_inverse_variance_weighted_mean() {
    let case = wht_case("stack", "wht_ivar");
    let (n, total) = (side(case), frame_count(case));
    let config = mean_config(false, false);
    for (meaning, with_err, expected) in [
        (Meaning::WhtType("ivar"), false, "expected"),
        (Meaning::WhtType("overlap_ivar"), false, "expected"),
        (Meaning::Resample("ivm"), false, "expected"),
        (Meaning::WhtType("ivar"), true, "expected_with_err"),
        (Meaning::Resample("ivm"), true, "expected_with_err"),
    ] {
        let what = format!("frames with a WHT plane, {meaning:?}, ERR {with_err}");
        let run = stack_wht(case, &WhtFrames::of(meaning, with_err), &config);
        assert_stack_matches(&run, &case[expected], n, &what);
        let (_, _, wht_header) = product_planes(&run.fits);
        assert_eq!(text(&wht_header, "WHTTYPE"), Some("ivar"), "{what}: WHT of the product is a sum of inverse variances");
        let summary = run.result.planes.as_ref().expect("the frames carry companion planes").summary();
        assert_eq!(
            (summary.error_extension, summary.weight_kind, summary.error_frames, summary.weight_frames, summary.excluded_pixels),
            (Some("ERR"), "ivar", total, total, no_data(case).len() as u64),
            "{what}"
        );
        assert!(
            ![W_WHT_ASSUMED, W_WHT_KIND_UNKNOWN, W_DRIZZLE_WEIGHT_UNUSED].iter().any(|text| run.result.warnings.contains(&every_frame(text, total))),
            "{what}: {:?}",
            run.result.warnings
        );
    }
}

#[test]
fn a_set_that_mixes_inverse_variance_and_relative_wht_planes_is_not_weighted_and_says_so() {
    let case = wht_case("stack", "wht_ivar");
    let total = frame_count(case);
    let dir = tempfile::tempdir().unwrap();
    let mut paths = write_wht_frames(&dir, case, &WhtFrames { prefix: "ivar", ..WhtFrames::of(Meaning::WhtType("ivar"), true) }, 0..2);
    paths.extend(write_wht_frames(&dir, case, &WhtFrames { prefix: "rel", ..WhtFrames::of(Meaning::WhtType("frames"), true) }, 2..total));
    let config = mean_config(false, false);
    let result = stack_from_paths(&paths, &config, None).unwrap();
    let warning = W_WEIGHT_PLANES_UNUSED_KINDS.replace("{ivar}", "1, 2").replace("{relative}", "3, 4").replace("{total}", &total.to_string());
    assert!(result.warnings.contains(&warning), "{:?}", result.warnings);
    let sci = frame_planes(case, "sci");
    let missing = no_data(case);
    for ((y, x), &found) in result.image.indexed_iter() {
        let used: Vec<f64> = (0..total)
            .filter(|&i| !missing.iter().any(|entry| (entry.0, entry.1, entry.2) == (i, y, x)))
            .map(|i| sci[i][[y, x]] as f64)
            .collect();
        let mean = used.iter().sum::<f64>() / used.len() as f64;
        assert_close(found as f64, mean, &format!("pixel ({y}, {x}) of the unweighted mean of {} frames", used.len()));
    }
    let planes = result.planes.as_ref().expect("the frames carry companion planes");
    assert_eq!((planes.weight_kind, planes.weight_frames, planes.excluded_pixels), (WeightKind::FrameCount, total, missing.len() as u64));
}

#[test]
fn drizzle_weights_every_drop_by_the_wht_plane_of_its_frame() {
    let case = wht_case("drizzle", "wht_relative");
    let total = frame_count(case);
    for (meaning, warning) in [(Meaning::Unstated, Some(W_WHT_ASSUMED)), (Meaning::Resample("exptime"), None)] {
        let run = drizzle_wht(case, &WhtFrames::of(meaning, true));
        assert_registered_on(&run.result.alignment, case);
        assert_drizzled_image_on(&run.result.image, case, &indices(&case["flagged_drops"]), "under the drop of an input pixel with no WHT");
        assert_drizzled_image_on(&run.result.image, case, &indices(&case["background"]), "on the background");
        let (err, wht, wht_header) = product_planes(&run.fits);
        assert_drizzled_planes(&err, &wht, case);
        assert_eq!(text(&wht_header, "WHTTYPE"), Some("overlap_relative"), "{meaning:?}");
        let summary = run.result.planes.as_ref().expect("the frames carry companion planes").summary();
        assert_eq!(
            (summary.weight_kind, summary.error_frames, summary.weight_frames, summary.excluded_pixels),
            ("overlap_relative", total, total, no_data(case).len() as u64),
            "{meaning:?}"
        );
        assert_eq!(run.result.warnings.contains(&every_frame(W_WHT_ASSUMED, total)), warning.is_some(), "{meaning:?}: {:?}", run.result.warnings);
    }
}

#[test]
fn drizzle_rgb_weights_the_drops_of_every_channel_by_their_wht_planes() {
    let case = wht_case("drizzle", "wht_relative");
    let total = frame_count(case);
    let dir = tempfile::tempdir().unwrap();
    let channel = |prefix: &'static str| {
        write_wht_frames(&dir, case, &WhtFrames { prefix, ..WhtFrames::of(Meaning::Resample("exptime"), true) }, 0..total)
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
    let summary = result.companion_planes.expect("the frames carry companion planes");
    assert_eq!((summary.weight_kind, summary.weight_frames), ("overlap_relative", 2 * total));
    let file = std::fs::File::open(&fits).unwrap();
    let listed = list_extensions(&file).unwrap();
    let index_of = |name: &str| {
        listed.iter().find(|info| info.index > 0 && info.extname.as_deref().map(str::trim) == Some(name)).map(|info| info.index).unwrap()
    };
    let err = extract_image_planes_by_index(&file, index_of("ERR")).unwrap();
    let wht = extract_image_planes_by_index(&file, index_of("WHT")).unwrap();
    assert_drizzled_planes(&err[0], &wht[0], case);
    assert_drizzled_planes(&err[1], &wht[1], case);
    let weight_header = extract_header_by_index(&file, index_of("WHT")).unwrap();
    assert_eq!(
        ["WHTTYPE1", "WHTTYPE2", "WHTTYPE3"].map(|key| text(&weight_header, key)),
        [Some("overlap_relative"), Some("overlap_relative"), Some("synthesised")]
    );
}

fn halves(dir: &tempfile::TempDir, paths: &[String], config: &StackConfig) -> Vec<String> {
    let half = paths.len() / 2;
    [&paths[..half], &paths[half..]]
        .iter()
        .enumerate()
        .map(|(k, part)| {
            let result = stack_from_paths(part, config, None).unwrap();
            let saved = save_stack(&result, part, &output_dir(dir), &format!("half{k}"), config).unwrap();
            saved.fits_path.expect("the stack writes a FITS product")
        })
        .collect()
}

#[test]
fn a_stack_written_by_the_app_is_weighted_by_its_wht_as_its_whttype_states_when_stacked_again() {
    let config = mean_config(false, false);
    let ivar = wht_case("stack", "wht_ivar");
    let dir = tempfile::tempdir().unwrap();
    let frames = write_wht_frames(&dir, ivar, &WhtFrames::of(Meaning::WhtType("ivar"), false), 0..frame_count(ivar));
    let products = halves(&dir, &frames, &config);
    for product in &products {
        assert_eq!(text(&product_planes(product).2, "WHTTYPE"), Some("ivar"), "{product}");
    }
    let result = stack_from_paths(&products, &config, None).unwrap();
    let saved = save_stack(&result, &products, &output_dir(&dir), "again", &config).unwrap();
    let again = Stacked { result, fits: saved.fits_path.unwrap(), _dir: dir };
    assert_stack_matches(&again, &ivar["expected"], side(ivar), "the stack of two inverse variance stacks, against the stack of all their frames");
    let summary = again.result.planes.as_ref().expect("the stacks carry ERR and WHT").summary();
    assert_eq!((summary.weight_kind, summary.error_frames, summary.weight_frames), ("ivar", 2, 2));
    assert!(!again.result.warnings.iter().any(|warning| warning.contains("WHT plane")), "{:?}", again.result.warnings);

    let counted = case("stack", "err_and_dq");
    let dir = tempfile::tempdir().unwrap();
    let frames = write_frames(&dir, counted, Companions::ErrAndDq);
    let products = halves(&dir, &frames, &config);
    for product in &products {
        assert_eq!(text(&product_planes(product).2, "WHTTYPE"), Some("frames"), "{product}");
    }
    let result = stack_from_paths(&products, &config, None).unwrap();
    let saved = save_stack(&result, &products, &output_dir(&dir), "again", &config).unwrap();
    let again = Stacked { result, fits: saved.fits_path.unwrap(), _dir: dir };
    assert_stack_matches(&again, &counted["expected"], side(counted), "the stack of two stacks whose WHT counts frames, against the stack of all their frames");
    let (_, _, wht_header) = product_planes(&again.fits);
    assert_eq!(text(&wht_header, "WHTTYPE"), Some("relative"));
    let summary = again.result.planes.as_ref().expect("the stacks carry ERR and WHT").summary();
    assert_eq!((summary.weight_kind, summary.error_frames, summary.weight_frames), ("relative", 2, 2));
    assert!(!again.result.warnings.iter().any(|warning| warning.contains("WHT plane")), "{:?}", again.result.warnings);
}

#[test]
fn a_wht_plane_beside_an_inverse_variance_plane_is_not_used_and_the_result_says_so() {
    let case = case("stack", "inverse_variance");
    let total = frame_planes(case, "sci").len();
    let config = mean_config(false, false);
    let plain = stacked_with(case, &FrameOptions::default(), |_| Companions::InverseVariance, &config);
    let options = FrameOptions { drizzle_weight: true, ..FrameOptions::default() };
    let run = stacked_with(case, &options, |_| Companions::InverseVariance, &config);
    assert_bits_equal(&run.result.image, &plain.result.image, "the stack of frames with IVAR that also carry a WHT plane");
    let ((err, wht, _), (plain_err, plain_wht, _)) = (product_planes(&run.fits), product_planes(&plain.fits));
    assert_bits_equal(&err, &plain_err, "ERR");
    assert_bits_equal(&wht, &plain_wht, "WHT");
    assert!(run.result.warnings.contains(&every_frame(W_DRIZZLE_WEIGHT_UNUSED, total)), "{:?}", run.result.warnings);
    assert!(!plain.result.warnings.contains(&every_frame(W_DRIZZLE_WEIGHT_UNUSED, total)), "{:?}", plain.result.warnings);
}

#[test]
fn the_result_of_jwst_like_frames_with_err_dq_and_wht_counts_their_wht_planes() {
    let n = 30;
    let dir = tempfile::tempdir().unwrap();
    let primary = header(&[("TELESCOP", "JWST"), ("INSTRUME", "NIRCAM"), ("FILTER", "F150W"), ("EXPTIME", "500.0")]);
    let science = header(&[("BUNIT", BUNIT)]);
    let paths: Vec<String> = (0..2)
        .map(|k| {
            let sci = Array2::from_shape_fn((n, n), |(y, x)| 1.0 + 0.01 * ((y * 7 + x * 3 + k) % 11) as f32);
            let err = Array2::<f32>::from_elem((n, n), 0.05);
            let mut dq = Array2::<u32>::zeros((n, n));
            dq.slice_mut(ndarray::s![10..13, 10..13]).fill(1);
            let wht = Array2::<f32>::from_elem((n, n), 400.0);
            let path = dir.path().join(format!("mef_f150w_{}_i2d.fits", k + 1)).to_str().unwrap().replace('\\', "/");
            let hdus = [
                ImageHdu { data: HduData::F32(&sci), header: Some(&science), extname: "SCI", extver: 1 },
                ImageHdu { data: HduData::F32(&err), header: None, extname: "ERR", extver: 1 },
                ImageHdu { data: HduData::U32(&dq), header: None, extname: "DQ", extver: 1 },
                ImageHdu { data: HduData::F32(&wht), header: None, extname: "WHT", extver: 1 },
            ];
            write_mef_images(&path, Some(&primary), &hdus).unwrap();
            path
        })
        .collect();
    let config = mean_config(false, false);
    let result = stack_from_paths(&paths, &config, None).unwrap();
    let saved = save_stack(&result, &paths, &output_dir(&dir), "stacked", &config).unwrap();
    let stats = compute_image_stats(&result.image);
    let json = stack_json(&result, &config, &paths, saved, &stats, 1);
    assert_eq!(
        json[COMPANION_PLANES],
        serde_json::json!({
            "error_extension": "ERR",
            "weight_extension": "WHT",
            "weight_kind": "relative",
            "dq_frames": 2,
            "error_frames": 2,
            "weight_frames": 2,
            "excluded_pixels": 18,
        })
    );
    assert!(result.warnings.contains(&every_frame(W_WHT_ASSUMED, 2)), "{:?}", result.warnings);
}

#[test]
fn the_memory_check_counts_the_wht_plane_a_frame_carries() {
    let case = wht_case("stack", "wht_relative");
    let dir = tempfile::tempdir().unwrap();
    let relative = write_wht_frames(&dir, case, &WhtFrames { prefix: "rel", ..WhtFrames::of(Meaning::Unstated, true) }, 0..1);
    let ivar = write_wht_frames(&dir, case, &WhtFrames { prefix: "ivar", ..WhtFrames::of(Meaning::WhtType("ivar"), false) }, 0..1);
    let beside_err = write_wht_frames(&dir, case, &WhtFrames { prefix: "err", ..WhtFrames::of(Meaning::WhtType("ivar"), true) }, 0..1);
    assert_eq!(companion_kinds(&relative[0]), CompanionKinds { sigma: true, mask: true, weight: true }, "ERR and a relative WHT");
    assert_eq!(companion_kinds(&ivar[0]), CompanionKinds { sigma: true, mask: true, weight: false }, "a WHTTYPE ivar plane alone");
    assert_eq!(companion_kinds(&beside_err[0]), CompanionKinds { sigma: true, mask: true, weight: true }, "ERR and a WHTTYPE ivar plane");
}

#[test]
fn a_product_written_with_err_and_wht_opens_on_its_image_and_pairs_its_planes() {
    let counted = case("stack", "err_and_dq");
    for (combine, planes) in [(CombineMethod::Mean, vec!["ERR", "WHT"]), (CombineMethod::Median, vec!["WHT"])] {
        let config = StackConfig { combine, ..mean_config(false, false) };
        let run = stacked_with(counted, &FrameOptions::default(), |_| Companions::ErrAndDq, &config);
        let hdus = written(&run.fits);
        let mut expected = vec!["PRIMARY".to_string()];
        expected.extend(planes.iter().map(|name| name.to_string()));
        assert_eq!(names(&hdus), expected, "{combine:?}");
        assert_bits_equal(&load_fits_image(&run.fits).unwrap(), &run.result.image, &format!("{combine:?} product opened by its path"));
        let (companions, info) = resolve_plane(&ImageRef::parse(&run.fits)).unwrap();
        assert_eq!(info.kind, PlaneSelector::Hdu(0), "{combine:?}: the product opens on its primary HDU");
        let err = hdus.iter().find(|hdu| hdu.extname.as_deref() == Some("ERR")).map(|hdu| ImageRef::hdu(&run.fits, hdu.index));
        assert_eq!(companions.err, err, "{combine:?}: the image pairs with its ERR extension");
    }
}

#[test]
fn frame_weights_multiply_the_relative_weight_of_a_wht_plane() {
    let case = wht_case("stack", "wht_relative");
    let (n, total) = (side(case), frame_count(case));
    let factors = frame_weights(total);
    let config = StackConfig { weights: Some(factors.clone()), ..mean_config(false, false) };
    let run = stack_wht(case, &WhtFrames::of(Meaning::WhtType("frames"), true), &config);
    let (sci, sigma, wht) = (frame_planes(case, "sci"), frame_planes(case, "err"), frame_planes(case, "wht"));
    let missing = no_data(case);
    let (err, product_wht, wht_header) = product_planes(&run.fits);
    for y in 0..n {
        for x in 0..n {
            let used: Vec<(f64, f64, f64)> = (0..total)
                .filter(|&i| !missing.iter().any(|entry| (entry.0, entry.1, entry.2) == (i, y, x)))
                .map(|i| (factors[i] * wht[i][[y, x]] as f64, sci[i][[y, x]] as f64, sigma[i][[y, x]] as f64))
                .collect();
            let total_weight: f64 = used.iter().map(|(w, _, _)| w).sum();
            let mean = used.iter().map(|(w, v, _)| w * v).sum::<f64>() / total_weight;
            let error = used.iter().map(|(w, _, s)| (w * s).powi(2)).sum::<f64>().sqrt() / total_weight;
            assert_close(run.result.image[[y, x]] as f64, mean, &format!("pixel ({y}, {x}), sum(f W v) / sum(f W),"));
            assert_close(err[[y, x]] as f64, error, &format!("ERR of pixel ({y}, {x}), sqrt(sum (f W sigma)^2) / sum(f W),"));
            assert!(
                (product_wht[[y, x]] as f64 / total_weight - 1.0).abs() <= 2e-6,
                "WHT of pixel ({y}, {x}) is {}, sum(f W) is {total_weight}",
                product_wht[[y, x]]
            );
        }
    }
    assert_eq!(text(&wht_header, "WHTTYPE"), Some("weights_relative"));
}

#[test]
fn an_aligned_stack_carries_the_wht_plane_of_every_frame_to_its_aligned_position() {
    const EXPOSURES: [f32; 3] = [1.0, 10.0, 100.0];
    let case = case("stack", "dithered");
    let n = side(case);
    let shifts = shifts(case);
    let dir = tempfile::tempdir().unwrap();
    let primary = header(&[("TELESCOP", "SYNTH"), ("INSTRUME", "SYNTH")]);
    let mut weight_header = HduHeader::empty();
    weight_header.set("WHTTYPE", "frames".to_string());
    let science = header(&[("BUNIT", BUNIT), ("EXPTIME", "100")]);
    let paths: Vec<String> = (0..EXPOSURES.len())
        .map(|i| {
            let sci = plane(&case["sci"][i], n);
            let err = plane(&case["err"][i], n);
            let wht = Array2::<f32>::from_elem((n, n), EXPOSURES[i]);
            let path = dir.path().join(format!("aligned{i}.fits")).to_str().unwrap().replace('\\', "/");
            let hdus = [
                ImageHdu { data: HduData::F32(&sci), header: Some(&science), extname: "SCI", extver: 1 },
                ImageHdu { data: HduData::F32(&err), header: None, extname: "ERR", extver: 1 },
                ImageHdu { data: HduData::F32(&wht), header: Some(&weight_header), extname: "WHT", extver: 1 },
            ];
            write_mef_images(&path, Some(&primary), &hdus).unwrap();
            path
        })
        .collect();
    let config = mean_config(true, star_registered(case));
    let result = stack_from_paths(&paths, &config, None).unwrap();
    assert_registered_on(&result.alignment, case);
    let planes = result.planes.as_ref().expect("the frames carry companion planes");
    assert_eq!((planes.weight_kind, planes.weight_frames), (WeightKind::Relative, EXPOSURES.len()));
    let everyone: f32 = EXPOSURES.iter().sum();
    let margin = 3;
    let mut inside = 0;
    for ((y, x), &weight) in planes.weight.indexed_iter() {
        let covering: f32 = EXPOSURES
            .iter()
            .zip(&shifts)
            .filter(|(_, (dx, dy))| {
                let (sy, sx) = (y as f64 + dy, x as f64 + dx);
                sy >= margin as f64 && sx >= margin as f64 && sy < (n - margin) as f64 && sx < (n - margin) as f64
            })
            .map(|(t, _)| t)
            .sum();
        if covering == everyone {
            assert_eq!(weight, everyone, "WHT of pixel ({y}, {x}), which every frame covers well inside its edges");
            inside += 1;
        }
        let subset_sum = (0..1u32 << EXPOSURES.len())
            .any(|mask| (0..EXPOSURES.len()).filter(|i| mask & (1 << i) != 0).map(|i| EXPOSURES[i]).sum::<f32>() == weight);
        assert!(subset_sum, "WHT of pixel ({y}, {x}) is {weight}, which is no sum of the frame weights {EXPOSURES:?}");
    }
    assert!(inside > n * n / 3, "only {inside} pixels are covered by every frame");
}
