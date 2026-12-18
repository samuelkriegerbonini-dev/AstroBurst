use std::collections::BTreeMap;

use super::images::mast_uri;
use crate::core::mast::types::{MastCalibration, MastMissionId, MastProduct, MastProductClass, MastProductList, OpensAs, ProductBadge, ProductGroup};
use crate::infra::mast::models::DatasetProduct;
use crate::infra::mast::transfer;

pub type ListedProduct = (DatasetProduct, Option<MastCalibration>);

const IMAGE_SUFFIXES: [&str; 11] = ["cal", "calints", "rate", "rateints", "crf", "i2d", "coadd", "flt", "flc", "drz", "drc"];
const CATALOGUES: [(&str, &str); 4] = [("cat", ".ecsv"), ("segm", ".fits"), ("point-cat", ".ecsv"), ("segment-cat", ".ecsv")];
const WHITE_LIGHT_TABLE: &str = "_whtlt.ecsv";
const PREVIEW_EXTENSIONS: [&str; 3] = [".jpg", ".jpeg", ".png"];
const OPENABLE_EXTENSIONS: [&str; 2] = [".fits", ".asdf"];
const HLSP_SPECTRA: [&str; 3] = ["coadded", "aspec", "cspec"];
const IUE_SPECTRA: [&str; 6] = ["mxlo", "mxhi", "mxlo_vo", "melol", "melos", "mehil"];
const IUE_IMAGES: [&str; 6] = ["silo", "sihi", "lilo", "lihi", "elbll", "elbls"];
const AUXILIARY_CATEGORIES: [&str; 3] = ["AUX", "JITTER/SUPPORT", "OTHER"];
const HAP_CATEGORY_PREFIX: &str = "HAP-";
const ROMAN_CGI_FRAME_SUFFIXES: [&str; 4] = ["l1", "l2a", "l2b", "l3"];

pub fn normalized_suffix(file_suffix: &str) -> String {
    file_suffix.trim().trim_start_matches('_').to_ascii_lowercase()
}

pub fn product_class(category: &str, product_type: &str, suffix: &str, filename: &str) -> MastProductClass {
    let category = category.trim();
    let filename = filename.trim().to_ascii_lowercase();
    let has_extension = |extensions: &[&str]| extensions.iter().any(|extension| filename.ends_with(extension));
    if category.eq_ignore_ascii_case("REFERENCE") {
        return MastProductClass::Reference;
    }
    if category.eq_ignore_ascii_case("GUIDESTAR") {
        return MastProductClass::Guidestar;
    }
    if product_type.trim().eq_ignore_ascii_case("association") || matches!(suffix, "asn" | "pool") {
        return MastProductClass::Association;
    }
    if has_extension(&PREVIEW_EXTENSIONS) || suffix.ends_with("thumb") || suffix.ends_with("preview") || suffix.starts_with("preview") {
        return MastProductClass::Preview;
    }
    if filename.ends_with(WHITE_LIGHT_TABLE) || CATALOGUES.iter().any(|(name, extension)| suffix == *name && filename.ends_with(extension)) {
        return MastProductClass::Catalog;
    }
    if has_extension(&OPENABLE_EXTENSIONS) {
        match suffix {
            _ if IMAGE_SUFFIXES.contains(&suffix) => return MastProductClass::Image,
            "s3d" => return MastProductClass::Cube,
            "x1d" | "x1dints" => return MastProductClass::Spectrum,
            _ if HLSP_SPECTRA.contains(&suffix) => return MastProductClass::Spectrum,
            "uncal" => return MastProductClass::Ramp,
            _ => {}
        }
    }
    if IUE_SPECTRA.contains(&suffix) {
        return MastProductClass::Spectrum;
    }
    if IUE_IMAGES.contains(&suffix) {
        return MastProductClass::Image;
    }
    if AUXILIARY_CATEGORIES.iter().any(|name| category.eq_ignore_ascii_case(name)) {
        return MastProductClass::Auxiliary;
    }
    MastProductClass::Other
}

pub fn roman_cgi_class(category: &str, product_type: &str, suffix: &str, filename: &str) -> MastProductClass {
    let fits_frame = ROMAN_CGI_FRAME_SUFFIXES.contains(&suffix) && filename.trim().to_ascii_lowercase().ends_with(".fits");
    if fits_frame {
        MastProductClass::Image
    } else {
        product_class(category, product_type, suffix, filename)
    }
}

pub fn opens_as(cls: MastProductClass) -> Option<OpensAs> {
    match cls {
        MastProductClass::Image => Some(OpensAs::Image),
        MastProductClass::Cube => Some(OpensAs::Cube),
        MastProductClass::Spectrum => Some(OpensAs::Spectrum),
        MastProductClass::Ramp => Some(OpensAs::Ramp),
        MastProductClass::Catalog => Some(OpensAs::Catalog),
        _ => None,
    }
}

pub fn default_visible(cls: MastProductClass) -> bool {
    opens_as(cls).is_some()
}

pub fn product_mast_uri(mission: MastMissionId, listing_uri: &str, filename: &str) -> String {
    let listing_uri = listing_uri.trim();
    if listing_uri.starts_with("mast:") {
        listing_uri.to_owned()
    } else {
        mast_uri(mission, None, filename)
    }
}

fn opens_in_app(cls: MastProductClass, filename: &str) -> Option<OpensAs> {
    let lower = filename.to_ascii_lowercase();
    let readable = cls == MastProductClass::Catalog || OPENABLE_EXTENSIONS.iter().any(|extension| lower.ends_with(extension));
    opens_as(cls).filter(|_| readable)
}

fn owner(dataset_ids: &[String], listed: Option<&str>) -> String {
    match listed.map(str::trim).filter(|name| !name.is_empty()) {
        Some(name) => match dataset_ids.iter().find(|id| id.eq_ignore_ascii_case(name)) {
            Some(id) => id.clone(),
            None if dataset_ids.len() == 1 => dataset_ids[0].clone(),
            None => name.to_owned(),
        },
        None if dataset_ids.len() == 1 => dataset_ids[0].clone(),
        None => String::new(),
    }
}

fn product(mission: MastMissionId, dataset_ids: &[String], base_url: &str, (raw, calibration): ListedProduct) -> MastProduct {
    let filename = raw.filename.trim().to_owned();
    let category = raw.category.trim().to_owned();
    let product_type = raw.product_type.trim().to_owned();
    let suffix = normalized_suffix(&raw.file_suffix);
    let cls = match mission {
        MastMissionId::RomanCgi => roman_cgi_class(&category, &product_type, &suffix, &filename),
        _ => product_class(&category, &product_type, &suffix, &filename),
    };
    let listed_uri = Some(raw.jdaviz_uri.trim()).filter(|uri| !uri.is_empty()).unwrap_or(&raw.uri);
    let mast_uri = product_mast_uri(mission, listed_uri, &filename);
    let hap = mission == MastMissionId::Hst && category.to_ascii_uppercase().starts_with(HAP_CATEGORY_PREFIX);
    MastProduct {
        dataset_id: owner(dataset_ids, raw.dataset.as_deref()),
        size_bytes: u64::try_from(raw.size).unwrap_or(0),
        access: raw.access.trim().to_owned(),
        download_url: transfer::download_url(base_url, &mast_uri).map(String::from).unwrap_or_default(),
        opens_as: opens_in_app(cls, &filename),
        badges: if hap { vec![ProductBadge::HapAligned] } else { Vec::new() },
        filename,
        category,
        product_type,
        suffix,
        cls,
        mast_uri,
        calibration,
    }
}

pub fn classify(mission: MastMissionId, dataset_ids: &[String], base_url: &str, listing: Vec<ListedProduct>) -> MastProductList {
    let mut products: Vec<MastProduct> = listing.into_iter().map(|listed| product(mission, dataset_ids, base_url, listed)).collect();
    products.sort_by(|a, b| (a.cls, &a.dataset_id, &a.filename).cmp(&(b.cls, &b.dataset_id, &b.filename)));
    let mut totals: BTreeMap<MastProductClass, (usize, u64)> = BTreeMap::new();
    for item in &products {
        let entry = totals.entry(item.cls).or_default();
        entry.0 += 1;
        entry.1 += item.size_bytes;
    }
    let groups = totals
        .into_iter()
        .map(|(cls, (count, bytes))| ProductGroup { cls, count, bytes, default_visible: default_visible(cls) })
        .collect();
    MastProductList {
        mission,
        dataset_ids: dataset_ids.to_vec(),
        total_count: products.len(),
        total_bytes: products.iter().map(|item| item.size_bytes).sum(),
        products,
        groups,
        elapsed_ms: 0,
        from_cache: false,
        cached_until: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infra::mast::models::DatasetProducts;
    use std::path::Path;

    const L3: &str = "jw02739-o001_t001_nircam";
    const ASSOCIATION: &str = "ICK909030";

    const MAST: &str = crate::infra::mast::client::DEFAULT_BASE_URL;
    const DOWNLOAD_FILE_URL: &str = "https://mast.stsci.edu/api/v0.1/Download/file?uri=";

    fn classified(mission: MastMissionId, dataset_ids: &[String], listing: Vec<DatasetProduct>) -> MastProductList {
        classify(mission, dataset_ids, MAST, listing.into_iter().map(|raw| (raw, None)).collect())
    }

    fn link(mast_uri: &str) -> String {
        transfer::download_url(MAST, mast_uri).unwrap().to_string()
    }

    fn listing(name: &str) -> Vec<DatasetProduct> {
        let text = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mast").join(name)).unwrap();
        serde_json::from_str::<DatasetProducts>(&text).unwrap().products
    }

    fn histogram(list: &MastProductList) -> BTreeMap<MastProductClass, usize> {
        let mut counts = BTreeMap::new();
        for product in &list.products {
            *counts.entry(product.cls).or_insert(0) += 1;
        }
        counts
    }

    fn groups(list: &MastProductList) -> Vec<(MastProductClass, usize, u64, bool)> {
        list.groups.iter().map(|g| (g.cls, g.count, g.bytes, g.default_visible)).collect()
    }

    fn find<'a>(list: &'a MastProductList, filename: &str) -> &'a MastProduct {
        list.products.iter().find(|p| p.filename == filename).unwrap_or_else(|| panic!("{filename} missing"))
    }

    fn sorted(list: &MastProductList) -> bool {
        list.products.windows(2).all(|pair| (pair[0].cls, &pair[0].dataset_id, &pair[0].filename) <= (pair[1].cls, &pair[1].dataset_id, &pair[1].filename))
    }

    #[test]
    fn classify_jwst_l3_listing() {
        use MastProductClass::*;
        let list = classified(MastMissionId::Jwst, &[L3.to_owned()], listing("prod_jw.json"));
        assert_eq!(list.mission, MastMissionId::Jwst);
        assert_eq!(list.dataset_ids, vec![L3.to_owned()]);
        assert_eq!(list.total_count, 108);
        assert_eq!(list.total_bytes, 32_869_323_631);
        assert_eq!(
            histogram(&list),
            BTreeMap::from([(Image, 6), (Catalog, 12), (Preview, 12), (Association, 7), (Reference, 38), (Guidestar, 33)])
        );
        assert_eq!(
            groups(&list),
            vec![
                (Image, 6, 19_088_533_440, true),
                (Catalog, 12, 1_982_531_990, true),
                (Preview, 12, 26_775_820, false),
                (Association, 7, 1_103_126, false),
                (Reference, 38, 11_644_739_255, false),
                (Guidestar, 33, 125_640_000, false),
            ]
        );
        assert!(sorted(&list));
        let images: Vec<&MastProduct> = list.products.iter().filter(|p| p.cls == Image).collect();
        let filters: Vec<&str> = images
            .iter()
            .map(|p| p.filename.trim_start_matches("jw02739-o001_t001_nircam_").trim_end_matches("_i2d.fits"))
            .collect();
        assert_eq!(filters, ["clear-f090w", "clear-f187n", "clear-f200w", "clear-f335m", "clear-f444w", "f444w-f470n"]);
        for image in &images {
            assert_eq!(image.opens_as, Some(OpensAs::Image));
            assert_eq!(image.suffix, "i2d");
            assert_eq!(image.dataset_id, L3);
            assert_eq!(image.category, "3");
            assert_eq!(image.product_type, "science");
            assert_eq!(image.access, "PUBLIC");
            assert_eq!(image.mast_uri, format!("mast:JWST/product/{}", image.filename));
            assert_eq!(image.download_url, format!("{DOWNLOAD_FILE_URL}mast%3AJWST%2Fproduct%2F{}", image.filename));
            assert!(image.badges.is_empty());
        }
        let segm = find(&list, "jw02739-o001_t001_nircam_f444w-f470n_segm.fits");
        assert_eq!((segm.cls, segm.opens_as, segm.suffix.as_str()), (Catalog, Some(OpensAs::Catalog), "segm"));
        let catalogue = find(&list, "jw02739-o001_t001_nircam_clear-f090w_cat.ecsv");
        assert_eq!((catalogue.cls, catalogue.opens_as), (Catalog, Some(OpensAs::Catalog)));
        let thumb = find(&list, "jw02739-o001_t001_nircam_clear-f187n_i2d_thumb.jpg");
        assert_eq!((thumb.cls, thumb.opens_as, thumb.suffix.as_str(), thumb.size_bytes), (Preview, None, "thumb", 3507));
        let preview = find(&list, "jw02739-o001_t001_nircam_clear-f444w_i2d.jpg");
        assert_eq!((preview.cls, preview.suffix.as_str()), (Preview, "preview"));
        let guide = find(&list, "jw02739001001_gs-track_2022226085853_cal.fits");
        assert_eq!((guide.cls, guide.opens_as, guide.suffix.as_str()), (Guidestar, None, "cal"));
        let dark = find(&list, "jwst_nircam_dark_0331.fits");
        assert_eq!((dark.cls, dark.size_bytes, dark.category.as_str()), (Reference, 6_291_483_840, "REFERENCE"));
        let pool = find(&list, "jw02739_20260928t225233_pool.csv");
        assert_eq!((pool.cls, pool.suffix.as_str()), (Association, "pool"));
        assert!(list.products.iter().all(|p| p.download_url == link(&p.mast_uri)));
        assert_eq!((list.elapsed_ms, list.from_cache, list.cached_until.as_deref()), (0, false, None));
    }

    #[test]
    fn classify_hst_listing() {
        use MastProductClass::*;
        let list = classified(MastMissionId::Hst, &[ASSOCIATION.to_owned()], listing("prod_hst.json"));
        assert_eq!(list.total_count, 94);
        assert_eq!(list.total_bytes, 8_625_648_596);
        assert_eq!(
            histogram(&list),
            BTreeMap::from([(Image, 14), (Catalog, 4), (Preview, 34), (Association, 1), (Auxiliary, 8), (Reference, 18), (Other, 15)])
        );
        assert_eq!(
            groups(&list),
            vec![
                (Image, 14, 7_375_374_720, true),
                (Catalog, 4, 20_785_330, true),
                (Preview, 34, 55_322_502, false),
                (Association, 1, 11_520, false),
                (Auxiliary, 8, 937_822, false),
                (Reference, 18, 1_100_146_095, false),
                (Other, 15, 73_070_607, false),
            ]
        );
        assert!(sorted(&list));
        let drc_jpegs: Vec<&MastProduct> = list.products.iter().filter(|p| p.suffix == "drc" && p.filename.ends_with(".jpg")).collect();
        assert_eq!(drc_jpegs.len(), 7);
        assert!(drc_jpegs.iter().all(|p| p.cls == Preview && p.opens_as.is_none()), "{drc_jpegs:?}");
        let images: Vec<&MastProduct> = list.products.iter().filter(|p| p.cls == Image).collect();
        assert!(images.iter().all(|p| p.filename.ends_with(".fits") && ["drz", "drc", "flc", "flt"].contains(&p.suffix.as_str())));
        assert_eq!(images.iter().filter(|p| p.badges == [ProductBadge::HapAligned]).count(), 8);
        let drc = find(&list, "ick909030_drc.fits");
        assert_eq!((drc.cls, drc.opens_as, drc.suffix.as_str(), drc.category.as_str()), (Image, Some(OpensAs::Image), "drc", "CALIBRATED"));
        assert!(drc.badges.is_empty());
        assert_eq!(drc.mast_uri, "mast:HST/product/ick909030_drc.fits");
        assert_eq!(drc.dataset_id, ASSOCIATION);
        let hlet = find(&list, "ick909c1q_flt_hlet.fits");
        assert_eq!((hlet.cls, hlet.suffix.as_str()), (Other, "flt_hlet"));
        let point = find(&list, "hst_13926_09_wfc3_uvis_total_ick909_point-cat.ecsv");
        assert_eq!((point.cls, point.opens_as, point.badges.as_slice()), (Catalog, Some(OpensAs::Catalog), [ProductBadge::HapAligned].as_slice()));
        assert_eq!(find(&list, "hst_13926_09_wfc3_uvis_total_ick909_segment-cat.ecsv").cls, Catalog);
        assert_eq!(find(&list, "ick909030_asn.fits").cls, Association);
        assert_eq!(find(&list, "ick909030_jif.fits").cls, Auxiliary);
        assert_eq!(find(&list, "ick909030_trl.fits").cls, Auxiliary);
        assert_eq!(find(&list, "ick909030_log.txt").cls, Auxiliary);
        assert_eq!(find(&list, "ick909c1q_raw.fits").cls, Other);
        assert_eq!(find(&list, "ick909030_spt.fits").cls, Other);
        assert_eq!(find(&list, "hst_13926_09_wfc3_uvis_f502n_ick909c1_trl.txt").cls, Other);
        assert_eq!(find(&list, "ick909c1q_raw_thumb.jpg").cls, Preview);
        let colour = find(&list, "hst_13926_09_wfc3_uvis_total_ick909_drc_color.jpg");
        assert_eq!((colour.cls, colour.suffix.as_str(), colour.badges.as_slice()), (Preview, "drc_color", [ProductBadge::HapAligned].as_slice()));
        assert_eq!(list.products.iter().filter(|p| !p.badges.is_empty()).count(), 38);
        assert!(list.products.iter().filter(|p| !p.badges.is_empty()).all(|p| p.category.starts_with("HAP-")));
        assert_eq!(find(&list, "2731450pi_idc.fits").cls, Reference);
        assert_eq!(find(&list, "hst_1338.pmap").cls, Reference);
    }

    #[test]
    fn classify_iue_listing_maps_the_dataset_case_and_keeps_listing_uris() {
        use MastProductClass::*;
        let list = classified(MastMissionId::Iue, &["LWP00501".to_owned()], listing("prod_iue.json"));
        assert_eq!(list.total_count, 6);
        assert!(list.products.iter().all(|p| p.dataset_id == "LWP00501"), "{:?}", list.products);
        let gif = find(&list, "lwp00501.gif");
        assert_eq!((gif.cls, gif.size_bytes, gif.suffix.as_str()), (Preview, 0, "mx_preview"));
        assert_eq!(gif.mast_uri, "mast:IUE/url/browse/previews/iue/mx/lwp/00000/gif/lwp00501.gif");
        let spectrum = find(&list, "lwp00501.mxhi.gz");
        assert_eq!((spectrum.cls, spectrum.opens_as), (Spectrum, None));
        assert_eq!(spectrum.mast_uri, "mast:IUE/url/missions/iue/data/lwp/00000/lwp00501.mxhi.gz");
        assert_eq!(spectrum.download_url, link("mast:IUE/url/missions/iue/data/lwp/00000/lwp00501.mxhi.gz"));
        assert_eq!(find(&list, "lwp00501.mehil.gz").cls, Spectrum);
        assert_eq!(find(&list, "lwp00501.lihi.gz").cls, Image);
        assert_eq!(find(&list, "lwp00501.sihi.gz").cls, Image);
        assert_eq!(find(&list, "lwp00501.rihi.gz").cls, Other);
        assert_eq!(histogram(&list), BTreeMap::from([(Image, 2), (Spectrum, 2), (Preview, 1), (Other, 1)]));
        assert!(list.products.iter().all(|p| p.opens_as.is_none()), "gzip files and GIF previews do not open in the app");
        assert_eq!(list.total_bytes, 717_341 + 495_268 + 344_941 + 646_013 + 683);
        let multi = classified(MastMissionId::Iue, &["SWP01000".to_owned(), "LWP00501".to_owned()], listing("prod_iue.json"));
        assert!(multi.products.iter().all(|p| p.dataset_id == "LWP00501"));
        let unknown = classified(MastMissionId::Iue, &["SWP01000".to_owned(), "SWP01001".to_owned()], listing("prod_iue.json"));
        assert!(unknown.products.iter().all(|p| p.dataset_id == "lwp00501"));
        let single = classified(MastMissionId::Iue, &["SWP01000".to_owned()], listing("prod_iue.json"));
        assert!(single.products.iter().all(|p| p.dataset_id == "SWP01000"), "a listing asked for one id belongs to that id");
    }

    #[test]
    fn product_rules_cover_the_design_table() {
        use MastProductClass::*;
        assert_eq!(normalized_suffix(" _I2D "), "i2d");
        assert_eq!(normalized_suffix("FLT_HLET"), "flt_hlet");
        assert_eq!(normalized_suffix(""), "");
        let cases = [
            ("2b", "science", "cal", "jw1_nrca1_cal.fits", Image),
            ("2b", "science", "calints", "jw1_calints.fits", Image),
            ("2a", "science", "rate", "jw1_rate.fits", Image),
            ("2a", "science", "rateints", "jw1_rateints.fits", Image),
            ("2b", "science", "crf", "jw1_crf.fits", Image),
            ("3", "science", "i2d", "r1_i2d.asdf", Image),
            ("3", "mosaic", "coadd", "r01006_p_v01001001001001_082m68x57y29_f213_coadd.asdf", Image),
            ("4", "level_four_product", "segm", "r01006_p_v01001001001001_082m68x57y29_f213_segm.asdf", Other),
            ("4", "level_four_product", "cat", "r01006_p_v01001001001001_082m68x57y29_f213_cat.parquet", Other),
            ("3", "preview", "preview", "r01006_p_v01001001001001_082m68x57y29_f213_preview.png", Preview),
            ("3", "asn", "asn", "r01006_p_v01001001001001_082m68x57y29_f213_asn.json", Association),
            ("3", "science", "s3d", "jw1_s3d.fits", Cube),
            ("3", "science", "x1d", "jw1_x1d.fits", Spectrum),
            ("2b", "science", "x1dints", "jw1_x1dints.fits", Spectrum),
            ("1b", "science", "uncal", "jw1_uncal.fits", Ramp),
            ("3", "science", "cat", "jw1_cat.ecsv", Catalog),
            ("3", "science", "segm", "jw1_segm.fits", Catalog),
            ("3", "science", "cat", "jw1_cat.fits", Other),
            ("3", "science", "i2d", "jw1_i2d.png", Preview),
            ("3", "science", "x1d", "jw1_x1d_preview.fits", Spectrum),
            ("3", "science", "x1d_preview", "jw1_x1d.fits", Preview),
            ("3", "science", "i2d", "jw1_i2d.json", Other),
            ("3", "auxiliary", "asn", "jw1_asn.json", Association),
            ("ASSOCIATION", "Association", "", "x.json", Association),
            ("reference", "reference", "cal", "jwst_cal.fits", Reference),
            ("GuideStar", "guidestar", "cal", "gs_cal.fits", Guidestar),
            ("AUX", "science", "trl", "x_trl.fits", Auxiliary),
            ("other", "science", "spt", "x_spt.fits", Auxiliary),
            ("UNCALIBRATED", "science", "raw", "x_raw.fits", Other),
            ("HAP-SVM", "exposure", "wht", "x_wht.fits", Other),
        ];
        for (category, product_type, suffix, filename, expected) in cases {
            assert_eq!(product_class(category, product_type, suffix, filename), expected, "{category} {product_type} {suffix} {filename}");
        }
        for (cls, opens) in [
            (Image, Some(OpensAs::Image)),
            (Cube, Some(OpensAs::Cube)),
            (Spectrum, Some(OpensAs::Spectrum)),
            (Ramp, Some(OpensAs::Ramp)),
            (Catalog, Some(OpensAs::Catalog)),
            (Preview, None),
            (Association, None),
            (Auxiliary, None),
            (Reference, None),
            (Guidestar, None),
            (Other, None),
        ] {
            assert_eq!(opens_as(cls), opens, "{cls:?}");
            assert_eq!(default_visible(cls), opens.is_some(), "{cls:?}");
        }
    }

    #[test]
    fn roman_cgi_frames_of_every_listed_level_open_as_images_with_the_listed_uri() {
        const DATASET: &str = "cgi_0116302001001001001_20261113t0100303";
        let list = classified(MastMissionId::RomanCgi, &[DATASET.to_owned()], listing("roman_cgi_products_bet_car.json"));
        let rows: Vec<(&str, &str, MastProductClass, Option<OpensAs>, u64)> =
            list.products.iter().map(|p| (p.filename.as_str(), p.suffix.as_str(), p.cls, p.opens_as, p.size_bytes)).collect();
        assert_eq!(
            rows,
            vec![
                ("cgi_0116302001001001001_20261113t0100303_l1_.fits", "l1", MastProductClass::Image, Some(OpensAs::Image), 5_299_200),
                ("cgi_0116302001001001001_20261113t0100303_l2a.fits", "l2a", MastProductClass::Image, Some(OpensAs::Image), 10_719_360),
                ("cgi_0116302001001001001_20261113t0100303_l2b.fits", "l2b", MastProductClass::Image, Some(OpensAs::Image), 10_725_120),
                ("cgi_0116302001001001001_20261113t0100303_l3_.fits", "l3", MastProductClass::Image, Some(OpensAs::Image), 305_280),
            ]
        );
        for product in &list.products {
            assert_eq!(product.dataset_id, DATASET);
            assert_eq!(product.access, "PUBLIC");
            assert_eq!(product.mast_uri, format!("mast:ROMAN/product/{}", product.filename));
            assert_eq!(product.download_url, format!("{DOWNLOAD_FILE_URL}mast%3AROMAN%2Fproduct%2F{}", product.filename));
        }
        assert_eq!(groups(&list), vec![(MastProductClass::Image, 4, 27_048_960, true)]);
        assert_eq!(list.total_bytes, 27_048_960);
        let jwst_named_alike = classified(MastMissionId::Jwst, &[DATASET.to_owned()], listing("roman_cgi_products_bet_car.json"));
        assert!(jwst_named_alike.products.iter().all(|p| p.cls == MastProductClass::Other));
        for (suffix, filename, expected) in [
            ("l2b", "x_l2b.fits", MastProductClass::Image),
            ("l2b", "x_l2b.json", MastProductClass::Other),
            ("l4", "x_l4.fits", MastProductClass::Other),
            ("l2b", "x_l2b_thumb.jpg", MastProductClass::Preview),
        ] {
            assert_eq!(roman_cgi_class("2b", "science", suffix, filename), expected, "{filename}");
        }
    }

    #[test]
    #[ignore = "opens a Roman CGI file downloaded from MAST, named by ASTROBURST_ROMAN_CGI_SAMPLE"]
    fn real_roman_cgi_frame_from_mast_opens_as_a_plain_image() {
        let Some(sample) = std::env::var_os("ASTROBURST_ROMAN_CGI_SAMPLE") else {
            eprintln!("SKIPPED: ASTROBURST_ROMAN_CGI_SAMPLE unset, no Roman CGI frame was opened");
            return;
        };
        let file = std::fs::File::open(&sample).unwrap();
        let extensions = crate::infra::fits::reader::list_extensions(&file).unwrap();
        for hdu in &extensions {
            println!("roman cgi hdu: {hdu:?}");
        }
        let opened = crate::infra::fits::reader::extract_image_mmap(&file).unwrap();
        let (rows, cols) = opened.image.dim();
        let finite = opened.image.iter().filter(|value| value.is_finite()).count();
        let level = opened.header.get("DATALVL").map(|value| value.trim_matches(|c| c == '\'' || c == ' ').to_owned());
        println!(
            "roman cgi frame: selected {:?} {cols}x{rows}, finite {finite} of {}, DATALVL {level:?}, BUNIT {:?}, CTYPE1 {:?}",
            opened.selected_extension,
            rows * cols,
            opened.header.get("BUNIT"),
            opened.header.get("CTYPE1")
        );
        assert_eq!(opened.selected_extension.as_deref(), Some("HDU 1"));
        assert!(rows >= 1024 && cols >= 1024, "{cols}x{rows}");
        assert!(finite > rows * cols / 2, "{finite}");
        assert_eq!(opened.header.get("INSTRUME").map(|value| value.trim_matches(|c| c == '\'' || c == ' ').to_owned()).as_deref(), Some("CGI"));
        assert!(level.is_some_and(|text| text.starts_with('L')));
    }

    #[test]
    fn a_white_light_table_is_classed_with_the_tables_that_open() {
        use MastProductClass::*;
        let cases = [
            ("3", "science", "whtlt", "jw02358-o030_t003_nirspec_clear-prism-s1600a1-sub2048_whtlt.ecsv", Catalog),
            ("3", "science", "", "jw01366-o002_t001_nircam_f322w2-grismr-subgrism256_whtlt.ecsv", Catalog),
            ("3", "science", "whtlt", "JW01274-O013_T008_MIRI_P750L-SLITLESSPRISM_WHTLT.ECSV", Catalog),
            ("3", "science", "whtlt", "jw1_whtlt.fits", Other),
            ("3", "science", "whtlt", "jw1_whtlt.csv", Other),
            ("REFERENCE", "reference", "whtlt", "x_whtlt.ecsv", Reference),
        ];
        for (category, product_type, suffix, filename, expected) in cases {
            assert_eq!(product_class(category, product_type, suffix, filename), expected, "{suffix} {filename}");
        }
        assert_eq!(opens_as(Catalog), Some(OpensAs::Catalog));
        assert!(default_visible(Catalog));
    }

    #[test]
    fn the_combined_1d_product_stays_among_the_files_that_do_not_open() {
        use MastProductClass::*;
        assert_eq!(product_class("3", "science", "c1d", "jw01366-o003_t001_nirspec_f290lp-g395h_c1d.fits"), Other);
        assert_eq!(opens_as(Other), None);
        assert!(!default_visible(Other));
    }

    #[test]
    fn a_time_series_listing_shows_the_white_light_table_and_hides_the_combined_spectrum() {
        use MastProductClass::*;
        const TSO: &str = "jw02358-o030_t003_nirspec";
        const WHITE_LIGHT: &str = "jw02358-o030_t003_nirspec_clear-prism-s1600a1-sub2048_whtlt.ecsv";
        const COMBINED: &str = "jw02358-o030_t003_nirspec_clear-prism-s1600a1-sub2048_c1d.fits";
        fn row(filename: &str, suffix: &str, size: i64) -> DatasetProduct {
            serde_json::from_value(serde_json::json!({
                "product_key": filename,
                "access": "PUBLIC",
                "dataset": TSO,
                "filename": filename,
                "uri": format!("{TSO}/{filename}"),
                "authz_primary_identifier": filename,
                "authz_secondary_identifier": filename,
                "file_suffix": suffix,
                "category": "3",
                "size": size,
                "type": "science"
            }))
            .unwrap()
        }
        let list = classified(
            MastMissionId::Jwst,
            &[TSO.to_owned()],
            vec![
                row("jw02358-o030_t003_nirspec_clear-prism-s1600a1-sub2048_x1dints.fits", "_x1dints", 14_702_400),
                row(WHITE_LIGHT, "_whtlt", 14_107),
                row(COMBINED, "_c1d", 31_680),
            ],
        );
        assert_eq!(groups(&list), vec![(Spectrum, 1, 14_702_400, true), (Catalog, 1, 14_107, true), (Other, 1, 31_680, false)]);
        let white_light = find(&list, WHITE_LIGHT);
        assert_eq!((white_light.cls, white_light.opens_as, white_light.suffix.as_str()), (Catalog, Some(OpensAs::Catalog), "whtlt"));
        assert_eq!(white_light.dataset_id, TSO);
        assert_eq!(white_light.mast_uri, "mast:JWST/product/jw02358-o030_t003_nirspec_clear-prism-s1600a1-sub2048_whtlt.ecsv");
        assert_eq!(find(&list, COMBINED).opens_as, None);
    }

    #[test]
    fn the_listed_jdaviz_uri_names_the_product_before_any_convention() {
        let text = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mast/prod_classy_2026-11-25.json")).unwrap();
        let mut value: serde_json::Value = serde_json::from_str(&text).unwrap();
        value["products"][0]["uri"] = serde_json::json!("J0021+0052/hlsp_classy_hst_cos_j0021+0052_multi_v1_coadded.fits");
        let mut empty = value["products"][0].clone();
        empty["jdaviz_uri"] = serde_json::json!("");
        empty["filename"] = serde_json::json!("jw02739-o001_t001_nircam_clear-f090w_i2d.fits");
        empty["uri"] = serde_json::json!("jw02739-o001_t001_nircam/jw02739-o001_t001_nircam_clear-f090w_i2d.fits");
        value["products"].as_array_mut().unwrap().push(empty);
        let listing = serde_json::from_value::<DatasetProducts>(value).unwrap().products;
        let list = classified(MastMissionId::Classy, &["J0021+0052".to_owned()], listing);
        let coadded = find(&list, "hlsp_classy_hst_cos_j0021+0052_multi_v1_coadded.fits");
        assert_eq!(coadded.mast_uri, "mast:HLSP/classy/j0021+0052/hlsp_classy_hst_cos_j0021+0052_multi_v1_coadded.fits");
        let derived = find(&list, "jw02739-o001_t001_nircam_clear-f090w_i2d.fits");
        assert_eq!(derived.mast_uri, "mast:CLASSY/product/jw02739-o001_t001_nircam_clear-f090w_i2d.fits");
    }

    #[test]
    fn mast_uri_and_download_url_forms() {
        assert_eq!(product_mast_uri(MastMissionId::Jwst, "jw02739-o001_t001_nircam/x_i2d.fits", "x_i2d.fits"), "mast:JWST/product/x_i2d.fits");
        assert_eq!(product_mast_uri(MastMissionId::Hst, "ICK909030/ick909030_drc.fits", "ick909030_drc.fits"), "mast:HST/product/ick909030_drc.fits");
        assert_eq!(product_mast_uri(MastMissionId::Hst, "", "ick909030_drc.fits"), "mast:HST/product/ick909030_drc.fits");
        assert_eq!(product_mast_uri(MastMissionId::Roman, " mast:ROMAN/product/r0001_cal.asdf ", "r0001_cal.asdf"), "mast:ROMAN/product/r0001_cal.asdf");
        assert_eq!(
            product_mast_uri(MastMissionId::Iue, "mast:IUE/url//pub/iue/data/lwp/00000/lwp00501.lihi.gz", "lwp00501.lihi.gz"),
            "mast:IUE/url//pub/iue/data/lwp/00000/lwp00501.lihi.gz"
        );
        assert_eq!(
            link("mast:JWST/product/jw02739-o001_t001_nircam_clear-f187n_i2d.fits"),
            "https://mast.stsci.edu/api/v0.1/Download/file?uri=mast%3AJWST%2Fproduct%2Fjw02739-o001_t001_nircam_clear-f187n_i2d.fits"
        );
        assert_eq!(
            link("mast:HLSP/classy/j0021+0052/hlsp_classy_hst_cos_j0021+0052_multi_v1_coadded.fits"),
            "https://mast.stsci.edu/api/v0.1/Download/file?uri=mast%3AHLSP%2Fclassy%2Fj0021%2B0052%2Fhlsp_classy_hst_cos_j0021%2B0052_multi_v1_coadded.fits"
        );
        assert_eq!(
            link("mast:IUE/url/pub/iue/data/lwp/01000/lwp01232.mxlo.gz"),
            "https://mast.stsci.edu/api/v0.1/Download/file?uri=mast%3AIUE%2Furl%2Fpub%2Fiue%2Fdata%2Flwp%2F01000%2Flwp01232.mxlo.gz"
        );
        let mirrored = classify(MastMissionId::Jwst, &[L3.to_owned()], "http://127.0.0.1:43123", listing("prod_jw.json").into_iter().map(|raw| (raw, None)).collect());
        assert!(mirrored.products.iter().all(|p| p.download_url.starts_with("http://127.0.0.1:43123/api/v0.1/Download/file?uri=mast%3A")));
    }
}
