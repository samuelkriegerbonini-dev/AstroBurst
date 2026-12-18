use std::fs::File;
use std::path::Path;

use rand::Rng;

use super::fits_seeds::{all_seeds, Seed};
use super::harness::{seeded, Sweep};
use super::mutate::{flip_bytes, truncated, FitsModel, BLOCK_BYTES};
use crate::core::cube::lazy::LazyCube;
use crate::infra::fits::asdf_hdu::{find_asdf_hdu, read_asdf_hdu_bytes};
use crate::infra::fits::band_planes::{band_plane_file_bytes, list_band_planes};
use crate::infra::fits::compress::is_compressed_image_hdu;
use crate::infra::fits::compressed_guard::{decode_int_planes, decode_planes};
use crate::infra::fits::file_bytes::IoMode;
use crate::infra::fits::header_peek::{parse_peek, HeaderWalker, PeekBudget, PeekTarget, PeekedHeaders};
use crate::infra::fits::mef_writer::{write_compressed_mef, CompressMode, CompressOptions};
use crate::infra::fits::reader::{
    auto_hdu_index, extract_header_mmap, extract_image_by_index_with_mode, extract_image_mmap,
    extract_image_plane_by_index, extract_image_planes_by_index, extract_int_planes_by_index, list_extensions_with_warning,
    load_fits_image, read_primary_header, try_extract_rgb_mmap, walk_hdus, FitsHeaders,
};
use crate::infra::fits::spectrum1d::{classify, load_spectrum1d, read_1d_array};
use crate::infra::fits::table::{list_tables, load_bintable, open_bintable};
use crate::infra::fits::x1dints::{probe_x1dints, read_x1dints_file, ReadBudget};

const MAX_HDUS_PER_INPUT: usize = 5;
const MAX_TABLE_ROWS: usize = 16;
const RANDOM_MUTANTS_PER_SEED: usize = 36;
const MAX_CARD_TRUNCATIONS_PER_SEED: usize = 24;
const SEEDED_TRUNCATIONS_PER_SEED: usize = 6;
const X1DINTS_BUDGET: u64 = 64 << 20;
const RANGED_PEEK_BUDGET: PeekBudget = PeekBudget { first_range: 2880, next_range: 5760, max_ranges: 64, max_bytes: 1 << 20 };
const MAX_PEEK_ROUNDS: usize = 10_000;

fn peek_in_ranges(bytes: &[u8], want: PeekTarget) -> anyhow::Result<PeekedHeaders> {
    let mut walker = HeaderWalker::new(want, 16, RANGED_PEEK_BUDGET);
    walker.set_file_len(bytes.len() as u64);
    for _ in 0..MAX_PEEK_ROUNDS {
        let Some((offset, len)) = walker.next_range() else {
            return Ok(walker.finish());
        };
        let start = usize::try_from(offset)?.min(bytes.len());
        let end = start.saturating_add(usize::try_from(len)?).min(bytes.len());
        walker.feed(&bytes[start..end], offset)?;
    }
    anyhow::bail!("the header walk still asks for bytes after {MAX_PEEK_ROUNDS} ranges")
}

pub(crate) fn exercise_fits(sweep: &mut Sweep, case: &str, bytes: &[u8], path: &Path) {
    sweep.input();
    let len = bytes.len();
    std::fs::write(path, bytes).unwrap();
    let text_path = path.to_str().unwrap();
    sweep.call(case, len, "reader::walk_hdus", || walk_hdus(bytes).map(|w| w.hdus.len()));
    sweep.call(case, len, "header_peek::parse_peek(AllSci)", || parse_peek(bytes, PeekTarget::AllSci, 16).map(|p| p.hdus.len()));
    sweep.call(case, len, "header_peek::parse_peek(FirstImage)", || parse_peek(bytes, PeekTarget::FirstImage, 16).map(|p| p.hdus.len()));
    sweep.call(case, len, "header_peek::HeaderWalker ranged(AllSci)", || peek_in_ranges(bytes, PeekTarget::AllSci).map(|p| p.hdus.len()));
    sweep.call(case, len, "header_peek::HeaderWalker ranged(FirstImage)", || peek_in_ranges(bytes, PeekTarget::FirstImage).map(|p| p.footprints.len()));
    {
        let file = File::open(path).unwrap();
        let headers = sweep.call(case, len, "FitsHeaders::scan", || FitsHeaders::scan(&file)).and_then(Result::ok);
        let hdu_count = headers.as_ref().map_or(1, |h| h.extensions().len()).clamp(1, MAX_HDUS_PER_INPUT);
        if let Some(headers) = &headers {
            sweep.call(case, len, "FitsHeaders::auto_index", || headers.auto_index());
            for index in 0..hdu_count {
                sweep.call(case, len, "FitsHeaders::merged_header", || headers.merged_header(index).map(|_| ()));
                sweep.call(case, len, "FitsHeaders::image", || headers.image(&file, index).map(|_| ()));
                sweep.call(case, len, "FitsHeaders::int_plane", || headers.int_plane(&file, index).map(|_| ()));
            }
        }
        for index in 0..hdu_count {
            sweep.call(case, len, "reader::extract_image_planes_by_index", || extract_image_planes_by_index(&file, index).map(|p| p.len()));
            sweep.call(case, len, "reader::extract_int_planes_by_index", || extract_int_planes_by_index(&file, index).map(|p| p.len()));
            sweep.call(case, len, "reader::extract_image_plane_by_index", || extract_image_plane_by_index(&file, index, 1).map(|_| ()));
            sweep.call(case, len, "reader::extract_image_by_index_with_mode(Read)", || {
                extract_image_by_index_with_mode(&file, index, IoMode::Read).map(|_| ())
            });
        }
        sweep.call(case, len, "reader::extract_image_mmap", || extract_image_mmap(&file).map(|_| ()));
        sweep.call(case, len, "reader::extract_header_mmap", || extract_header_mmap(&file).map(|_| ()));
        sweep.call(case, len, "reader::try_extract_rgb_mmap", || try_extract_rgb_mmap(&file).map(|r| r.is_some()));
        sweep.call(case, len, "reader::list_extensions_with_warning", || list_extensions_with_warning(&file).map(|_| ()));
        sweep.call(case, len, "reader::auto_hdu_index", || auto_hdu_index(&file));
        exercise_tables(sweep, case, len, &file, text_path);
        sweep.call(case, len, "spectrum1d::classify", || classify(&file).map(|k| k.is_some()));
        sweep.call(case, len, "x1dints::probe_x1dints", || probe_x1dints(&file).map(|s| s.is_some()));
        sweep.call(case, len, "asdf_hdu::find_and_read", || {
            find_asdf_hdu(&file).and_then(|found| found.map(|hdu| read_asdf_hdu_bytes(&file, &hdu).map(|b| b.len())).transpose())
        });
    }
    sweep.call(case, len, "reader::read_primary_header", || read_primary_header(text_path).map(|_| ()));
    sweep.call(case, len, "reader::load_fits_image", || load_fits_image(text_path).map(|_| ()));
    sweep.call(case, len, "spectrum1d::load_spectrum1d", || load_spectrum1d(text_path, None).map(|_| ()));
    sweep.call(case, len, "spectrum1d::read_1d_array", || read_1d_array(text_path, 0).map(|_| ()));
    sweep.call(case, len, "x1dints::read_x1dints_file", || {
        read_x1dints_file(text_path, &mut ReadBudget { cap: X1DINTS_BUDGET, used: 0 }).map(|_| ())
    });
    sweep.call(case, len, "cube::LazyCube frames, spectrum and rows", || {
        LazyCube::open(text_path).and_then(|cube| {
            let last = cube.geometry.depth.saturating_sub(1);
            let (x, y) = (cube.geometry.naxis1.saturating_sub(1), cube.geometry.naxis2.saturating_sub(1));
            cube.get_frame(0)?;
            cube.frame_uncached(last)?;
            cube.decode_rows(last, y, 1)?;
            cube.extract_dq_spectrum_at(y, x)?;
            cube.extract_spectrum_at(y, x).map(|s| s.len())
        })
    });
    sweep.call(case, len, "band_planes::list_band_planes", || list_band_planes(text_path).map(|p| p.len()));
    for index in 0..2 {
        sweep.call(case, len, "band_planes::band_plane_file_bytes", || band_plane_file_bytes(bytes, index, 0).map(|b| b.len()));
    }
    exercise_compressed(sweep, case, bytes);
    let compressed_copy = path.with_extension("fz.fits");
    sweep.call(case, len, "mef_writer::write_compressed_mef", || {
        write_compressed_mef(
            text_path,
            compressed_copy.to_str().unwrap(),
            &CompressOptions { mode: CompressMode::Lossless, drop_extnames: vec![], raw_extnames: vec![] },
        )
        .map(|_| ())
    });
    let _ = std::fs::remove_file(&compressed_copy);
    let _ = std::fs::remove_file(path);
}

fn exercise_tables(sweep: &mut Sweep, case: &str, len: usize, file: &File, text_path: &str) {
    let Some(Ok(tables)) = sweep.call(case, len, "table::list_tables", || list_tables(file)) else {
        return;
    };
    for (table, _) in tables.iter().take(MAX_HDUS_PER_INPUT) {
        sweep.call(case, len, "table::load_bintable", || load_bintable(text_path, table.index).map(|_| ()));
        sweep.call(case, len, "table::open_bintable.read_rows", || {
            open_bintable(text_path, table.index).and_then(|mut reader| {
                let names: Vec<String> = reader.columns().iter().map(|c| c.name.clone()).collect();
                let refs: Vec<&str> = names.iter().map(String::as_str).collect();
                let rows = reader.n_rows().min(MAX_TABLE_ROWS);
                reader.read_rows(0..rows, &refs).map(|c| c.len())
            })
        });
    }
}

fn exercise_compressed(sweep: &mut Sweep, case: &str, bytes: &[u8]) {
    let len = bytes.len();
    let Some(Ok(walk)) = sweep.call(case, len, "reader::walk_hdus", || walk_hdus(bytes)) else {
        return;
    };
    for (index, parsed) in walk.hdus.iter().enumerate().take(MAX_HDUS_PER_INPUT) {
        if !is_compressed_image_hdu(&parsed.header) {
            continue;
        }
        sweep.call(case, len, "compressed_guard::decode_planes", || {
            decode_planes(bytes, &parsed.header, parsed.data_start).map(|p| p.len())
        });
        sweep.call(case, len, "compressed_guard::decode_int_planes", || {
            decode_int_planes(bytes, &parsed.header, parsed.data_start, index, 1.0, 0.0).map(|p| p.len())
        });
    }
}

fn mutants(seed_index: usize, seed: &Seed) -> Vec<(String, Vec<u8>)> {
    let model = FitsModel::parse(&seed.bytes);
    let bytes = model.to_bytes();
    let mut out = Vec::new();
    let boundaries = model.card_boundaries();
    let stride = boundaries.len().div_ceil(MAX_CARD_TRUNCATIONS_PER_SEED).max(1);
    for at in boundaries.into_iter().step_by(stride) {
        if at < bytes.len() {
            out.push((format!("truncated at card boundary {at}"), truncated(&bytes, at)));
        }
    }
    let mut rng = seeded(seed_index as u64);
    for _ in 0..SEEDED_TRUNCATIONS_PER_SEED {
        let at = rng.gen_range(0..bytes.len());
        out.push((format!("truncated at {at}"), truncated(&bytes, at)));
    }
    let headers = model.header_regions();
    for _ in 0..RANDOM_MUTANTS_PER_SEED {
        match rng.gen_range(0..10) {
            0 => {
                let (mutated, label) = flip_bytes(&bytes, 0..bytes.len(), rng.gen_range(1..9), &mut rng);
                out.push((label, mutated));
            }
            1 => {
                let region = headers[rng.gen_range(0..headers.len())].clone();
                let (mutated, label) = flip_bytes(&bytes, region, rng.gen_range(1..4), &mut rng);
                out.push((format!("header {label}"), mutated));
            }
            2..=6 => {
                let mut copy = model.clone();
                let label = copy.mutate_structure(&mut rng);
                out.push((label, copy.to_bytes()));
            }
            _ => {
                let mut copy = model.clone();
                let steps = rng.gen_range(2..5);
                let labels: Vec<String> = (0..steps).map(|_| copy.mutate_structure(&mut rng)).collect();
                let mut mutated = copy.to_bytes();
                if rng.gen_bool(0.3) {
                    let cut = rng.gen_range(BLOCK_BYTES.min(mutated.len())..=mutated.len());
                    mutated.truncate(cut);
                    out.push((format!("{} then cut to {cut}", labels.join("; ")), mutated));
                } else {
                    out.push((labels.join("; "), mutated));
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infra::fits::reader::extract_image_mmap;

    #[test]
    fn every_seed_is_a_readable_fits_file() {
        let dir = tempfile::tempdir().unwrap();
        for seed in all_seeds(dir.path()) {
            let walk = walk_hdus(&seed.bytes).unwrap();
            assert!(walk.stopped.is_none(), "{}: {:?}", seed.name, walk.stopped);
            assert_eq!(FitsModel::parse(&seed.bytes).to_bytes(), seed.bytes, "{} round trip", seed.name);
            let path = dir.path().join("seed.fits");
            std::fs::write(&path, &seed.bytes).unwrap();
            let file = File::open(&path).unwrap();
            let planes = (0..walk.hdus.len()).find_map(|i| extract_image_planes_by_index(&file, i).ok()).map_or(0, |p| p.len());
            let spectrum = load_spectrum1d(path.to_str().unwrap(), None).is_ok() || probe_x1dints(&file).unwrap().is_some();
            let asdf = find_asdf_hdu(&file).unwrap().is_some();
            assert!(planes > 0 || spectrum || asdf, "{} reads as nothing", seed.name);
        }
    }

    fn refusal<T>(result: anyhow::Result<T>) -> String {
        match result {
            Ok(_) => panic!("an absurd size was accepted"),
            Err(error) => format!("{error:#}"),
        }
    }

    #[test]
    fn absurd_sizes_in_a_small_file_are_refused_from_the_header_before_allocating() {
        let dir = tempfile::tempdir().unwrap();
        let seeds = all_seeds(dir.path());
        let seed = |name: &str| FitsModel::parse(&seeds.iter().find(|s| s.name == name).unwrap().bytes);
        let mut image = seed("primary BITPIX -64");
        image.set(0, "NAXIS1", "2147483647");
        image.set(0, "NAXIS2", "2147483647");
        let mut cube = seed("cube MEF");
        cube.set(1, "NAXIS3", "1099511627776");
        let mut table = seed("image and binary table MEF");
        table.set(3, "NAXIS2", "1099511627776");
        let write = |name: &str, model: &FitsModel| {
            let path = dir.path().join(name);
            std::fs::write(&path, model.to_bytes()).unwrap();
            path
        };
        let image_path = write("image.fits", &image);
        let cube_path = write("cube.fits", &cube);
        let table_path = write("table.fits", &table);
        let expectations = [
            (refusal(extract_image_mmap(&File::open(&image_path).unwrap())), "data unit size overflows"),
            (refusal(extract_image_planes_by_index(&File::open(&image_path).unwrap(), 0)), "data unit size overflows"),
            (refusal(extract_image_planes_by_index(&File::open(&cube_path).unwrap(), 1)), "exceeds file size"),
            (refusal(LazyCube::open(cube_path.to_str().unwrap())), "exceeds file size 8640"),
            (refusal(load_bintable(table_path.to_str().unwrap(), 3)), "NAXIS2=1099511627776) but only 2880 bytes"),
            (refusal(open_bintable(table_path.to_str().unwrap(), 3)), "NAXIS2=1099511627776) but only 2880 bytes"),
        ];
        for (message, expected) in &expectations {
            assert!(message.contains(expected), "{message}");
        }
    }

    #[test]
    fn seeded_mutations_never_panic_or_hang_the_fits_readers() {
        let dir = tempfile::tempdir().unwrap();
        let mut sweep = Sweep::default();
        for (seed_index, seed) in all_seeds(dir.path()).iter().enumerate() {
            for (n, (mutation, bytes)) in mutants(seed_index, seed).into_iter().enumerate() {
                let case = format!("{} / {mutation}", seed.name);
                exercise_fits(&mut sweep, &case, &bytes, &dir.path().join(format!("s{seed_index}_m{n}.fits")));
            }
        }
        eprintln!("{}", sweep.summary("FITS sweep"));
        sweep.assert_clean("FITS readers");
    }
}
