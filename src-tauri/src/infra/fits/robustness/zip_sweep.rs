use std::fs::File;
use std::io::{Cursor, Write};
use std::path::Path;

use rand::rngs::StdRng;
use rand::Rng;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use super::fits_seeds::{all_seeds, Seed};
use super::harness::{seeded, Sweep};
use super::mutate::{find_all, flip_bytes, truncated, write_le};
use crate::infra::fits::dispatcher::{list_source_extensions, resolve_single_image};
use crate::infra::fits::gzip::test_support::gzip_bytes;
use crate::infra::fits::reader::extract_image_mmap;

const LOCAL_HEADER: [u8; 4] = [0x50, 0x4b, 0x03, 0x04];
const CENTRAL_HEADER: [u8; 4] = [0x50, 0x4b, 0x01, 0x02];
const END_OF_DIRECTORY: [u8; 4] = [0x50, 0x4b, 0x05, 0x06];
const RANDOM_MUTANTS_PER_SEED: usize = 70;
const SEEDED_TRUNCATIONS_PER_SEED: usize = 8;

const SIZE_VALUES: [u64; 9] = [0, 1, 2, 0xFFFF, 0xFFFF_FFFF, 0xFFFF_FFFE, 0x7FFF_FFFF, 0x8000_0000, 31];
const METHODS: [u64; 11] = [0, 1, 6, 8, 9, 12, 14, 93, 95, 99, 0xFFFF];

const LOCAL_FIELDS: [(usize, usize, &str); 6] = [
    (8, 2, "method"),
    (14, 4, "crc"),
    (18, 4, "compressed size"),
    (22, 4, "uncompressed size"),
    (26, 2, "name length"),
    (28, 2, "extra length"),
];

const CENTRAL_FIELDS: [(usize, usize, &str); 9] = [
    (10, 2, "method"),
    (16, 4, "crc"),
    (20, 4, "compressed size"),
    (24, 4, "uncompressed size"),
    (28, 2, "name length"),
    (30, 2, "extra length"),
    (32, 2, "comment length"),
    (42, 4, "local header offset"),
    (6, 2, "version needed"),
];

const END_FIELDS: [(usize, usize, &str); 6] = [
    (4, 2, "disk number"),
    (8, 2, "entries on disk"),
    (10, 2, "total entries"),
    (12, 4, "directory size"),
    (16, 4, "directory offset"),
    (20, 2, "comment length"),
];

fn zip_of(entries: &[(&str, &[u8], CompressionMethod)]) -> Vec<u8> {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, bytes, method) in entries {
        writer.start_file(*name, SimpleFileOptions::default().compression_method(*method)).unwrap();
        writer.write_all(bytes).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

fn zip_seeds(fits: &[Seed]) -> Vec<Seed> {
    let primary = &fits.iter().find(|s| s.name == "primary BITPIX -32").unwrap().bytes;
    let mef = &fits.iter().find(|s| s.name == "image and binary table MEF").unwrap().bytes;
    let inner = zip_of(&[("inner.fits", primary, CompressionMethod::Stored)]);
    vec![
        Seed {
            name: "ZIP with stored and deflated FITS",
            bytes: zip_of(&[
                ("a/frame.fits", primary, CompressionMethod::Deflated),
                ("b/mef.fits", mef, CompressionMethod::Stored),
                ("notes.txt", b"not an image", CompressionMethod::Deflated),
            ]),
        },
        Seed {
            name: "ZIP with a gzip member",
            bytes: zip_of(&[("frame.fits.gz", &gzip_bytes(primary), CompressionMethod::Stored)]),
        },
        Seed {
            name: "ZIP with a nested ZIP",
            bytes: zip_of(&[("night.zip", &inner, CompressionMethod::Deflated), ("z_ref.fits", mef, CompressionMethod::Deflated)]),
        },
    ]
}

fn rewrite_field(bytes: &[u8], rng: &mut StdRng) -> Option<(Vec<u8>, String)> {
    let (signature, fields, record): (&[u8; 4], &[(usize, usize, &str)], &str) = match rng.gen_range(0..3) {
        0 => (&LOCAL_HEADER, &LOCAL_FIELDS, "local header"),
        1 => (&CENTRAL_HEADER, &CENTRAL_FIELDS, "central directory entry"),
        _ => (&END_OF_DIRECTORY, &END_FIELDS, "end of central directory"),
    };
    let starts = find_all(bytes, signature);
    if starts.is_empty() {
        return None;
    }
    let start = starts[rng.gen_range(0..starts.len())];
    let (offset, width, name) = fields[rng.gen_range(0..fields.len())];
    let value = if name == "method" {
        METHODS[rng.gen_range(0..METHODS.len())]
    } else if rng.gen_bool(0.2) {
        bytes.len() as u64 + rng.gen_range(0..64)
    } else {
        SIZE_VALUES[rng.gen_range(0..SIZE_VALUES.len())]
    };
    let mut out = bytes.to_vec();
    write_le(&mut out, start + offset, value, width);
    Some((out, format!("{record} at {start}: {name} = {value}")))
}

fn mutants(seed_index: usize, seed: &Seed) -> Vec<(String, Vec<u8>)> {
    let bytes = &seed.bytes;
    let mut out = Vec::new();
    let mut boundaries: Vec<usize> = [LOCAL_HEADER, CENTRAL_HEADER, END_OF_DIRECTORY]
        .iter()
        .flat_map(|signature| find_all(bytes, signature))
        .flat_map(|at| [at, at + 4, at + 22, at + 30])
        .filter(|at| *at < bytes.len())
        .collect();
    boundaries.sort_unstable();
    boundaries.dedup();
    for at in boundaries {
        out.push((format!("truncated at record boundary {at}"), truncated(bytes, at)));
    }
    let mut rng = seeded(2000 + seed_index as u64);
    for _ in 0..SEEDED_TRUNCATIONS_PER_SEED {
        let at = rng.gen_range(0..bytes.len());
        out.push((format!("truncated at {at}"), truncated(bytes, at)));
    }
    for _ in 0..RANDOM_MUTANTS_PER_SEED {
        let mutated = match rng.gen_range(0..6) {
            0 => Some(flip_bytes(bytes, 0..bytes.len(), rng.gen_range(1..9), &mut rng)),
            1 => rewrite_field(bytes, &mut rng).map(|(partial, label)| match rewrite_field(&partial, &mut rng) {
                Some((again, second)) => (again, format!("{label}; {second}")),
                None => (partial, label),
            }),
            _ => rewrite_field(bytes, &mut rng),
        };
        if let Some((mutated, label)) = mutated {
            out.push((label, mutated));
        }
    }
    out
}

fn exercise_zip(sweep: &mut Sweep, case: &str, bytes: &[u8], path: &Path) {
    sweep.input();
    let len = bytes.len();
    std::fs::write(path, bytes).unwrap();
    let text_path = path.to_str().unwrap();
    sweep.call(case, len, "dispatcher::list_source_extensions", || list_source_extensions(text_path).map(|e| e.len()));
    let resolved = sweep.call(case, len, "dispatcher::resolve_single_image", || resolve_single_image(text_path)).and_then(Result::ok);
    if let Some((image, _tmp)) = resolved {
        sweep.call(case, len, "reader::extract_image_mmap(extracted)", || {
            File::open(&image).map_err(anyhow::Error::from).and_then(|file| extract_image_mmap(&file)).map(|_| ())
        });
    }
    let _ = std::fs::remove_file(path);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_zip_seed_opens_its_first_image() {
        let dir = tempfile::tempdir().unwrap();
        for (n, seed) in zip_seeds(&all_seeds(dir.path())).iter().enumerate() {
            let path = dir.path().join(format!("seed{n}.zip"));
            std::fs::write(&path, &seed.bytes).unwrap();
            let (image, _tmp) = resolve_single_image(path.to_str().unwrap()).unwrap_or_else(|e| panic!("{}: {e:#}", seed.name));
            extract_image_mmap(&File::open(&image).unwrap()).unwrap_or_else(|e| panic!("{}: {e:#}", seed.name));
        }
    }

    #[test]
    fn seeded_mutations_never_panic_or_hang_the_zip_reader() {
        let dir = tempfile::tempdir().unwrap();
        let mut sweep = Sweep::default();
        for (seed_index, seed) in zip_seeds(&all_seeds(dir.path())).iter().enumerate() {
            for (n, (mutation, bytes)) in mutants(seed_index, seed).into_iter().enumerate() {
                let case = format!("{} / {mutation}", seed.name);
                exercise_zip(&mut sweep, &case, &bytes, &dir.path().join(format!("s{seed_index}_m{n}.zip")));
            }
        }
        eprintln!("{}", sweep.summary("ZIP sweep"));
        sweep.assert_clean("ZIP reader");
    }
}
