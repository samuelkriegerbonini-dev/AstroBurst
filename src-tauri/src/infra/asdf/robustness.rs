use std::io::Write;
use std::path::Path;

use rand::rngs::StdRng;
use rand::Rng;

use super::asdf_bridge::{
    asdf_plane_header, extract_image_from_asdf, extract_plane_from_open_asdf, header_from_open_asdf, list_asdf_arrays,
    try_extract_rgb_from_asdf,
};
use super::blocks::{BlockHeader, Compression};
use super::converter::test_fixtures::nircam_gwcs_with_inline_data;
use super::converter::{auto_data_key, is_asdf_file, list_arrays};
use super::parser::AsdfError;
use super::{AsdfFile, AsdfImage, AsdfLazyArray};
use crate::core::stacking::memory::MemoryInfo;
use crate::infra::fits::robustness::harness::{seeded, Sweep};
use crate::infra::fits::robustness::mutate::{find_all, flip_bytes, truncated, write_be};

const HEADER: &str = "#ASDF 1.0.0\n#ASDF_STANDARD 1.5.0\n%YAML 1.1\n%TAG ! tag:stsci.edu:asdf/\n--- !core/asdf-1.1.0\n";
const BLOCK_MAGIC: [u8; 4] = [0xd3, 0x42, 0x4c, 0x4b];
const MAX_KEYS_PER_INPUT: usize = 4;
const MAX_BLOCKS_PER_INPUT: usize = 4;
const RANDOM_MUTANTS_PER_SEED: usize = 60;
const LARGE_SEED_BYTES: usize = 8 * 1024;
const RANDOM_MUTANTS_PER_LARGE_SEED: usize = 20;
const SEEDED_TRUNCATIONS_PER_SEED: usize = 6;
const BOMB_BYTES: usize = 64 << 20;

struct Seed {
    name: &'static str,
    bytes: Vec<u8>,
}

fn block(flags: u32, compression: &[u8; 4], stored: &[u8], data_size: usize) -> Vec<u8> {
    let mut out = BLOCK_MAGIC.to_vec();
    out.extend_from_slice(&48u16.to_be_bytes());
    out.extend_from_slice(&flags.to_be_bytes());
    out.extend_from_slice(compression);
    let size = if flags & 1 != 0 { 0 } else { stored.len() as u64 };
    out.extend_from_slice(&size.to_be_bytes());
    out.extend_from_slice(&size.to_be_bytes());
    out.extend_from_slice(&(data_size as u64).to_be_bytes());
    out.extend_from_slice(&[0u8; 16]);
    out.extend_from_slice(stored);
    out
}

fn raw_block(data: &[u8]) -> Vec<u8> {
    block(0, b"\0\0\0\0", data, data.len())
}

fn zlib(bytes: &[u8]) -> Vec<u8> {
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(bytes).unwrap();
    encoder.finish().unwrap()
}

fn bzip2(bytes: &[u8]) -> Vec<u8> {
    let mut encoder = ::bzip2::write::BzEncoder::new(Vec::new(), ::bzip2::Compression::default());
    encoder.write_all(bytes).unwrap();
    encoder.finish().unwrap()
}

fn lz4(bytes: &[u8]) -> Vec<u8> {
    let body = lz4_flex::block::compress(bytes);
    let mut out = ((body.len() + 4) as u32).to_be_bytes().to_vec();
    out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(&body);
    out
}

fn asdf(tree: &str, blocks: &[Vec<u8>], with_index: bool) -> Vec<u8> {
    let mut out = HEADER.as_bytes().to_vec();
    out.extend_from_slice(tree.as_bytes());
    out.extend_from_slice(b"...\n");
    let mut offsets = Vec::new();
    for b in blocks {
        offsets.push(out.len());
        out.extend_from_slice(b);
    }
    if with_index {
        out.extend_from_slice(b"#ASDF BLOCK INDEX\n%YAML 1.1\n---\n");
        for offset in offsets {
            out.extend_from_slice(format!("- {offset}\n").as_bytes());
        }
        out.extend_from_slice(b"...\n");
    }
    out
}

fn f32_le(values: impl IntoIterator<Item = f32>) -> Vec<u8> {
    values.into_iter().flat_map(|v| v.to_le_bytes()).collect()
}

fn seeds() -> Vec<Seed> {
    let image = f32_le((0..6).map(|i| i as f32 * 1.5 - 2.0));
    let dq: Vec<u8> = (0..6i16).flat_map(|v| (v * 3).to_be_bytes()).collect();
    let cube = f32_le((0..12).map(|i| i as f32 - 5.0));
    let ints: Vec<u8> = (0..6i32).flat_map(|v| (v * 1000 - 7).to_be_bytes()).collect();
    let shorts: Vec<u8> = (0..6u16).flat_map(|v| (v * 300).to_le_bytes()).collect();
    let rgb: Vec<u8> = (0..18u8).map(|v| v * 13).collect();
    let binary_tree = "data: !core/ndarray-1.0.0\n  source: 0\n  datatype: float32\n  byteorder: little\n  shape: [2, 3]\ndq: !core/ndarray-1.0.0\n  source: 1\n  datatype: int16\n  byteorder: big\n  shape: [2, 3]\nmeta:\n  bunit_data: MJy/sr\n  exposure:\n    start_time: !time/time-1.1.0 {value: 60000.5, format: mjd, scale: utc}\n";
    vec![
        Seed { name: "binary blocks with index", bytes: asdf(binary_tree, &[raw_block(&image), raw_block(&dq)], true) },
        Seed {
            name: "inline array",
            bytes: asdf(
                "data: !core/ndarray-1.0.0\n  data: [[1.0, 2.0, 3.0], [4.0, 5.0, 6.0]]\n  datatype: float64\n  shape: [2, 3]\nanchored: &a {x: [1, 2]}\nalias: *a\n",
                &[],
                false,
            ),
        },
        Seed {
            name: "zlib cube",
            bytes: asdf(
                "data: !core/ndarray-1.0.0\n  source: 0\n  datatype: float32\n  byteorder: little\n  shape: [3, 2, 2]\n",
                &[block(0, b"zlib", &zlib(&cube), cube.len())],
                false,
            ),
        },
        Seed {
            name: "bzip2 block",
            bytes: asdf(
                "data: !core/ndarray-1.0.0\n  source: 0\n  datatype: int32\n  byteorder: big\n  shape: [2, 3]\n",
                &[block(0, b"bzp2", &bzip2(&ints), ints.len())],
                false,
            ),
        },
        Seed {
            name: "lz4 block",
            bytes: asdf(
                "data: !core/ndarray-1.0.0\n  source: 0\n  datatype: uint16\n  byteorder: little\n  shape: [2, 3]\n",
                &[block(0, b"lz4\0", &lz4(&shorts), shorts.len())],
                false,
            ),
        },
        Seed {
            name: "strided view with offset",
            bytes: asdf(
                "data: !core/ndarray-1.0.0\n  source: 0\n  datatype: float32\n  byteorder: little\n  shape: [2, 2]\n  strides: [12, 4]\n  offset: 4\n",
                &[raw_block(&image)],
                false,
            ),
        },
        Seed {
            name: "interleaved RGB",
            bytes: asdf(
                "data: !core/ndarray-1.0.0\n  source: 0\n  datatype: uint8\n  byteorder: little\n  shape: [2, 3, 3]\n",
                &[raw_block(&rgb)],
                false,
            ),
        },
        Seed {
            name: "streamed block",
            bytes: asdf(
                "data: !core/ndarray-1.0.0\n  source: -1\n  datatype: float32\n  byteorder: little\n  shape: ['*', 3]\n",
                &[[block(1, b"\0\0\0\0", &[], 0), image.clone()].concat()],
                false,
            ),
        },
        Seed { name: "NIRCam gwcs with inline data", bytes: nircam_gwcs_with_inline_data() },
    ]
}

fn yaml_end(bytes: &[u8]) -> usize {
    find_all(bytes, b"\n...").first().map_or(bytes.len(), |at| at + 1)
}

const NUMBERS: [&str; 12] = [
    "-1",
    "0",
    "4294967296",
    "9223372036854775807",
    "-9223372036854775808",
    "18446744073709551615",
    "18446744073709551616",
    "99999999999999999999",
    "1e308",
    "0.5",
    "'7'",
    "null",
];

const REWRITES: [(&str, &[&str]); 7] = [
    ("float32", &["float128", "complex64", "complex128", "ucs4", "[ascii, 4]", "[ucs4, 2147483647]", "{}", "bool8", "int64", "uint64", "float16", "''"]),
    ("int16", &["int8", "uint32", "bogus", "[int16]"]),
    ("little", &["big", "middle", "''", "[]"]),
    ("shape: [2, 3]", &["shape: []", "shape: [0]", "shape: [0, 3]", "shape: [-1, 3]", "shape: [[2]]", "shape: [2, 3, 4, 5, 6, 7]", "shape: {a: 1}", "shape: [18446744073709551615, 18446744073709551615]", "shape: [4294967296, 4294967296]", "shape: ['*', '*']", "shape: 6", "shape: [2, 3]\n  strides: [0, 0]", "shape: [2, 3]\n  strides: [-4, 9223372036854775807]", "shape: [2, 3]\n  offset: 18446744073709551615", "shape: [2, 3]\n  offset: -8"]),
    ("source: 0", &["source: 99", "source: -1", "source: -7", "source: 18446744073709551615", "source: 'x'", "source: [0]", "source: other.asdf", "source: 0.5"]),
    ("datatype:", &["datatype: !core/ndarray-1.0.0 {}\n  was:", "data: [1, [2, [3]]]\n  was:"]),
    ("!core/ndarray-1.0.0", &["!core/ndarray-9.9.9", "!core/complex-1.0.0", "!unit/quantity-1.1.0", "!time/time-1.1.0", ""]),
];

fn replace_nth(text: &str, pattern: &str, nth: usize, with: &str) -> String {
    let at = text.match_indices(pattern).nth(nth).map(|(at, _)| at).expect("occurrence present");
    format!("{}{}{}", &text[..at], with, &text[at + pattern.len()..])
}

fn rewrite_yaml(bytes: &[u8], rng: &mut StdRng) -> Option<(String, Vec<u8>)> {
    let end = yaml_end(bytes);
    let text = std::str::from_utf8(&bytes[..end]).ok()?;
    let tail = &bytes[end..];
    let header_end = text.find("--- ").map_or(0, |at| at + 4);
    if rng.gen_bool(0.4) {
        let digits: Vec<usize> = text
            .char_indices()
            .filter(|(at, c)| *at > header_end && c.is_ascii_digit() && !text[..*at].ends_with(|p: char| p.is_ascii_alphanumeric() || p == '.' || p == '-'))
            .map(|(at, _)| at)
            .collect();
        if digits.is_empty() {
            return None;
        }
        let at = digits[rng.gen_range(0..digits.len())];
        let len = text[at..].find(|c: char| !(c.is_ascii_digit() || c == '.' || c == 'e' || c == 'E')).unwrap_or(0);
        let number = NUMBERS[rng.gen_range(0..NUMBERS.len())];
        let mutated = format!("{}{}{}", &text[..at], number, &text[at + len..]);
        let label = format!("number at {at} ({}) = {number}", &text[at..at + len]);
        return Some((label, [mutated.as_bytes(), tail].concat()));
    }
    let present: Vec<&(&str, &[&str])> = REWRITES.iter().filter(|(pattern, _)| text[header_end..].contains(pattern)).collect();
    if present.is_empty() {
        return None;
    }
    let (pattern, choices) = present[rng.gen_range(0..present.len())];
    let count = text[header_end..].matches(pattern).count();
    let nth = rng.gen_range(0..count);
    let with = choices[rng.gen_range(0..choices.len())];
    let body = replace_nth(&text[header_end..], pattern, nth, with);
    let mutated = format!("{}{}", &text[..header_end], body);
    Some((format!("{pattern:?} #{nth} -> {with:?}"), [mutated.as_bytes(), tail].concat()))
}

const BLOCK_SIZE_VALUES: [u64; 10] = [0, 1, 2, 7, 1 << 31, 1 << 32, 1 << 63, u64::MAX, u64::MAX - 5, 48];

fn rewrite_block_header(bytes: &[u8], rng: &mut StdRng) -> Option<(String, Vec<u8>)> {
    let starts: Vec<usize> = find_all(bytes, &BLOCK_MAGIC).into_iter().filter(|at| *at >= yaml_end(bytes)).collect();
    if starts.is_empty() {
        return None;
    }
    let start = starts[rng.gen_range(0..starts.len())];
    let mut out = bytes.to_vec();
    let label = match rng.gen_range(0..6) {
        0 => {
            let size = [0u64, 1, 6, 47, 49, 1000, 65535][rng.gen_range(0..7)];
            write_be(&mut out, start + 4, size, 2);
            format!("block at {start} header_size = {size}")
        }
        1 => {
            let flags = [1u64, 2, 0xFFFF_FFFF][rng.gen_range(0..3)];
            write_be(&mut out, start + 6, flags, 4);
            format!("block at {start} flags = {flags:#x}")
        }
        2 => {
            let names: [&[u8; 4]; 6] = [b"zlib", b"bzp2", b"lz4\0", b"\0\0\0\0", b"xxxx", b"\xff\xfe\0\0"];
            let name = names[rng.gen_range(0..names.len())];
            if start + 14 <= out.len() {
                out[start + 10..start + 14].copy_from_slice(name);
            }
            format!("block at {start} compression = {:?}", String::from_utf8_lossy(name))
        }
        field => {
            let (offset, name) = [(14, "allocated_size"), (22, "used_size"), (30, "data_size")][field - 3];
            let value = BLOCK_SIZE_VALUES[rng.gen_range(0..BLOCK_SIZE_VALUES.len())];
            write_be(&mut out, start + offset, value, 8);
            format!("block at {start} {name} = {value}")
        }
    };
    Some((label, out))
}

const BLOCK_INDEXES: [&[u8]; 5] = [
    b"#ASDF BLOCK INDEX\n%YAML 1.1\n---\n- 999999999999\n- -1\n- abc\n...\n",
    b"#ASDF BLOCK INDEX\n",
    b"#ASDF BLOCK INDEX\n%YAML 1.1\n--- [[[[[[[[\n",
    b"#ASDF BLOCK INDEX\n%YAML 1.1\n---\n- 0\n...\n\x00\xd3BLK",
    b"\xd3BLK\x00",
];

fn mutants(seed_index: usize, seed: &Seed) -> Vec<(String, Vec<u8>)> {
    let bytes = &seed.bytes;
    let end = yaml_end(bytes);
    let mut out = Vec::new();
    let mut boundaries: Vec<usize> = bytes[..end].iter().enumerate().filter(|(_, b)| **b == b'\n').map(|(at, _)| at + 1).collect();
    for start in find_all(bytes, &BLOCK_MAGIC).into_iter().filter(|at| *at >= end) {
        boundaries.extend([start, start + 4, start + 6, start + 30, start + 54, start + 60]);
    }
    let stride = boundaries.len().div_ceil(30).max(1);
    for at in boundaries.into_iter().step_by(stride).filter(|at| *at < bytes.len()) {
        out.push((format!("truncated at boundary {at}"), truncated(bytes, at)));
    }
    let mut rng = seeded(1000 + seed_index as u64);
    for _ in 0..SEEDED_TRUNCATIONS_PER_SEED {
        let at = rng.gen_range(0..bytes.len());
        out.push((format!("truncated at {at}"), truncated(bytes, at)));
    }
    let random = if bytes.len() > LARGE_SEED_BYTES { RANDOM_MUTANTS_PER_LARGE_SEED } else { RANDOM_MUTANTS_PER_SEED };
    for _ in 0..random {
        let mutated = match rng.gen_range(0..10) {
            0 => Some(flip_bytes(bytes, 0..bytes.len(), rng.gen_range(1..9), &mut rng)),
            1 => {
                let (mutated, label) = flip_bytes(bytes, 0..end, rng.gen_range(1..4), &mut rng);
                Some((mutated, format!("yaml {label}")))
            }
            2 | 3 => rewrite_block_header(bytes, &mut rng).map(|(l, b)| (b, l)),
            4 => {
                let index = BLOCK_INDEXES[rng.gen_range(0..BLOCK_INDEXES.len())];
                Some(([bytes.as_slice(), index].concat(), format!("block index {:?} appended", String::from_utf8_lossy(index))))
            }
            _ => rewrite_yaml(bytes, &mut rng).map(|(l, b)| (b, l)),
        };
        if let Some((mutated, label)) = mutated {
            out.push((label, mutated));
        }
    }
    out
}

fn hostile_trees() -> Vec<(String, Vec<u8>)> {
    let deep_list = format!("data: {}{}\n", "[".repeat(5000), "]".repeat(5000));
    let deep_map = format!("data: {}1{}\n", "{a: ".repeat(3000), "}".repeat(3000));
    let mut laughs = String::from("l0: &l0 [x, x, x, x, x, x, x, x, x, x]\n");
    for level in 1..10 {
        let refs = vec![format!("*l{}", level - 1); 10].join(", ");
        laughs.push_str(&format!("l{level}: &l{level} [{refs}]\n"));
    }
    let laughs_array = format!("{laughs}data: !core/ndarray-1.0.0\n  data: *l9\n  datatype: float64\n  shape: [10, 10]\n");
    let cyclic = "a: &a [*a]\ndata: *a\n".to_string();
    let self_merge = "a: &a {<<: *a}\n".to_string();
    let deep_ndarray = format!(
        "data: !core/ndarray-1.0.0\n  data: {}1.0{}\n  datatype: float64\n  shape: [1]\n",
        "[".repeat(200),
        "]".repeat(200)
    );
    let alias_arrays = "base: &n !core/ndarray-1.0.0\n  data: [[1.0, 2.0], [3.0, 4.0]]\n  datatype: float64\n  shape: [2, 2]\ndata: *n\nsci: *n\nerr: *n\n".to_string();
    let many_keys: String = (0..2000).map(|i| format!("k{i}: !core/ndarray-1.0.0 {{source: 0, datatype: float32, shape: [1]}}\n")).collect();
    [
        ("5000-deep flow list", deep_list),
        ("3000-deep flow map", deep_map),
        ("billion laughs", laughs),
        ("billion laughs as array data", laughs_array),
        ("cyclic anchor", cyclic),
        ("self-referential merge key", self_merge),
        ("200-deep inline ndarray", deep_ndarray),
        ("one ndarray behind many aliases", alias_arrays),
        ("2000 ndarrays on one block", many_keys),
    ]
    .into_iter()
    .map(|(name, tree)| {
        let blocks = if name.starts_with("2000") { vec![raw_block(&[0u8; 4])] } else { vec![] };
        (name.to_string(), asdf(&tree, &blocks, false))
    })
    .collect()
}

fn exercise_asdf(sweep: &mut Sweep, case: &str, bytes: &[u8], path: &Path) {
    sweep.input();
    let len = bytes.len();
    let opened = sweep.call(case, len, "AsdfFile::from_bytes", || AsdfFile::from_bytes(bytes.to_vec())).and_then(Result::ok);
    if let Some(file) = &opened {
        for index in 0..file.blocks.len().min(MAX_BLOCKS_PER_INPUT) {
            sweep.call(case, len, "AsdfFile::block_data", || file.block_data(index).map(|b| b.len()));
            sweep.call(case, len, "AsdfFile::block_len", || file.block_len(index));
        }
        sweep.call(case, len, "AsdfImage::from_file", || AsdfImage::from_file(file).map(|i| i.data.len()));
        sweep.call(case, len, "AsdfImage::describe_file", || AsdfImage::describe_file(file).map(|_| ()));
        sweep.call(case, len, "converter::auto_data_key", || auto_data_key(file));
        sweep.call(case, len, "asdf_bridge::header_from_open_asdf", || header_from_open_asdf(file, None).map(|_| ()));
        sweep.call(case, len, "asdf_bridge::extract_plane_from_open_asdf", || extract_plane_from_open_asdf(file, None).map(|_| ()));
        let keys: Vec<String> = sweep
            .call(case, len, "converter::list_arrays", || list_arrays(file))
            .unwrap_or_default()
            .into_iter()
            .map(|info| info.key)
            .take(MAX_KEYS_PER_INPUT)
            .collect();
        for key in &keys {
            sweep.call(case, len, "AsdfImage::load_array", || AsdfImage::load_array(file, key).map(|i| i.data.len()));
            sweep.call(case, len, "AsdfImage::load_array_plane", || AsdfImage::load_array_plane(file, key, 1).map(|_| ()));
            sweep.call(case, len, "AsdfImage::load_array_int", || AsdfImage::load_array_int(file, key).map(|p| p.is_some()));
            sweep.call(case, len, "AsdfImage::describe_array", || AsdfImage::describe_array(file, key).map(|_| ()));
            sweep.call(case, len, "asdf_bridge::header_from_open_asdf(key)", || header_from_open_asdf(file, Some(key.as_str())).map(|_| ()));
            sweep.call(case, len, "asdf_bridge::extract_plane_from_open_asdf(key)", || {
                extract_plane_from_open_asdf(file, Some(key.as_str())).map(|_| ())
            });
            sweep.call(case, len, "AsdfLazyArray::plane_and_series", || {
                AsdfFile::from_bytes(bytes.to_vec())
                    .and_then(|owned| AsdfLazyArray::from_file(owned, key))
                    .and_then(|lazy| {
                        let last = lazy.plane_count().saturating_sub(1);
                        lazy.plane(0)?;
                        lazy.plane(last)?;
                        lazy.pixel_series(lazy.width().saturating_sub(1), lazy.height().saturating_sub(1))
                    })
                    .map(|s| s.is_some())
            });
        }
    }
    std::fs::write(path, bytes).unwrap();
    sweep.call(case, len, "converter::is_asdf_file", || is_asdf_file(path));
    sweep.call(case, len, "AsdfFile::open", || AsdfFile::open(path).map(|f| f.blocks.len()));
    sweep.call(case, len, "asdf_bridge::extract_image_from_asdf", || extract_image_from_asdf(path).map(|_| ()));
    sweep.call(case, len, "asdf_bridge::list_asdf_arrays", || list_asdf_arrays(path).map(|a| a.len()));
    sweep.call(case, len, "asdf_bridge::try_extract_rgb_from_asdf", || try_extract_rgb_from_asdf(path).map(|r| r.is_some()));
    sweep.call(case, len, "asdf_bridge::asdf_plane_header", || asdf_plane_header(path, None).map(|_| ()));
    let _ = std::fs::remove_file(path);
}

fn bomb_header(compression: Compression, used: usize, data_size: u64) -> BlockHeader {
    BlockHeader { header_size: 48, flags: 0, compression, allocated_size: used as u64, used_size: used as u64, data_size }
}

fn bombs() -> Vec<(&'static str, Compression, Vec<u8>)> {
    let zeros = vec![0u8; BOMB_BYTES];
    vec![("zlib", Compression::Zlib, zlib(&zeros)), ("bzip2", Compression::Bzip2, bzip2(&zeros)), ("lz4", Compression::Lz4, lz4(&zeros))]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_asdf_seed_loads_its_arrays() {
        for seed in seeds() {
            let file = AsdfFile::from_bytes(seed.bytes.clone()).unwrap_or_else(|e| panic!("{}: {e}", seed.name));
            let arrays = list_arrays(&file);
            assert!(!arrays.is_empty(), "{} lists no array", seed.name);
            for info in arrays {
                AsdfImage::load_array(&file, &info.key).unwrap_or_else(|e| panic!("{} {}: {e}", seed.name, info.key));
            }
        }
    }

    #[test]
    fn seeded_mutations_never_panic_or_hang_the_asdf_readers() {
        let dir = tempfile::tempdir().unwrap();
        let mut sweep = Sweep::default();
        for (seed_index, seed) in seeds().iter().enumerate() {
            for (n, (mutation, bytes)) in mutants(seed_index, seed).into_iter().enumerate() {
                let case = format!("{} / {mutation}", seed.name);
                exercise_asdf(&mut sweep, &case, &bytes, &dir.path().join(format!("s{seed_index}_m{n}.asdf")));
            }
        }
        for (n, (name, bytes)) in hostile_trees().into_iter().enumerate() {
            exercise_asdf(&mut sweep, &name, &bytes, &dir.path().join(format!("hostile{n}.asdf")));
        }
        eprintln!("{}", sweep.summary("ASDF sweep"));
        sweep.assert_clean("ASDF readers");
    }

    #[test]
    fn a_compressed_block_that_inflates_past_its_declared_size_is_refused_on_every_codec() {
        for (name, compression, payload) in bombs() {
            assert!(payload.len() < BOMB_BYTES / 64, "{name} payload must be a bomb: {} bytes", payload.len());
            let result = bomb_header(compression, payload.len(), 4096).decompress(&payload);
            match result {
                Err(AsdfError::DecompressionFailed(reason)) => assert!(reason.contains("4096") || reason.contains("lz4"), "{name}: {reason}"),
                other => panic!("{name}: expected a refusal, got {:?}", other.map(|b| b.len())),
            }
        }
    }

    #[test]
    fn a_compressed_block_declaring_more_than_the_memory_budget_is_refused_before_inflating() {
        let budget = MemoryInfo { physical_available: 1 << 20, commit_available: 1 << 20 };
        for (name, compression, payload) in bombs() {
            match bomb_header(compression, payload.len(), BOMB_BYTES as u64).decompress_within(&payload, Some(budget)) {
                Err(AsdfError::TooLarge { needed, available, .. }) => assert_eq!((needed, available), (BOMB_BYTES as u64, 1 << 20), "{name}"),
                other => panic!("{name}: expected a memory refusal, got {:?}", other.map(|b| b.len())),
            }
        }
    }

    #[test]
    fn a_block_declaring_an_absurd_data_size_is_refused_without_allocating() {
        let payload = zlib(&[1u8; 64]);
        for data_size in [u64::MAX, 1 << 63, isize::MAX as u64 + 1, 1 << 50] {
            match bomb_header(Compression::Zlib, payload.len(), data_size).decompress(&payload) {
                Err(AsdfError::ShapeOverflow(_)) | Err(AsdfError::TooLarge { .. }) => {}
                other => panic!("data_size {data_size}: expected a refusal, got {:?}", other.map(|b| b.len())),
            }
        }
    }
}
