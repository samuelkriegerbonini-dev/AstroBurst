use std::fs::File;
use std::path::Path;

use rand::Rng;

use super::fits_seeds::all_seeds;
use super::harness::{seeded, Sweep};
use super::mutate::{flip_bytes, truncated};
use crate::infra::fits::bzip::test_support::bzip2_bytes;
use crate::infra::fits::gzip::resolve_gzip_fresh;
use crate::infra::fits::gzip::test_support::gzip_bytes;
use crate::infra::fits::reader::{extract_image_mmap, read_primary_header};

const RANDOM_MUTANTS_PER_STREAM: usize = 60;
const STREAM_SEEDS: [&str; 3] = ["primary BITPIX -32", "image and binary table MEF", "RICE_1 16-bit image"];

fn streams(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let fits = all_seeds(dir);
    STREAM_SEEDS
        .iter()
        .flat_map(|name| {
            let plain = &fits.iter().find(|seed| seed.name == *name).unwrap().bytes;
            [(format!("gzip of {name}"), gzip_bytes(plain)), (format!("bzip2 of {name}"), bzip2_bytes(plain))]
        })
        .collect()
}

fn mutants(stream_index: usize, bytes: &[u8]) -> Vec<(String, Vec<u8>)> {
    let mut out: Vec<(String, Vec<u8>)> = (0..24).step_by(3).map(|at| (format!("truncated at {at}"), truncated(bytes, at))).collect();
    let mut rng = seeded(4000 + stream_index as u64);
    for _ in 0..RANDOM_MUTANTS_PER_STREAM {
        let (mutated, label) = match rng.gen_range(0..6) {
            0 => flip_bytes(bytes, 0..bytes.len().min(16), rng.gen_range(1..3), &mut rng),
            1 => flip_bytes(bytes, bytes.len().saturating_sub(8)..bytes.len(), rng.gen_range(1..3), &mut rng),
            2 => flip_bytes(bytes, 0..bytes.len(), rng.gen_range(1..9), &mut rng),
            3 => {
                let at = rng.gen_range(0..bytes.len());
                (truncated(bytes, at), format!("truncated at {at}"))
            }
            4 => {
                let tail: Vec<u8> = (0..rng.gen_range(1..64)).map(|_| rng.gen()).collect();
                ([bytes, tail.as_slice()].concat(), format!("{} trailing bytes", tail.len()))
            }
            _ => {
                let cut = rng.gen_range(0..bytes.len());
                ([bytes, &bytes[..cut]].concat(), format!("second member cut at {cut}"))
            }
        };
        out.push((label, mutated));
    }
    out
}

fn exercise_stream(sweep: &mut Sweep, case: &str, bytes: &[u8], path: &Path) {
    sweep.input();
    let len = bytes.len();
    std::fs::write(path, bytes).unwrap();
    sweep.call(case, len, "reader::read_primary_header(compressed)", || read_primary_header(path.to_str().unwrap()).map(|_| ()));
    let resolved = sweep.call(case, len, "gzip::resolve_gzip_fresh", || resolve_gzip_fresh(path)).and_then(Result::ok);
    if let Some((plain, _dir)) = resolved {
        sweep.call(case, len, "reader::extract_image_mmap(decompressed)", || {
            File::open(&plain).map_err(anyhow::Error::from).and_then(|file| extract_image_mmap(&file)).map(|_| ())
        });
    }
    let _ = std::fs::remove_file(path);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seeded_mutations_of_gzip_and_bzip2_fits_never_panic_or_hang() {
        let dir = tempfile::tempdir().unwrap();
        let mut sweep = Sweep::default();
        for (stream_index, (name, bytes)) in streams(dir.path()).into_iter().enumerate() {
            let suffix = if name.starts_with("gzip") { "fits.gz" } else { "fits.bz2" };
            let original = dir.path().join(format!("original{stream_index}.{suffix}"));
            std::fs::write(&original, &bytes).unwrap();
            let (plain, _dir) = resolve_gzip_fresh(&original).unwrap();
            extract_image_mmap(&File::open(&plain).unwrap()).unwrap_or_else(|e| panic!("{name}: {e:#}"));
            for (n, (mutation, mutated)) in mutants(stream_index, &bytes).into_iter().enumerate() {
                let case = format!("{name} / {mutation}");
                exercise_stream(&mut sweep, &case, &mutated, &dir.path().join(format!("s{stream_index}_m{n}.{suffix}")));
            }
        }
        eprintln!("{}", sweep.summary("gzip and bzip2 sweep"));
        sweep.assert_clean("compressed FITS streams");
    }
}
