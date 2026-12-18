use rand::rngs::StdRng;
use rand::Rng;

use super::fits_seeds::{all_seeds, Seed};
use super::harness::{seeded, Sweep};
use super::mutate::{pick, values_for, FitsModel};
use crate::infra::fits::compress::is_compressed_image_hdu;
use crate::infra::fits::compressed_guard::{decode_int_planes, decode_plane, decode_planes};
use crate::infra::fits::reader::{walk_hdus, ParsedHdu};

const DATA_MUTANTS_PER_HDU: usize = 260;
const HEADER_MUTANTS_PER_HDU: usize = 140;
const TILE_KEYS: [&str; 20] = [
    "ZBITPIX", "ZNAXIS", "ZNAXIS1", "ZNAXIS2", "ZNAXIS3", "ZTILE1", "ZTILE2", "ZTILE3", "ZNAME1", "ZVAL1", "ZNAME2",
    "ZVAL2", "ZQUANTIZ", "ZDITHER0", "ZBLANK", "ZCMPTYPE", "THEAP", "PCOUNT", "TFORM1", "NAXIS1",
];

struct TileUnit {
    hdu: usize,
    table_start: usize,
    table_len: usize,
    heap_start: usize,
    heap_len: usize,
}

fn tile_units(bytes: &[u8]) -> Vec<TileUnit> {
    let walk = walk_hdus(bytes).unwrap();
    walk.hdus
        .iter()
        .enumerate()
        .filter(|(_, parsed)| is_compressed_image_hdu(&parsed.header))
        .map(|(hdu, parsed)| {
            let header = &parsed.header;
            let table_len = (header.get_i64("NAXIS1").unwrap() * header.get_i64("NAXIS2").unwrap()) as usize;
            let heap_offset = header.get_i64("THEAP").map_or(table_len, |t| t as usize);
            TileUnit {
                hdu,
                table_start: parsed.data_start,
                table_len,
                heap_start: parsed.data_start + heap_offset,
                heap_len: header.get_i64("PCOUNT").unwrap_or(0) as usize,
            }
        })
        .collect()
}

fn mutate_tile_data(bytes: &[u8], unit: &TileUnit, rng: &mut StdRng) -> (Vec<u8>, String) {
    let mut out = bytes.to_vec();
    let heap = unit.heap_start..(unit.heap_start + unit.heap_len).min(out.len());
    match rng.gen_range(0..5) {
        0 | 1 if !heap.is_empty() => {
            let spots: Vec<String> = (0..rng.gen_range(1..7))
                .map(|_| {
                    let at = rng.gen_range(heap.clone());
                    out[at] ^= 1 << rng.gen_range(0..8);
                    (at - heap.start).to_string()
                })
                .collect();
            (out, format!("heap bits flipped at {}", spots.join(",")))
        }
        2 if !heap.is_empty() => {
            let start = rng.gen_range(heap.clone());
            let end = rng.gen_range(start..=heap.end);
            let fill = [0u8, 0xFF, rng.gen()][rng.gen_range(0..3)];
            out[start..end].fill(fill);
            (out, format!("heap bytes {}..{} set to {fill:#x}", start - heap.start, end - heap.start))
        }
        3 if unit.table_len >= 4 => {
            let at = unit.table_start + rng.gen_range(0..unit.table_len / 4) * 4;
            let word = [0u32, 1, 2, 0x7FFF_FFFF, 0x8000_0000, 0xFFFF_FFFF, unit.heap_len as u32, unit.heap_len as u32 + 1][rng.gen_range(0..8)];
            out[at..at + 4].copy_from_slice(&word.to_be_bytes());
            (out, format!("descriptor word at {} = {word:#x}", at - unit.table_start))
        }
        _ if unit.table_len >= 16 => {
            let entries = unit.table_len / 8;
            let a = unit.table_start + rng.gen_range(0..entries) * 8;
            let b = unit.table_start + rng.gen_range(0..entries) * 8;
            let first: [u8; 8] = out[a..a + 8].try_into().unwrap();
            out.copy_within(b..b + 8, a);
            out[b..b + 8].copy_from_slice(&first);
            (out, format!("descriptors at {} and {} swapped", a - unit.table_start, b - unit.table_start))
        }
        _ => (out, "unchanged".into()),
    }
}

fn decode_every_way(sweep: &mut Sweep, case: &str, bytes: &[u8], hdu: usize, parsed: &ParsedHdu) {
    let len = bytes.len();
    sweep.call(case, len, "compressed_guard::decode_planes", || decode_planes(bytes, &parsed.header, parsed.data_start).map(|p| p.len()));
    sweep.call(case, len, "compressed_guard::decode_int_planes", || {
        decode_int_planes(bytes, &parsed.header, parsed.data_start, hdu, 1.0, 0.0).map(|p| p.len())
    });
    sweep.call(case, len, "compressed_guard::decode_plane", || decode_plane(bytes, &parsed.header, parsed.data_start, 0, hdu).map(|_| ()));
}

fn decode_compressed_hdus(sweep: &mut Sweep, case: &str, bytes: &[u8]) {
    sweep.input();
    let Some(Ok(walk)) = sweep.call(case, bytes.len(), "reader::walk_hdus", || walk_hdus(bytes)) else {
        return;
    };
    for (hdu, parsed) in walk.hdus.iter().enumerate() {
        if is_compressed_image_hdu(&parsed.header) {
            decode_every_way(sweep, case, bytes, hdu, parsed);
        }
    }
}

fn compressed_seeds(dir: &std::path::Path) -> Vec<Seed> {
    all_seeds(dir).into_iter().filter(|seed| !tile_units(&seed.bytes).is_empty()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_tile_seed_decodes_before_mutation() {
        let dir = tempfile::tempdir().unwrap();
        let seeds = compressed_seeds(dir.path());
        assert_eq!(seeds.len(), 5, "{:?}", seeds.iter().map(|s| s.name).collect::<Vec<_>>());
        for seed in seeds {
            let walk = walk_hdus(&seed.bytes).unwrap();
            for unit in tile_units(&seed.bytes) {
                let parsed = &walk.hdus[unit.hdu];
                let planes = decode_planes(&seed.bytes, &parsed.header, parsed.data_start).unwrap_or_else(|e| panic!("{}: {e:#}", seed.name));
                assert_eq!(planes.len(), 1, "{}", seed.name);
                assert!(unit.heap_len > 0, "{} has a heap", seed.name);
            }
        }
    }

    #[test]
    fn seeded_tile_mutations_never_panic_or_hang_the_tile_decoders() {
        let dir = tempfile::tempdir().unwrap();
        let mut sweep = Sweep::default();
        for (seed_index, seed) in compressed_seeds(dir.path()).iter().enumerate() {
            let mut rng = seeded(3000 + seed_index as u64);
            let walk = walk_hdus(&seed.bytes).unwrap();
            for unit in tile_units(&seed.bytes) {
                for _ in 0..DATA_MUTANTS_PER_HDU {
                    let (mutated, label) = mutate_tile_data(&seed.bytes, &unit, &mut rng);
                    sweep.input();
                    decode_every_way(&mut sweep, &format!("{} HDU{} / {label}", seed.name, unit.hdu), &mutated, unit.hdu, &walk.hdus[unit.hdu]);
                }
                let model = FitsModel::parse(&seed.bytes);
                for _ in 0..HEADER_MUTANTS_PER_HDU {
                    let mut copy = model.clone();
                    let labels: Vec<String> = (0..rng.gen_range(1..3))
                        .map(|_| {
                            let key = pick(&mut rng, &TILE_KEYS);
                            let value = pick(&mut rng, &values_for(key));
                            copy.set(unit.hdu, key, value);
                            format!("{key} = {value:?}")
                        })
                        .collect();
                    decode_compressed_hdus(&mut sweep, &format!("{} HDU{} / {}", seed.name, unit.hdu, labels.join("; ")), &copy.to_bytes());
                }
            }
        }
        eprintln!("{}", sweep.summary("tile sweep"));
        sweep.assert_clean("tile decoders");
    }
}
