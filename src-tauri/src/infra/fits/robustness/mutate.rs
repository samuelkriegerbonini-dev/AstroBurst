use std::ops::Range;

use rand::rngs::StdRng;
use rand::Rng;

use crate::infra::fits::reader::walk_hdus;

pub(crate) const CARD_BYTES: usize = 80;
pub(crate) const BLOCK_BYTES: usize = 2880;

pub(crate) const EXTREME_NUMBERS: [&str; 22] = [
    "0",
    "-1",
    "1",
    "-2147483648",
    "2147483647",
    "2147483648",
    "4294967296",
    "9223372036854775807",
    "-9223372036854775808",
    "9223372036854775808",
    "18446744073709551616",
    "99999999999999999999999",
    "1E308",
    "-1E308",
    "1E-308",
    "1.5",
    "'text'",
    "",
    "T",
    "'   '",
    "NAN",
    "1D999",
];

const TFORM_VALUES: [&str; 20] = [
    "'1PE(2147483647)'",
    "'1QD(9223372036854775807)'",
    "'1PB(18446744073709551616)'",
    "'2147483647E'",
    "'9223372036854775807J'",
    "'0E'",
    "'-1E'",
    "'E'",
    "'1PB'",
    "'1P'",
    "'X'",
    "'99X'",
    "'9999999999A'",
    "'1PJ(0)'",
    "'1QE'",
    "'K'",
    "'1C'",
    "'1M'",
    "''",
    "'1PZ(4)'",
];

const TDIM_VALUES: [&str; 7] = [
    "'(2147483647,2147483647)'",
    "'(0)'",
    "'(-1,2)'",
    "'('",
    "'()'",
    "'(3,4'",
    "'(18446744073709551616)'",
];

const COMPRESSION_TYPES: [&str; 8] = [
    "'RICE_1'",
    "'GZIP_1'",
    "'GZIP_2'",
    "'PLIO_1'",
    "'HCOMPRESS_1'",
    "'NOCOMPRESS'",
    "'RICE_ONE'",
    "''",
];

const XTENSIONS: [&str; 6] = ["'IMAGE   '", "'BINTABLE'", "'TABLE   '", "'A3DTABLE'", "'FOREIGN '", "''"];

const BITPIX_VALUES: [&str; 9] = ["8", "16", "32", "64", "-32", "-64", "24", "-16", "0"];

const QUANTIZE_VALUES: [&str; 5] = ["'NO_DITHER'", "'SUBTRACTIVE_DITHER_1'", "'SUBTRACTIVE_DITHER_2'", "'BOGUS'", "''"];

const ZNAME_VALUES: [&str; 4] = ["'BLOCKSIZE'", "'BYTEPIX'", "'NOISEBIT'", "'SMOOTH'"];

pub(crate) const TARGET_KEYS: [&str; 46] = [
    "SIMPLE", "BITPIX", "NAXIS", "NAXIS1", "NAXIS2", "NAXIS3", "NAXIS4", "PCOUNT", "GCOUNT", "THEAP", "TFIELDS",
    "TFORM1", "TFORM2", "TFORM3", "TDIM1", "TDIM2", "TSCAL1", "TZERO1", "TNULL1", "XTENSION", "EXTEND", "ZIMAGE",
    "ZCMPTYPE", "ZBITPIX", "ZNAXIS", "ZNAXIS1", "ZNAXIS2", "ZNAXIS3", "ZTILE1", "ZTILE2", "ZTILE3", "ZNAME1",
    "ZVAL1", "ZNAME2", "ZVAL2", "ZQUANTIZ", "ZDITHER0", "ZBLANK", "ZSCALE", "ZZERO", "BSCALE", "BZERO", "BLANK",
    "CTYPE3", "CDELT1", "EXTNAME",
];

pub(crate) const MANDATORY_KEYS: [&str; 13] = [
    "SIMPLE", "XTENSION", "BITPIX", "NAXIS", "NAXIS1", "NAXIS2", "NAXIS3", "PCOUNT", "GCOUNT", "TFIELDS", "ZBITPIX",
    "ZNAXIS", "ZCMPTYPE",
];

pub(crate) fn pick<'a>(rng: &mut StdRng, values: &[&'a str]) -> &'a str {
    values[rng.gen_range(0..values.len())]
}

pub(crate) fn values_for(key: &str) -> Vec<&'static str> {
    let mut values: Vec<&'static str> = EXTREME_NUMBERS.to_vec();
    let special: &[&'static str] = match key {
        k if k.starts_with("TFORM") => &TFORM_VALUES,
        k if k.starts_with("TDIM") => &TDIM_VALUES,
        "ZCMPTYPE" => &COMPRESSION_TYPES,
        "XTENSION" => &XTENSIONS,
        "BITPIX" | "ZBITPIX" => &BITPIX_VALUES,
        "ZQUANTIZ" => &QUANTIZE_VALUES,
        k if k.starts_with("ZNAME") => &ZNAME_VALUES,
        _ => &[],
    };
    if !special.is_empty() {
        values.extend_from_slice(special);
        values.extend_from_slice(special);
    }
    values
}

pub(crate) fn flip_bytes(bytes: &[u8], region: Range<usize>, count: usize, rng: &mut StdRng) -> (Vec<u8>, String) {
    let mut out = bytes.to_vec();
    let region = region.start.min(out.len())..region.end.min(out.len());
    if region.is_empty() {
        return (out, "no bytes to flip".into());
    }
    let mut spots = Vec::new();
    for _ in 0..count {
        let at = rng.gen_range(region.clone());
        if rng.gen_bool(0.5) {
            out[at] ^= 1 << rng.gen_range(0..8);
        } else {
            out[at] = rng.gen();
        }
        spots.push(at.to_string());
    }
    (out, format!("bytes changed at {}", spots.join(",")))
}

pub(crate) fn truncated(bytes: &[u8], at: usize) -> Vec<u8> {
    bytes[..at.min(bytes.len())].to_vec()
}

pub(crate) fn write_be(bytes: &mut [u8], at: usize, value: u64, width: usize) {
    let all = value.to_be_bytes();
    if at + width <= bytes.len() {
        bytes[at..at + width].copy_from_slice(&all[8 - width..]);
    }
}

pub(crate) fn write_le(bytes: &mut [u8], at: usize, value: u64, width: usize) {
    let all = value.to_le_bytes();
    if at + width <= bytes.len() {
        bytes[at..at + width].copy_from_slice(&all[..width]);
    }
}

pub(crate) fn find_all(haystack: &[u8], needle: &[u8]) -> Vec<usize> {
    haystack
        .windows(needle.len())
        .enumerate()
        .filter(|(_, window)| *window == needle)
        .map(|(at, _)| at)
        .collect()
}

#[derive(Clone)]
pub(crate) struct ModelHdu {
    pub cards: Vec<Vec<u8>>,
    pub data: Vec<u8>,
}

#[derive(Clone)]
pub(crate) struct FitsModel {
    pub hdus: Vec<ModelHdu>,
}

fn card_key(card: &[u8]) -> String {
    String::from_utf8_lossy(&card[..8.min(card.len())]).trim().to_string()
}

pub(crate) fn make_card(key: &str, value: &str) -> Vec<u8> {
    let mut card = if value.is_empty() {
        format!("{key:<8}= ").into_bytes()
    } else {
        format!("{key:<8}= {value:>20}").into_bytes()
    };
    card.resize(CARD_BYTES, b' ');
    card.truncate(CARD_BYTES);
    card
}

impl FitsModel {
    pub(crate) fn parse(bytes: &[u8]) -> Self {
        let walk = walk_hdus(bytes).expect("seed files are valid FITS");
        assert!(walk.stopped.is_none(), "seed walk stopped: {:?}", walk.stopped);
        let hdus = walk
            .hdus
            .iter()
            .map(|parsed| {
                let cards = bytes[parsed.header_start..parsed.data_start]
                    .chunks(CARD_BYTES)
                    .take_while(|card| card_key(card) != "END")
                    .map(|card| card.to_vec())
                    .collect();
                let end = parsed.next_hdu_offset.min(bytes.len());
                ModelHdu { cards, data: bytes[parsed.data_start..end].to_vec() }
            })
            .collect();
        Self { hdus }
    }

    pub(crate) fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for hdu in &self.hdus {
            for card in &hdu.cards {
                out.extend_from_slice(card);
            }
            out.extend_from_slice(&make_card_end());
            pad_to_block(&mut out, b' ');
            out.extend_from_slice(&hdu.data);
            pad_to_block(&mut out, 0);
        }
        out
    }

    pub(crate) fn card_boundaries(&self) -> Vec<usize> {
        let mut offsets = Vec::new();
        let mut at = 0usize;
        for hdu in &self.hdus {
            for _ in 0..=hdu.cards.len() {
                offsets.push(at);
                at += CARD_BYTES;
            }
            at = at.div_ceil(BLOCK_BYTES) * BLOCK_BYTES;
            offsets.push(at);
            at = (at + hdu.data.len()).div_ceil(BLOCK_BYTES) * BLOCK_BYTES;
        }
        offsets.push(at);
        offsets.dedup();
        offsets
    }

    pub(crate) fn header_regions(&self) -> Vec<Range<usize>> {
        let mut regions = Vec::new();
        let mut at = 0usize;
        for hdu in &self.hdus {
            let header_end = (at + (hdu.cards.len() + 1) * CARD_BYTES).div_ceil(BLOCK_BYTES) * BLOCK_BYTES;
            regions.push(at..header_end);
            at = (header_end + hdu.data.len()).div_ceil(BLOCK_BYTES) * BLOCK_BYTES;
        }
        regions
    }

    fn position(&self, hdu: usize, key: &str) -> Option<usize> {
        self.hdus[hdu].cards.iter().position(|card| card_key(card) == key)
    }

    pub(crate) fn keys(&self, hdu: usize) -> Vec<String> {
        self.hdus[hdu].cards.iter().map(|card| card_key(card)).collect()
    }

    pub(crate) fn set(&mut self, hdu: usize, key: &str, value: &str) {
        let card = make_card(key, value);
        match self.position(hdu, key) {
            Some(at) => self.hdus[hdu].cards[at] = card,
            None => self.hdus[hdu].cards.push(card),
        }
    }

    pub(crate) fn remove(&mut self, hdu: usize, key: &str) -> bool {
        match self.position(hdu, key) {
            Some(at) => {
                self.hdus[hdu].cards.remove(at);
                true
            }
            None => false,
        }
    }

    pub(crate) fn mutate_structure(&mut self, rng: &mut StdRng) -> String {
        let hdu = rng.gen_range(0..self.hdus.len());
        let present = self.keys(hdu);
        match rng.gen_range(0..9) {
            0 | 1 => {
                let key = if rng.gen_bool(0.6) && !present.is_empty() {
                    let candidates: Vec<&String> =
                        present.iter().filter(|k| TARGET_KEYS.contains(&k.as_str())).collect();
                    if candidates.is_empty() {
                        pick(rng, &TARGET_KEYS).to_string()
                    } else {
                        candidates[rng.gen_range(0..candidates.len())].clone()
                    }
                } else {
                    pick(rng, &TARGET_KEYS).to_string()
                };
                let value = pick(rng, &values_for(&key));
                self.set(hdu, &key, value);
                format!("HDU{hdu} {key} = {value:?}")
            }
            2 => {
                let key = pick(rng, &MANDATORY_KEYS);
                if self.remove(hdu, key) {
                    format!("HDU{hdu} {key} removed")
                } else {
                    format!("HDU{hdu} {key} absent, nothing removed")
                }
            }
            3 if !self.hdus[hdu].cards.is_empty() => {
                let at = rng.gen_range(0..self.hdus[hdu].cards.len());
                let copy = self.hdus[hdu].cards[at].clone();
                let to = rng.gen_range(0..=self.hdus[hdu].cards.len());
                self.hdus[hdu].cards.insert(to, copy);
                format!("HDU{hdu} card {at} ({}) duplicated at {to}", present[at])
            }
            4 if self.hdus[hdu].cards.len() > 1 => {
                let a = rng.gen_range(0..self.hdus[hdu].cards.len());
                let b = rng.gen_range(0..self.hdus[hdu].cards.len());
                self.hdus[hdu].cards.swap(a, b);
                format!("HDU{hdu} cards {a} ({}) and {b} ({}) swapped", present[a], present[b])
            }
            5 => {
                let card = hostile_card(rng);
                let to = rng.gen_range(0..=self.hdus[hdu].cards.len());
                let label = format!("HDU{hdu} card {:?} inserted at {to}", String::from_utf8_lossy(&card));
                self.hdus[hdu].cards.insert(to, card);
                label
            }
            6 if self.hdus[hdu].data.len() >= 4 => {
                let data = &mut self.hdus[hdu].data;
                let at = rng.gen_range(0..data.len() / 4) * 4;
                let word = [0u32, 1, 0x7FFF_FFFF, 0x8000_0000, 0xFFFF_FFFF, data.len() as u32, data.len() as u32 + 1, 0x0001_0000][rng.gen_range(0..8)];
                data[at..at + 4].copy_from_slice(&word.to_be_bytes());
                format!("HDU{hdu} data word at {at} = {word:#x}")
            }
            7 if !self.hdus[hdu].data.is_empty() => {
                let data = &mut self.hdus[hdu].data;
                let flips: Vec<String> = (0..rng.gen_range(1..5))
                    .map(|_| {
                        let at = rng.gen_range(0..data.len());
                        data[at] ^= 1 << rng.gen_range(0..8);
                        at.to_string()
                    })
                    .collect();
                format!("HDU{hdu} data bits flipped at {}", flips.join(","))
            }
            _ => {
                let cut = rng.gen_range(0..=self.hdus[hdu].data.len());
                self.hdus[hdu].data.truncate(cut);
                format!("HDU{hdu} data cut to {cut} bytes")
            }
        }
    }
}

const HOSTILE_CARDS: [&[u8]; 14] = [
    b"HIERARCH ESO DET CHIP NAME = '\xc3\xa9t\xc3\xa9' / non-ASCII value",
    b"HIERARCH = 5",
    b"HIERARCH",
    b"OBJECT  = 'long string continues&'",
    b"CONTINUE  '&'",
    b"CONTINUE  'unterminated",
    b"OBJECT  = 'unterminated",
    b"NAXIS\xc3\xa9 = 3",
    b"BITPIX \xc3= -32",
    b"END",
    b"XTENSION= 'IMAGE   '",
    b"SIMPLE  = T",
    b"\x00\x00\x00\x00\x00\x00\x00\x00= 1",
    b"\xff\xff\xff\xff\xff\xff\xff\xff\xff\xff\xff\xff",
];

fn hostile_card(rng: &mut StdRng) -> Vec<u8> {
    let mut card = HOSTILE_CARDS[rng.gen_range(0..HOSTILE_CARDS.len())].to_vec();
    let fill = if card.starts_with(b"\xff") { 0xff } else { b' ' };
    card.resize(CARD_BYTES, fill);
    card
}

fn make_card_end() -> Vec<u8> {
    let mut end = b"END".to_vec();
    end.resize(CARD_BYTES, b' ');
    end
}

fn pad_to_block(out: &mut Vec<u8>, fill: u8) {
    let padded = out.len().div_ceil(BLOCK_BYTES) * BLOCK_BYTES;
    out.resize(padded, fill);
}
