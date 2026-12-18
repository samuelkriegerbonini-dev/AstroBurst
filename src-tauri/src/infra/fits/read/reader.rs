use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fs::File;

use anyhow::{anyhow, bail, Context, Result};
use memmap2::{Mmap, MmapOptions};
use ndarray::Array2;
use rayon::prelude::*;

use crate::core::imaging::asinh::{asinh_refusal, asinh_scale, linearise_plane, mark_linearised};
use crate::types::constants::BLOCK_SIZE;
use crate::types::header::{is_commentary_key, parse_fits_float, MAX_FITS_AXES};
use crate::types::image::IntPlane;
use crate::types::stacking::{PRODUCT_ERROR_EXTNAME, PRODUCT_WEIGHT_EXTNAME};
use crate::types::{HduHeader, ImageRef, PlaneSelector};

use crate::infra::fits::band_planes::band_labels;
use crate::infra::fits::bzip::{starts_with_bzip2, BZIP2_BYTES_REFUSAL, BZIP2_HEAD_BYTES};
use crate::infra::fits::compress;
use super::compressed_guard;
#[cfg(test)]
use super::file_bytes::read_file_bytes;
use super::file_bytes::{io_mode, FileView, IoMode};
use crate::infra::fits::gzip::{decompressed_stream, resolve_gzip, starts_with_gzip, GZIP_BYTES_REFUSAL};

#[cfg(test)]
thread_local! {
    static HEADER_WALKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static HEADER_BYTES_READ: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) mod test_counters {
    pub fn header_walks_on_this_thread() -> usize {
        super::HEADER_WALKS.with(|count| count.get())
    }

    pub fn header_bytes_read_on_this_thread() -> usize {
        super::HEADER_BYTES_READ.with(|count| count.get())
    }
}

pub fn create_mmap_random(file: &File) -> Result<Mmap> {
    let mmap = unsafe { MmapOptions::new().map(file).context("mmap random failed")? };
    #[cfg(unix)]
    {
        let _ = mmap.advise(memmap2::Advice::Random);
    }
    Ok(mmap)
}

const MAX_HEADER_BLOCKS: usize = 4096;
const HEADER_READ_AHEAD: usize = 64 * 1024;
const PRIMARY_SIGNATURE: &[u8] = b"SIMPLE  =";
const EXTENSION_SIGNATURE: &[u8] = b"XTENSION=";
const EMPTY_FILE: &str = "File is empty (0 bytes): the download or copy may have failed";

fn scale_card(header: &HduHeader, key: &str, default: f64) -> Result<f64> {
    match header.get(key).map(str::trim).filter(|raw| !raw.is_empty()) {
        None => Ok(default),
        Some(raw) => match parse_fits_float(raw) {
            Some(value) if value.is_finite() => Ok(value),
            Some(_) => bail!("{key} = '{raw}' is not a finite number; the pixel values cannot be scaled"),
            None => bail!("{key} = '{raw}' is not a number; the pixel values cannot be scaled"),
        },
    }
}

pub(crate) fn scaling(header: &HduHeader) -> Result<(f64, f64)> {
    let bscale = scale_card(header, "BSCALE", 1.0)?;
    if bscale == 0.0 {
        bail!("BSCALE = 0 gives every pixel the same value; the pixel values cannot be scaled");
    }
    Ok((scale_card(header, "BZERO", 0.0)?, bscale))
}

#[inline]
fn blank_value(header: &HduHeader) -> Option<i64> {
    header.get_i64("BLANK")
}

#[inline]
fn is_identity_scaling(bscale: f64, bzero: f64) -> bool {
    (bscale - 1.0).abs() < 1e-15 && bzero.abs() < 1e-15
}

pub fn decode_pixels(data: &[u8], bitpix: i64, bscale: f64, bzero: f64) -> Vec<f32> {
    decode_pixels_blank(data, bitpix, bscale, bzero, None)
}

pub fn decode_pixels_blank(
    data: &[u8],
    bitpix: i64,
    bscale: f64,
    bzero: f64,
    blank: Option<i64>,
) -> Vec<f32> {
    let identity = is_identity_scaling(bscale, bzero);

    match bitpix {
        8 => {
            data.par_iter()
                .map(|&b| {
                    if blank == Some(b as i64) {
                        f32::NAN
                    } else if identity {
                        b as f32
                    } else {
                        (b as f64 * bscale + bzero) as f32
                    }
                })
                .collect()
        }
        16 => data
            .par_chunks_exact(2)
            .map(|c| {
                let v = i16::from_be_bytes([c[0], c[1]]);
                if blank == Some(v as i64) {
                    f32::NAN
                } else if identity {
                    v as f32
                } else {
                    (v as f64 * bscale + bzero) as f32
                }
            })
            .collect(),
        32 => data
            .par_chunks_exact(4)
            .map(|c| {
                let v = i32::from_be_bytes([c[0], c[1], c[2], c[3]]);
                if blank == Some(v as i64) {
                    f32::NAN
                } else if identity {
                    v as f32
                } else {
                    (v as f64 * bscale + bzero) as f32
                }
            })
            .collect(),
        64 => data
            .par_chunks_exact(8)
            .map(|c| {
                let v = i64::from_be_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]);
                if blank == Some(v) {
                    f32::NAN
                } else if identity {
                    v as f32
                } else {
                    (v as f64 * bscale + bzero) as f32
                }
            })
            .collect(),
        -32 => {
            if identity {
                data.par_chunks_exact(4)
                    .map(|c| f32::from_be_bytes([c[0], c[1], c[2], c[3]]))
                    .collect()
            } else {
                data.par_chunks_exact(4)
                    .map(|c| {
                        let v = f32::from_be_bytes([c[0], c[1], c[2], c[3]]);
                        (v as f64 * bscale + bzero) as f32
                    })
                    .collect()
            }
        }
        -64 => {
            if identity {
                data.par_chunks_exact(8)
                    .map(|c| {
                        f64::from_be_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]) as f32
                    })
                    .collect()
            } else {
                data.par_chunks_exact(8)
                    .map(|c| {
                        let v = f64::from_be_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]);
                        (v * bscale + bzero) as f32
                    })
                    .collect()
            }
        }
        _ => Vec::new(),
    }
}

pub enum IntPixels {
    U32(Vec<u32>),
    I32(Vec<i32>),
}

pub fn decode_pixels_int(data: &[u8], bitpix: i64, bscale: f64, bzero: f64) -> Result<IntPixels> {
    if bscale != 1.0 || !bzero.is_finite() || bzero.fract() != 0.0 {
        bail!("scaled integer data (BSCALE={}, BZERO={})", bscale, bzero);
    }
    match bitpix {
        8 if bzero < 0.0 => {
            if bzero < i32::MIN as f64 {
                bail!("BZERO {} out of range for BITPIX 8", bzero);
            }
            let off = bzero as i32;
            Ok(IntPixels::I32(data.par_iter().map(|&b| b as i32 + off).collect()))
        }
        8 => {
            if bzero > u32::MAX as f64 {
                bail!("BZERO {} out of range for BITPIX 8", bzero);
            }
            let off = bzero as u32;
            let out: Result<Vec<u32>> = data
                .par_iter()
                .map(|&b| (b as u32).checked_add(off).context("BITPIX 8 value overflow"))
                .collect();
            Ok(IntPixels::U32(out?))
        }
        16 => {
            if bzero == 32768.0 {
                Ok(IntPixels::U32(
                    data.par_chunks_exact(2)
                        .map(|c| (i16::from_be_bytes([c[0], c[1]]) as i64 + 32768) as u32)
                        .collect(),
                ))
            } else {
                if bzero < i32::MIN as f64 || bzero > i32::MAX as f64 {
                    bail!("BZERO {} out of range for BITPIX 16", bzero);
                }
                let off = bzero as i32;
                let out: Result<Vec<i32>> = data
                    .par_chunks_exact(2)
                    .map(|c| {
                        (i16::from_be_bytes([c[0], c[1]]) as i32)
                            .checked_add(off)
                            .context("BITPIX 16 value overflow")
                    })
                    .collect();
                Ok(IntPixels::I32(out?))
            }
        }
        32 => {
            if bzero == 2147483648.0 {
                Ok(IntPixels::U32(
                    data.par_chunks_exact(4)
                        .map(|c| (i32::from_be_bytes([c[0], c[1], c[2], c[3]]) as i64 + 2147483648) as u32)
                        .collect(),
                ))
            } else {
                if bzero < i32::MIN as f64 || bzero > i32::MAX as f64 {
                    bail!("BZERO {} out of range for BITPIX 32", bzero);
                }
                let off = bzero as i32;
                let out: Result<Vec<i32>> = data
                    .par_chunks_exact(4)
                    .map(|c| {
                        i32::from_be_bytes([c[0], c[1], c[2], c[3]])
                            .checked_add(off)
                            .context("BITPIX 32 value overflow")
                    })
                    .collect();
                Ok(IntPixels::I32(out?))
            }
        }
        other => bail!("not an integer plane (BITPIX={})", other),
    }
}

pub fn int_pixels_to_plane(px: IntPixels, rows: usize, cols: usize) -> Result<IntPlane> {
    let (bits, signed) = match px {
        IntPixels::U32(v) => (v, false),
        IntPixels::I32(v) => (v.into_iter().map(|x| x as u32).collect(), true),
    };
    let bits = Array2::from_shape_vec((rows, cols), bits)
        .context("Failed to reshape integer plane")?;
    Ok(IntPlane { bits, signed })
}

fn indexed_hdu(hdus: &[ScannedHdu], hdu_index: usize) -> Result<&ScannedHdu> {
    hdus.get(hdu_index)
        .with_context(|| format!("HDU index {} out of range (file has {} HDUs)", hdu_index, hdus.len()))
}

fn plane_out_of_range(plane: usize, hdu_index: usize, planes: impl std::fmt::Display) -> String {
    format!("plane {plane} is out of range: HDU {hdu_index} has {planes} planes, numbered from 0")
}

fn compressed_unit<'a>(view: &'a FileView, hdu: &ScannedHdu) -> Result<(Cow<'a, [u8]>, usize)> {
    let start = hdu.info.data_start;
    if let Some(bytes) = view.whole() {
        return Ok((Cow::Borrowed(bytes), start));
    }
    let end = start.saturating_add(hdu.header.data_byte_count()).min(view.len());
    Ok((view.range(start.min(end)..end)?, 0))
}

fn int_planes_of(
    view: &FileView,
    hdu: &ScannedHdu,
    hdu_index: usize,
    single: bool,
    only: Option<usize>,
) -> Result<Vec<IntPlane>> {
    if hdu.is_compressed {
        let info = &hdu.info;
        if info.naxis < 2 || info.naxis1 <= 0 || info.naxis2 <= 0 {
            bail!("HDU {} is not a 2D image (ZNAXIS={})", hdu_index, info.naxis);
        }
        if single && hdu.plane_count != 1 {
            bail!(
                "HDU {} is a {}D cube of {} planes, not a 2D integer plane",
                hdu_index, info.naxis, hdu.plane_count
            );
        }
        let (bzero, bscale) = scaling(&hdu.header)?;
        let (data, data_start) = compressed_unit(view, hdu)?;
        let mut planes = compressed_guard::decode_int_planes(&data, &hdu.header, data_start, hdu_index, bscale, bzero)?;
        return match only {
            Some(plane) if plane < planes.len() => Ok(vec![planes.swap_remove(plane)]),
            Some(plane) => bail!(plane_out_of_range(plane, hdu_index, planes.len())),
            None => Ok(planes),
        };
    }
    let h = &hdu.header;
    let naxis = h.get_i64("NAXIS").unwrap_or(0);
    let naxis1_i = h.get_i64("NAXIS1").unwrap_or(0);
    let naxis2_i = h.get_i64("NAXIS2").unwrap_or(0);
    if naxis < 2 || naxis1_i <= 0 || naxis2_i <= 0 {
        bail!("HDU {} is not a 2D image (NAXIS={})", hdu_index, naxis);
    }
    let planes = declared_plane_count(h, naxis);
    if single && planes != 1 {
        bail!(
            "HDU {} is a {}D cube of {} planes, not a 2D integer plane",
            hdu_index, naxis, planes
        );
    }
    let planes = usize::try_from(planes).with_context(|| format!("HDU {} declares {} planes", hdu_index, planes))?;
    let bitpix = h.get_i64("BITPIX").context("Missing BITPIX")?;
    if !matches!(bitpix, 8 | 16 | 32) {
        bail!("not an integer plane (BITPIX={})", bitpix);
    }
    let (naxis1, naxis2) = (naxis1_i as usize, naxis2_i as usize);
    let bytes_per_pixel = (bitpix.unsigned_abs() / 8) as usize;
    let slice_bytes = naxis1
        .checked_mul(naxis2)
        .and_then(|v| v.checked_mul(bytes_per_pixel))
        .context("Image size overflow")?;
    let data_end = slice_bytes
        .checked_mul(planes)
        .and_then(|bytes| hdu.info.data_start.checked_add(bytes))
        .context("Image data end overflow")?;
    if data_end > view.len() {
        bail!("Image data exceeds file size");
    }
    let wanted = match only {
        Some(plane) if plane < planes => plane..plane + 1,
        Some(plane) => bail!(plane_out_of_range(plane, hdu_index, planes)),
        None => 0..planes,
    };
    let (bzero, bscale) = scaling(h)?;
    wanted
        .map(|z| {
            let start = hdu.info.data_start + z * slice_bytes;
            let raw = view.range(start..start + slice_bytes)?;
            let px = decode_pixels_int(&raw, bitpix, bscale, bzero)?;
            int_pixels_to_plane(px, naxis2, naxis1)
        })
        .collect()
}

pub fn extract_int_planes_by_index(file: &File, hdu_index: usize) -> Result<Vec<IntPlane>> {
    let headers = FitsHeaders::scan(file)?;
    let view = FileView::open(file)?;
    int_planes_of(&view, indexed_hdu(&headers.hdus, hdu_index)?, hdu_index, false, None)
}

pub fn extract_image_planes_by_index(file: &File, hdu_index: usize) -> Result<Vec<Array2<f32>>> {
    let headers = FitsHeaders::scan(file)?;
    let view = FileView::open(file)?;
    let hdu = indexed_hdu(&headers.hdus, hdu_index)?;
    if !hdu.info.has_data {
        bail!("HDU {} holds no image planes: {}", hdu_index, hdu_usability_reason(hdu));
    }
    if hdu.is_compressed {
        scaling(&hdu.header)?;
        let (data, data_start) = compressed_unit(&view, hdu)?;
        let mut planes = compressed_guard::decode_planes(&data, &hdu.header, data_start)?;
        linearise_asinh(hdu, &mut planes)?;
        return Ok(planes);
    }
    if let Some(overrun) = image_unit_overrun(hdu, view.len()) {
        return Err(overrun);
    }
    let planes = usize::try_from(hdu.plane_count).with_context(|| format!("HDU {} declares {} planes", hdu_index, hdu.plane_count))?;
    (0..planes).map(|z| decode_hdu_plane(&view, hdu, z)).collect()
}

fn image_unit_overrun(hdu: &ScannedHdu, file_len: usize) -> Option<anyhow::Error> {
    let h = &hdu.header;
    let naxis = h.get_i64("NAXIS").unwrap_or(0).clamp(0, MAX_FITS_AXES);
    let bitpix = h.get_i64("BITPIX").unwrap_or(0);
    let lengths: Vec<(i64, i64)> = (1..=naxis).map(|axis| (axis, h.get_i64(&format!("NAXIS{axis}")).unwrap_or(0))).collect();
    let needed = lengths
        .iter()
        .fold(u128::from(bitpix.unsigned_abs() / 8), |acc, &(_, len)| acc.saturating_mul(u128::try_from(len).unwrap_or(0)));
    let available = file_len.saturating_sub(hdu.info.data_start);
    if needed <= available as u128 {
        return None;
    }
    let axes: Vec<String> = lengths.iter().map(|(axis, len)| format!("NAXIS{axis}={len}")).collect();
    Some(anyhow!(
        "{}: image data exceeds file size: header declares {needed} bytes of image data ({}, BITPIX={bitpix}) but only {available} bytes follow the header",
        hdu_label(hdu),
        axes.join(" x ")
    ))
}

pub fn extract_image_plane_by_index(file: &File, hdu_index: usize, plane_index: usize) -> Result<Array2<f32>> {
    let headers = FitsHeaders::scan(file)?;
    let view = FileView::open(file)?;
    let hdu = indexed_hdu(&headers.hdus, hdu_index)?;
    if !hdu.info.has_data {
        bail!("HDU {} holds no image planes: {}", hdu_index, hdu_usability_reason(hdu));
    }
    if i64::try_from(plane_index).map_or(true, |plane| plane >= hdu.plane_count) {
        bail!(plane_out_of_range(plane_index, hdu_index, hdu.plane_count));
    }
    decode_hdu_plane(&view, hdu, plane_index)
}

pub fn extract_int_plane_at(file: &File, hdu_index: usize, plane_index: usize) -> Result<IntPlane> {
    let headers = FitsHeaders::scan(file)?;
    let view = FileView::open(file)?;
    let mut planes = int_planes_of(&view, indexed_hdu(&headers.hdus, hdu_index)?, hdu_index, false, Some(plane_index))?;
    Ok(planes.swap_remove(0))
}

pub fn extract_int_plane_by_index(file: &File, hdu_index: usize) -> Result<IntPlane> {
    FitsHeaders::scan(file)?.int_plane(file, hdu_index)
}

pub fn auto_hdu_index(file: &File) -> Result<usize> {
    FitsHeaders::scan(file)?.auto_index()
}

pub fn extract_header_by_index_merged(file: &File, hdu_index: usize) -> Result<HduHeader> {
    FitsHeaders::scan(file)?.merged_header(hdu_index)
}

fn extract_header_value(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix('\'') {
        let mut out = String::new();
        let mut chars = rest.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '\'' {
                if chars.peek() == Some(&'\'') {
                    out.push('\'');
                    chars.next();
                } else {
                    break;
                }
            } else {
                out.push(c);
            }
        }
        return out.trim_end().to_string();
    }
    match trimmed.find('/') {
        Some(pos) => trimmed[..pos].trim().to_string(),
        None => trimmed.to_string(),
    }
}

pub struct ParsedHdu {
    pub header: HduHeader,
    pub header_start: usize,
    pub data_start: usize,
    pub next_hdu_offset: usize,
}

enum HeaderCard {
    Value { key: String, value: String, quoted: bool, continues: bool },
    Continue { value: String, continues: bool },
    Commentary { key: String, text: String },
    Ignored,
}

fn card_value(raw: &str) -> (String, bool, bool) {
    let quoted = raw.trim_start().starts_with('\'');
    let value = extract_header_value(raw);
    let continues = quoted && value.ends_with('&');
    (value, quoted, continues)
}

fn parse_card(card: &[u8]) -> HeaderCard {
    let keyword = String::from_utf8_lossy(&card[..8]).trim().to_string();
    let body = String::from_utf8_lossy(&card[8..]);
    if is_commentary_key(&keyword) {
        return HeaderCard::Commentary { key: keyword, text: body.trim().to_string() };
    }
    match keyword.as_str() {
        "CONTINUE" if body.trim_start().starts_with('\'') => {
            let (value, _, continues) = card_value(&body);
            HeaderCard::Continue { value, continues }
        }
        "HIERARCH" => match body.split_once('=') {
            Some((name, raw)) if !name.trim().is_empty() => {
                let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
                let (value, quoted, continues) = card_value(raw);
                HeaderCard::Value { key: format!("HIERARCH {name}"), value, quoted, continues }
            }
            _ => HeaderCard::Ignored,
        },
        _ if body.starts_with("= ") => {
            let (value, quoted, continues) = card_value(&body[2..]);
            HeaderCard::Value { key: keyword, value, quoted, continues }
        }
        _ => HeaderCard::Ignored,
    }
}

fn refuse_compressed_bytes(head: &[u8]) -> Result<()> {
    if starts_with_gzip(head) {
        bail!(GZIP_BYTES_REFUSAL);
    }
    if starts_with_bzip2(head) {
        bail!(BZIP2_BYTES_REFUSAL);
    }
    Ok(())
}

fn refuse_compressed_file(file: &File) -> Result<()> {
    use std::io::{Read, Seek, SeekFrom};

    let mut f = file;
    f.seek(SeekFrom::Start(0)).context("seek to the start of the file failed")?;
    let mut head = Vec::with_capacity(BZIP2_HEAD_BYTES);
    f.take(BZIP2_HEAD_BYTES as u64).read_to_end(&mut head).context("reading the start of the file failed")?;
    refuse_compressed_bytes(&head)
}

pub fn parse_header_at(mmap: &[u8], offset: usize) -> Result<ParsedHdu> {
    if offset == 0 {
        refuse_compressed_bytes(mmap)?;
    }
    parse_header_blocks(mmap, offset)
}

fn parse_header_blocks(mmap: &[u8], offset: usize) -> Result<ParsedHdu> {
    let mut cards: Vec<(String, String)> = Vec::new();
    let mut index = HashMap::new();
    let mut string_keys = HashSet::new();
    let mut long_string: Option<(usize, bool)> = None;
    let mut pos = offset;
    let mut end_found = false;
    let mut blocks = 0usize;

    while !end_found {
        if blocks == MAX_HEADER_BLOCKS {
            bail!(no_end_card(offset));
        }
        blocks += 1;
        let block = pos
            .checked_add(BLOCK_SIZE)
            .and_then(|end| mmap.get(pos..end))
            .with_context(|| format!("Unexpected end of file while reading header at offset {}", offset))?;
        pos += BLOCK_SIZE;

        for card_bytes in block.chunks_exact(80) {
            if String::from_utf8_lossy(&card_bytes[..8]).trim() == "END" {
                end_found = true;
                break;
            }

            let open = long_string.take();
            match parse_card(card_bytes) {
                HeaderCard::Value { key, value, quoted, continues } => {
                    let first_of_its_key = !index.contains_key(&key);
                    long_string = continues.then_some((cards.len(), first_of_its_key));
                    if first_of_its_key {
                        if quoted {
                            string_keys.insert(key.clone());
                        }
                        index.insert(key.clone(), value.clone());
                    }
                    cards.push((key, value));
                }
                HeaderCard::Continue { value, continues } => {
                    if let Some((at, indexed)) = open {
                        if let Some((key, text)) = cards.get_mut(at) {
                            text.pop();
                            text.push_str(&value);
                            if indexed {
                                index.insert(key.clone(), text.clone());
                            }
                            long_string = open.filter(|_| continues);
                        }
                    }
                }
                HeaderCard::Commentary { key, text } => cards.push((key, text)),
                HeaderCard::Ignored => {}
            }
        }
    }

    let header = HduHeader { cards, index, string_keys: Some(string_keys) };
    let data_start = pos;
    let next_hdu_offset = header
        .checked_padded_data_bytes()
        .and_then(|padded| data_start.checked_add(padded).context("data unit end overflows"))
        .with_context(|| format!("Invalid data unit size in the header at offset {}", offset))?;

    Ok(ParsedHdu {
        header,
        header_start: offset,
        data_start,
        next_hdu_offset,
    })
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct HduInfo {
    pub index: usize,
    pub extname: Option<String>,
    pub extver: Option<i64>,
    pub naxis: i64,
    pub naxis1: i64,
    pub naxis2: i64,
    pub naxis3: i64,
    pub naxis4: i64,
    pub bitpix: i64,
    pub has_data: bool,
    #[serde(skip)]
    pub header_start: usize,
    #[serde(skip)]
    pub data_start: usize,
}

struct ScannedHdu {
    info: HduInfo,
    header: HduHeader,
    is_compressed: bool,
    is_image_hdu: bool,
    plane_count: i64,
    is_single_plane_image: bool,
}

fn declared_plane_count_with_prefix(header: &HduHeader, naxis: i64, prefix: &str) -> i64 {
    (3..=naxis.clamp(0, MAX_FITS_AXES))
        .map(|axis| header.get_i64(&format!("{prefix}NAXIS{axis}")).unwrap_or(1))
        .fold(1i64, |acc, len| acc.saturating_mul(len))
}

fn declared_plane_count(header: &HduHeader, naxis: i64) -> i64 {
    declared_plane_count_with_prefix(header, naxis, "")
}

fn build_scanned_hdu(parsed: ParsedHdu, idx: usize) -> ScannedHdu {
    let h = &parsed.header;

    let extname = h.get("EXTNAME").map(|s| s.to_string());
    let extver = h.get_i64("EXTVER");
    let is_image_hdu = h
        .get("XTENSION")
        .is_none_or(|x| x.trim().eq_ignore_ascii_case("IMAGE"));
    let is_compressed = compress::is_compressed_image_hdu(h);

    // A compressed-image BINTABLE describes its decompressed image in ZNAXIS/ZNAXISn/ZBITPIX; NAXIS/NAXISn/BITPIX describe the table storage.
    let (naxis, naxis1, naxis2, naxis3, naxis4, bitpix, plane_count) = if is_compressed {
        let shape = compress::read_compressed_shape(h);
        let planes = declared_plane_count_with_prefix(h, shape.znaxis, "Z");
        let naxis3 = if shape.znaxis == 3 { shape.znaxis3 } else { 0 };
        let naxis4 = if shape.znaxis >= 4 { h.get_i64("ZNAXIS4").unwrap_or(0) } else { 0 };
        (shape.znaxis, shape.znaxis1, shape.znaxis2, naxis3, naxis4, shape.zbitpix, planes)
    } else {
        let naxis = h.get_i64("NAXIS").unwrap_or(0);
        let naxis1 = h.get_i64("NAXIS1").unwrap_or(0);
        let naxis2 = h.get_i64("NAXIS2").unwrap_or(0);
        let naxis3 = h.get_i64("NAXIS3").unwrap_or(0);
        let naxis4 = h.get_i64("NAXIS4").unwrap_or(0);
        let bitpix = h.get_i64("BITPIX").unwrap_or(0);
        (naxis, naxis1, naxis2, naxis3, naxis4, bitpix, declared_plane_count(h, naxis))
    };

    let decodable = if is_compressed { naxis <= 3 } else { is_image_hdu };
    let has_data = decodable && naxis >= 2 && naxis1 > 1 && naxis2 > 1 && plane_count >= 1;
    let is_single_plane_image = has_data && plane_count == 1;

    ScannedHdu {
        info: HduInfo {
            index: idx,
            extname,
            extver,
            naxis,
            naxis1,
            naxis2,
            naxis3,
            naxis4,
            bitpix,
            has_data,
            header_start: parsed.header_start,
            data_start: parsed.data_start,
        },
        header: parsed.header,
        is_compressed,
        is_image_hdu,
        plane_count,
        is_single_plane_image,
    }
}

fn no_end_card(offset: usize) -> String {
    format!(
        "the header at offset {offset} has no END card in its first {MAX_HEADER_BLOCKS} blocks: not a FITS header, or a damaged file"
    )
}

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
struct NotAnHduStart {
    message: String,
    padding: bool,
}

fn check_hdu_start(head: &[u8], offset: usize) -> std::result::Result<(), NotAnHduStart> {
    let signature = if offset == 0 { PRIMARY_SIGNATURE } else { EXTENSION_SIGNATURE };
    if head.starts_with(signature) {
        return Ok(());
    }
    let keyword: String = head
        .iter()
        .take(8)
        .map(|&b| if b.is_ascii_graphic() || b == b' ' { b as char } else { '.' })
        .collect();
    let keyword = keyword.trim_end();
    let message = if offset == 0 {
        format!("not a FITS file: the first card starts with '{keyword}', a FITS file starts with SIMPLE")
    } else {
        format!("the bytes at offset {offset} do not start a FITS extension (first keyword '{keyword}')")
    };
    Err(NotAnHduStart { message, padding: offset > 0 && head.iter().all(|&b| b == 0 || b == b' ') })
}

pub(crate) struct HduWalk {
    pub hdus: Vec<ParsedHdu>,
    pub stopped: Option<String>,
}

fn walk(len: usize, mut header_at: impl FnMut(usize) -> Result<ParsedHdu>) -> Result<HduWalk> {
    let mut hdus: Vec<ParsedHdu> = Vec::new();
    let mut stopped = None;
    let mut offset: usize = 0;

    while offset < len {
        if len - offset < BLOCK_SIZE {
            if hdus.is_empty() {
                bail!("FITS file too small to contain a valid header");
            }
            break;
        }
        match header_at(offset) {
            Ok(parsed) => {
                offset = parsed.next_hdu_offset;
                hdus.push(parsed);
            }
            Err(error) if hdus.is_empty() => return Err(error),
            Err(error) => {
                let padding = error.downcast_ref::<NotAnHduStart>().is_some_and(|start| start.padding);
                if !padding {
                    stopped = Some(format!(
                        "the HDU list stops at offset {offset}, after HDU {}: {error:#}; the rest of the file was not read",
                        hdus.len() - 1
                    ));
                }
                break;
            }
        }
    }

    Ok(HduWalk { hdus, stopped })
}

pub(crate) fn walk_hdus(bytes: &[u8]) -> Result<HduWalk> {
    if bytes.is_empty() {
        bail!(EMPTY_FILE);
    }
    refuse_compressed_bytes(bytes)?;
    walk(bytes.len(), |offset| {
        check_hdu_start(&bytes[offset..offset + BLOCK_SIZE], offset)?;
        parse_header_blocks(bytes, offset)
    })
}

pub(crate) fn walk_file_hdus(file: &File) -> Result<HduWalk> {
    use std::io::{Seek, SeekFrom};

    let len = file.metadata().context("stat failed")?.len() as usize;
    if len == 0 {
        bail!(EMPTY_FILE);
    }
    refuse_compressed_file(file)?;
    let mut reader = std::io::BufReader::with_capacity(HEADER_READ_AHEAD, file);
    reader.seek(SeekFrom::Start(0)).context("seek to the start of the file failed")?;
    let mut position: usize = 0;
    walk(len, |offset| {
        let step = i64::try_from(offset)
            .ok()
            .zip(i64::try_from(position).ok())
            .map(|(to, from)| to - from)
            .with_context(|| format!("header offset {offset} is out of range"))?;
        reader
            .seek_relative(step)
            .with_context(|| format!("seek to header at offset {offset} failed"))?;
        let parsed = read_header_stream(&mut reader, offset)?;
        position = parsed.data_start;
        Ok(parsed)
    })
}

fn read_header_stream(reader: &mut impl std::io::Read, offset: usize) -> Result<ParsedHdu> {
    let mut buf: Vec<u8> = Vec::with_capacity(BLOCK_SIZE);
    'blocks: loop {
        if buf.len() >= MAX_HEADER_BLOCKS * BLOCK_SIZE {
            bail!(no_end_card(offset));
        }
        let start = buf.len();
        buf.resize(start + BLOCK_SIZE, 0);
        reader.read_exact(&mut buf[start..]).with_context(|| {
            format!("Unexpected end of file while reading header at offset {offset}")
        })?;
        #[cfg(test)]
        HEADER_BYTES_READ.with(|count| count.set(count.get() + BLOCK_SIZE));
        if start == 0 {
            check_hdu_start(&buf, offset)?;
        }
        for card in buf[start..].chunks_exact(80) {
            if String::from_utf8_lossy(&card[0..8]).trim() == "END" {
                break 'blocks;
            }
        }
    }

    let parsed = parse_header_blocks(&buf, 0)?;
    let shift = |relative: usize| {
        offset
            .checked_add(relative)
            .with_context(|| format!("HDU offsets overflow in the header at offset {offset}"))
    };
    Ok(ParsedHdu {
        data_start: shift(parsed.data_start)?,
        next_hdu_offset: shift(parsed.next_hdu_offset)?,
        header: parsed.header,
        header_start: offset,
    })
}

pub(crate) fn read_header_blocks(file: &File, offset: usize) -> Result<ParsedHdu> {
    use std::io::{Seek, SeekFrom};

    if offset == 0 {
        refuse_compressed_file(file)?;
    }
    let mut f = file;
    f.seek(SeekFrom::Start(offset as u64))
        .with_context(|| format!("seek to header at offset {offset} failed"))?;
    read_header_stream(&mut f, offset)
}

pub struct FitsHeaders {
    hdus: Vec<ScannedHdu>,
    walk_warning: Option<String>,
}

impl FitsHeaders {
    pub fn scan(file: &File) -> Result<Self> {
        #[cfg(test)]
        HEADER_WALKS.with(|count| count.set(count.get() + 1));
        Ok(Self::from_walk(walk_file_hdus(file)?))
    }

    fn from_walk(walk: HduWalk) -> Self {
        let hdus = walk
            .hdus
            .into_iter()
            .enumerate()
            .map(|(index, parsed)| build_scanned_hdu(parsed, index))
            .collect();
        Self { hdus, walk_warning: walk.stopped }
    }

    pub fn extensions(&self) -> Vec<HduInfo> {
        self.hdus.iter().map(|hdu| hdu.info.clone()).collect()
    }

    pub fn walk_warning(&self) -> Option<&str> {
        self.walk_warning.as_deref()
    }

    pub fn header(&self, hdu_index: usize) -> Result<&HduHeader> {
        Ok(&indexed_hdu(&self.hdus, hdu_index)?.header)
    }

    pub fn merged_header(&self, hdu_index: usize) -> Result<HduHeader> {
        indexed_hdu(&self.hdus, hdu_index)?;
        Ok(build_merged_header(&self.hdus, hdu_index))
    }

    pub fn auto_index(&self) -> Result<usize> {
        if self.hdus.is_empty() {
            bail!("No HDUs found in FITS file");
        }
        select_auto_image_hdu(&self.hdus)
    }

    pub fn image(&self, file: &File, hdu_index: usize) -> Result<MmapImageResult> {
        self.image_with_mode(file, hdu_index, io_mode())
    }

    fn image_with_mode(&self, file: &File, hdu_index: usize, mode: IoMode) -> Result<MmapImageResult> {
        let hdus = &self.hdus;
        let hdu = indexed_hdu(hdus, hdu_index)?;
        if !hdu.info.has_data {
            bail!(
                "HDU {} cannot be loaded as a 2D image: {}",
                hdu_index,
                hdu_usability_reason(hdu)
            );
        }

        let view = FileView::open_with_mode(file, mode)?;
        let image = decode_hdu_plane(&view, hdu, 0)?;
        let header = build_merged_header(hdus, hdu_index);

        let base_extension = hdu.info.extname.clone().or_else(|| Some(format!("HDU {}", hdu_index)));
        let selected_extension = if hdu.plane_count > 1 {
            base_extension.map(|name| format!("{} (plane 1 of {})", name.trim(), hdu.plane_count))
        } else if hdu_index > 0 {
            base_extension
        } else {
            None
        };

        Ok(MmapImageResult {
            header,
            image,
            selected_extension,
            extensions: self.extensions(),
        })
    }

    pub fn int_plane(&self, file: &File, hdu_index: usize) -> Result<IntPlane> {
        let view = FileView::open(file)?;
        let mut planes = int_planes_of(&view, indexed_hdu(&self.hdus, hdu_index)?, hdu_index, true, None)?;
        Ok(planes.swap_remove(0))
    }
}

#[cfg(test)]
fn scan_all_hdus(mmap: &[u8]) -> Result<Vec<ScannedHdu>> {
    Ok(FitsHeaders::from_walk(walk_hdus(mmap)?).hdus)
}

#[cfg(test)]
fn scan_hdu_headers(file: &File) -> Result<Vec<ScannedHdu>> {
    Ok(FitsHeaders::scan(file)?.hdus)
}

fn select_best_image_hdu(hdus: &[ScannedHdu]) -> Option<usize> {
    if hdus.len() == 1 && hdus[0].is_single_plane_image {
        return Some(0);
    }

    for (i, hdu) in hdus.iter().enumerate() {
        if let Some(ref name) = hdu.info.extname {
            if name.eq_ignore_ascii_case("SCI") && hdu.is_single_plane_image {
                return Some(i);
            }
        }
    }

    if is_image_with_product_planes(hdus) {
        return Some(0);
    }

    for (i, hdu) in hdus.iter().enumerate() {
        if i == 0 {
            continue;
        }
        if hdu.is_single_plane_image {
            return Some(i);
        }
    }

    if hdus.first().map(|h| h.is_single_plane_image).unwrap_or(false) {
        return Some(0);
    }

    None
}

fn is_image_with_product_planes(hdus: &[ScannedHdu]) -> bool {
    let Some((primary, extensions)) = hdus.split_first() else {
        return false;
    };
    let images: Vec<&ScannedHdu> = extensions.iter().filter(|hdu| hdu.is_single_plane_image).collect();
    primary.is_single_plane_image
        && !images.is_empty()
        && images.iter().all(|hdu| {
            hdu.info.extname.as_deref().is_some_and(|name| {
                [PRODUCT_ERROR_EXTNAME, PRODUCT_WEIGHT_EXTNAME].iter().any(|plane| name.trim().eq_ignore_ascii_case(plane))
            })
        })
}

fn select_auto_image_hdu(hdus: &[ScannedHdu]) -> Result<usize> {
    let has_2d_science = hdus.iter().any(|hdu| hdu.is_single_plane_image && is_science_extension(hdu));
    if !has_2d_science {
        if let Some(band_cube) = (0..hdus.len()).find(|&i| is_band_cube(hdus, i)) {
            return Ok(band_cube);
        }
    }
    let selected = select_best_image_hdu(hdus).with_context(|| no_image_hdu_error(hdus))?;
    if let Some(rgb) = select_rgb_cube_hdu(hdus).and_then(|i| hdus.get(i)) {
        let plane_hint = if rgb.is_compressed {
            String::new()
        } else {
            format!(
                "; one plane of the cube opens with #hdu={}&plane=<n> (n from 0 to {})",
                rgb.info.index,
                rgb.info.naxis3 - 1
            )
        };
        bail!(
            "{} holds an RGB colour cube, so this file opens as a colour composite and has no single mono image; {} is a separate plane, open it explicitly with #hdu={}{}",
            hdu_label(rgb),
            hdu_label(&hdus[selected]),
            selected,
            plane_hint
        );
    }
    Ok(selected)
}

fn xtension_label(header: &HduHeader) -> &str {
    header
        .get("XTENSION")
        .map(|x| x.trim())
        .filter(|x| !x.is_empty())
        .unwrap_or("PRIMARY")
}

fn shape_label(hdu: &ScannedHdu) -> String {
    let prefix = if hdu.is_compressed { "Z" } else { "" };
    let naxis = hdu.info.naxis;
    if naxis <= 0 {
        return format!("{prefix}NAXIS=0");
    }
    let dims: Vec<String> = (1..=naxis.clamp(1, MAX_FITS_AXES))
        .map(|axis| {
            hdu.header
                .get_i64(&format!("{prefix}NAXIS{axis}"))
                .unwrap_or(0)
                .to_string()
        })
        .collect();
    format!("{prefix}NAXIS={naxis} [{}]", dims.join("x"))
}

pub const ONE_D_ARRAY_VERDICT: &str = "1D array, not an image";

fn hdu_usability_reason(hdu: &ScannedHdu) -> String {
    if hdu.is_single_plane_image {
        return "loadable 2D image".to_string();
    }
    if !hdu.is_image_hdu && !hdu.is_compressed {
        return format!("{} extension, holds no image pixels", xtension_label(&hdu.header));
    }
    if hdu.info.naxis <= 0 {
        return "header only, no pixel data".to_string();
    }
    if hdu.info.naxis == 1 {
        return ONE_D_ARRAY_VERDICT.to_string();
    }
    if hdu.plane_count > 1 {
        return format!(
            "{}D cube of {} planes, not a single 2D image",
            hdu.info.naxis, hdu.plane_count
        );
    }
    if hdu.plane_count <= 0 {
        return "declared axis of length zero, no pixel data".to_string();
    }
    if hdu.is_compressed && hdu.info.naxis > 3 {
        return format!(
            "compressed {}D block, only 2D and 3D compressed images are supported",
            hdu.info.naxis
        );
    }
    format!(
        "degenerate image dimensions {}x{}",
        hdu.info.naxis1, hdu.info.naxis2
    )
}

fn hdu_label(hdu: &ScannedHdu) -> String {
    let name = hdu
        .info
        .extname
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(|n| n.to_string())
        .unwrap_or_else(|| xtension_label(&hdu.header).to_string());
    format!("HDU {} ({})", hdu.info.index, name)
}

fn most_image_like_hdu(hdus: &[ScannedHdu]) -> Option<&ScannedHdu> {
    let rank = |hdu: &ScannedHdu| {
        (
            u8::from((hdu.is_image_hdu || hdu.is_compressed) && hdu.info.naxis >= 2),
            u8::from(
                hdu.info
                    .extname
                    .as_deref()
                    .is_some_and(|n| n.trim().eq_ignore_ascii_case("SCI")),
            ),
            hdu.info.naxis1.saturating_mul(hdu.info.naxis2),
        )
    };
    hdus.iter()
        .filter(|hdu| hdu.info.naxis > 0)
        .fold(None, |best: Option<&ScannedHdu>, hdu| match best {
            Some(current) if rank(current) >= rank(hdu) => Some(current),
            _ => Some(hdu),
        })
        .or_else(|| hdus.first())
}

const MAX_INVENTORY_ENTRIES: usize = 12;

fn no_image_hdu_error(hdus: &[ScannedHdu]) -> String {
    let mut entries: Vec<String> = hdus
        .iter()
        .take(MAX_INVENTORY_ENTRIES)
        .map(|hdu| {
            format!(
                "[{}] EXTNAME={} XTENSION={} {} -- {}",
                hdu.info.index,
                hdu.info
                    .extname
                    .as_deref()
                    .map(str::trim)
                    .filter(|n| !n.is_empty())
                    .unwrap_or("(none)"),
                xtension_label(&hdu.header),
                shape_label(hdu),
                hdu_usability_reason(hdu),
            )
        })
        .collect();
    if hdus.len() > MAX_INVENTORY_ENTRIES {
        entries.push(format!("... {} more HDUs", hdus.len() - MAX_INVENTORY_ENTRIES));
    }
    let verdict = match most_image_like_hdu(hdus) {
        Some(hdu) => format!("{}: {}; ", hdu_label(hdu), hdu_usability_reason(hdu)),
        None => String::new(),
    };
    format!(
        "{verdict}no HDU in this file holds a 2D image. HDUs: {}",
        entries.join("; ")
    )
}

const COLOUR_AXIS_NAMES: [&str; 3] = ["RGB", "COLOR", "COLOUR"];

const NON_COLOUR_AXIS_TYPES: [&str; 12] = [
    "WAVE", "AWAV", "FREQ", "VELO", "VRAD", "VOPT", "ENER", "WAVN", "ZOPT", "BETA", "STOKES",
    "TIME",
];

fn normalised_card(value: &str) -> String {
    value.trim().trim_matches('\'').trim().to_ascii_uppercase()
}

fn is_colour_marker(value: &str) -> bool {
    let normalised = normalised_card(value);
    COLOUR_AXIS_NAMES.contains(&normalised.as_str())
}

fn is_non_colour_axis_type(value: &str) -> bool {
    let normalised = normalised_card(value);
    let head = normalised.split('-').next().unwrap_or("");
    NON_COLOUR_AXIS_TYPES.contains(&head)
}

fn has_rgb_marker(hdu: &ScannedHdu) -> bool {
    hdu.header.get("CTYPE3").is_some_and(is_colour_marker)
        || hdu.info.extname.as_deref().is_some_and(is_colour_marker)
}

fn third_axis_is_not_colour(hdu: &ScannedHdu) -> bool {
    let h = &hdu.header;
    h.get("CTYPE3").is_some_and(is_non_colour_axis_type)
        || h.get("CUNIT3").is_some_and(|u| !normalised_card(u).is_empty())
        || (h.get_f64("CRVAL3").is_some() && h.get_f64("CDELT3").is_some())
}

fn has_rgb_cube_shape(hdu: &ScannedHdu) -> bool {
    (hdu.is_image_hdu || hdu.is_compressed)
        && hdu.info.naxis == 3
        && (3..=4).contains(&hdu.info.naxis3)
        && hdu.info.naxis1 > 1
        && hdu.info.naxis2 > 1
}

fn is_science_extension(hdu: &ScannedHdu) -> bool {
    hdu.info
        .extname
        .as_deref()
        .is_some_and(|n| n.trim().eq_ignore_ascii_case("SCI"))
}

fn select_rgb_cube_hdu(hdus: &[ScannedHdu]) -> Option<usize> {
    if let Some(marked) = hdus
        .iter()
        .position(|hdu| has_rgb_cube_shape(hdu) && has_rgb_marker(hdu) && !is_band_cube(hdus, hdu.info.index))
    {
        return Some(marked);
    }
    let has_2d_science = hdus.iter().any(|hdu| hdu.is_single_plane_image && is_science_extension(hdu));
    if has_2d_science {
        return None;
    }
    let has_2d_image = hdus.iter().any(|hdu| hdu.is_single_plane_image);
    hdus.iter().position(|hdu| {
        has_rgb_cube_shape(hdu)
            && !third_axis_is_not_colour(hdu)
            && !is_band_cube(hdus, hdu.info.index)
            && (!has_2d_image || hdu.info.index == 0)
    })
}

fn is_band_cube(hdus: &[ScannedHdu], index: usize) -> bool {
    let hdu = &hdus[index];
    (hdu.is_image_hdu || hdu.is_compressed)
        && hdu.info.naxis == 3
        && hdu.info.naxis1 > 1
        && hdu.info.naxis2 > 1
        && hdu.info.naxis3 >= 2
        && usize::try_from(hdu.info.naxis3)
            .is_ok_and(|planes| !band_labels(&build_merged_header(hdus, index), planes).is_empty())
}

fn image_view_header(hdu: &ScannedHdu) -> HduHeader {
    let mut header = hdu.header.clone();
    if !hdu.is_compressed {
        return header;
    }
    let storage_axes = hdu.header.get_i64("NAXIS").unwrap_or(0).clamp(0, MAX_FITS_AXES);
    let image_axes = hdu.info.naxis.clamp(0, MAX_FITS_AXES);
    header.set("BITPIX", hdu.info.bitpix.to_string());
    header.set("NAXIS", image_axes.to_string());
    for axis in 1..=storage_axes.max(image_axes) {
        let key = format!("NAXIS{axis}");
        match hdu.header.get(&format!("ZNAXIS{axis}")).filter(|_| axis <= image_axes) {
            Some(len) => header.set(&key, len.trim().to_string()),
            None => header.remove(&key),
        }
    }
    header
}

fn build_merged_header(hdus: &[ScannedHdu], selected_idx: usize) -> HduHeader {
    let selected = image_view_header(&hdus[selected_idx]);
    let mut merged = if selected_idx == 0 || hdus.len() == 1 {
        selected
    } else {
        hdus[0].header.merge_with(&selected)
    };
    if let Some(scale) = asinh_scale(&hdus[selected_idx].header) {
        mark_linearised(&mut merged, &scale);
    }
    merged
}

fn linearise_asinh(hdu: &ScannedHdu, planes: &mut [Array2<f32>]) -> Result<()> {
    if let Some(reason) = asinh_refusal(&hdu.header) {
        bail!("HDU {}: {}", hdu.info.index, reason);
    }
    if let Some(scale) = asinh_scale(&hdu.header) {
        for plane in planes {
            linearise_plane(plane, &scale);
        }
    }
    Ok(())
}

fn extract_image_from_hdu(view: &FileView, hdu: &ScannedHdu) -> Result<Array2<f32>> {
    if !hdu.is_single_plane_image {
        bail!(
            "HDU {} cannot be loaded as a 2D image: {}",
            hdu.info.index,
            hdu_usability_reason(hdu)
        );
    }
    decode_hdu_plane(view, hdu, 0)
}

fn decode_hdu_plane(view: &FileView, hdu: &ScannedHdu, plane_index: usize) -> Result<Array2<f32>> {
    if hdu.is_compressed {
        scaling(&hdu.header)?;
        let (data, data_start) = compressed_unit(view, hdu)?;
        let mut plane = compressed_guard::decode_plane(&data, &hdu.header, data_start, plane_index, hdu.info.index)?;
        linearise_asinh(hdu, std::slice::from_mut(&mut plane))?;
        return Ok(plane);
    }

    let h = &hdu.header;
    let naxis1_i = h.get_i64("NAXIS1").unwrap_or(0);
    let naxis2_i = h.get_i64("NAXIS2").unwrap_or(0);
    if naxis1_i <= 0 || naxis2_i <= 0 {
        bail!("Invalid image dimensions NAXIS1={}, NAXIS2={}", naxis1_i, naxis2_i);
    }
    let naxis1 = naxis1_i as usize;
    let naxis2 = naxis2_i as usize;
    let bitpix = h.get_i64("BITPIX").context("Missing BITPIX")?;
    let bytes_per_pixel = (bitpix.unsigned_abs() / 8) as usize;
    if bytes_per_pixel == 0 {
        bail!("Unsupported BITPIX={}", bitpix);
    }
    let slice_bytes = naxis1
        .checked_mul(naxis2)
        .and_then(|v| v.checked_mul(bytes_per_pixel))
        .context("Image size overflow")?;

    let plane_offset = slice_bytes
        .checked_mul(plane_index)
        .context("Plane offset overflow")?;
    let data_begin = hdu
        .info
        .data_start
        .checked_add(plane_offset)
        .context("Plane start overflow")?;
    let data_end = data_begin
        .checked_add(slice_bytes)
        .context("Image data end overflow")?;
    if data_end > view.len() {
        return Err(image_unit_overrun(hdu, view.len())
            .unwrap_or_else(|| anyhow!("{}: image data exceeds file size", hdu_label(hdu))));
    }

    let (bzero, bscale) = scaling(h)?;
    let raw = view.range(data_begin..data_end)?;
    let pixels = decode_pixels_blank(&raw, bitpix, bscale, bzero, blank_value(h));
    let mut image = Array2::from_shape_vec((naxis2, naxis1), pixels)
        .context("Failed to reshape image pixels")?;
    linearise_asinh(hdu, std::slice::from_mut(&mut image))?;

    Ok(image)
}

pub struct MmapImageResult {
    pub header: HduHeader,
    pub image: Array2<f32>,
    pub selected_extension: Option<String>,
    pub extensions: Vec<HduInfo>,
}

pub struct MmapRgbResult {
    pub header: HduHeader,
    pub r: Array2<f32>,
    pub g: Array2<f32>,
    pub b: Array2<f32>,
}

pub fn extract_image_mmap(file: &File) -> Result<MmapImageResult> {
    let headers = FitsHeaders::scan(file)?;
    let hdus = &headers.hdus;

    if hdus.is_empty() {
        bail!("No HDUs found in FITS file");
    }

    let selected_idx = select_auto_image_hdu(hdus)?;
    let band_cube = is_band_cube(hdus, selected_idx);

    let view = FileView::open(file)?;
    let image = if band_cube {
        decode_hdu_plane(&view, &hdus[selected_idx], 0)?
    } else {
        extract_image_from_hdu(&view, &hdus[selected_idx])?
    };
    let header = build_merged_header(hdus, selected_idx);

    let selected_extension = if band_cube {
        let name = hdus[selected_idx].info.extname.clone().unwrap_or_else(|| format!("HDU {}", selected_idx));
        Some(format!("{} (plane 1 of {})", name.trim(), hdus[selected_idx].plane_count))
    } else if selected_idx > 0 {
        hdus[selected_idx].info.extname.clone()
            .or_else(|| Some(format!("HDU {}", selected_idx)))
    } else {
        None
    };

    Ok(MmapImageResult {
        header,
        image,
        selected_extension,
        extensions: headers.extensions(),
    })
}

pub fn extract_header_mmap(file: &File) -> Result<HduHeader> {
    let headers = FitsHeaders::scan(file)?;
    let hdus = &headers.hdus;

    if hdus.is_empty() {
        bail!("No HDUs found in FITS file");
    }

    let selected_idx = match select_rgb_cube_hdu(hdus) {
        Some(rgb) => rgb,
        None => select_auto_image_hdu(hdus)?,
    };

    Ok(build_merged_header(hdus, selected_idx))
}

pub fn extract_image_mmap_by_index(file: &File, hdu_index: usize) -> Result<MmapImageResult> {
    FitsHeaders::scan(file)?.image(file, hdu_index)
}

pub fn extract_image_by_index_with_mode(file: &File, hdu_index: usize, mode: IoMode) -> Result<MmapImageResult> {
    FitsHeaders::scan(file)?.image_with_mode(file, hdu_index, mode)
}

pub fn try_extract_rgb_mmap(file: &File) -> Result<Option<MmapRgbResult>> {
    let headers = FitsHeaders::scan(file)?;
    let hdus = &headers.hdus;

    if hdus.is_empty() {
        bail!("No HDUs found in FITS file");
    }

    let Some(hdu) = select_rgb_cube_hdu(hdus).and_then(|i| hdus.get(i)) else {
        return Ok(None);
    };

    let view = FileView::open(file)?;
    let (r, g, b) = if hdu.is_compressed {
        scaling(&hdu.header)?;
        let (data, data_start) = compressed_unit(&view, hdu)?;
        let mut planes = compressed_guard::decode_planes(&data, &hdu.header, data_start)?;
        linearise_asinh(hdu, &mut planes)?;
        if planes.len() < 3 {
            bail!("Compressed RGB HDU decoded {} planes, expected at least 3", planes.len());
        }
        let b = planes.swap_remove(2);
        let g = planes.swap_remove(1);
        let r = planes.swap_remove(0);
        (r, g, b)
    } else {
        (
            decode_hdu_plane(&view, hdu, 0).context("Failed to decode the R channel")?,
            decode_hdu_plane(&view, hdu, 1).context("Failed to decode the G channel")?,
            decode_hdu_plane(&view, hdu, 2).context("Failed to decode the B channel")?,
        )
    };

    Ok(Some(MmapRgbResult {
        header: build_merged_header(hdus, hdu.info.index),
        r,
        g,
        b,
    }))
}

pub fn list_extensions(file: &File) -> Result<Vec<HduInfo>> {
    Ok(FitsHeaders::scan(file)?.extensions())
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct ExtensionList {
    pub extensions: Vec<HduInfo>,
    pub walk_warning: Option<String>,
}

pub fn list_extensions_with_warning(file: &File) -> Result<ExtensionList> {
    let headers = FitsHeaders::scan(file)?;
    Ok(ExtensionList {
        extensions: headers.extensions(),
        walk_warning: headers.walk_warning().map(str::to_string),
    })
}

pub fn extract_header_by_index(file: &File, hdu_index: usize) -> Result<HduHeader> {
    FitsHeaders::scan(file)?.header(hdu_index).cloned()
}

pub fn load_fits_image(path: &str) -> Result<Array2<f32>> {
    let r = ImageRef::parse(path);
    let (readable, _decompressed) = resolve_gzip(std::path::Path::new(&r.path))?;
    let file = File::open(&readable)
        .with_context(|| format!("Failed to open {}", r.path))?;
    let result = match &r.plane {
        PlaneSelector::Auto => extract_image_mmap(&file),
        PlaneSelector::Hdu(n) => extract_image_mmap_by_index(&file, *n),
        PlaneSelector::Array(_) => bail!("FITS files have no ASDF arrays; use #hdu=<n>: {}", path),
    }
    .with_context(|| format!("Failed to load {}", path))?;
    Ok(result.image)
}

pub fn read_primary_header(path: &str) -> Result<HduHeader> {
    if let Some(mut stream) = decompressed_stream(std::path::Path::new(path))? {
        return Ok(read_header_stream(&mut stream, 0)?.header);
    }
    let file = File::open(path)
        .with_context(|| format!("Failed to open {}", path))?;
    Ok(read_header_blocks(&file, 0)?.header)
}

#[cfg(any(test, feature = "test-support"))]
pub mod test_fixtures {
    use std::io::Write;

    use crate::types::constants::BLOCK_SIZE;

    pub enum HduData {
        F32(Vec<f32>),
        I32(Vec<i32>),
        I16(Vec<i16>),
    }

    pub struct TestHdu {
        pub extname: Option<&'static str>,
        pub extver: Option<i64>,
        pub cols: usize,
        pub rows: usize,
        pub data: HduData,
        pub extra_cards: Vec<(&'static str, String)>,
    }

    fn card(key: &str, value: &str) -> Vec<u8> {
        let mut bytes = format!("{key:<8}= {value}").into_bytes();
        bytes.resize(80, b' ');
        bytes
    }

    fn header_block(cards: &[(&str, String)]) -> Vec<u8> {
        let mut out = Vec::new();
        for (k, v) in cards {
            out.extend_from_slice(&card(k, v));
        }
        let mut end = b"END".to_vec();
        end.resize(80, b' ');
        out.extend_from_slice(&end);
        while out.len() % BLOCK_SIZE != 0 {
            out.push(b' ');
        }
        out
    }

    fn pad(mut out: Vec<u8>) -> Vec<u8> {
        while out.len() % BLOCK_SIZE != 0 {
            out.push(0);
        }
        out
    }

    pub fn write_raw_hdus(path: &std::path::Path, hdus: &[(Vec<(&'static str, String)>, Vec<u8>)]) {
        let mut buf = Vec::new();
        for (cards, data) in hdus {
            buf.extend_from_slice(&header_block(cards));
            buf.extend_from_slice(&pad(data.clone()));
        }
        std::fs::File::create(path).unwrap().write_all(&buf).unwrap();
    }

    pub fn empty_primary_cards() -> Vec<(&'static str, String)> {
        vec![
            ("SIMPLE", "T".into()),
            ("BITPIX", "8".into()),
            ("NAXIS", "0".into()),
            ("EXTEND", "T".into()),
        ]
    }

    pub fn cube_hdu(
        extname: &'static str,
        cols: usize,
        rows: usize,
        planes: usize,
        extra: &[(&'static str, String)],
    ) -> (Vec<(&'static str, String)>, Vec<u8>) {
        let mut cards: Vec<(&'static str, String)> = vec![
            ("XTENSION", "'IMAGE   '".into()),
            ("BITPIX", "-32".into()),
            ("NAXIS", "3".into()),
            ("NAXIS1", cols.to_string()),
            ("NAXIS2", rows.to_string()),
            ("NAXIS3", planes.to_string()),
            ("PCOUNT", "0".into()),
            ("GCOUNT", "1".into()),
            ("EXTNAME", format!("'{extname:<8}'")),
        ];
        cards.extend(extra.iter().cloned());
        let data: Vec<u8> = (0..cols * rows * planes)
            .flat_map(|i| (i as f32).to_be_bytes())
            .collect();
        (cards, data)
    }

    pub fn plane_hdu(
        extname: &'static str,
        cols: usize,
        rows: usize,
    ) -> (Vec<(&'static str, String)>, Vec<u8>) {
        let cards: Vec<(&'static str, String)> = vec![
            ("XTENSION", "'IMAGE   '".into()),
            ("BITPIX", "-32".into()),
            ("NAXIS", "2".into()),
            ("NAXIS1", cols.to_string()),
            ("NAXIS2", rows.to_string()),
            ("PCOUNT", "0".into()),
            ("GCOUNT", "1".into()),
            ("EXTNAME", format!("'{extname:<8}'")),
        ];
        let data: Vec<u8> = (0..cols * rows).flat_map(|i| (i as f32).to_be_bytes()).collect();
        (cards, data)
    }

    pub fn write_test_mef(path: &std::path::Path, primary_cards: &[(&str, String)], hdus: &[TestHdu]) {
        let mut buf = Vec::new();
        let mut primary: Vec<(&str, String)> = vec![
            ("SIMPLE", "T".into()),
            ("BITPIX", "8".into()),
            ("NAXIS", "0".into()),
            ("EXTEND", "T".into()),
        ];
        primary.extend(primary_cards.iter().cloned());
        buf.extend_from_slice(&header_block(&primary));
        for hdu in hdus {
            let (bitpix, data) = match &hdu.data {
                HduData::F32(v) => ("-32", v.iter().flat_map(|x| x.to_be_bytes()).collect::<Vec<u8>>()),
                HduData::I32(v) => ("32", v.iter().flat_map(|x| x.to_be_bytes()).collect()),
                HduData::I16(v) => ("16", v.iter().flat_map(|x| x.to_be_bytes()).collect()),
            };
            let mut cards: Vec<(&str, String)> = vec![
                ("XTENSION", "'IMAGE   '".into()),
                ("BITPIX", bitpix.into()),
                ("NAXIS", "2".into()),
                ("NAXIS1", hdu.cols.to_string()),
                ("NAXIS2", hdu.rows.to_string()),
                ("PCOUNT", "0".into()),
                ("GCOUNT", "1".into()),
            ];
            if let Some(n) = hdu.extname {
                cards.push(("EXTNAME", format!("'{n:<8}'")));
            }
            if let Some(v) = hdu.extver {
                cards.push(("EXTVER", v.to_string()));
            }
            cards.extend(hdu.extra_cards.iter().cloned());
            buf.extend_from_slice(&header_block(&cards));
            buf.extend_from_slice(&pad(data));
        }
        std::fs::File::create(path).unwrap().write_all(&buf).unwrap();
    }

    pub fn ramp_f32(cols: usize, rows: usize) -> Vec<f32> {
        (0..cols * rows).map(|i| i as f32).collect()
    }

    pub fn sci_err_dq_mef(path: &std::path::Path, cols: usize, rows: usize, dq_bits: Vec<i32>) {
        sci_err_dq_mef_with_dq_cards(path, cols, rows, dq_bits, vec![]);
    }

    pub fn sci_err_dq_mef_with_dq_cards(
        path: &std::path::Path,
        cols: usize,
        rows: usize,
        dq_bits: Vec<i32>,
        dq_cards: Vec<(&'static str, String)>,
    ) {
        let mut dq_extra: Vec<(&'static str, String)> = vec![("BZERO", "2147483648".into()), ("BSCALE", "1".into())];
        dq_extra.extend(dq_cards);
        write_test_mef(
            path,
            &[],
            &[
                TestHdu { extname: Some("SCI"), extver: Some(1), cols, rows, data: HduData::F32(ramp_f32(cols, rows)), extra_cards: vec![("BUNIT", "'MJy/sr'".into())] },
                TestHdu { extname: Some("ERR"), extver: Some(1), cols, rows, data: HduData::F32(ramp_f32(cols, rows).iter().map(|v| v * 0.5).collect()), extra_cards: vec![("BUNIT", "'MJy/sr'".into())] },
                TestHdu { extname: Some("DQ"), extver: Some(1), cols, rows, data: HduData::I32(dq_bits), extra_cards: dq_extra },
                TestHdu { extname: Some("SCI"), extver: Some(2), cols, rows, data: HduData::F32(ramp_f32(cols, rows)), extra_cards: vec![] },
            ],
        );
    }

    pub fn sci_err_dq_wave_mef(
        path: &std::path::Path,
        cols: usize,
        rows: usize,
        dq_bits: Vec<i32>,
        wavelengths: Vec<f32>,
    ) {
        sci_err_dq_wave_mef_with_wave_cards(path, cols, rows, dq_bits, wavelengths, vec![("BUNIT", "'um'".into())]);
    }

    pub fn sci_err_dq_wave_mef_with_wave_cards(
        path: &std::path::Path,
        cols: usize,
        rows: usize,
        dq_bits: Vec<i32>,
        wavelengths: Vec<f32>,
        wave_cards: Vec<(&'static str, String)>,
    ) {
        write_test_mef(
            path,
            &[],
            &[
                TestHdu { extname: Some("SCI"), extver: Some(1), cols, rows, data: HduData::F32(ramp_f32(cols, rows)), extra_cards: vec![("BUNIT", "'MJy/sr'".into())] },
                TestHdu { extname: Some("ERR"), extver: Some(1), cols, rows, data: HduData::F32(ramp_f32(cols, rows).iter().map(|v| v * 0.5).collect()), extra_cards: vec![("BUNIT", "'MJy/sr'".into())] },
                TestHdu { extname: Some("DQ"), extver: Some(1), cols, rows, data: HduData::I32(dq_bits), extra_cards: vec![("BZERO", "2147483648".into()), ("BSCALE", "1".into())] },
                TestHdu { extname: Some("SCI"), extver: Some(2), cols, rows, data: HduData::F32(ramp_f32(cols, rows)), extra_cards: vec![] },
                TestHdu { extname: Some("WAVELENGTH"), extver: Some(1), cols, rows, data: HduData::F32(wavelengths), extra_cards: wave_cards },
            ],
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::test_fixtures::*;

    #[test]
    fn decode_int_bitpix8_with_bzero() {
        let px = decode_pixels_int(&[0, 255, 7], 8, 1.0, 0.0).unwrap();
        assert!(matches!(px, IntPixels::U32(ref v) if v == &[0, 255, 7]));
        let px = decode_pixels_int(&[0, 255], 8, 1.0, 10.0).unwrap();
        assert!(matches!(px, IntPixels::U32(ref v) if v == &[10, 265]));
        let px = decode_pixels_int(&[0, 127, 128, 255], 8, 1.0, -128.0).unwrap();
        assert!(matches!(px, IntPixels::I32(ref v) if v == &[-128, -1, 0, 127]));
        let px = decode_pixels_int(&[1], 8, 1.0, -1.0).unwrap();
        assert!(matches!(px, IntPixels::I32(ref v) if v == &[0]));
        assert!(decode_pixels_int(&[1], 8, 1.0, -3.0e9).is_err());
    }

    #[test]
    fn decode_int_bitpix16_unsigned_via_bzero_32768() {
        let data: Vec<u8> = [i16::MAX, i16::MIN, -1i16, 0].iter().flat_map(|v| v.to_be_bytes()).collect();
        let px = decode_pixels_int(&data, 16, 1.0, 32768.0).unwrap();
        match px {
            IntPixels::U32(v) => assert_eq!(v, vec![65535, 0, 32767, 32768]),
            _ => panic!("expected U32"),
        }
    }

    #[test]
    fn decode_int_bitpix16_signed_negative() {
        let data: Vec<u8> = [-5i16, 300].iter().flat_map(|v| v.to_be_bytes()).collect();
        match decode_pixels_int(&data, 16, 1.0, 0.0).unwrap() {
            IntPixels::I32(v) => assert_eq!(v, vec![-5, 300]),
            _ => panic!("expected I32"),
        }
        match decode_pixels_int(&data, 16, 1.0, -10.0).unwrap() {
            IntPixels::I32(v) => assert_eq!(v, vec![-15, 290]),
            _ => panic!("expected I32"),
        }
    }

    #[test]
    fn decode_int_bitpix32_unsigned_via_bzero_keeps_bit31() {
        let data: Vec<u8> = [-1i32, i32::MIN, 1].iter().flat_map(|v| v.to_be_bytes()).collect();
        match decode_pixels_int(&data, 32, 1.0, 2147483648.0).unwrap() {
            IntPixels::U32(v) => {
                assert_eq!(v, vec![0x7FFF_FFFF, 0, 0x8000_0001]);
                assert_ne!(v[2] & (1 << 31), 0);
            }
            _ => panic!("expected U32"),
        }
    }

    #[test]
    fn decode_int_bitpix32_signed_and_overflow() {
        let data: Vec<u8> = [-7i32, i32::MAX].iter().flat_map(|v| v.to_be_bytes()).collect();
        match decode_pixels_int(&data, 32, 1.0, 0.0).unwrap() {
            IntPixels::I32(v) => assert_eq!(v, vec![-7, i32::MAX]),
            _ => panic!("expected I32"),
        }
        assert!(decode_pixels_int(&data, 32, 1.0, 1.0).is_err());
    }

    #[test]
    fn decode_int_rejects_scaled_and_float() {
        assert!(decode_pixels_int(&[1, 2], 16, 2.0, 0.0).is_err());
        assert!(decode_pixels_int(&[1, 2], 16, 1.0, 0.5).is_err());
        assert!(decode_pixels_int(&[0; 4], -32, 1.0, 0.0).is_err());
        assert!(decode_pixels_int(&[0; 8], 64, 1.0, 0.0).is_err());
        assert!(decode_pixels_int(&[0; 8], -64, 1.0, 0.0).is_err());
    }

    #[test]
    fn int_pixels_to_plane_marks_signedness() {
        let p = int_pixels_to_plane(IntPixels::I32(vec![-1, 2]), 1, 2).unwrap();
        assert!(p.signed);
        assert_eq!(p.bits[[0, 0]], u32::MAX);
        assert_eq!(p.value_at(0, 0), -1);
        let p = int_pixels_to_plane(IntPixels::U32(vec![u32::MAX]), 1, 1).unwrap();
        assert!(!p.signed);
        assert_eq!(p.value_at(0, 0), 4294967295);
        assert!(int_pixels_to_plane(IntPixels::U32(vec![1, 2, 3]), 2, 2).is_err());
    }

    #[test]
    fn extract_int_plane_by_index_preserves_high_bits() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("dq.fits");
        let mut dq = vec![0i32; 16];
        dq[5] = 1;
        dq[9] = ((2147483648u32 | 1) as i64 - 2147483648) as i32;
        sci_err_dq_mef(&path, 4, 4, dq);
        let file = File::open(&path).unwrap();
        let plane = extract_int_plane_by_index(&file, 3).unwrap();
        assert!(!plane.signed);
        assert_eq!(plane.bits.dim(), (4, 4));
        assert_eq!(plane.bits[[1, 1]], 2147483649);
        assert_eq!(plane.bits[[2, 1]], 2147483649);
        assert_eq!(plane.bits[[1, 1]] & (1 << 31), 1 << 31);
        assert_eq!(plane.value_at(2, 1), 2147483649);
        assert!(extract_int_plane_by_index(&file, 1).is_err());
        assert!(extract_int_plane_by_index(&file, 0).is_err());
        assert!(extract_int_plane_by_index(&file, 9).is_err());
    }

    #[test]
    fn extract_int_plane_by_index_rejects_a_cube() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("dq_cube.fits");
        let cards: Vec<(&'static str, String)> = vec![
            ("XTENSION", "'IMAGE   '".into()),
            ("BITPIX", "32".into()),
            ("NAXIS", "3".into()),
            ("NAXIS1", "4".into()),
            ("NAXIS2", "3".into()),
            ("NAXIS3", "5".into()),
            ("PCOUNT", "0".into()),
            ("GCOUNT", "1".into()),
            ("EXTNAME", "'DQ      '".into()),
        ];
        let data: Vec<u8> = (0..4 * 3 * 5).flat_map(|i| (i as i32).to_be_bytes()).collect();
        write_raw_hdus(&path, &[(empty_primary_cards(), Vec::new()), (cards, data)]);
        let file = File::open(&path).unwrap();
        let err = extract_int_plane_by_index(&file, 1).unwrap_err();
        assert!(
            err.to_string().contains("3D cube of 5 planes"),
            "a DQ cube must not be silently truncated to plane 0: {err}"
        );
    }

    #[test]
    fn extract_int_plane_by_index_reads_a_tile_compressed_integer_plane() {
        let path = compressed_fixtures_dir()
            .expect("the bundled compressed fixtures")
            .join("rice_i16_default_tile.fits");
        let file = File::open(&path).unwrap();
        let plane = extract_int_plane_by_index(&file, 1).unwrap();
        assert!(plane.signed);
        assert_eq!(plane.bits.dim(), (23, 37));
        assert_eq!(plane.value_at(0, 0), 13);
        assert_eq!(plane.value_at(22, 36), 266);
        let sum: i64 = (0..23)
            .flat_map(|y| (0..37).map(move |x| (y, x)))
            .map(|(y, x)| plane.value_at(y, x))
            .sum();
        assert_eq!(sum, 261_136);
    }

    #[test]
    fn auto_hdu_index_prefers_sci() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mef.fits");
        write_test_mef(
            &path,
            &[("TELESCOP", "'JWST    '".into())],
            &[
                TestHdu { extname: Some("WEIGHT"), extver: None, cols: 4, rows: 4, data: HduData::F32(ramp_f32(4, 4)), extra_cards: vec![] },
                TestHdu { extname: Some("SCI"), extver: None, cols: 6, rows: 3, data: HduData::F32(ramp_f32(6, 3)), extra_cards: vec![] },
            ],
        );
        let file = File::open(&path).unwrap();
        assert_eq!(auto_hdu_index(&file).unwrap(), 2);
        let merged = extract_header_by_index_merged(&file, 2).unwrap();
        assert_eq!(merged.get("EXTNAME"), Some("SCI"));
        assert_eq!(merged.get("TELESCOP"), Some("JWST"));
        assert_eq!(merged.get("EXTEND"), None);
        assert!(extract_header_by_index_merged(&file, 5).is_err());
    }

    fn bintable_hdu(
        extname: &'static str,
        row_bytes: usize,
        rows: usize,
    ) -> (Vec<(&'static str, String)>, Vec<u8>) {
        let cards: Vec<(&'static str, String)> = vec![
            ("XTENSION", "'BINTABLE'".into()),
            ("BITPIX", "8".into()),
            ("NAXIS", "2".into()),
            ("NAXIS1", row_bytes.to_string()),
            ("NAXIS2", rows.to_string()),
            ("PCOUNT", "0".into()),
            ("GCOUNT", "1".into()),
            ("TFIELDS", "2".into()),
            ("TTYPE1", "'WAVELENGTH'".into()),
            ("TFORM1", "'1D      '".into()),
            ("TTYPE2", "'FLUX    '".into()),
            ("TFORM2", "'1D      '".into()),
            ("EXTNAME", format!("'{extname:<8}'")),
        ];
        (cards, vec![0u8; row_bytes * rows])
    }

    #[test]
    fn spectral_cube_is_rejected_instead_of_collapsing_to_plane_zero() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s3d.fits");
        write_raw_hdus(
            &path,
            &[
                (empty_primary_cards(), Vec::new()),
                cube_hdu("SCI", 4, 3, 5, &[("CTYPE3", "'WAVE    '".into())]),
            ],
        );
        let file = File::open(&path).unwrap();

        let err = auto_hdu_index(&file).unwrap_err();
        let msg = format!("{err:#}");
        assert!(msg.starts_with("HDU 1 (SCI): 3D cube of 5 planes"), "{msg}");
        assert!(msg.contains("NAXIS=3 [4x3x5]"), "{msg}");

        assert!(extract_image_mmap(&file).is_err());
        assert!(extract_header_mmap(&file).is_err());
        assert!(load_fits_image(path.to_str().unwrap()).is_err());
    }

    #[test]
    fn spectral_cube_stays_openable_through_an_explicit_hdu_reference() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s3d_explicit.fits");
        write_raw_hdus(
            &path,
            &[
                (empty_primary_cards(), Vec::new()),
                cube_hdu("SCI", 4, 3, 5, &[("CTYPE3", "'WAVE    '".into())]),
            ],
        );
        let file = File::open(&path).unwrap();

        let exts = list_extensions(&file).unwrap();
        assert!(exts[1].has_data, "the cube HDU still holds pixel data");
        assert_eq!(exts[1].naxis3, 5);

        let result = extract_image_mmap_by_index(&file, 1).expect("explicit #hdu= must open a cube");
        assert_eq!(result.image.dim(), (3, 4));
        assert_eq!(result.image[[0, 0]], 0.0);
        assert_eq!(result.image[[2, 3]], 11.0);
        assert_eq!(result.selected_extension.as_deref(), Some("SCI (plane 1 of 5)"));
        assert_eq!(result.header.get("NAXIS3"), Some("5"));

        let by_ref = format!("{}#hdu=1", path.to_str().unwrap());
        assert_eq!(load_fits_image(&by_ref).unwrap().dim(), (3, 4));
    }

    #[test]
    fn degenerate_third_and_fourth_axes_still_load_as_2d() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("degenerate.fits");
        let mut four_d = cube_hdu("SCI", 5, 2, 1, &[]);
        four_d.0.retain(|(k, _)| *k != "NAXIS");
        four_d.0.push(("NAXIS", "4".into()));
        four_d.0.push(("NAXIS4", "1".into()));
        write_raw_hdus(
            &path,
            &[
                (empty_primary_cards(), Vec::new()),
                cube_hdu("SCI", 6, 4, 1, &[]),
            ],
        );
        let file = File::open(&path).unwrap();
        assert_eq!(auto_hdu_index(&file).unwrap(), 1);
        assert_eq!(extract_image_mmap(&file).unwrap().image.dim(), (4, 6));

        let path4 = dir.path().join("degenerate4.fits");
        write_raw_hdus(&path4, &[(empty_primary_cards(), Vec::new()), four_d]);
        let file4 = File::open(&path4).unwrap();
        assert_eq!(auto_hdu_index(&file4).unwrap(), 1);
        assert_eq!(extract_image_mmap(&file4).unwrap().image.dim(), (2, 5));
    }

    #[test]
    fn rejection_message_lists_the_hdu_inventory() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x1d.fits");
        write_raw_hdus(
            &path,
            &[
                (empty_primary_cards(), Vec::new()),
                bintable_hdu("EXTRACT1D", 16, 4),
            ],
        );
        let file = File::open(&path).unwrap();
        let msg = format!("{:#}", auto_hdu_index(&file).unwrap_err());

        assert!(msg.contains("EXTRACT1D"), "{msg}");
        assert!(msg.contains("BINTABLE"), "{msg}");
        assert!(msg.contains("holds no image pixels"), "{msg}");
        assert!(msg.contains("[0] EXTNAME=(none) XTENSION=PRIMARY"), "{msg}");
        assert!(!msg.contains("not found"), "{msg}");
        assert!(!msg.contains("No such file"), "{msg}");
        assert!(!msg.contains("Permission denied"), "{msg}");
        assert!(!msg.contains("Calibration reference file"), "{msg}");
    }

    #[test]
    fn a_short_x1d_names_its_larger_asdf_table_and_lists_the_extract1d_entry_the_frontend_reads() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("short_x1d.fits");
        write_raw_hdus(
            &path,
            &[
                (empty_primary_cards(), Vec::new()),
                bintable_hdu("EXTRACT1D", 16, 4),
                bintable_hdu("ASDF", 128, 1),
            ],
        );
        let msg = format!("{:#}", auto_hdu_index(&File::open(&path).unwrap()).unwrap_err());
        assert!(
            msg.starts_with("HDU 2 (ASDF): BINTABLE extension, holds no image pixels;"),
            "{msg}"
        );
        assert!(
            msg.contains("[1] EXTNAME=EXTRACT1D XTENSION=BINTABLE NAXIS=2 [16x4] -- BINTABLE extension, holds no image pixels"),
            "{msg}"
        );
    }

    #[test]
    fn rejection_message_front_loads_the_verdict_for_the_most_image_like_hdu() {
        let dir = tempfile::tempdir().unwrap();

        let x1d = dir.path().join("verdict_x1d.fits");
        write_raw_hdus(
            &x1d,
            &[
                (empty_primary_cards(), Vec::new()),
                bintable_hdu("EXTRACT1D", 16, 4),
            ],
        );
        let msg = format!("{:#}", auto_hdu_index(&File::open(&x1d).unwrap()).unwrap_err());
        assert!(
            msg.starts_with("HDU 1 (EXTRACT1D): BINTABLE extension, holds no image pixels;"),
            "{msg}"
        );

        let s3d = dir.path().join("verdict_s3d.fits");
        write_raw_hdus(
            &s3d,
            &[
                (empty_primary_cards(), Vec::new()),
                cube_hdu("SCI", 6, 4, 1400, &[("CTYPE3", "'WAVE    '".into())]),
                cube_hdu("ERR", 6, 4, 1400, &[]),
                bintable_hdu("HDRTAB", 8, 2),
            ],
        );
        let msg = format!("{:#}", auto_hdu_index(&File::open(&s3d).unwrap()).unwrap_err());
        assert!(
            msg.starts_with("HDU 1 (SCI): 3D cube of 1400 planes, not a single 2D image;"),
            "{msg}"
        );
        assert!(msg[..50].contains("cube"), "the first 50 rendered characters must carry the verdict: {msg}");
    }

    #[test]
    fn rgb_cube_is_rejected_only_when_the_third_axis_is_not_a_colour_axis() {
        let dir = tempfile::tempdir().unwrap();

        let unmarked = dir.path().join("three_plane.fits");
        write_raw_hdus(
            &unmarked,
            &[(empty_primary_cards(), Vec::new()), cube_hdu("SCI", 4, 3, 3, &[])],
        );
        let stack = try_extract_rgb_mmap(&File::open(&unmarked).unwrap())
            .unwrap()
            .expect("an unmarked 3-plane stack is still a colour composite");
        assert_eq!(stack.r.dim(), (3, 4));
        assert_eq!(stack.b[[0, 0]], 24.0);

        let spectral = dir.path().join("three_plane_wave.fits");
        write_raw_hdus(
            &spectral,
            &[
                (empty_primary_cards(), Vec::new()),
                cube_hdu("SCI", 4, 3, 3, &[("CTYPE3", "'WAVE    '".into())]),
            ],
        );
        assert!(try_extract_rgb_mmap(&File::open(&spectral).unwrap()).unwrap().is_none());

        let velocity = dir.path().join("three_plane_velo.fits");
        write_raw_hdus(
            &velocity,
            &[
                (empty_primary_cards(), Vec::new()),
                cube_hdu("SCI", 4, 3, 3, &[("CTYPE3", "'VELO-LSR'".into())]),
            ],
        );
        assert!(try_extract_rgb_mmap(&File::open(&velocity).unwrap()).unwrap().is_none());

        let calibrated_axis = dir.path().join("three_plane_cunit.fits");
        write_raw_hdus(
            &calibrated_axis,
            &[
                (empty_primary_cards(), Vec::new()),
                cube_hdu("SCI", 4, 3, 3, &[("CUNIT3", "'um      '".into())]),
            ],
        );
        assert!(try_extract_rgb_mmap(&File::open(&calibrated_axis).unwrap()).unwrap().is_none());

        let sampled_axis = dir.path().join("three_plane_crval.fits");
        write_raw_hdus(
            &sampled_axis,
            &[
                (empty_primary_cards(), Vec::new()),
                cube_hdu("SCI", 4, 3, 3, &[("CRVAL3", "4.9".into()), ("CDELT3", "0.008".into())]),
            ],
        );
        assert!(try_extract_rgb_mmap(&File::open(&sampled_axis).unwrap()).unwrap().is_none());

        let colour_named_table = dir.path().join("colortab.fits");
        write_raw_hdus(
            &colour_named_table,
            &[
                (empty_primary_cards(), Vec::new()),
                cube_hdu("COLORTAB", 4, 3, 3, &[("CTYPE3", "'WAVE    '".into())]),
            ],
        );
        assert!(
            try_extract_rgb_mmap(&File::open(&colour_named_table).unwrap()).unwrap().is_none(),
            "EXTNAME must match a colour name exactly, not merely contain one"
        );

        let ctype = dir.path().join("rgb_ctype.fits");
        write_raw_hdus(
            &ctype,
            &[
                (empty_primary_cards(), Vec::new()),
                cube_hdu("SCI", 4, 3, 3, &[("CTYPE3", "'RGB     '".into())]),
            ],
        );
        let rgb = try_extract_rgb_mmap(&File::open(&ctype).unwrap()).unwrap().unwrap();
        assert_eq!(rgb.r.dim(), (3, 4));
        assert_eq!(rgb.r[[0, 0]], 0.0);
        assert_eq!(rgb.g[[0, 0]], 12.0);
        assert_eq!(rgb.b[[0, 0]], 24.0);

        let named = dir.path().join("rgb_extname.fits");
        write_raw_hdus(
            &named,
            &[(empty_primary_cards(), Vec::new()), cube_hdu("RGB", 4, 3, 3, &[])],
        );
        assert!(try_extract_rgb_mmap(&File::open(&named).unwrap()).unwrap().is_some());

        let marked_with_axis_cards = dir.path().join("rgb_with_axis_cards.fits");
        write_raw_hdus(
            &marked_with_axis_cards,
            &[
                (empty_primary_cards(), Vec::new()),
                cube_hdu(
                    "SCI",
                    4,
                    3,
                    3,
                    &[("CTYPE3", "'RGB     '".into()), ("CUNIT3", "'        '".into())],
                ),
            ],
        );
        assert!(
            try_extract_rgb_mmap(&File::open(&marked_with_axis_cards).unwrap()).unwrap().is_some(),
            "an explicit colour CTYPE3 outranks the non-colour axis heuristics"
        );
    }

    #[test]
    fn compressed_3d_cube_is_not_selectable_as_an_image() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("zcube.fits");
        let cards: Vec<(&'static str, String)> = vec![
            ("XTENSION", "'BINTABLE'".into()),
            ("BITPIX", "8".into()),
            ("NAXIS", "2".into()),
            ("NAXIS1", "8".into()),
            ("NAXIS2", "3".into()),
            ("PCOUNT", "0".into()),
            ("GCOUNT", "1".into()),
            ("TFIELDS", "1".into()),
            ("TTYPE1", "'COMPRESSED_DATA'".into()),
            ("TFORM1", "'1PB     '".into()),
            ("ZIMAGE", "T".into()),
            ("ZCMPTYPE", "'RICE_1  '".into()),
            ("ZBITPIX", "-32".into()),
            ("ZNAXIS", "3".into()),
            ("ZNAXIS1", "4".into()),
            ("ZNAXIS2", "3".into()),
            ("ZNAXIS3", "5".into()),
            ("EXTNAME", "'SCI     '".into()),
        ];
        write_raw_hdus(
            &path,
            &[(empty_primary_cards(), Vec::new()), (cards, vec![0u8; 24])],
        );
        let file = File::open(&path).unwrap();
        let msg = format!("{:#}", auto_hdu_index(&file).unwrap_err());
        assert!(msg.starts_with("HDU 1 (SCI): 3D cube of 5 planes"), "{msg}");
        assert!(msg.contains("ZNAXIS=3 [4x3x5]"), "{msg}");
    }

    #[test]
    fn compressed_four_dimensional_block_reports_its_real_shape() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("z4d.fits");
        let cards: Vec<(&'static str, String)> = vec![
            ("XTENSION", "'BINTABLE'".into()),
            ("BITPIX", "8".into()),
            ("NAXIS", "2".into()),
            ("NAXIS1", "8".into()),
            ("NAXIS2", "3".into()),
            ("PCOUNT", "0".into()),
            ("GCOUNT", "1".into()),
            ("TFIELDS", "1".into()),
            ("TTYPE1", "'COMPRESSED_DATA'".into()),
            ("TFORM1", "'1PB     '".into()),
            ("ZIMAGE", "T".into()),
            ("ZCMPTYPE", "'RICE_1  '".into()),
            ("ZBITPIX", "-32".into()),
            ("ZNAXIS", "4".into()),
            ("ZNAXIS1", "100".into()),
            ("ZNAXIS2", "100".into()),
            ("ZNAXIS3", "1".into()),
            ("ZNAXIS4", "7".into()),
            ("EXTNAME", "'SCI     '".into()),
        ];
        write_raw_hdus(
            &path,
            &[(empty_primary_cards(), Vec::new()), (cards, vec![0u8; 24])],
        );
        let file = File::open(&path).unwrap();
        let msg = format!("{:#}", auto_hdu_index(&file).unwrap_err());
        assert!(msg.contains("4D cube of 7 planes"), "{msg}");
        assert!(!msg.contains("degenerate image dimensions"), "{msg}");
    }

    #[test]
    fn declared_plane_count_saturates_instead_of_overflowing() {
        let header = HduHeader {
            cards: vec![],
            index: HashMap::from([
                ("NAXIS".to_string(), "6".to_string()),
                ("NAXIS3".to_string(), "3037000500".to_string()),
                ("NAXIS4".to_string(), "3037000500".to_string()),
                ("NAXIS5".to_string(), "3037000500".to_string()),
                ("NAXIS6".to_string(), "3037000500".to_string()),
            ]),
            string_keys: None,
        };
        assert_eq!(declared_plane_count(&header, 6), i64::MAX);
    }

    #[test]
    fn load_fits_image_honours_hdu_ref() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.fits");
        write_test_mef(
            &path,
            &[],
            &[
                TestHdu { extname: Some("A"), extver: None, cols: 5, rows: 2, data: HduData::F32(ramp_f32(5, 2)), extra_cards: vec![] },
                TestHdu { extname: Some("SCI"), extver: None, cols: 3, rows: 7, data: HduData::F32(ramp_f32(3, 7)), extra_cards: vec![] },
            ],
        );
        let key = format!("{}#hdu=1", path.to_str().unwrap());
        assert_eq!(load_fits_image(&key).unwrap().dim(), (2, 5));
        assert_eq!(load_fits_image(path.to_str().unwrap()).unwrap().dim(), (7, 3));
        assert!(load_fits_image(&format!("{}#array=dq", path.to_str().unwrap())).is_err());
    }

    #[test]
    fn test_decode_pixels_i16() {
        let data: &[u8] = &[0x01, 0x00, 0xFF, 0xFF];
        let pixels = decode_pixels(data, 16, 1.0, 0.0);
        assert_eq!(pixels.len(), 2);
        assert!((pixels[0] - 256.0).abs() < 1e-6);
        assert!((pixels[1] - (-1.0)).abs() < 1e-6);
    }

    #[test]
    fn test_decode_pixels_f32() {
        let data: &[u8] = &[0x3F, 0x80, 0x00, 0x00];
        let pixels = decode_pixels(data, -32, 1.0, 0.0);
        assert_eq!(pixels.len(), 1);
        assert!((pixels[0] - 1.0).abs() < 1e-6);
    }

    #[test]
    fn test_decode_pixels_with_scaling() {
        let data: &[u8] = &[100];
        let pixels = decode_pixels(data, 8, 2.0, 10.0);
        assert!((pixels[0] - 210.0).abs() < 1e-6);
    }

    #[test]
    fn test_decode_pixels_identity_f32_fast_path() {
        let val = std::f32::consts::PI;
        let data = val.to_be_bytes();
        let pixels = decode_pixels(&data, -32, 1.0, 0.0);
        assert_eq!(pixels[0], val);
    }

    #[test]
    fn test_is_identity_scaling() {
        assert!(is_identity_scaling(1.0, 0.0));
        assert!(!is_identity_scaling(2.0, 0.0));
        assert!(!is_identity_scaling(1.0, 32768.0));
    }

    #[test]
    fn test_hdu_info_serializable() {
        let info = HduInfo {
            index: 0,
            extname: Some("SCI".to_string()),
            extver: Some(1),
            naxis: 2,
            naxis1: 100,
            naxis2: 100,
            naxis3: 0,
            naxis4: 0,
            bitpix: -32,
            has_data: true,
            header_start: 0,
            data_start: 2880,
        };
        let json = serde_json::to_value(&info).unwrap();
        assert_eq!(json["extname"], "SCI");
        assert_eq!(json["naxis4"], 0);
        assert!(json.get("header_start").is_none());
    }

    #[test]
    fn hdu_info_reports_the_fourth_axis_length_and_zero_when_absent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ramp_mef.fits");
        let ramp_cards: Vec<(&'static str, String)> = vec![
            ("XTENSION", "'IMAGE   '".into()),
            ("BITPIX", "16".into()),
            ("NAXIS", "4".into()),
            ("NAXIS1", "4".into()),
            ("NAXIS2", "3".into()),
            ("NAXIS3", "5".into()),
            ("NAXIS4", "2".into()),
            ("PCOUNT", "0".into()),
            ("GCOUNT", "1".into()),
            ("EXTNAME", "'SCI'".into()),
        ];
        let ramp_bytes = vec![0u8; 4 * 3 * 5 * 2 * 2];
        test_fixtures::write_raw_hdus(
            &path,
            &[
                (test_fixtures::empty_primary_cards(), Vec::new()),
                (ramp_cards, ramp_bytes),
                test_fixtures::cube_hdu("CUBE", 4, 3, 5, &[]),
                test_fixtures::plane_hdu("FLAT", 4, 3),
            ],
        );
        let hdus = list_extensions(&File::open(&path).unwrap()).unwrap();
        assert_eq!(hdus.len(), 4);
        assert_eq!((hdus[0].naxis, hdus[0].naxis3, hdus[0].naxis4), (0, 0, 0));
        assert_eq!((hdus[1].naxis, hdus[1].naxis3, hdus[1].naxis4), (4, 5, 2));
        assert_eq!((hdus[2].naxis, hdus[2].naxis3, hdus[2].naxis4), (3, 5, 0));
        assert_eq!((hdus[3].naxis, hdus[3].naxis3, hdus[3].naxis4), (2, 0, 0));
        assert_eq!(serde_json::to_value(&hdus[1]).unwrap()["naxis4"], 2);
    }

    fn compressed_fixtures_dir() -> Option<std::path::PathBuf> {
        if let Ok(d) = std::env::var("FITS_COMPRESSED_FIXTURES") {
            return Some(std::path::PathBuf::from(d));
        }
        let bundled = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("fits_compressed");
        bundled.is_dir().then_some(bundled)
    }

    #[test]
    fn compressed_image_reference_suite() {
        let dir = match compressed_fixtures_dir() {
            Some(d) => d,
            None => return,
        };

        // (filename, expected sum of finite pixels, absolute tolerance).
        // Expected values computed once via astropy's own decompression
        // (`uv run --with astropy`); RICE_1/GZIP_1/GZIP_2 are lossless for
        // integer data so those match to a tight tolerance, while the
        // quantized-float case carries float32-rounding-level slack.
        let cases: &[(&str, f64, f64)] = &[
            ("rice_i16_default_tile.fits", 261136.0, 1e-6),
            ("rice_i32_default_tile.fits", 111456500.0, 1e-3),
            ("rice_u8_default_tile.fits", 90752.0, 1e-6),
            // same source data as rice_i16_default_tile, but tiled 6x16
            // instead of row-tiled -- cross-checks the 2D tile-geometry math
            // (tiles_x>1 and tiles_y>1, partial edge tiles) independent of
            // BSCALE/BZERO/dtype correctness.
            ("rice_i16_2d_tiles.fits", 261136.0, 1e-6),
            ("rice_f32_quantized.fits", -650.953536, 1e-2),
            // every row here is internally uniform, so the quantizer falls
            // back to GZIP_COMPRESSED_DATA (raw physical float bytes) for
            // every tile instead of quantized RICE_1 -- exercises that
            // fallback path and its "use global BSCALE/BZERO, not per-tile
            // ZSCALE/ZZERO" scaling rule.
            ("rice_f32_uniform_rows_gzip_fallback.fits", -58506.25, 1e-2),
            ("gzip1_i16.fits", 261136.0, 1e-6),
            ("gzip2_i32.fits", 111456500.0, 1e-3),
            ("gzip2_i16_2d_tiles.fits", 261136.0, 1e-6),
        ];

        let mut failures = Vec::new();
        for (name, expected, tol) in cases {
            let path = dir.join(name);
            if !path.exists() {
                eprintln!("SKIP {name} (not bundled)");
                continue;
            }
            let path_str = path.to_string_lossy().to_string();
            match load_fits_image(&path_str) {
                Ok(image) => {
                    let sum: f64 = image.iter().filter(|v| v.is_finite()).map(|&v| v as f64).sum();
                    if (sum - expected).abs() > *tol {
                        eprintln!("FAIL {name} (sum {sum} expected {expected})");
                        failures.push(*name);
                    } else {
                        eprintln!("PASS {name} (sum {sum:.4})");
                    }
                }
                Err(e) => {
                    eprintln!("FAIL {name} (load error: {e})");
                    failures.push(*name);
                }
            }
        }

        assert!(failures.is_empty(), "compressed-image reference suite failures: {:?}", failures);
    }

    #[test]
    fn compressed_image_hdu_info_reports_decompressed_shape() {
        let dir = match compressed_fixtures_dir() {
            Some(d) => d,
            None => return,
        };
        let path = dir.join("rice_i16_default_tile.fits");
        if !path.exists() {
            return;
        }
        let file = File::open(&path).unwrap();
        let exts = list_extensions(&file).unwrap();
        // HDU 1 is the compressed-image BINTABLE; HduInfo should surface the
        // *decompressed* image shape (ZNAXISn/ZBITPIX), not the BINTABLE's
        // own row-bytes/row-count/BITPIX=8 storage shape.
        let compressed = &exts[1];
        assert!(compressed.has_data);
        assert_eq!(compressed.naxis1, 37);
        assert_eq!(compressed.naxis2, 23);
        assert_eq!(compressed.bitpix, 16);

        let header = extract_header_mmap(&file).unwrap();
        assert_eq!(header.get_i64("NAXIS1"), Some(37));
        assert_eq!(header.get_i64("NAXIS2"), Some(23));
        assert_eq!(header.get_i64("BITPIX"), Some(16));
        assert_eq!(extract_header_by_index_merged(&file, 1).unwrap().get_i64("NAXIS1"), Some(37));
        let loaded = extract_image_mmap(&file).unwrap();
        assert_eq!(loaded.header.get_i64("NAXIS1"), Some(loaded.image.ncols() as i64));
    }

    #[test]
    fn seek_scanner_matches_full_scan_on_every_fixture() {
        let dir = match compressed_fixtures_dir() {
            Some(d) => d,
            None => return,
        };
        let mut checked = 0;
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_none_or(|e| e != "fits") {
                continue;
            }
            let file = File::open(&path).unwrap();
            let bytes = read_file_bytes(&file).unwrap();
            let full = scan_all_hdus(&bytes).unwrap();
            let seek = scan_hdu_headers(&file).unwrap();

            assert_eq!(full.len(), seek.len(), "{path:?}: HDU count");
            for (f, s) in full.iter().zip(seek.iter()) {
                assert_eq!(f.info.index, s.info.index, "{path:?}");
                assert_eq!(f.info.extname, s.info.extname, "{path:?}");
                assert_eq!(f.info.naxis, s.info.naxis, "{path:?}");
                assert_eq!(f.info.naxis1, s.info.naxis1, "{path:?}");
                assert_eq!(f.info.naxis2, s.info.naxis2, "{path:?}");
                assert_eq!(f.info.naxis3, s.info.naxis3, "{path:?}");
                assert_eq!(f.info.bitpix, s.info.bitpix, "{path:?}");
                assert_eq!(f.info.has_data, s.info.has_data, "{path:?}");
                assert_eq!(f.info.header_start, s.info.header_start, "{path:?}");
                assert_eq!(f.info.data_start, s.info.data_start, "{path:?}");
                assert_eq!(f.is_compressed, s.is_compressed, "{path:?}");
                assert_eq!(f.header.cards, s.header.cards, "{path:?}");
            }
            checked += 1;
        }
        assert!(checked > 0, "no fixtures found to check");
    }

    fn raw_header_block(cards: &[&str]) -> Vec<u8> {
        let mut out = Vec::new();
        for card in cards.iter().chain(std::iter::once(&"END")) {
            let mut bytes = card.as_bytes().to_vec();
            assert!(bytes.len() <= 80, "card longer than 80 bytes: {card}");
            bytes.resize(80, b' ');
            out.extend_from_slice(&bytes);
        }
        while out.len() % BLOCK_SIZE != 0 {
            out.push(b' ');
        }
        out
    }

    fn primary_image_cards(bitpix: &str, axes: &[&str], extra: &[(&'static str, String)]) -> Vec<(&'static str, String)> {
        const AXIS_KEYS: [&str; 4] = ["NAXIS1", "NAXIS2", "NAXIS3", "NAXIS4"];
        let mut cards: Vec<(&'static str, String)> = vec![
            ("SIMPLE", "T".into()),
            ("BITPIX", bitpix.into()),
            ("NAXIS", axes.len().to_string()),
        ];
        cards.extend(AXIS_KEYS.iter().zip(axes).map(|(k, v)| (*k, v.to_string())));
        cards.push(("EXTEND", "T".into()));
        cards.extend(extra.iter().cloned());
        cards
    }

    fn compressed_image_hdu(znaxis: &[usize]) -> (Vec<(&'static str, String)>, Vec<u8>) {
        const ZAXIS_KEYS: [&str; 3] = ["ZNAXIS1", "ZNAXIS2", "ZNAXIS3"];
        let mut cards: Vec<(&'static str, String)> = vec![
            ("XTENSION", "'BINTABLE'".into()),
            ("BITPIX", "8".into()),
            ("NAXIS", "2".into()),
            ("NAXIS1", "8".into()),
            ("NAXIS2", "3".into()),
            ("PCOUNT", "0".into()),
            ("GCOUNT", "1".into()),
            ("TFIELDS", "1".into()),
            ("TTYPE1", "'COMPRESSED_DATA'".into()),
            ("TFORM1", "'1PB     '".into()),
            ("ZIMAGE", "T".into()),
            ("ZCMPTYPE", "'RICE_1  '".into()),
            ("ZBITPIX", "16".into()),
            ("ZNAXIS", znaxis.len().to_string()),
        ];
        cards.extend(ZAXIS_KEYS.iter().zip(znaxis).map(|(k, v)| (*k, v.to_string())));
        cards.push(("EXTNAME", "'SCI     '".into()));
        (cards, vec![0u8; 24])
    }

    #[test]
    fn header_keeps_commentary_hierarch_and_continued_strings() {
        let bytes = raw_header_block(&[
            "SIMPLE  =                    T",
            "BITPIX  =                    8",
            "NAXIS   =                    0",
            "FILENAME= 'jw01234_very_long_&'",
            "CONTINUE  'middle_part_&'",
            "CONTINUE  'rest.fits'          / tail comment",
            "HIERARCH ESO DET DIT = 10.0 / integration time",
            "HIERARCH ESO INS FILT1 NAME = 'Ks' / filter",
            "HISTORY   calibrated with pipeline 1.2",
            "COMMENT   first note",
            "COMMENT   second note",
            "DANGLING= 'ends with &'",
            "OBJECT  = 'M31'",
            "CONTINUE  'orphan'",
        ]);
        let parsed = parse_header_at(&bytes, 0).unwrap();
        let h = &parsed.header;

        assert_eq!(h.get("FILENAME"), Some("jw01234_very_long_middle_part_rest.fits"));
        assert_eq!(h.get_f64("HIERARCH ESO DET DIT"), Some(10.0));
        assert_eq!(h.get("HIERARCH ESO INS FILT1 NAME"), Some("Ks"));
        let commentary = |key: &str| -> Vec<&str> {
            h.cards.iter().filter(|(k, _)| k == key).map(|(_, v)| v.as_str()).collect()
        };
        assert_eq!(commentary("HISTORY"), vec!["calibrated with pipeline 1.2"]);
        assert_eq!(commentary("COMMENT"), vec!["first note", "second note"]);
        assert_eq!(h.get("HISTORY"), None, "commentary cards never shadow a keyword lookup");
        assert_eq!(h.get("DANGLING"), Some("ends with &"));
        assert_eq!(h.get("OBJECT"), Some("M31"));
        assert!(!h.cards.iter().any(|(k, _)| k == "CONTINUE"));
        assert_eq!(parsed.next_hdu_offset, BLOCK_SIZE);
    }

    #[test]
    fn fortran_d_exponents_scale_integer_pixels() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fortran_scaled.fits");
        let data: Vec<u8> = [-32768i16, 0, 1, 32767].iter().flat_map(|v| v.to_be_bytes()).collect();
        let cards = primary_image_cards(
            "16",
            &["2", "2"],
            &[("BZERO", "3.2768D+04".into()), ("BSCALE", "1.0D+00".into())],
        );
        write_raw_hdus(&path, &[(cards, data.clone())]);

        let image = load_fits_image(path.to_str().unwrap()).unwrap();
        assert_eq!(image.iter().copied().collect::<Vec<f32>>(), vec![0.0, 32768.0, 32769.0, 65535.0]);
        let plane = extract_int_plane_by_index(&File::open(&path).unwrap(), 0).unwrap();
        assert!(!plane.signed);
        assert_eq!(plane.value_at(1, 1), 65535);

        let bad = dir.path().join("bad_scale.fits");
        let cards = primary_image_cards("16", &["2", "2"], &[("BZERO", "'abc'".into())]);
        write_raw_hdus(&bad, &[(cards, data)]);
        let err = format!("{:#}", load_fits_image(bad.to_str().unwrap()).unwrap_err());
        assert!(err.contains("BZERO = 'abc' is not a number"), "{err}");
    }

    #[test]
    fn signed_byte_dq_keeps_its_integer_plane() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("int8_dq.fits");
        let cards: Vec<(&'static str, String)> = vec![
            ("XTENSION", "'IMAGE   '".into()),
            ("BITPIX", "8".into()),
            ("NAXIS", "2".into()),
            ("NAXIS1", "2".into()),
            ("NAXIS2", "2".into()),
            ("PCOUNT", "0".into()),
            ("GCOUNT", "1".into()),
            ("BZERO", "-128".into()),
            ("BSCALE", "1".into()),
            ("EXTNAME", "'DQ      '".into()),
        ];
        write_raw_hdus(&path, &[(empty_primary_cards(), Vec::new()), (cards, vec![0, 127, 128, 255])]);
        let plane = extract_int_plane_by_index(&File::open(&path).unwrap(), 1).unwrap();
        assert!(plane.signed);
        assert_eq!(plane.value_at(0, 0), -128);
        assert_eq!(plane.value_at(0, 1), -1);
        assert_eq!(plane.value_at(1, 0), 0);
        assert_eq!(plane.value_at(1, 1), 127);
    }

    #[test]
    fn a_context_cube_after_a_2d_science_image_is_not_read_as_rgb() {
        let dir = tempfile::tempdir().unwrap();

        for planes in [3, 4] {
            let i2d = dir.path().join(format!("i2d_con{planes}.fits"));
            write_raw_hdus(
                &i2d,
                &[
                    (empty_primary_cards(), Vec::new()),
                    plane_hdu("SCI", 4, 3),
                    plane_hdu("ERR", 4, 3),
                    cube_hdu("CON", 4, 3, planes, &[]),
                ],
            );
            let file = File::open(&i2d).unwrap();
            assert!(
                try_extract_rgb_mmap(&file).unwrap().is_none(),
                "a {planes}-plane context cube must not hide the 2D SCI image"
            );
            assert_eq!(auto_hdu_index(&file).unwrap(), 1);
            assert_eq!(extract_image_mmap(&file).unwrap().image.dim(), (3, 4));
        }

        let weight_then_cube = dir.path().join("wht_cube.fits");
        write_raw_hdus(
            &weight_then_cube,
            &[
                (empty_primary_cards(), Vec::new()),
                plane_hdu("WHT", 4, 3),
                cube_hdu("STACK", 4, 3, 3, &[]),
            ],
        );
        assert!(try_extract_rgb_mmap(&File::open(&weight_then_cube).unwrap()).unwrap().is_none());

        let marked = dir.path().join("sci_and_marked_rgb.fits");
        write_raw_hdus(
            &marked,
            &[
                (empty_primary_cards(), Vec::new()),
                plane_hdu("SCI", 4, 3),
                cube_hdu("COLOUR", 4, 3, 3, &[("CTYPE3", "'RGB     '".into())]),
            ],
        );
        let rgb = try_extract_rgb_mmap(&File::open(&marked).unwrap()).unwrap().expect("an explicit colour marker wins");
        assert_eq!(rgb.header.get("EXTNAME"), Some("COLOUR"));
    }

    #[test]
    fn auto_selection_refuses_a_mono_plane_beside_an_rgb_cube() {
        let dir = tempfile::tempdir().unwrap();

        let marked = dir.path().join("rgb_with_mask.fits");
        write_raw_hdus(
            &marked,
            &[
                (empty_primary_cards(), Vec::new()),
                cube_hdu("SCI", 4, 3, 3, &[("CTYPE3", "'RGB     '".into())]),
                plane_hdu("MASK", 4, 3),
            ],
        );
        let file = File::open(&marked).unwrap();
        assert!(try_extract_rgb_mmap(&file).unwrap().is_some());
        let msg = format!("{:#}", auto_hdu_index(&file).unwrap_err());
        assert!(msg.contains("HDU 1 (SCI) holds an RGB colour cube"), "{msg}");
        assert!(msg.contains("#hdu=2"), "{msg}");
        assert!(extract_image_mmap(&file).is_err());
        assert!(load_fits_image(marked.to_str().unwrap()).is_err());
        assert_eq!(extract_image_mmap_by_index(&file, 2).unwrap().image.dim(), (3, 4));

        let primary_cube = dir.path().join("primary_rgb_with_weight.fits");
        let data: Vec<u8> = (0..4 * 3 * 3).flat_map(|i| (i as f32).to_be_bytes()).collect();
        write_raw_hdus(
            &primary_cube,
            &[(primary_image_cards("-32", &["4", "3", "3"], &[]), data), plane_hdu("WHT", 4, 3)],
        );
        let file = File::open(&primary_cube).unwrap();
        let rgb = try_extract_rgb_mmap(&file).unwrap().expect("an unmarked primary cube is the colour image");
        assert_eq!(rgb.b[[0, 0]], 24.0);
        assert!(auto_hdu_index(&file).is_err());
    }

    #[test]
    fn the_header_of_a_colour_file_is_its_rgb_cube_header() {
        let dir = tempfile::tempdir().unwrap();

        let beside_mask = dir.path().join("rgb_beside_mask.fits");
        let mut primary = empty_primary_cards();
        primary.push(("TELESCOP", "'RC8     '".into()));
        write_raw_hdus(
            &beside_mask,
            &[
                (primary, Vec::new()),
                cube_hdu("SCI", 4, 3, 3, &[("CTYPE3", "'RGB     '".into()), ("CRVAL1", "150.0".into())]),
                plane_hdu("MASK", 4, 3),
            ],
        );
        let header = extract_header_mmap(&File::open(&beside_mask).unwrap()).unwrap();
        assert_eq!(header.get("EXTNAME"), Some("SCI"), "the mask header must not stand in for the colour image");
        assert_eq!(header.get_i64("NAXIS3"), Some(3));
        assert_eq!(header.get_f64("CRVAL1"), Some(150.0));
        assert_eq!(header.get("TELESCOP"), Some("RC8"));

        let lone_cube = dir.path().join("lone_rgb.fits");
        let data: Vec<u8> = (0..5 * 3 * 3).flat_map(|i| (i as f32).to_be_bytes()).collect();
        write_raw_hdus(&lone_cube, &[(primary_image_cards("-32", &["5", "3", "3"], &[]), data)]);
        let file = File::open(&lone_cube).unwrap();
        assert!(try_extract_rgb_mmap(&file).unwrap().is_some());
        let header = extract_header_mmap(&file).unwrap();
        assert_eq!(header.get_i64("NAXIS1"), Some(5));
        assert_eq!(header.get_i64("NAXIS3"), Some(3));
        assert!(auto_hdu_index(&file).is_err(), "a header read never makes a colour file loadable as mono");

        let i2d = dir.path().join("i2d_con.fits");
        write_raw_hdus(
            &i2d,
            &[
                (empty_primary_cards(), Vec::new()),
                plane_hdu("SCI", 4, 3),
                cube_hdu("CON", 4, 3, 3, &[]),
            ],
        );
        assert_eq!(extract_header_mmap(&File::open(&i2d).unwrap()).unwrap().get("EXTNAME"), Some("SCI"));
    }

    #[test]
    fn compressed_headers_describe_the_decompressed_image() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("z2d.fits");
        write_raw_hdus(&path, &[(empty_primary_cards(), Vec::new()), compressed_image_hdu(&[37, 23])]);
        let file = File::open(&path).unwrap();

        for header in [extract_header_mmap(&file).unwrap(), extract_header_by_index_merged(&file, 1).unwrap()] {
            assert_eq!(header.get_i64("NAXIS"), Some(2));
            assert_eq!(header.get_i64("NAXIS1"), Some(37));
            assert_eq!(header.get_i64("NAXIS2"), Some(23));
            assert_eq!(header.get_i64("BITPIX"), Some(16));
        }
        let raw = extract_header_by_index(&file, 1).unwrap();
        assert_eq!(raw.get_i64("NAXIS1"), Some(8), "the raw card view keeps the table storage shape");
    }

    #[test]
    fn corrupt_sizes_are_errors_instead_of_wrapped_offsets() {
        let negative = raw_header_block(&[
            "SIMPLE  =                    T",
            "BITPIX  =                   16",
            "NAXIS   =                    2",
            "NAXIS1  =                   -1",
            "NAXIS2  =                  100",
        ]);
        let err = parse_header_at(&negative, 0).err().expect("a negative axis has no data size");
        assert!(format!("{err:#}").contains("NAXIS1 = -1 is negative"), "{err:#}");

        let overflowing = raw_header_block(&[
            "SIMPLE  =                    T",
            "BITPIX  =                   16",
            "NAXIS   =                    1",
            "NAXIS1  =  9223372036854775807",
        ]);
        assert!(parse_header_at(&overflowing, 0).is_err());

        let runaway = raw_header_block(&[
            "SIMPLE  =                    T",
            "BITPIX  =                   16",
            "NAXIS   =         999999999999",
        ]);
        assert!(parse_header_at(&runaway, 0).is_err());

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("corrupt_tail.fits");
        let mut bad_ext = plane_hdu("BAD", 4, 3);
        bad_ext.0.retain(|(k, _)| *k != "NAXIS1");
        bad_ext.0.push(("NAXIS1", "-1".into()));
        write_raw_hdus(
            &path,
            &[(empty_primary_cards(), Vec::new()), plane_hdu("SCI", 4, 3), bad_ext],
        );
        let file = File::open(&path).unwrap();
        assert_eq!(list_extensions(&file).unwrap().len(), 2, "the scan stops at the corrupt HDU");
        assert_eq!(scan_all_hdus(&read_file_bytes(&file).unwrap()).unwrap().len(), 2);
        assert_eq!(extract_image_mmap(&file).unwrap().image.dim(), (3, 4));
    }

    #[test]
    fn a_crafted_three_plane_header_is_an_error_not_a_panic() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("crafted_rgb.fits");
        let cards = primary_image_cards("16", &["1024819115206086201", "3", "3"], &[]);
        write_raw_hdus(&path, &[(cards, vec![0u8; 16])]);
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 2 * BLOCK_SIZE as u64);
        let file = File::open(&path).unwrap();
        assert!(try_extract_rgb_mmap(&file).is_err());
        assert!(extract_image_mmap(&file).is_err());
    }

    #[test]
    fn gzip_bytes_handed_to_an_open_file_reader_are_refused_and_path_readers_decompress_them() {
        use crate::infra::fits::gzip::test_support::gzip_bytes as gzip;
        use crate::infra::fits::gzip::GZIP_BYTES_REFUSAL;

        let dir = tempfile::tempdir().unwrap();
        let large = dir.path().join("large.fits");
        let mut noisy = plane_hdu("SCI", 64, 64);
        let mut state: u32 = 12345;
        noisy.1 = (0..64 * 64)
            .flat_map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                state.to_be_bytes()
            })
            .collect();
        write_raw_hdus(&large, &[(empty_primary_cards(), Vec::new()), noisy]);
        let small = dir.path().join("small.fits");
        write_raw_hdus(&small, &[(empty_primary_cards(), Vec::new())]);

        let large_gz = gzip(&std::fs::read(&large).unwrap());
        let small_gz = gzip(&std::fs::read(&small).unwrap());
        assert!(large_gz.len() >= BLOCK_SIZE, "one archive must pass the one-block size check");
        assert!(small_gz.len() < BLOCK_SIZE, "one archive must be shorter than a FITS block");

        for (name, bytes, plain) in [("large.fits.gz", large_gz, &large), ("small.fits.gz", small_gz, &small)] {
            let gz = dir.path().join(name);
            std::fs::write(&gz, &bytes).unwrap();
            let file = File::open(&gz).unwrap();
            let errors = [
                extract_image_mmap(&file).err(),
                extract_image_mmap_by_index(&file, 1).err(),
                extract_int_plane_by_index(&file, 1).err(),
                try_extract_rgb_mmap(&file).err(),
                extract_header_mmap(&file).err(),
                extract_header_by_index(&file, 0).err(),
                list_extensions(&file).err(),
                auto_hdu_index(&file).err(),
                read_header_blocks(&file, 0).err(),
                parse_header_at(&bytes, 0).err(),
            ];
            for (i, err) in errors.into_iter().enumerate() {
                let msg = format!("{:#}", err.unwrap_or_else(|| panic!("{name}: reader {i} accepted gzip bytes")));
                assert!(msg.contains(GZIP_BYTES_REFUSAL), "{name}: reader {i}: {msg}");
            }
            assert_eq!(
                read_primary_header(gz.to_str().unwrap()).unwrap().cards,
                read_primary_header(plain.to_str().unwrap()).unwrap().cards,
                "{name}"
            );
        }

        let large_gz = dir.path().join("large.fits.gz");
        assert_eq!(load_fits_image(&format!("{}#hdu=1", large_gz.to_str().unwrap())).unwrap().dim(), (64, 64));
        assert_eq!(extract_image_mmap(&File::open(&large).unwrap()).unwrap().image.dim(), (64, 64));
    }

    #[test]
    fn string_keys_record_which_values_were_fits_strings() {
        let block = raw_header_block(&[
            "SIMPLE  =                    T",
            "BITPIX  =                    8",
            "NAXIS   =                    0",
            "PROGRAM = '01234   '           / program id",
            "VISIT   =                  001",
            "LINENUM = '01.001  '",
            "FLAG    = 'T       '",
            "LOGIC   =                    F",
            "RATIO   =            1.234D-05",
            "LONGSTR = 'first part&'",
            "CONTINUE  'second part'",
            "HIERARCH ESO DET CHIP = '12' / hierarch string",
            "HIERARCH ESO DET NX = 2048",
            "DUP     = '1       '",
            "DUP     =                    2",
            "REDO    =                    3",
            "REDO    = 'three   '",
            "HISTORY 'not a value card'",
            "COMMENT = 'still commentary'",
        ]);
        let parsed = parse_header_at(&block, 0).unwrap();
        let string_keys = parsed.header.string_keys.as_ref().expect("a header read from a file knows its value types");
        let mut quoted: Vec<&str> = string_keys.iter().map(String::as_str).collect();
        quoted.sort_unstable();
        assert_eq!(quoted, vec!["DUP", "FLAG", "HIERARCH ESO DET CHIP", "LINENUM", "LONGSTR", "PROGRAM"]);
        assert_eq!(parsed.header.get("PROGRAM"), Some("01234"));
        assert_eq!(parsed.header.get("VISIT"), Some("001"));
        assert_eq!(parsed.header.get("LONGSTR"), Some("first partsecond part"));
        assert_eq!(parsed.header.get("DUP"), Some("1"), "a repeated keyword keeps the value and the type of its first card");
        assert_eq!(parsed.header.get("REDO"), Some("3"));
        assert_eq!(parsed.header.repeated_keys(), vec!["DUP".to_string(), "REDO".to_string()]);

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("quoted.fits");
        std::fs::write(&path, &block).unwrap();
        let positioned = read_header_blocks(&File::open(&path).unwrap(), 0).unwrap();
        assert_eq!(positioned.header.string_keys, parsed.header.string_keys);
    }

    const ASINH_STORED: [f32; 6] = [0.0, 2.5, 5.0, f32::NAN, -5.0, 10.0];
    const ASINH_LINEAR: [f64; 6] = [3.5, 5.975, 28.4975, f64::NAN, -21.4975, 2503.499975];

    fn asinh_pair() -> [(&'static str, String); 2] {
        [("BSOFTEN", "0.25".into()), ("BOFFSET", "3.5".into())]
    }

    fn big_endian_f32(values: &[f32]) -> Vec<u8> {
        values.iter().flat_map(|value| value.to_be_bytes()).collect()
    }

    fn assert_pixels_close(found: &Array2<f32>, expected: &[f64], relative: f64) {
        assert_eq!(found.len(), expected.len());
        for (i, (&pixel, &wanted)) in found.iter().zip(expected).enumerate() {
            if wanted.is_nan() {
                assert!(pixel.is_nan(), "pixel {i}: {pixel} against NaN");
                continue;
            }
            let difference = (f64::from(pixel) - wanted).abs();
            assert!(difference <= relative * wanted.abs(), "pixel {i}: {pixel} against {wanted}");
        }
    }

    fn has_card(header: &HduHeader, key: &str) -> bool {
        header.cards.iter().any(|(k, _)| k == key)
    }

    fn assert_marked_linear(header: &HduHeader, bsoften: f64, boffset: f64) {
        use crate::core::imaging::asinh::{linearised_warning, ASINH_LINEARISED_WARNING};

        for key in ["BSOFTEN", "BOFFSET"] {
            assert_eq!(header.get(key), None, "{key}");
            assert!(!has_card(header, key), "{key}");
        }
        assert_eq!(header.get_f64("ABSOFTEN"), Some(bsoften));
        assert_eq!(header.get_f64("ABOFFSET"), Some(boffset));
        assert_eq!(linearised_warning(header), Some(ASINH_LINEARISED_WARNING));
    }

    fn assert_keeps_the_asinh_pair(header: &HduHeader) {
        assert_eq!(header.get_f64("BSOFTEN"), Some(0.25));
        assert_eq!(header.get_f64("BOFFSET"), Some(3.5));
        for key in ["ABSOFTEN", "ABOFFSET"] {
            assert_eq!(header.get(key), None, "{key}");
        }
        assert_eq!(crate::core::imaging::asinh::linearised_warning(header), None);
    }

    #[test]
    fn asinh_scaled_pixels_are_linear_after_load_and_the_header_records_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ps1_stack.fits");
        let mut extra = asinh_pair().to_vec();
        extra.push(("OBJECT", "'ps1     '".into()));
        write_raw_hdus(&path, &[(primary_image_cards("-32", &["3", "2"], &extra), big_endian_f32(&ASINH_STORED))]);
        let file = File::open(&path).unwrap();
        let key = path.to_str().unwrap();

        let loaded = load_fits_image(key).unwrap();
        assert_eq!(loaded.dim(), (2, 3));
        assert_pixels_close(&loaded, &ASINH_LINEAR, 1e-6);
        let auto = extract_image_mmap(&file).unwrap();
        assert_eq!(auto.image.dim(), (2, 3));
        assert_pixels_close(&auto.image, &ASINH_LINEAR, 1e-6);

        for header in [
            auto.header,
            extract_header_mmap(&file).unwrap(),
            extract_header_by_index_merged(&file, 0).unwrap(),
        ] {
            assert_marked_linear(&header, 0.25, 3.5);
            assert_eq!(header.get("OBJECT"), Some("ps1"));
        }
        for header in [extract_header_by_index(&file, 0).unwrap(), read_primary_header(key).unwrap()] {
            assert_keeps_the_asinh_pair(&header);
        }
    }

    #[test]
    fn asinh_linearisation_comes_after_bscale_bzero_and_blank() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("scaled_asinh.fits");
        let mut extra: Vec<(&'static str, String)> =
            vec![("BSCALE", "0.01".into()), ("BZERO", "1.0".into()), ("BLANK", "-32768".into())];
        extra.extend(asinh_pair());
        let data: Vec<u8> = [150i16, -100, 400, -32768].iter().flat_map(|v| v.to_be_bytes()).collect();
        write_raw_hdus(&path, &[(primary_image_cards("16", &["2", "2"], &extra), data)]);

        let image = load_fits_image(path.to_str().unwrap()).unwrap();
        assert_eq!(image.dim(), (2, 2));
        assert_pixels_close(&image, &[5.975, 3.5, 28.4975, f64::NAN], 1e-5);
    }

    #[test]
    fn the_cards_of_the_image_hdu_decide_not_those_of_the_primary() {
        let dir = tempfile::tempdir().unwrap();
        let stored = [0.0f32, 2.5, 5.0, 0.0, 2.5, 5.0];
        let linear = [3.5, 5.975, 28.4975, 3.5, 5.975, 28.4975];
        let mut primary = empty_primary_cards();
        primary.push(("TELESCOP", "'PS1     '".into()));

        let on_extension = dir.path().join("pair_on_extension.fits");
        let mut science = plane_hdu("SCI", 3, 2);
        science.0.extend(asinh_pair());
        science.1 = big_endian_f32(&stored);
        write_raw_hdus(&on_extension, &[(primary.clone(), Vec::new()), science]);
        let file = File::open(&on_extension).unwrap();
        for loaded in [extract_image_mmap(&file).unwrap(), extract_image_mmap_by_index(&file, 1).unwrap()] {
            assert_pixels_close(&loaded.image, &linear, 1e-6);
            assert_marked_linear(&loaded.header, 0.25, 3.5);
            assert_eq!(loaded.header.get("TELESCOP"), Some("PS1"));
        }
        assert_keeps_the_asinh_pair(&extract_header_by_index(&file, 1).unwrap());

        let on_primary = dir.path().join("pair_on_primary.fits");
        primary.extend(asinh_pair());
        let mut science = plane_hdu("SCI", 3, 2);
        science.1 = big_endian_f32(&stored);
        write_raw_hdus(&on_primary, &[(primary, Vec::new()), science]);
        let loaded = extract_image_mmap_by_index(&File::open(&on_primary).unwrap(), 1).unwrap();
        assert_eq!(
            loaded.image.iter().map(|v| v.to_bits()).collect::<Vec<u32>>(),
            stored.iter().map(|v| v.to_bits()).collect::<Vec<u32>>()
        );
        assert_keeps_the_asinh_pair(&loaded.header);
    }

    #[test]
    fn an_unusable_pair_refuses_the_image_and_still_shows_its_header() {
        let dir = tempfile::tempdir().unwrap();
        let cases: [(&[(&'static str, &str, &str)], &str); 4] = [
            (&[("BSOFTEN", "0.25", "0.25")], "BSOFTEN but no BOFFSET"),
            (&[("BOFFSET", "3.5", "3.5")], "BOFFSET but no BSOFTEN"),
            (&[("BSOFTEN", "0", "0"), ("BOFFSET", "3.5", "3.5")], "BSOFTEN = 0"),
            (&[("BSOFTEN", "'abc     '", "abc"), ("BOFFSET", "3.5", "3.5")], "is not a finite number"),
        ];
        for (case, (written, problem)) in cases.into_iter().enumerate() {
            let path = dir.path().join(format!("unusable_{case}.fits"));
            let extra: Vec<(&'static str, String)> = written.iter().map(|(key, raw, _)| (*key, raw.to_string())).collect();
            write_raw_hdus(
                &path,
                &[(primary_image_cards("-32", &["3", "2"], &extra), big_endian_f32(&ASINH_STORED))],
            );
            let file = File::open(&path).unwrap();
            let refusals = [
                extract_image_mmap(&file).err().map(|e| format!("{e:#}")),
                load_fits_image(path.to_str().unwrap()).err().map(|e| format!("{e:#}")),
            ];
            for refusal in refusals {
                let message = refusal.unwrap_or_else(|| panic!("{problem}: the image was read as linear"));
                for fragment in ["HDU 0", problem, "refused"] {
                    assert!(message.contains(fragment), "{problem}: {message}");
                }
            }
            let header = extract_header_mmap(&file).unwrap();
            for key in ["BSOFTEN", "BOFFSET", "ABSOFTEN", "ABOFFSET"] {
                let as_written = written.iter().find(|(k, _, _)| *k == key).map(|(_, _, value)| *value);
                assert_eq!(header.get(key), as_written, "{problem}: {key}");
            }
        }
    }

    #[test]
    fn colour_cubes_and_plane_lists_are_linearised_too() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("asinh_rgb.fits");
        let mut extra: Vec<(&'static str, String)> = vec![("CTYPE3", "'RGB     '".into())];
        extra.extend(asinh_pair());
        let mut cube = cube_hdu("SCI", 2, 2, 3, &extra);
        cube.1 = big_endian_f32(&[0.0, 2.5, 5.0, -5.0, 10.0, 0.0, 2.5, 5.0, -5.0, 10.0, 0.0, 2.5]);
        write_raw_hdus(&path, &[(empty_primary_cards(), Vec::new()), cube]);
        let file = File::open(&path).unwrap();
        let channels: [[f64; 4]; 3] = [
            [3.5, 5.975, 28.4975, -21.4975],
            [2503.499975, 3.5, 5.975, 28.4975],
            [-21.4975, 2503.499975, 3.5, 5.975],
        ];

        let rgb = try_extract_rgb_mmap(&file).unwrap().expect("a marked colour cube");
        assert_marked_linear(&rgb.header, 0.25, 3.5);
        let planes = extract_image_planes_by_index(&file, 1).unwrap();
        assert_eq!(planes.len(), 3);
        for (channel, linear) in channels.iter().enumerate() {
            assert_pixels_close([&rgb.r, &rgb.g, &rgb.b][channel], linear, 1e-6);
            assert_eq!(planes[channel].dim(), (2, 2));
            assert_pixels_close(&planes[channel], linear, 1e-6);
        }
    }

    #[test]
    fn tile_compressed_asinh_pixels_are_linear_after_load() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("fits_compressed")
            .join("rice_i16_asinh.fits");
        let bytes = std::fs::read(&path).unwrap();
        let table = parse_header_at(&bytes, BLOCK_SIZE).unwrap();
        let stored = compressed_guard::decode_planes(&bytes, &table.header, table.data_start).unwrap();
        for ((y, x), value) in [((1, 2), 9.005000114440918f64), ((22, 36), 12.258000373840332)] {
            let decoded = f64::from(stored[0][[y, x]]);
            assert!((decoded - value).abs() < 1e-6, "tile decoder [{y}, {x}] = {decoded} against {value}");
        }

        let image = load_fits_image(path.to_str().unwrap()).unwrap();
        assert_eq!(image.dim(), (23, 37));
        assert!((f64::from(image[[0, 0]]) - 3.0).abs() < 1e-5, "[0, 0] = {}", image[[0, 0]]);
        let samples = [
            ((0, 1), -2090.603759765625f64),
            ((1, 2), 49996.09765625),
            ((3, 4), -1292.5960693359375),
            ((11, 18), -4001.107666015625),
            ((22, 36), 1000256.6875),
            ((22, 0), 3601.360595703125),
        ];
        for ((y, x), linear) in samples {
            let pixel = f64::from(image[[y, x]]);
            assert!((pixel - linear).abs() <= 1e-6 * linear.abs(), "[{y}, {x}] = {pixel} against {linear}");
        }
        let sum: f64 = image.iter().map(|&v| f64::from(v)).sum();
        assert!((sum - 1792590.1351852417).abs() <= 1e-6 * 1792590.1351852417, "sum {sum}");

        let file = File::open(&path).unwrap();
        let planes = extract_image_planes_by_index(&file, 1).unwrap();
        assert_eq!(planes.len(), 1);
        assert_eq!(
            planes[0].iter().map(|v| v.to_bits()).collect::<Vec<u32>>(),
            image.iter().map(|v| v.to_bits()).collect::<Vec<u32>>()
        );

        let header = extract_header_mmap(&file).unwrap();
        assert_marked_linear(&header, 12.5, 3.0);
        assert_eq!(header.get_i64("NAXIS1"), Some(37));
        assert_eq!(header.get_i64("BITPIX"), Some(16));
    }

    #[test]
    fn images_without_the_cards_are_read_as_before() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("plain_mef.fits");
        sci_err_dq_mef(&path, 6, 5, vec![0i32; 30]);
        let loaded = extract_image_mmap(&File::open(&path).unwrap()).unwrap();
        assert_eq!(loaded.image.dim(), (5, 6));
        assert_eq!(
            loaded.image.iter().map(|v| v.to_bits()).collect::<Vec<u32>>(),
            ramp_f32(6, 5).iter().map(|v| v.to_bits()).collect::<Vec<u32>>()
        );
        for key in ["BSOFTEN", "BOFFSET", "ABSOFTEN", "ABOFFSET"] {
            assert_eq!(loaded.header.get(key), None, "{key}");
        }
    }

    #[test]
    #[ignore = "needs ASTROBURST_SCIENCE_DATA_DIR: survey/P1/ps1_A_<g,r,i>_stack_480px.fits"]
    fn real_ps1_cutouts_carry_no_asinh_cards_and_load_unchanged() {
        use sha2::{Digest, Sha256};

        use crate::core::astrometry::gwcs::test_support::env_dir;

        for (band, pixel_sha256, lowest, highest) in [
            ("g", "55770ba138c4afd39b0ce02ab7ad39bb15c06a9f2b990b891b0a687da2b0c2f7", -307.52593994140625f32, 4532.796875f32),
            ("r", "8c497f3e17909076c69c3ce27d8f18ea1e6d38907db2b3ddcb74b95f2f8f499a", -439.5460510253906, 14411.896484375),
            ("i", "e2424a24d1165e51750fef949bfbbf79f850d31d8748964a1799971a17666d77", -1645.451171875, 69730.140625),
        ] {
            let path = env_dir("ASTROBURST_SCIENCE_DATA_DIR")
                .join("survey")
                .join("P1")
                .join(format!("ps1_A_{band}_stack_480px.fits"));
            let file = File::open(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
            let loaded = extract_image_mmap(&file).unwrap();
            let pixels: Vec<u8> = loaded.image.iter().flat_map(|value| value.to_le_bytes()).collect();
            let measured: String = Sha256::digest(&pixels).iter().map(|b| format!("{b:02x}")).collect();
            let minimum = loaded.image.iter().copied().fold(f32::INFINITY, f32::min);
            let maximum = loaded.image.iter().copied().fold(f32::NEG_INFINITY, f32::max);
            println!(
                "{band}: shape {:?}, pixel SHA-256 {measured}, minimum {minimum}, maximum {maximum}",
                loaded.image.dim()
            );
            for key in ["BSOFTEN", "BOFFSET", "ABSOFTEN", "ABOFFSET"] {
                assert_eq!(loaded.header.get(key), None, "{band}: {key}");
            }
            assert_eq!(loaded.image.dim(), (480, 480), "{band}");
            assert_eq!(
                measured, pixel_sha256,
                "plan/goldens/survey/file_facts.json sha256_of_little_endian_pixels of HDU 0, band {band}"
            );
            assert_eq!((minimum, maximum), (lowest, highest), "{band}");
        }
    }

    #[test]
    fn bzip2_bytes_handed_to_an_open_file_reader_are_refused_and_path_readers_decompress_them() {
        use crate::infra::fits::bzip::test_support::bzip2_bytes;
        use crate::infra::fits::bzip::BZIP2_BYTES_REFUSAL;

        let dir = tempfile::tempdir().unwrap();
        let large = dir.path().join("large.fits");
        let mut noisy = plane_hdu("SCI", 64, 64);
        let mut state: u32 = 12345;
        noisy.1 = (0..64 * 64)
            .flat_map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                state.to_be_bytes()
            })
            .collect();
        write_raw_hdus(&large, &[(empty_primary_cards(), Vec::new()), noisy]);
        let small = dir.path().join("small.fits");
        write_raw_hdus(&small, &[(empty_primary_cards(), Vec::new())]);

        let large_bz2 = bzip2_bytes(&std::fs::read(&large).unwrap());
        let small_bz2 = bzip2_bytes(&std::fs::read(&small).unwrap());
        assert!(large_bz2.len() >= BLOCK_SIZE, "one archive must pass the one-block size check");
        assert!(small_bz2.len() < BLOCK_SIZE, "one archive must be shorter than a FITS block");

        for (name, bytes, plain) in [("large.fits.bz2", large_bz2, &large), ("small.fits.bz2", small_bz2, &small)] {
            let bz2 = dir.path().join(name);
            std::fs::write(&bz2, &bytes).unwrap();
            let file = File::open(&bz2).unwrap();
            let errors = [
                extract_image_mmap(&file).err(),
                extract_image_mmap_by_index(&file, 1).err(),
                extract_int_plane_by_index(&file, 1).err(),
                try_extract_rgb_mmap(&file).err(),
                extract_header_mmap(&file).err(),
                extract_header_by_index(&file, 0).err(),
                list_extensions(&file).err(),
                auto_hdu_index(&file).err(),
                read_header_blocks(&file, 0).err(),
                parse_header_at(&bytes, 0).err(),
            ];
            for (i, err) in errors.into_iter().enumerate() {
                let msg = format!("{:#}", err.unwrap_or_else(|| panic!("{name}: reader {i} accepted bzip2 bytes")));
                assert!(msg.contains(BZIP2_BYTES_REFUSAL), "{name}: reader {i}: {msg}");
            }
            assert_eq!(
                read_primary_header(bz2.to_str().unwrap()).unwrap().cards,
                read_primary_header(plain.to_str().unwrap()).unwrap().cards,
                "{name}"
            );
        }

        let large_bz2 = dir.path().join("large.fits.bz2");
        assert_eq!(load_fits_image(&format!("{}#hdu=1", large_bz2.to_str().unwrap())).unwrap().dim(), (64, 64));

        let short = dir.path().join("short.fits.bz2");
        std::fs::write(&short, b"BZh91AY&S").unwrap();
        let file = File::open(&short).unwrap();
        let errors = [
            list_extensions(&file).err(),
            read_header_blocks(&file, 0).err(),
            extract_image_mmap(&file).err(),
            parse_header_at(b"BZh91AY&S", 0).err(),
        ];
        for (i, err) in errors.into_iter().enumerate() {
            let msg = format!("{:#}", err.unwrap_or_else(|| panic!("reader {i} accepted a 9-byte file")));
            assert!(!msg.contains(BZIP2_BYTES_REFUSAL), "reader {i}: {msg}");
        }
    }

    #[test]
    #[ignore = "needs ASTROBURST_SCIENCE_DATA_DIR: survey/S1/frame-r-001462-4-0165.fits.bz2"]
    fn real_sdss_frame_bytes_are_refused_by_open_file_readers() {
        use crate::core::astrometry::gwcs::test_support::env_dir;
        use crate::infra::fits::bzip::BZIP2_BYTES_REFUSAL;

        let path = env_dir("ASTROBURST_SCIENCE_DATA_DIR")
            .join("survey")
            .join("S1")
            .join("frame-r-001462-4-0165.fits.bz2");
        let file = File::open(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        let refusal = format!("{:#}", list_extensions(&file).err().expect("bzip2 bytes are not a FITS header"));
        println!("list_extensions on the compressed frame: {refusal}");
        assert!(refusal.contains(BZIP2_BYTES_REFUSAL), "{refusal}");
        let header = read_primary_header(path.to_str().unwrap()).unwrap();
        println!("primary header through the path reader: BUNIT = {:?}", header.get("BUNIT"));
        assert_eq!(header.get("BUNIT"), Some("nanomaggy"));
    }

    #[test]
    fn the_colour_cube_refusal_names_the_plane_key() {
        let dir = tempfile::tempdir().unwrap();

        let marked = dir.path().join("rgb_with_mask.fits");
        write_raw_hdus(
            &marked,
            &[
                (empty_primary_cards(), Vec::new()),
                cube_hdu("SCI", 4, 3, 3, &[("CTYPE3", "'RGB     '".into())]),
                plane_hdu("MASK", 4, 3),
            ],
        );
        let msg = format!("{:#}", auto_hdu_index(&File::open(&marked).unwrap()).unwrap_err());
        assert!(msg.contains("open it explicitly with #hdu=2"), "{msg}");
        assert!(msg.contains("one plane of the cube opens with #hdu=1&plane=<n> (n from 0 to 2)"), "{msg}");

        let primary_cube = dir.path().join("primary_rgb_with_weight.fits");
        let data: Vec<u8> = (0..4 * 3 * 3).flat_map(|i| (i as f32).to_be_bytes()).collect();
        write_raw_hdus(
            &primary_cube,
            &[(primary_image_cards("-32", &["4", "3", "3"], &[]), data), plane_hdu("WHT", 4, 3)],
        );
        let msg = format!("{:#}", auto_hdu_index(&File::open(&primary_cube).unwrap()).unwrap_err());
        assert!(msg.contains("#hdu=0&plane=<n> (n from 0 to 2)"), "{msg}");
    }

    #[test]
    fn a_tile_compressed_colour_cube_gets_no_plane_hint() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("compressed_rgb.fits");
        let (mut cards, data) = compressed_image_hdu(&[4, 3, 3]);
        for card in cards.iter_mut().filter(|(key, _)| *key == "EXTNAME") {
            card.1 = "'RGB     '".into();
        }
        write_raw_hdus(&path, &[(empty_primary_cards(), Vec::new()), (cards, data), plane_hdu("MASK", 4, 3)]);

        let msg = format!("{:#}", auto_hdu_index(&File::open(&path).unwrap()).unwrap_err());
        assert!(msg.contains("holds an RGB colour cube"), "{msg}");
        assert!(!msg.contains("&plane="), "{msg}");
    }

    #[test]
    fn a_cube_labelled_with_bands_opens_on_its_first_band_and_never_as_a_colour_composite() {
        let dir = tempfile::tempdir().unwrap();
        let open = |name: &str, hdus: &[(Vec<(&'static str, String)>, Vec<u8>)]| {
            let path = dir.path().join(name);
            write_raw_hdus(&path, hdus);
            File::open(path).unwrap()
        };
        let rgb_beside_mask = |bands: &[(&'static str, String)]| {
            vec![(empty_primary_cards(), Vec::new()), cube_hdu("RGB", 4, 3, 3, bands), plane_hdu("MASK", 4, 3)]
        };
        let gri = [("BANDS", "'gri     '".to_string())];
        let first_plane: Vec<f32> = (0..12).map(|v| v as f32).collect();

        let labelled = open("labelled.fits", &rgb_beside_mask(&gri));
        assert!(try_extract_rgb_mmap(&labelled).unwrap().is_none());
        assert_eq!(auto_hdu_index(&labelled).unwrap(), 1);
        let first = extract_image_mmap(&labelled).unwrap();
        assert_eq!(first.image.dim(), (3, 4));
        assert_eq!(first.image.iter().copied().collect::<Vec<f32>>(), first_plane);
        assert_eq!(first.selected_extension.as_deref(), Some("RGB (plane 1 of 3)"));
        let header = extract_header_mmap(&labelled).unwrap();
        assert_eq!(header.get("BANDS"), Some("gri"));
        assert_eq!(header.get_i64("NAXIS3"), Some(3));

        for (name, bands) in [("unlabelled.fits", Vec::new()), ("four_labels.fits", vec![("BANDS", "'griz    '".to_string())])] {
            let composite = open(name, &rgb_beside_mask(&bands));
            assert!(try_extract_rgb_mmap(&composite).unwrap().is_some(), "{name}");
            let msg = format!("{:#}", auto_hdu_index(&composite).unwrap_err());
            assert!(msg.contains("holds an RGB colour cube"), "{name}: {msg}");
            assert!(msg.contains("#hdu=1&plane=<n> (n from 0 to 2)"), "{name}: {msg}");
        }

        let mut with_science = rgb_beside_mask(&gri);
        with_science.push(plane_hdu("SCI", 4, 3));
        let with_science = open("labelled_with_sci.fits", &with_science);
        assert_eq!(auto_hdu_index(&with_science).unwrap(), 3);
        assert!(try_extract_rgb_mmap(&with_science).unwrap().is_none());

        let five = open(
            "five_bands.fits",
            &[(empty_primary_cards(), Vec::new()), cube_hdu("IMG", 4, 3, 5, &[("BANDS", "'ugriz   '".into())])],
        );
        assert_eq!(auto_hdu_index(&five).unwrap(), 1);
        let first = extract_image_mmap(&five).unwrap();
        assert_eq!(first.image.iter().copied().collect::<Vec<f32>>(), first_plane);
        assert_eq!(first.selected_extension.as_deref(), Some("IMG (plane 1 of 5)"));
    }
    fn fitsio_fixture(name: &str) -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures").join("fitsio").join(name)
    }

    fn fitsio_goldens() -> serde_json::Value {
        let path = fitsio_fixture("astropy_fitsio_goldens.json");
        let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("golden {} unreadable: {e}", path.display()));
        serde_json::from_str(&text).unwrap_or_else(|e| panic!("golden is not JSON: {e}"))
    }

    const NEVER_INHERITED_GOLDEN_KEYS: [&str; 7] = ["BUNIT", "CRVAL1", "CTYPE1", "DATAMAX", "NAXIS3", "SIMPLE", "EXTEND"];

    #[test]
    fn merged_header_of_an_extension_does_not_take_structure_range_or_wcs_from_a_primary_with_data() {
        let goldens = fitsio_goldens();
        let cases = goldens["merged_headers"].as_array().expect("scripts/oracle/fitsio_review_goldens.py, astropy 8.0.2");
        assert_eq!(cases.len(), 4);
        for case in cases {
            let name = case["file"].as_str().unwrap();
            let file = File::open(fitsio_fixture(name)).unwrap();
            let merged = extract_header_by_index_merged(&file, 1).unwrap();
            let astropy = &case["astropy_header_1"];
            assert_eq!(merged.get("EXTNAME"), astropy["EXTNAME"].as_str(), "{name}");
            assert_eq!(merged.get_i64("NAXIS"), astropy["NAXIS"].as_i64(), "{name}");
            for key in NEVER_INHERITED_GOLDEN_KEYS {
                assert!(astropy[key].is_null(), "{name}: the golden shows {key} in the extension itself");
                assert_eq!(merged.get(key), None, "{name}: {key} came from the primary");
                assert!(!merged.cards.iter().any(|(k, _)| k == key), "{name}: {key} card came from the primary");
            }
            let inherits_observation_cards = name == "empty_primary_sci.fits";
            assert_eq!(merged.get("TELESCOP"), inherits_observation_cards.then_some("JWST"), "{name}");
            assert_eq!(merged.get("FILTER"), inherits_observation_cards.then_some("F200W"), "{name}");
        }
    }

    #[test]
    fn a_repeated_keyword_reads_the_first_card_like_astropy() {
        let goldens = fitsio_goldens();
        let golden = &goldens["duplicate_keys"];
        let file = File::open(fitsio_fixture(golden["file"].as_str().unwrap())).unwrap();
        let header = extract_header_mmap(&file).unwrap();
        assert_eq!(header.get_f64("EXPTIME"), golden["astropy_exptime"].as_f64());
        assert_eq!(header.get("BUNIT"), golden["astropy_bunit"].as_str());
        assert_eq!(header.is_string_value("BUNIT"), Some(true));
        assert_eq!(header.cards.iter().filter(|(k, _)| k == "EXPTIME").count() as u64, golden["exptime_cards"].as_u64().unwrap());
        let positioned = read_header_blocks(&file, 0).unwrap().header;
        assert_eq!(positioned.get_f64("EXPTIME"), golden["astropy_exptime"].as_f64());
    }

    #[test]
    fn a_compressed_image_with_a_gap_before_its_heap_is_refused_naming_theap() {
        let goldens = fitsio_goldens();
        let golden = &goldens["heap_gap"];
        assert_eq!(golden["astropy_identical_to_ungapped"].as_bool(), Some(true));
        let path = fitsio_fixture(golden["file"].as_str().unwrap());
        match load_fits_image(path.to_str().unwrap()) {
            Err(error) => assert!(format!("{error:#}").contains("THEAP"), "{error:#}"),
            Ok(image) => {
                let sum: f64 = image.iter().map(|&v| f64::from(v)).sum();
                assert_eq!(Some(sum), golden["astropy_sum"].as_f64(), "pixels other than the ones astropy decodes");
            }
        }
    }

    #[test]
    fn loading_one_hdu_in_read_mode_reads_only_that_data_unit() {
        use crate::infra::fits::file_bytes::bytes_read_on_this_thread;

        const SIDE: usize = 724;
        let plane_bytes = SIDE * SIDE * 4;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("three_planes.fits");
        let plane = |scale: f32| HduData::F32((0..SIDE * SIDE).map(|i| (i % 1000) as f32 * scale).collect());
        write_test_mef(
            &path,
            &[],
            &[
                TestHdu { extname: Some("SCI"), extver: Some(1), cols: SIDE, rows: SIDE, data: plane(1.0), extra_cards: vec![] },
                TestHdu { extname: Some("ERR"), extver: Some(1), cols: SIDE, rows: SIDE, data: plane(0.5), extra_cards: vec![] },
                TestHdu { extname: Some("WHT"), extver: Some(1), cols: SIDE, rows: SIDE, data: plane(0.25), extra_cards: vec![] },
            ],
        );
        let file = File::open(&path).unwrap();
        let mapped = extract_image_by_index_with_mode(&file, 2, IoMode::Mmap).unwrap();
        let before = bytes_read_on_this_thread() + test_counters::header_bytes_read_on_this_thread();
        let read = extract_image_by_index_with_mode(&file, 2, IoMode::Read).unwrap();
        let fetched = bytes_read_on_this_thread() + test_counters::header_bytes_read_on_this_thread() - before;
        assert_eq!(read.image, mapped.image);
        assert_eq!(read.image[[0, 2]], 1.0);
        assert_eq!(read.header.cards, mapped.header.cards);
        assert!(
            fetched < plane_bytes + 64 * 1024,
            "read mode fetched {fetched} bytes to load one HDU of {plane_bytes} bytes from a file of {} bytes",
            std::fs::metadata(&path).unwrap().len()
        );
    }

    fn quantized_rgb_cube(dir: &std::path::Path) -> std::path::PathBuf {
        let path = dir.join("quantized_rgb.fits");
        let channel = |seed: f32| Array2::from_shape_fn((24, 40), |(y, x)| seed + ((y * 37 + x * 11) % 97) as f32 * 0.37);
        crate::infra::fits::writer::write_fits_rgb_rice(
            path.to_str().unwrap(),
            &channel(10.0),
            &channel(500.0),
            &channel(-30.0),
            None,
            -32,
            16.0,
        )
        .unwrap();
        path
    }

    fn pixel_bits(image: &Array2<f32>) -> Vec<u32> {
        image.iter().map(|v| v.to_bits()).collect()
    }

    #[test]
    fn one_plane_of_a_row_tiled_compressed_cube_decodes_only_its_own_tiles() {
        use crate::infra::fits::compressed_guard::tile_rows_decoded_on_this_thread;

        let dir = tempfile::tempdir().unwrap();
        let path = quantized_rgb_cube(dir.path());
        let file = File::open(&path).unwrap();
        let table = extract_header_by_index(&file, 1).unwrap();
        assert_eq!(table.get("ZQUANTIZ").map(str::trim), Some("SUBTRACTIVE_DITHER_1"), "the cube must exercise the dither seed");
        let tiles_per_plane = table.get_i64("NAXIS2").unwrap() as u64 / 3;
        assert_eq!(tiles_per_plane, table.get_i64("ZNAXIS2").unwrap() as u64);
        let whole = extract_image_planes_by_index(&file, 1).unwrap();
        assert_eq!(whole.len(), 3);

        let before = tile_rows_decoded_on_this_thread();
        let first = extract_image_mmap_by_index(&file, 1).unwrap().image;
        assert_eq!(tile_rows_decoded_on_this_thread() - before, tiles_per_plane, "plane 0 needs the tiles of plane 0 only");
        assert_eq!(pixel_bits(&first), pixel_bits(&whole[0]));
        for (index, plane) in whole.iter().enumerate() {
            let alone = extract_image_plane_by_index(&file, 1, index).unwrap();
            assert_eq!(pixel_bits(&alone), pixel_bits(plane), "plane {index} decoded alone differs from the whole cube decode");
        }
        let err = extract_image_plane_by_index(&file, 1, 3).unwrap_err();
        assert!(format!("{err:#}").contains("plane 3 is out of range"), "{err:#}");
    }

    #[test]
    fn a_cube_whose_naxis3_runs_past_the_file_names_the_hdu_and_the_cards() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("long_naxis3.fits");
        let (mut cards, data) = cube_hdu("SCI", 4, 3, 2, &[]);
        for card in cards.iter_mut().filter(|(key, _)| *key == "NAXIS3") {
            card.1 = "100".into();
        }
        write_raw_hdus(&path, &[(empty_primary_cards(), Vec::new()), (cards, data)]);
        let file = File::open(&path).unwrap();
        let expected = "HDU 1 (SCI): image data exceeds file size: header declares 4800 bytes of image data \
                        (NAXIS1=4 x NAXIS2=3 x NAXIS3=100, BITPIX=-32) but only 2880 bytes follow the header";

        let whole = format!("{:#}", extract_image_planes_by_index(&file, 1).unwrap_err());
        let last = format!("{:#}", extract_image_plane_by_index(&file, 1, 99).unwrap_err());

        assert_eq!(whole, expected);
        assert_eq!(last, expected);
        assert_eq!(extract_image_plane_by_index(&file, 1, 0).unwrap().dim(), (3, 4));
    }

    #[test]
    fn one_plane_of_an_uncompressed_cube_is_read_by_its_index() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rateints.fits");
        let flags: Vec<u8> = (0..4 * 3 * 3).flat_map(|i| (i as i32 * 3).to_be_bytes()).collect();
        let dq_cards: Vec<(&'static str, String)> = vec![
            ("XTENSION", "'IMAGE   '".into()),
            ("BITPIX", "32".into()),
            ("NAXIS", "3".into()),
            ("NAXIS1", "4".into()),
            ("NAXIS2", "3".into()),
            ("NAXIS3", "3".into()),
            ("PCOUNT", "0".into()),
            ("GCOUNT", "1".into()),
            ("EXTNAME", "'DQ      '".into()),
        ];
        write_raw_hdus(&path, &[(empty_primary_cards(), Vec::new()), cube_hdu("SCI", 4, 3, 3, &[]), (dq_cards, flags)]);
        let file = File::open(&path).unwrap();
        for plane in 0..3 {
            let image = extract_image_plane_by_index(&file, 1, plane).unwrap();
            assert_eq!(image.dim(), (3, 4));
            let expected: Vec<f32> = (plane * 12..(plane + 1) * 12).map(|i| i as f32).collect();
            assert_eq!(image.iter().copied().collect::<Vec<f32>>(), expected, "integration {plane}");
            let dq = extract_int_plane_at(&file, 2, plane).unwrap();
            let expected: Vec<u32> = (plane * 12..(plane + 1) * 12).map(|i| i as u32 * 3).collect();
            assert_eq!(dq.bits.iter().copied().collect::<Vec<u32>>(), expected, "integration {plane}");
        }
        for err in [
            format!("{:#}", extract_image_plane_by_index(&file, 1, 3).unwrap_err()),
            format!("{:#}", extract_int_plane_at(&file, 2, 3).unwrap_err()),
        ] {
            assert!(err.contains("plane 3 is out of range") && err.contains("3 planes"), "{err}");
        }
    }

    #[test]
    fn a_file_that_is_not_fits_is_refused_after_one_block() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.fits");
        std::fs::write(&path, vec![0x41u8; 8 * 1024 * 1024]).unwrap();
        let file = File::open(&path).unwrap();
        let before = test_counters::header_bytes_read_on_this_thread();
        let error = format!("{:#}", list_extensions(&file).unwrap_err());
        let fetched = test_counters::header_bytes_read_on_this_thread() - before;
        assert!(fetched <= BLOCK_SIZE, "{fetched} bytes were read before the file was refused");
        assert!(error.contains("not a FITS file"), "{error}");
        let mapped = format!("{:#}", extract_image_by_index_with_mode(&file, 0, IoMode::Mmap).err().unwrap());
        assert!(mapped.contains("not a FITS file"), "{mapped}");
    }

    #[test]
    fn a_header_without_an_end_card_is_refused_at_the_size_limit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("no_end.fits");
        let mut bytes = raw_header_block(&["SIMPLE  =                    T", "BITPIX  =                    8", "NAXIS   =                    0"]);
        bytes.truncate(BLOCK_SIZE);
        let comment: Vec<u8> = format!("{:<80}", "COMMENT filler").into_bytes();
        bytes[3 * 80..4 * 80].copy_from_slice(&comment);
        let blocks = MAX_HEADER_BLOCKS + 8;
        let mut file_bytes = bytes.clone();
        for _ in 1..blocks {
            file_bytes.extend(comment.iter().cycle().take(BLOCK_SIZE));
        }
        std::fs::write(&path, &file_bytes).unwrap();
        let file = File::open(&path).unwrap();
        let before = test_counters::header_bytes_read_on_this_thread();
        let error = format!("{:#}", list_extensions(&file).unwrap_err());
        let fetched = test_counters::header_bytes_read_on_this_thread() - before;
        assert!(error.contains("no END card"), "{error}");
        assert!(fetched <= MAX_HEADER_BLOCKS * BLOCK_SIZE, "{fetched}");
        let in_memory = format!("{:#}", parse_header_at(&file_bytes, 0).err().unwrap());
        assert!(in_memory.contains("no END card"), "{in_memory}");
    }

    #[test]
    fn a_damaged_later_header_is_reported_with_its_offset() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("damaged_err.fits");
        write_raw_hdus(&path, &[(empty_primary_cards(), Vec::new()), plane_hdu("SCI", 4, 3), plane_hdu("ERR", 4, 3)]);
        let intact = list_extensions_with_warning(&File::open(&path).unwrap()).unwrap();
        assert_eq!(intact.extensions.len(), 3);
        assert_eq!(intact.walk_warning, None);
        let offset = intact.extensions[2].header_start;

        let mut bytes = std::fs::read(&path).unwrap();
        bytes[offset..offset + 8].copy_from_slice(b"JUNKJUNK");
        std::fs::write(&path, &bytes).unwrap();
        let file = File::open(&path).unwrap();
        let damaged = list_extensions_with_warning(&file).unwrap();
        assert_eq!(damaged.extensions.len(), 2, "the HDUs before the damage stay readable");
        let warning = damaged.walk_warning.expect("losing HDUs is reported");
        assert!(warning.contains(&format!("offset {offset}")), "{warning}");
        assert!(warning.contains("JUNKJUNK"), "{warning}");
        assert_eq!(list_extensions(&file).unwrap().len(), 2);

        bytes.truncate(offset);
        bytes.extend(vec![0u8; BLOCK_SIZE]);
        std::fs::write(&path, &bytes).unwrap();
        let padded = list_extensions_with_warning(&File::open(&path).unwrap()).unwrap();
        assert_eq!(padded.extensions.len(), 2);
        assert_eq!(padded.walk_warning, None, "a trailing block of zeros is padding, not a lost HDU");
    }

    #[test]
    fn a_non_finite_or_zero_scale_card_is_refused_naming_the_card() {
        let dir = tempfile::tempdir().unwrap();
        for (n, (key, value)) in [("BSCALE", "NaN"), ("BSCALE", "inf"), ("BSCALE", "0"), ("BSCALE", "0.0"), ("BZERO", "NaN"), ("BZERO", "-Infinity")]
            .into_iter()
            .enumerate()
        {
            let path = dir.path().join(format!("scale_{n}.fits"));
            write_test_mef(
                &path,
                &[],
                &[TestHdu { extname: Some("SCI"), extver: None, cols: 2, rows: 2, data: HduData::I16(vec![1, 2, 3, 4]), extra_cards: vec![(key, value.to_string())] }],
            );
            let error = match load_fits_image(&format!("{}#hdu=1", path.display())) {
                Ok(image) => panic!("{key} = {value} was accepted and gave {image:?}"),
                Err(error) => format!("{error:#}"),
            };
            assert!(error.contains(key) && error.contains("cannot be scaled"), "{key} = {value}: {error}");
        }
        let path = dir.path().join("scale_ok.fits");
        write_test_mef(
            &path,
            &[],
            &[TestHdu { extname: Some("SCI"), extver: None, cols: 2, rows: 2, data: HduData::I16(vec![1, 2, 3, 4]), extra_cards: vec![("BSCALE", "2.0".into()), ("BZERO", "0".into())] }],
        );
        assert_eq!(load_fits_image(&format!("{}#hdu=1", path.display())).unwrap().iter().copied().collect::<Vec<f32>>(), vec![2.0, 4.0, 6.0, 8.0]);
    }

    #[test]
    fn reading_the_primary_header_of_a_gzip_file_makes_no_decompressed_copy() {
        use std::io::Write;

        let dir = tempfile::tempdir().unwrap();
        let plain = dir.path().join("light.fits");
        write_test_mef(
            &plain,
            &[("OBJECT", "'M 31    '".into()), ("EXPTIME", "120.0".into())],
            &[TestHdu { extname: Some("SCI"), extver: None, cols: 64, rows: 64, data: HduData::F32(ramp_f32(64, 64)), extra_cards: vec![] }],
        );
        let gz = dir.path().join("light.fits.gz");
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(&std::fs::read(&plain).unwrap()).unwrap();
        std::fs::write(&gz, encoder.finish().unwrap()).unwrap();

        let before = crate::infra::fits::gzip::test_support::decodes_on_this_thread();
        let header = read_primary_header(gz.to_str().unwrap()).unwrap();
        assert_eq!(crate::infra::fits::gzip::test_support::decodes_on_this_thread() - before, 0, "a header read must not decompress the file to disk");
        assert_eq!(header.cards, read_primary_header(plain.to_str().unwrap()).unwrap().cards);
        assert_eq!(header.get("OBJECT"), Some("M 31"));
    }
}
