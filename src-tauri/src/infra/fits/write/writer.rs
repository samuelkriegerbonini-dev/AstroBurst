use anyhow::{bail, Context, Result};
use fitsio_pure::compress::{compress_image_hdu, DitherSeed, Quantize, TileCompression};
use ndarray::Array2;
use rayon::prelude::*;
use std::borrow::Cow;
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use crate::core::astrometry::wcs::SIP_RESIDUAL_KEYS;
use crate::types::header::HduHeader;

const FITS_BLOCK_SIZE: usize = 2880;

const WCS_PREFIXES: &[&str] = &[
    "CRPIX", "CRVAL", "CDELT", "CTYPE", "CUNIT", "CROTA",
    "CD1_1", "CD1_2", "CD2_1", "CD2_2",
    "PC1_1", "PC1_2", "PC2_1", "PC2_2",
    "PC001001", "PC001002", "PC002001", "PC002002",
    "CD001001", "CD001002", "CD002001", "CD002002",
    "LONPOLE", "LATPOLE", "RADESYS", "EQUINOX", "EPOCH",
    "A_ORDER", "B_ORDER", "AP_ORDER", "BP_ORDER",
    "A_", "B_", "AP_", "BP_",
    "PV1_", "PV2_",
    "WCSAXES", "WCSNAME",
];

pub(crate) fn is_wcs_card(key: &str) -> bool {
    WCS_PREFIXES.iter().any(|p| key.starts_with(p)) || SIP_RESIDUAL_KEYS.contains(&key)
}

pub fn filter_header(header: &HduHeader, copy_wcs: bool, copy_metadata: bool) -> Option<HduHeader> {
    if !copy_wcs && !copy_metadata {
        return None;
    }
    if copy_wcs && copy_metadata {
        return Some(header.clone());
    }
    let mut filtered = HduHeader::empty();
    for (key, value) in &header.cards {
        if is_wcs_card(key.trim()) == copy_wcs {
            filtered.cards.push((key.clone(), value.clone()));
            if !matches!(key.trim(), "HISTORY" | "COMMENT" | "") {
                filtered.index.insert(key.clone(), value.clone());
            }
        }
    }
    filtered.inherit_string_keys(header);
    if filtered.cards.is_empty() {
        None
    } else {
        Some(filtered)
    }
}

const LAYOUT_CARDS: &[&str] = &[
    "SIMPLE", "XTENSION", "BITPIX", "NAXIS", "EXTEND", "PCOUNT", "GCOUNT", "BZERO", "BSCALE",
    "BLANK", "END", "CHECKSUM", "DATASUM", "TFIELDS", "THEAP",
    "ZIMAGE", "ZCMPTYPE", "ZBITPIX", "ZNAXIS", "ZQUANTIZ", "ZDITHER0", "ZMASKCMP", "ZSIMPLE",
    "ZTENSION", "ZEXTEND", "ZBLOCKED", "ZPCOUNT", "ZGCOUNT", "ZHECKSUM", "ZDATASUM", "ZSCALE",
    "ZZERO", "ZBLANK",
];

const LAYOUT_INDEXED_PREFIXES: &[&str] = &[
    "NAXIS", "TTYPE", "TFORM", "TUNIT", "TDIM", "TNULL", "TSCAL", "TZERO", "TDISP", "TBCOL",
    "ZNAXIS", "ZTILE", "ZNAME", "ZVAL",
];

fn has_index_suffix(key: &str, prefix: &str) -> bool {
    key.strip_prefix(prefix)
        .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
}

pub(crate) fn is_layout_card(key: &str) -> bool {
    LAYOUT_CARDS.contains(&key) || LAYOUT_INDEXED_PREFIXES.iter().any(|p| has_index_suffix(key, p))
}

fn pad_to_block(writer: &mut BufWriter<File>, bytes_written: usize, fill: u8) -> Result<()> {
    let remainder = bytes_written % FITS_BLOCK_SIZE;
    if remainder != 0 {
        let padding = FITS_BLOCK_SIZE - remainder;
        writer.write_all(&vec![fill; padding])?;
    }
    Ok(())
}

fn build_value_card(key: &str, value: &str, comment: &str) -> [u8; 80] {
    let mut card = format!("{:<8}= {:>20}", key, value);
    if !comment.is_empty() {
        card = format!("{} / {}", card, comment);
    }
    let truncated = truncate_str_bytes(&card, 80);
    let mut out = [b' '; 80];
    out[..truncated.len()].copy_from_slice(truncated);
    out
}

fn write_header_card(writer: &mut BufWriter<File>, key: &str, value: &str, comment: &str) -> Result<usize> {
    writer.write_all(&build_value_card(key, value, comment))?;
    Ok(80)
}

fn write_string_header_card(writer: &mut BufWriter<File>, key: &str, value: &str) -> Result<usize> {
    let mut buf = Vec::new();
    push_header_card(&mut buf, key, value);
    writer.write_all(&buf)?;
    Ok(buf.len())
}

fn write_header_end(writer: &mut BufWriter<File>, bytes_written: usize) -> Result<usize> {
    let end_card = format!("{:<80}", "END");
    writer.write_all(end_card.as_bytes())?;
    let total = bytes_written + 80;
    pad_to_block(writer, total, b' ')?;
    Ok(total)
}

const I16_BLANK: i16 = i16::MIN;

const RGB_AXIS_TYPE: &str = "RGB";

fn write_be_slice<T: Copy>(
    writer: &mut BufWriter<File>,
    slice: &[T],
    encode: impl Fn(T) -> [u8; 4],
) -> Result<()> {
    const CHUNK: usize = 16384;
    let mut be_buf = vec![0u8; CHUNK * 4];

    for chunk in slice.chunks(CHUNK) {
        let buf = &mut be_buf[..chunk.len() * 4];
        chunk
            .iter()
            .zip(buf.chunks_exact_mut(4))
            .for_each(|(&val, out)| out.copy_from_slice(&encode(val)));
        writer.write_all(buf)?;
    }

    Ok(())
}

fn write_f32_slice_as_be(writer: &mut BufWriter<File>, slice: &[f32]) -> Result<()> {
    write_be_slice(writer, slice, f32::to_be_bytes)
}

fn write_i16_slice_as_be(writer: &mut BufWriter<File>, data: &[f32], bzero: f64, bscale: f64) -> Result<()> {
    const CHUNK: usize = 16384;
    let mut be_buf = vec![0u8; CHUNK * 2];

    for chunk in data.chunks(CHUNK) {
        let buf = &mut be_buf[..chunk.len() * 2];
        chunk
            .iter()
            .zip(buf.chunks_exact_mut(2))
            .for_each(|(&val, out)| {
                let raw = if val.is_finite() {
                    let physical = ((val as f64) - bzero) / bscale;
                    physical.clamp((I16_BLANK as f64) + 1.0, i16::MAX as f64).round() as i16
                } else {
                    I16_BLANK
                };
                out.copy_from_slice(&raw.to_be_bytes());
            });
        writer.write_all(buf)?;
    }

    Ok(())
}

fn write_f64_slice_as_be(writer: &mut BufWriter<File>, data: &[f32]) -> Result<()> {
    const CHUNK: usize = 16384;
    let mut be_buf = vec![0u8; CHUNK * 8];

    for chunk in data.chunks(CHUNK) {
        let buf = &mut be_buf[..chunk.len() * 8];
        chunk
            .iter()
            .zip(buf.chunks_exact_mut(8))
            .for_each(|(&val, out)| {
                out.copy_from_slice(&(val as f64).to_be_bytes());
            });
        writer.write_all(buf)?;
    }

    Ok(())
}

fn compute_bzero_bscale(data: &[f32]) -> (f64, f64) {
    compute_bzero_bscale_slices(&[data])
}

fn compute_bzero_bscale_slices(slices: &[&[f32]]) -> (f64, f64) {
    let mut dmin = f64::INFINITY;
    let mut dmax = f64::NEG_INFINITY;
    for data in slices {
        for &v in *data {
            let v = v as f64;
            if v.is_finite() {
                if v < dmin { dmin = v; }
                if v > dmax { dmax = v; }
            }
        }
    }
    if !dmin.is_finite() || !dmax.is_finite() {
        return (32768.0, 1.0);
    }
    if dmax - dmin < 1e-30 {
        return (dmin, 1.0);
    }
    let bscale = (dmax - dmin) / 65534.0;
    let bzero = dmin + bscale * 32767.0;
    (bzero, bscale)
}

fn compute_bzero_bscale_array(data: &Array2<f32>) -> (f64, f64) {
    let slice = data.as_slice().unwrap_or(&[]);
    compute_bzero_bscale(slice)
}

fn write_array_with_bitpix(
    writer: &mut BufWriter<File>,
    data: &Array2<f32>,
    bitpix: i32,
    bzero: f64,
    bscale: f64,
) -> Result<usize> {
    let slice = data.as_slice().context("Array not contiguous")?;
    match bitpix {
        16 => {
            write_i16_slice_as_be(writer, slice, bzero, bscale)?;
            Ok(slice.len() * 2)
        }
        -64 => {
            write_f64_slice_as_be(writer, slice)?;
            Ok(slice.len() * 8)
        }
        _ => {
            write_f32_slice_as_be(writer, slice)?;
            Ok(slice.len() * 4)
        }
    }
}

fn write_slice_with_bitpix(
    writer: &mut BufWriter<File>,
    slice: &[f32],
    bitpix: i32,
    bzero: f64,
    bscale: f64,
) -> Result<usize> {
    match bitpix {
        16 => {
            write_i16_slice_as_be(writer, slice, bzero, bscale)?;
            Ok(slice.len() * 2)
        }
        -64 => {
            write_f64_slice_as_be(writer, slice)?;
            Ok(slice.len() * 8)
        }
        _ => {
            write_f32_slice_as_be(writer, slice)?;
            Ok(slice.len() * 4)
        }
    }
}

fn truncate_str_bytes(s: &str, max: usize) -> &[u8] {
    if s.len() <= max {
        return s.as_bytes();
    }
    let mut end = max;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s.as_bytes()[..end]
}

const CARD_LEN: usize = 80;
const COMMENTARY_WIDTH: usize = 72;
const VALUE_START: usize = 10;
const FIXED_VALUE_END: usize = 30;
const MIN_QUOTED_LEN: usize = 9;
const MAX_STRING_CONTENT: usize = 68;
const LONG_STRING_CHUNK: usize = 67;
const HIERARCH_PREFIX: &str = "HIERARCH ";
const CONTINUE_HEAD: &str = "CONTINUE  ";

fn is_fits_number(text: &str, allow_zero_padding: bool) -> bool {
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    let unsigned = text.strip_prefix(['+', '-']).unwrap_or(text);
    let (mantissa, exponent) = match unsigned.find(['E', 'e', 'D', 'd']) {
        Some(i) => (&unsigned[..i], Some(&unsigned[i + 1..])),
        None => (unsigned, None),
    };
    let (int_part, frac_part) = match mantissa.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (mantissa, None),
    };
    let mantissa_ok = digits(int_part)
        && frac_part.is_none_or(digits)
        && (!int_part.is_empty() || frac_part.is_some_and(|f| !f.is_empty()));
    let exponent_ok = exponent.is_none_or(|e| {
        let e = e.strip_prefix(['+', '-']).unwrap_or(e);
        !e.is_empty() && digits(e)
    });
    let zero_padded = int_part.len() > 1 && int_part.starts_with('0');
    mantissa_ok && exponent_ok && (allow_zero_padding || !zero_padded)
}

fn fits_literal_text(value: &str, allow_zero_padding: bool) -> Option<String> {
    let text = value.trim();
    if text == "T" || text == "F" {
        return Some(text.to_string());
    }
    if !is_fits_number(text, allow_zero_padding) {
        return None;
    }
    if text.len() <= CARD_LEN - VALUE_START {
        return Some(text.to_ascii_uppercase());
    }
    let v: f64 = text.replace(['D', 'd'], "E").parse().ok()?;
    v.is_finite().then(|| format!("{v:E}"))
}

fn quoted_fits_string(value: &str) -> Vec<u8> {
    let mut out = vec![b'\''];
    let mut utf8 = [0u8; 4];
    for ch in value.chars() {
        let unit: &[u8] = if ch == '\'' { b"''" } else { ch.encode_utf8(&mut utf8).as_bytes() };
        if out.len() - 1 + unit.len() > MAX_STRING_CONTENT {
            break;
        }
        out.extend_from_slice(unit);
    }
    while out.len() < MIN_QUOTED_LEN {
        out.push(b' ');
    }
    out.push(b'\'');
    out
}

fn is_fits_keyword(key: &str) -> bool {
    key.len() <= 8
        && key
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

#[derive(Clone, Copy)]
enum ValueType {
    Inferred,
    Text,
    Literal,
}

fn source_value_type(source: &HduHeader, key: &str) -> ValueType {
    match source.is_string_value(key) {
        None => ValueType::Inferred,
        Some(true) => ValueType::Text,
        Some(false) => ValueType::Literal,
    }
}

fn push_header_card(out: &mut Vec<u8>, key: &str, value: &str) {
    push_typed_card(out, key, value, ValueType::Inferred);
}

fn push_source_card(out: &mut Vec<u8>, key: &str, value: &str, source: &HduHeader) {
    push_typed_card(out, key, value, source_value_type(source, key));
}

fn literal_of(value: &str, value_type: ValueType) -> Option<String> {
    match value_type {
        ValueType::Text => None,
        ValueType::Inferred => fits_literal_text(value, false),
        ValueType::Literal => fits_literal_text(value, true),
    }
}

fn push_padded_card(out: &mut Vec<u8>, text: &str) {
    let bytes = truncate_str_bytes(text, CARD_LEN);
    out.extend_from_slice(bytes);
    out.resize(out.len() + CARD_LEN - bytes.len(), b' ');
}

fn is_hierarch_name(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|b| (b' '..=b'~').contains(&b) && b != b'=')
}

fn hierarch_card_text(name: &str, value: &str, value_type: ValueType) -> Option<String> {
    if !is_hierarch_name(name) {
        return None;
    }
    let field = literal_of(value, value_type).unwrap_or_else(|| String::from_utf8_lossy(&quoted_fits_string(value)).into_owned());
    let mut text = format!("{HIERARCH_PREFIX}{name} = {field}");
    if text.len() == CARD_LEN + 1 {
        text = format!("{HIERARCH_PREFIX}{name}= {field}");
    }
    (text.len() <= CARD_LEN).then_some(text)
}

fn push_hierarch_card(out: &mut Vec<u8>, name: &str, value: &str, value_type: ValueType) {
    if let Some(text) = hierarch_card_text(name, value, value_type) {
        push_padded_card(out, &text);
    }
}

pub(crate) fn hierarch_card_fits(header: &HduHeader, key: &str) -> bool {
    match (key.strip_prefix(HIERARCH_PREFIX), header.get(key)) {
        (Some(name), Some(value)) => hierarch_card_text(name.trim(), value, source_value_type(header, key)).is_some(),
        _ => true,
    }
}

fn escaped_len(value: &str) -> usize {
    value.len() + value.matches('\'').count()
}

fn splits_a_doubled_quote(text: &str, start: usize, end: usize) -> bool {
    let run = text.as_bytes()[start..end].iter().rev().take_while(|&&b| b == b'\'').count();
    end < text.len() && run % 2 == 1
}

fn long_string_groups(text: &str, width: usize) -> Vec<&str> {
    let len = text.len();
    let blanks: Vec<usize> = text.bytes().enumerate().filter(|&(_, b)| b == b' ').map(|(i, _)| i).chain([len]).collect();
    let mut groups = Vec::new();
    let mut start = 0;
    while start < len {
        let limit = start + width;
        let after_blank = blanks.iter().take_while(|&&b| b < limit).last().map(|&b| (b + 1).min(len));
        let mut end = match after_blank {
            Some(end) if end > start => end,
            _ => limit.min(len),
        };
        while end > start + 1 && (!text.is_char_boundary(end) || splits_a_doubled_quote(text, start, end)) {
            end -= 1;
        }
        while !text.is_char_boundary(end) {
            end += 1;
        }
        groups.push(&text[start..end]);
        start = end;
    }
    groups
}

fn push_long_string_cards(out: &mut Vec<u8>, key: &str, value: &str) {
    let escaped = value.replace('\'', "''");
    let groups = long_string_groups(&escaped, LONG_STRING_CHUNK);
    let last = groups.len().saturating_sub(1);
    for (i, group) in groups.iter().enumerate() {
        let head = if i == 0 { format!("{key:<8}= ") } else { CONTINUE_HEAD.to_string() };
        let close = if i == last { "'" } else { "&'" };
        push_padded_card(out, &format!("{head}'{group}{close}"));
    }
}

fn push_typed_card(out: &mut Vec<u8>, key: &str, value: &str, value_type: ValueType) {
    if let Some(name) = key.strip_prefix(HIERARCH_PREFIX) {
        push_hierarch_card(out, name.trim(), value, value_type);
        return;
    }
    if !is_fits_keyword(key) {
        return;
    }
    let mut card = [b' '; CARD_LEN];
    card[..key.len()].copy_from_slice(key.as_bytes());

    if matches!(key, "COMMENT" | "HISTORY" | "") {
        let mut rest = value;
        loop {
            let line = truncate_str_bytes(rest, COMMENTARY_WIDTH);
            let mut commentary = card;
            commentary[8..8 + line.len()].copy_from_slice(line);
            out.extend_from_slice(&commentary);
            rest = &rest[line.len()..];
            if rest.is_empty() || line.is_empty() {
                return;
            }
        }
    }

    card[8] = b'=';
    let literal = literal_of(value, value_type);
    if literal.is_none() && escaped_len(value) > MAX_STRING_CONTENT {
        push_long_string_cards(out, key, value);
        return;
    }
    let field: Vec<u8> = match literal {
        Some(number) if number.len() <= FIXED_VALUE_END - VALUE_START => {
            let mut right_justified = vec![b' '; FIXED_VALUE_END - VALUE_START - number.len()];
            right_justified.extend_from_slice(number.as_bytes());
            right_justified
        }
        Some(number) => number.into_bytes(),
        None => quoted_fits_string(value),
    };
    let field = &field[..field.len().min(CARD_LEN - VALUE_START)];
    card[VALUE_START..VALUE_START + field.len()].copy_from_slice(field);

    out.extend_from_slice(&card);
}

fn write_extra_header_cards(
    writer: &mut BufWriter<File>,
    hdr: &HduHeader,
    skip: impl Fn(&str) -> bool,
) -> Result<usize> {
    let mut buf: Vec<u8> = Vec::new();
    for card in &hdr.cards {
        let key = card.0.trim();
        if skip(key) {
            continue;
        }
        push_source_card(&mut buf, key, &card.1, hdr);
    }
    writer.write_all(&buf)?;
    Ok(buf.len())
}

fn push_provenance(out: &mut Vec<u8>, header: Option<&HduHeader>) {
    let version = env!("CARGO_PKG_VERSION");
    let source_names_its_program =
        header.is_some_and(|h| h.cards.iter().any(|(k, _)| k.trim() == "PROGRAM"));
    if !source_names_its_program {
        push_header_card(out, "PROGRAM", &format!("AstroBurst {version}"));
    }
    push_header_card(out, "HISTORY", &format!("Processed with AstroBurst {version}"));
}

fn write_provenance(writer: &mut BufWriter<File>, header: Option<&HduHeader>) -> Result<usize> {
    let mut buf = Vec::new();
    push_provenance(&mut buf, header);
    writer.write_all(&buf)?;
    Ok(buf.len())
}

pub(crate) fn validate_quantize_level(quantize_level: f64) -> Result<()> {
    if !(quantize_level.is_finite() && quantize_level > 0.0) {
        bail!("quantize_level must be a finite number greater than 0 (got {quantize_level})");
    }
    Ok(())
}

static PARTIAL_OUTPUTS: AtomicU64 = AtomicU64::new(0);
const PARTIAL_NAME_ATTEMPTS: usize = 8;
const WINDOWS_ACCESS_DENIED: i32 = 5;
const WINDOWS_SHARING_VIOLATION: i32 = 32;
const RENAME_RETRY_DELAYS: [Duration; 6] = [
    Duration::from_millis(10),
    Duration::from_millis(20),
    Duration::from_millis(40),
    Duration::from_millis(80),
    Duration::from_millis(160),
    Duration::from_millis(320),
];

struct PartialOutput {
    path: PathBuf,
    committed: bool,
}

impl PartialOutput {
    fn create_beside(target: &Path) -> Result<(Self, File)> {
        let name = target.file_name().context("The output path has no file name")?.to_string_lossy().into_owned();
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        if let Ok(replaced) = std::fs::metadata(target) {
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            options.mode(replaced.permissions().mode() & 0o777);
        }
        let mut attempts = 1;
        loop {
            let path = target.with_file_name(format!(
                ".{name}.{}-{}.partial",
                std::process::id(),
                PARTIAL_OUTPUTS.fetch_add(1, Ordering::Relaxed)
            ));
            match options.open(&path) {
                Ok(file) => return Ok((Self { path, committed: false }, file)),
                Err(error) if error.kind() == ErrorKind::AlreadyExists && attempts < PARTIAL_NAME_ATTEMPTS => attempts += 1,
                Err(error) => return Err(error).with_context(|| format!("cannot create {}", path.display())),
            }
        }
    }

    fn commit(mut self, target: &Path) -> Result<()> {
        rename_once_released(&self.path, target).with_context(|| format!("cannot replace it with {}", self.path.display()))?;
        self.committed = true;
        Ok(())
    }
}

impl Drop for PartialOutput {
    fn drop(&mut self) {
        if !self.committed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

fn rename_once_released(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut delays = RENAME_RETRY_DELAYS.into_iter();
    loop {
        match std::fs::rename(from, to) {
            Err(error) if is_held_by_another_handle(&error) => match delays.next() {
                Some(delay) => std::thread::sleep(delay),
                None => return Err(error),
            },
            renamed => return renamed,
        }
    }
}

fn is_held_by_another_handle(error: &std::io::Error) -> bool {
    cfg!(windows) && matches!(error.raw_os_error(), Some(WINDOWS_ACCESS_DENIED | WINDOWS_SHARING_VIOLATION))
}

fn write_replacing(path: &str, body: impl FnOnce(&mut BufWriter<File>) -> Result<()>) -> Result<()> {
    write_partial_then_rename(Path::new(path), body).with_context(|| format!("Failed to write FITS file {path}"))
}

pub(crate) fn write_partial_then_rename(target: &Path, body: impl FnOnce(&mut BufWriter<File>) -> Result<()>) -> Result<()> {
    let (partial, file) = PartialOutput::create_beside(target)?;
    let mut writer = BufWriter::with_capacity(2 * 1024 * 1024, file);
    body(&mut writer)?;
    let file = writer.into_inner().map_err(|error| error.into_error())?;
    file.sync_all()?;
    drop(file);
    partial.commit(target)
}

pub fn write_fits_mono(
    path: &str,
    data: &Array2<f32>,
    header: Option<&HduHeader>,
) -> Result<()> {
    write_fits_mono_bitpix(path, data, header, -32)
}

pub fn write_fits_mono_bitpix(
    path: &str,
    data: &Array2<f32>,
    header: Option<&HduHeader>,
    bitpix: i32,
) -> Result<()> {
    let (rows, cols) = data.dim();
    let (bitpix_str, bitpix_comment) = match bitpix {
        16 => ("16", "16-bit signed integer"),
        -64 => ("-64", "64-bit double"),
        _ => ("-32", "32-bit float"),
    };

    let (bzero, bscale) = if bitpix == 16 {
        compute_bzero_bscale_array(data)
    } else {
        (0.0, 1.0)
    };

    write_replacing(path, |writer| {
        let mut bytes = 0;
        bytes += write_header_card(writer, "SIMPLE", "T", "FITS standard")?;
        bytes += write_header_card(writer, "BITPIX", bitpix_str, bitpix_comment)?;
        bytes += write_header_card(writer, "NAXIS", "2", "2D image")?;
        bytes += write_header_card(writer, "NAXIS1", &cols.to_string(), "width")?;
        bytes += write_header_card(writer, "NAXIS2", &rows.to_string(), "height")?;
        bytes += write_header_card(writer, "BZERO", &format!("{:.10E}", bzero), "")?;
        bytes += write_header_card(writer, "BSCALE", &format!("{:.10E}", bscale), "")?;
        if bitpix == 16 {
            bytes += write_header_card(writer, "BLANK", &I16_BLANK.to_string(), "undefined pixel value")?;
        }
        if let Some(hdr) = header {
            bytes += write_extra_header_cards(writer, hdr, is_layout_card)?;
        }
        bytes += write_provenance(writer, header)?;
        write_header_end(writer, bytes)?;
        let data_bytes = write_array_with_bitpix(writer, data, bitpix, bzero, bscale)?;
        pad_to_block(writer, data_bytes, 0u8)
    })
}

pub fn write_fits_mono_int(
    path: &str,
    data: &Array2<i32>,
    header: Option<&HduHeader>,
    bitpix: i32,
) -> Result<()> {
    let bitpix_comment = match bitpix {
        16 => "16-bit signed integer",
        32 => "32-bit signed integer",
        other => bail!("an integer image is written with BITPIX 16 or 32, not {other}"),
    };
    if bitpix == 16 && data.iter().any(|&v| i16::try_from(v).is_err()) {
        bail!("a value does not fit BITPIX 16; write this image with BITPIX 32");
    }
    let (rows, cols) = data.dim();
    write_replacing(path, |writer| {
        let mut bytes = 0;
        bytes += write_header_card(writer, "SIMPLE", "T", "FITS standard")?;
        bytes += write_header_card(writer, "BITPIX", &bitpix.to_string(), bitpix_comment)?;
        bytes += write_header_card(writer, "NAXIS", "2", "2D image")?;
        bytes += write_header_card(writer, "NAXIS1", &cols.to_string(), "width")?;
        bytes += write_header_card(writer, "NAXIS2", &rows.to_string(), "height")?;
        if let Some(hdr) = header {
            bytes += write_extra_header_cards(writer, hdr, is_layout_card)?;
        }
        bytes += write_provenance(writer, header)?;
        write_header_end(writer, bytes)?;

        let values = data.as_standard_layout();
        let slice = values.as_slice().context("integer plane not contiguous")?;
        let data_bytes = if bitpix == 16 {
            for chunk in slice.chunks(16384) {
                let encoded: Vec<u8> = chunk.iter().flat_map(|&v| (v as i16).to_be_bytes()).collect();
                writer.write_all(&encoded)?;
            }
            slice.len() * 2
        } else {
            write_be_slice(writer, slice, i32::to_be_bytes)?;
            slice.len() * 4
        };
        pad_to_block(writer, data_bytes, 0u8)
    })
}

pub fn write_fits_rgb(
    path: &str,
    r: &Array2<f32>,
    g: &Array2<f32>,
    b: &Array2<f32>,
    header: Option<&HduHeader>,
) -> Result<()> {
    write_fits_rgb_bitpix(path, r, g, b, header, -32)
}

pub fn write_fits_rgb_bitpix(
    path: &str,
    r: &Array2<f32>,
    g: &Array2<f32>,
    b: &Array2<f32>,
    header: Option<&HduHeader>,
    bitpix: i32,
) -> Result<()> {
    let (rows, cols) = r.dim();
    if g.dim() != (rows, cols) || b.dim() != (rows, cols) {
        bail!(
            "RGB channel dimension mismatch: R={}x{}, G={}x{}, B={}x{}",
            cols, rows, g.dim().1, g.dim().0, b.dim().1, b.dim().0
        );
    }

    let (bitpix_str, bitpix_comment) = match bitpix {
        16 => ("16", "16-bit signed integer"),
        -64 => ("-64", "64-bit double"),
        _ => ("-32", "32-bit float"),
    };

    let (bzero, bscale) = if bitpix == 16 {
        let r_sl = r.as_slice().unwrap_or(&[]);
        let g_sl = g.as_slice().unwrap_or(&[]);
        let b_sl = b.as_slice().unwrap_or(&[]);
        compute_bzero_bscale_slices(&[r_sl, g_sl, b_sl])
    } else {
        (0.0, 1.0)
    };

    write_replacing(path, |writer| {
        let mut bytes = 0;
        bytes += write_header_card(writer, "SIMPLE", "T", "FITS standard")?;
        bytes += write_header_card(writer, "BITPIX", bitpix_str, bitpix_comment)?;
        bytes += write_header_card(writer, "NAXIS", "3", "3D RGB cube")?;
        bytes += write_header_card(writer, "NAXIS1", &cols.to_string(), "width")?;
        bytes += write_header_card(writer, "NAXIS2", &rows.to_string(), "height")?;
        bytes += write_header_card(writer, "NAXIS3", "3", "RGB channels")?;
        bytes += write_string_header_card(writer, "CTYPE3", RGB_AXIS_TYPE)?;
        bytes += write_header_card(writer, "BZERO", &format!("{:.10E}", bzero), "")?;
        bytes += write_header_card(writer, "BSCALE", &format!("{:.10E}", bscale), "")?;
        if bitpix == 16 {
            bytes += write_header_card(writer, "BLANK", &I16_BLANK.to_string(), "undefined pixel value")?;
        }
        if let Some(hdr) = header {
            bytes += write_extra_header_cards(writer, hdr, |key| is_layout_card(key) || key == "CTYPE3")?;
        }
        bytes += write_provenance(writer, header)?;
        write_header_end(writer, bytes)?;
        let mut data_bytes = 0;
        for channel in [r, g, b] {
            let sl = channel.as_slice().context("Channel not contiguous")?;
            data_bytes += write_slice_with_bitpix(writer, sl, bitpix, bzero, bscale)?;
        }
        pad_to_block(writer, data_bytes, 0u8)
    })
}



const RICE_DITHER_SEED: u16 = 1;

pub(crate) fn write_primary_hdu_stub(
    writer: &mut BufWriter<File>,
    extra_header: Option<&HduHeader>,
) -> Result<()> {
    let mut buf: Vec<u8> = Vec::new();
    push_header_card(&mut buf, "SIMPLE", "T");
    push_header_card(&mut buf, "BITPIX", "8");
    push_header_card(&mut buf, "NAXIS", "0");
    push_header_card(&mut buf, "EXTEND", "T");
    if let Some(hdr) = extra_header {
        for card in &hdr.cards {
            let key = card.0.trim();
            if is_layout_card(key) {
                continue;
            }
            push_source_card(&mut buf, key, &card.1, hdr);
        }
    }
    writer.write_all(&buf)?;
    write_header_end(writer, buf.len())?;
    Ok(())
}

enum TilePixels<'a> {
    U8(Vec<u8>),
    I16(Vec<i16>),
    I32(Vec<i32>),
    F32(Cow<'a, [f32]>),
    F64(Vec<f64>),
}

fn int16_pixels(data: &[f32], bzero: f64, bscale: f64) -> Vec<i16> {
    data.par_iter()
        .map(|&val| {
            if val.is_finite() {
                let physical = (val as f64 - bzero) / bscale;
                physical
                    .clamp(I16_BLANK as f64 + 1.0, i16::MAX as f64)
                    .round() as i16
            } else {
                I16_BLANK
            }
        })
        .collect()
}

fn rice_quantized(quantize_level: f64) -> TileCompression {
    TileCompression::rice().quantize(
        Quantize::new()
            .level(quantize_level as f32)
            .seed(DitherSeed::Fixed(RICE_DITHER_SEED)),
    )
}

fn quantizes_floats(compression: &TileCompression) -> bool {
    *compression != compression.clone().lossless()
}

const NOISE5_WEIGHT_SUM: f32 = 16.0;

fn quantizable_floats<'a, T>(pixels: &'a [T], naxes: &[usize], limit: T, nan: T) -> Result<Cow<'a, [T]>>
where
    T: Copy + Send + Sync + Into<f64> + std::fmt::LowerExp,
{
    let bound: f64 = limit.into();
    let too_large = |v: f64| v.is_finite() && v.abs() > bound;
    if let Some(index) = pixels.par_iter().position_first(|&v| too_large(v.into())) {
        let plane_pixels = naxes[0] * naxes[1];
        let plane = if naxes.len() > 2 { format!(" of plane {}", index / plane_pixels) } else { String::new() };
        bail!(
            "cannot quantize the value {:e} at column {}, row {}{plane}: a quantized export needs every value within ±{limit:e}; use a lossless or 16-bit export for this image",
            pixels[index],
            index % naxes[0],
            index % plane_pixels / naxes[0],
        );
    }
    let is_infinite = |v: T| Into::<f64>::into(v).is_infinite();
    Ok(if pixels.par_iter().any(|&v| is_infinite(v)) {
        Cow::Owned(pixels.par_iter().map(|&v| if is_infinite(v) { nan } else { v }).collect())
    } else {
        Cow::Borrowed(pixels)
    })
}

struct CompressedHdu {
    header: Vec<u8>,
    table: Vec<u8>,
    data_start: usize,
}

impl CompressedHdu {
    fn write_to(&self, writer: &mut BufWriter<File>) -> Result<()> {
        writer.write_all(&self.header)?;
        write_header_end(writer, self.header.len())?;
        writer.write_all(&self.table[self.data_start..])?;
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
fn compressed_image_hdu(
    pixels: TilePixels,
    ncols: usize,
    nrows_per_plane: usize,
    nplanes: usize,
    colour_axis: bool,
    compression: &TileCompression,
    blank: Option<i64>,
    bzero: f64,
    bscale: f64,
    header: Option<&HduHeader>,
) -> Result<CompressedHdu> {
    let mut naxes = vec![ncols, nrows_per_plane];
    if nplanes > 1 {
        naxes.push(nplanes);
    }
    let quantized = quantizes_floats(compression);
    let hdu = match &pixels {
        TilePixels::U8(p) => compress_image_hdu(&naxes, p, compression, &[]),
        TilePixels::I16(p) => compress_image_hdu(&naxes, p, compression, &[]),
        TilePixels::I32(p) => compress_image_hdu(&naxes, p, compression, &[]),
        TilePixels::F32(p) if quantized => {
            let limit = f32::MAX / NOISE5_WEIGHT_SUM;
            compress_image_hdu(&naxes, &quantizable_floats(p, &naxes, limit, f32::NAN)?, compression, &[])
        }
        TilePixels::F64(p) if quantized => {
            let limit = f64::MAX / f64::from(NOISE5_WEIGHT_SUM);
            compress_image_hdu(&naxes, &quantizable_floats(p, &naxes, limit, f64::NAN)?, compression, &[])
        }
        TilePixels::F32(p) => compress_image_hdu(&naxes, p, compression, &[]),
        TilePixels::F64(p) => compress_image_hdu(&naxes, p, compression, &[]),
    }
    .map_err(|e| anyhow::anyhow!("tile compression failed: {e}"))?;

    let end = hdu
        .chunks(CARD_LEN)
        .position(|card| card.starts_with(b"END     "))
        .context("compressed HDU header has no END card")?;
    let data_start = ((end + 1) * CARD_LEN).div_ceil(FITS_BLOCK_SIZE) * FITS_BLOCK_SIZE;

    let mut buf = hdu[..end * CARD_LEN].to_vec();
    if colour_axis {
        push_header_card(&mut buf, "CTYPE3", RGB_AXIS_TYPE);
    }
    if let Some(blank_value) = blank {
        push_header_card(&mut buf, "BLANK", &blank_value.to_string());
    }
    push_header_card(&mut buf, "BZERO", &format!("{:.10E}", bzero));
    push_header_card(&mut buf, "BSCALE", &format!("{:.10E}", bscale));
    if let Some(hdr) = header {
        for card in &hdr.cards {
            let key = card.0.trim();
            if is_layout_card(key) || (colour_axis && key == "CTYPE3") {
                continue;
            }
            push_source_card(&mut buf, key, &card.1, hdr);
        }
    }
    push_provenance(&mut buf, header);

    Ok(CompressedHdu {
        header: buf,
        table: hdu,
        data_start,
    })
}

pub fn write_fits_mono_rice(
    path: &str,
    data: &Array2<f32>,
    header: Option<&HduHeader>,
    bitpix: i32,
    quantize_level: f64,
) -> Result<()> {
    if bitpix != 16 && bitpix != -32 {
        bail!("RICE_1 compression only supports bitpix 16 or -32 (got {bitpix})");
    }
    let (nrows, ncols) = data.dim();
    let slice = data.as_slice().context("Array not contiguous")?;
    let quantized = bitpix == -32;
    if quantized {
        validate_quantize_level(quantize_level)?;
    }

    let (bzero, bscale) =
        if quantized { (0.0, 1.0) } else { compute_bzero_bscale_array(data) };
    let (pixels, compression, blank) = if quantized {
        (
            TilePixels::F32(Cow::Borrowed(slice)),
            rice_quantized(quantize_level),
            None,
        )
    } else {
        (
            TilePixels::I16(int16_pixels(slice, bzero, bscale)),
            TileCompression::rice(),
            Some(I16_BLANK as i64),
        )
    };

    let hdu = compressed_image_hdu(
        pixels,
        ncols,
        nrows,
        1,
        false,
        &compression,
        blank,
        bzero,
        bscale,
        header,
    )?;
    write_compressed_file(path, &hdu)
}

fn write_compressed_file(path: &str, hdu: &CompressedHdu) -> Result<()> {
    write_replacing(path, |writer| {
        write_primary_hdu_stub(writer, None)?;
        hdu.write_to(writer)
    })
}

pub fn write_fits_rgb_rice(
    path: &str,
    r: &Array2<f32>,
    g: &Array2<f32>,
    b: &Array2<f32>,
    header: Option<&HduHeader>,
    bitpix: i32,
    quantize_level: f64,
) -> Result<()> {
    if bitpix != 16 && bitpix != -32 {
        bail!("RICE_1 compression only supports bitpix 16 or -32 (got {bitpix})");
    }
    let (nrows, ncols) = r.dim();
    if g.dim() != (nrows, ncols) || b.dim() != (nrows, ncols) {
        bail!(
            "RGB channel dimension mismatch: R={}x{}, G={}x{}, B={}x{}",
            ncols, nrows, g.dim().1, g.dim().0, b.dim().1, b.dim().0
        );
    }
    let quantized = bitpix == -32;
    if quantized {
        validate_quantize_level(quantize_level)?;
    }

    let (bzero, bscale) = if quantized {
        (0.0, 1.0)
    } else {
        let r_sl = r.as_slice().unwrap_or(&[]);
        let g_sl = g.as_slice().unwrap_or(&[]);
        let b_sl = b.as_slice().unwrap_or(&[]);
        let mut combined = Vec::with_capacity(r_sl.len() + g_sl.len() + b_sl.len());
        combined.extend_from_slice(r_sl);
        combined.extend_from_slice(g_sl);
        combined.extend_from_slice(b_sl);
        compute_bzero_bscale(&combined)
    };

    let mut planes = Vec::with_capacity(nrows * ncols * 3);
    for channel in [r, g, b] {
        planes.extend_from_slice(channel.as_slice().context("Channel not contiguous")?);
    }
    let (pixels, compression, blank) = if quantized {
        (
            TilePixels::F32(Cow::Owned(planes)),
            rice_quantized(quantize_level),
            None,
        )
    } else {
        (
            TilePixels::I16(int16_pixels(&planes, bzero, bscale)),
            TileCompression::rice(),
            Some(I16_BLANK as i64),
        )
    };

    let hdu = compressed_image_hdu(
        pixels,
        ncols,
        nrows,
        3,
        true,
        &compression,
        blank,
        bzero,
        bscale,
        header,
    )?;
    write_compressed_file(path, &hdu)
}

pub(crate) fn write_planes_quantized(
    writer: &mut BufWriter<File>,
    planes: &[Array2<f32>],
    header: Option<&HduHeader>,
    quantize_level: f64,
) -> Result<()> {
    validate_quantize_level(quantize_level)?;
    let (nrows, ncols) = planes.first().context("at least one plane required")?.dim();
    for p in &planes[1..] {
        if p.dim() != (nrows, ncols) {
            bail!("all planes must share the same dimensions ({ncols}x{nrows})");
        }
    }

    let mut pixels = Vec::with_capacity(nrows * ncols * planes.len());
    for p in planes {
        pixels.extend_from_slice(p.as_slice().context("plane not contiguous")?);
    }

    compressed_image_hdu(
        TilePixels::F32(Cow::Owned(pixels)),
        ncols,
        nrows,
        planes.len(),
        false,
        &rice_quantized(quantize_level),
        None,
        0.0,
        1.0,
        header,
    )?
    .write_to(writer)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn write_planes_lossless_int(
    writer: &mut BufWriter<File>,
    raw_planes: &[Vec<i64>],
    ncols: usize,
    nrows: usize,
    zbitpix: i32,
    blank: Option<i64>,
    bzero: f64,
    bscale: f64,
    header: Option<&HduHeader>,
) -> Result<()> {
    for plane in raw_planes {
        if plane.len() != nrows * ncols {
            bail!(
                "plane length {} does not match {ncols}x{nrows}",
                plane.len()
            );
        }
    }
    let values = raw_planes.iter().flatten();
    let pixels = match zbitpix {
        8 => TilePixels::U8(values.map(|&v| v as u8).collect()),
        16 => TilePixels::I16(values.map(|&v| v as i16).collect()),
        32 => TilePixels::I32(values.map(|&v| v as i32).collect()),
        other => bail!("write_planes_lossless_int: unsupported ZBITPIX {other}"),
    };

    compressed_image_hdu(
        pixels,
        ncols,
        nrows,
        raw_planes.len(),
        false,
        &TileCompression::rice(),
        blank,
        bzero,
        bscale,
        header,
    )?
    .write_to(writer)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn write_planes_gzip2_lossless(
    writer: &mut BufWriter<File>,
    raw_plane_bytes: &[&[u8]],
    ncols: usize,
    nrows: usize,
    zbitpix: i32,
    bzero: f64,
    bscale: f64,
    header: Option<&HduHeader>,
) -> Result<()> {
    let bytepix = match zbitpix {
        -32 => 4usize,
        -64 => 8usize,
        other => bail!("write_planes_gzip2_lossless: unsupported ZBITPIX {other} (need -32/-64)"),
    };
    let row_bytes = ncols * bytepix;
    let plane_bytes = row_bytes * nrows;

    for plane in raw_plane_bytes {
        if plane.len() != plane_bytes {
            bail!(
                "plane byte length {} does not match {ncols}x{nrows}x{bytepix}",
                plane.len()
            );
        }
    }

    let bytes = raw_plane_bytes
        .iter()
        .flat_map(|plane| plane.chunks_exact(bytepix));
    let pixels = if bytepix == 4 {
        TilePixels::F32(Cow::Owned(
            bytes
                .map(|b| f32::from_be_bytes(b.try_into().unwrap()))
                .collect(),
        ))
    } else {
        TilePixels::F64(
            bytes
                .map(|b| f64::from_be_bytes(b.try_into().unwrap()))
                .collect(),
        )
    };

    compressed_image_hdu(
        pixels,
        ncols,
        nrows,
        raw_plane_bytes.len(),
        false,
        &TileCompression::gzip2().lossless().gzip_level(6),
        None,
        bzero,
        bscale,
        header,
    )?
    .write_to(writer)
}

pub enum HduData<'a> {
    F32(&'a Array2<f32>),
    I32(&'a Array2<i32>),
    U32(&'a Array2<u32>),
    F32Cube(&'a [Array2<f32>]),
    I32Cube(&'a [Array2<i32>]),
    U32Cube(&'a [Array2<u32>]),
}

pub enum TableValues<'a> {
    Text(&'a [String]),
    F64(&'a [f64]),
}

pub struct TableColumn<'a> {
    pub name: &'a str,
    pub unit: Option<&'a str>,
    pub values: TableValues<'a>,
}

pub struct BinTableHdu<'a> {
    pub columns: &'a [TableColumn<'a>],
    pub extname: &'a str,
    pub extver: u32,
}

pub struct ImageHdu<'a> {
    pub data: HduData<'a>,
    pub header: Option<&'a HduHeader>,
    pub extname: &'a str,
    pub extver: u32,
}

const U32_BZERO: i64 = 2147483648;

fn is_mef_structural_key(key: &str) -> bool {
    is_layout_card(key) || matches!(key, "EXTNAME" | "EXTVER")
}

fn without_structural_cards(header: &HduHeader) -> HduHeader {
    let mut out = HduHeader::empty();
    for (key, value) in &header.cards {
        let key = key.trim();
        if !is_mef_structural_key(key) {
            out.cards.push((key.to_string(), value.clone()));
            out.index.insert(key.to_string(), value.clone());
        }
    }
    out.inherit_string_keys(header);
    out
}

fn u32_to_bzero_shifted_be(val: u32) -> [u8; 4] {
    ((val as i64 - U32_BZERO) as i32).to_be_bytes()
}

struct ImageLayout {
    rows: usize,
    cols: usize,
    planes: Option<usize>,
    bitpix: &'static str,
}

fn cube_dims<T>(planes: &[Array2<T>]) -> Result<(usize, usize)> {
    let first = planes.first().context("a cube needs at least one plane")?;
    let dims = first.dim();
    if let Some(other) = planes.iter().find(|plane| plane.dim() != dims) {
        bail!("cube planes differ in size: {}x{} and {}x{}", dims.1, dims.0, other.dim().1, other.dim().0);
    }
    Ok(dims)
}

fn image_layout(data: &HduData) -> Result<ImageLayout> {
    let plane = |(rows, cols): (usize, usize), bitpix| ImageLayout { rows, cols, planes: None, bitpix };
    let cube = |planes: usize, (rows, cols): (usize, usize), bitpix| ImageLayout { rows, cols, planes: Some(planes), bitpix };
    Ok(match data {
        HduData::F32(a) => plane(a.dim(), "-32"),
        HduData::I32(a) => plane(a.dim(), "32"),
        HduData::U32(a) => plane(a.dim(), "32"),
        HduData::F32Cube(p) => cube(p.len(), cube_dims(p)?, "-32"),
        HduData::I32Cube(p) => cube(p.len(), cube_dims(p)?, "32"),
        HduData::U32Cube(p) => cube(p.len(), cube_dims(p)?, "32"),
    })
}

fn write_plane<T: Copy>(writer: &mut BufWriter<File>, plane: &Array2<T>, encode: impl Fn(T) -> [u8; 4]) -> Result<usize> {
    let owned = plane.as_standard_layout();
    let slice = owned.as_slice().context("image plane not contiguous")?;
    write_be_slice(writer, slice, encode)?;
    Ok(slice.len() * 4)
}

fn write_planes<T: Copy>(writer: &mut BufWriter<File>, planes: &[Array2<T>], encode: impl Fn(T) -> [u8; 4] + Copy) -> Result<usize> {
    planes.iter().map(|plane| write_plane(writer, plane, encode)).sum()
}

fn write_image_extension(writer: &mut BufWriter<File>, hdu: &ImageHdu) -> Result<()> {
    let layout = image_layout(&hdu.data)?;
    let mut buf: Vec<u8> = Vec::new();
    push_header_card(&mut buf, "XTENSION", "IMAGE");
    push_header_card(&mut buf, "BITPIX", layout.bitpix);
    push_header_card(&mut buf, "NAXIS", if layout.planes.is_some() { "3" } else { "2" });
    push_header_card(&mut buf, "NAXIS1", &layout.cols.to_string());
    push_header_card(&mut buf, "NAXIS2", &layout.rows.to_string());
    if let Some(planes) = layout.planes {
        push_header_card(&mut buf, "NAXIS3", &planes.to_string());
    }
    push_header_card(&mut buf, "PCOUNT", "0");
    push_header_card(&mut buf, "GCOUNT", "1");
    push_header_card(&mut buf, "EXTNAME", hdu.extname);
    push_header_card(&mut buf, "EXTVER", &hdu.extver.to_string());
    if matches!(hdu.data, HduData::U32(_) | HduData::U32Cube(_)) {
        push_header_card(&mut buf, "BZERO", &U32_BZERO.to_string());
        push_header_card(&mut buf, "BSCALE", "1");
    }
    if let Some(hdr) = hdu.header {
        for card in &hdr.cards {
            let key = card.0.trim();
            if !is_mef_structural_key(key) {
                push_source_card(&mut buf, key, &card.1, hdr);
            }
        }
    }
    writer.write_all(&buf)?;
    write_header_end(writer, buf.len())?;

    let data_bytes = match hdu.data {
        HduData::F32(a) => write_plane(writer, a, f32::to_be_bytes)?,
        HduData::I32(a) => write_plane(writer, a, i32::to_be_bytes)?,
        HduData::U32(a) => write_plane(writer, a, u32_to_bzero_shifted_be)?,
        HduData::F32Cube(planes) => write_planes(writer, planes, f32::to_be_bytes)?,
        HduData::I32Cube(planes) => write_planes(writer, planes, i32::to_be_bytes)?,
        HduData::U32Cube(planes) => write_planes(writer, planes, u32_to_bzero_shifted_be)?,
    };
    pad_to_block(writer, data_bytes, 0u8)
}

pub fn write_fits_cube(path: &str, planes: &[Array2<f32>], header: Option<&HduHeader>) -> Result<()> {
    let (rows, cols) = cube_dims(planes)?;
    write_replacing(path, |writer| {
        let mut bytes = 0;
        bytes += write_header_card(writer, "SIMPLE", "T", "FITS standard")?;
        bytes += write_header_card(writer, "BITPIX", "-32", "32-bit float")?;
        bytes += write_header_card(writer, "NAXIS", "3", "3D cube")?;
        bytes += write_header_card(writer, "NAXIS1", &cols.to_string(), "width")?;
        bytes += write_header_card(writer, "NAXIS2", &rows.to_string(), "height")?;
        bytes += write_header_card(writer, "NAXIS3", &planes.len().to_string(), "planes")?;
        bytes += write_header_card(writer, "EXTEND", "T", "")?;
        if let Some(hdr) = header {
            bytes += write_extra_header_cards(writer, hdr, is_layout_card)?;
        }
        bytes += write_provenance(writer, header)?;
        write_header_end(writer, bytes)?;
        let data_bytes = write_planes(writer, planes, f32::to_be_bytes)?;
        pad_to_block(writer, data_bytes, 0u8)
    })
}

pub fn write_fits_f64(path: &str, data: &Array2<f64>, header: Option<&HduHeader>) -> Result<()> {
    write_fits_f64_with_tables(path, data, header, &[])
}

pub fn write_fits_f64_with_tables(path: &str, data: &Array2<f64>, header: Option<&HduHeader>, tables: &[BinTableHdu]) -> Result<()> {
    for table in tables {
        table_rows(table)?;
    }
    let (rows, cols) = data.dim();
    write_replacing(path, |writer| {
        let mut bytes = 0;
        bytes += write_header_card(writer, "SIMPLE", "T", "FITS standard")?;
        bytes += write_header_card(writer, "BITPIX", "-64", "64-bit double")?;
        bytes += write_header_card(writer, "NAXIS", "2", "2D image")?;
        bytes += write_header_card(writer, "NAXIS1", &cols.to_string(), "width")?;
        bytes += write_header_card(writer, "NAXIS2", &rows.to_string(), "height")?;
        if !tables.is_empty() {
            bytes += write_header_card(writer, "EXTEND", "T", "")?;
        }
        if let Some(hdr) = header {
            bytes += write_extra_header_cards(writer, hdr, is_layout_card)?;
        }
        bytes += write_provenance(writer, header)?;
        write_header_end(writer, bytes)?;
        for value in data.iter() {
            writer.write_all(&value.to_be_bytes())?;
        }
        pad_to_block(writer, data.len() * 8, 0u8)?;
        for table in tables {
            write_bintable_extension(writer, table)?;
        }
        Ok(())
    })
}

fn column_rows(column: &TableColumn) -> usize {
    match column.values {
        TableValues::Text(values) => values.len(),
        TableValues::F64(values) => values.len(),
    }
}

fn column_width(column: &TableColumn) -> usize {
    match column.values {
        TableValues::Text(values) => values.iter().map(String::len).max().unwrap_or(0).max(1),
        TableValues::F64(_) => 8,
    }
}

fn table_rows(table: &BinTableHdu) -> Result<usize> {
    let first = table.columns.first().with_context(|| format!("table {} has no column", table.extname))?;
    let rows = column_rows(first);
    if let Some(other) = table.columns.iter().find(|column| column_rows(column) != rows) {
        bail!(
            "table {} columns differ in length: {} has {} rows, {} has {}",
            table.extname,
            first.name,
            rows,
            other.name,
            column_rows(other)
        );
    }
    Ok(rows)
}

fn write_bintable_extension(writer: &mut BufWriter<File>, table: &BinTableHdu) -> Result<()> {
    let rows = table_rows(table)?;
    let widths: Vec<usize> = table.columns.iter().map(column_width).collect();
    let row_width: usize = widths.iter().sum();
    let mut buf: Vec<u8> = Vec::new();
    push_header_card(&mut buf, "XTENSION", "BINTABLE");
    push_header_card(&mut buf, "BITPIX", "8");
    push_header_card(&mut buf, "NAXIS", "2");
    push_header_card(&mut buf, "NAXIS1", &row_width.to_string());
    push_header_card(&mut buf, "NAXIS2", &rows.to_string());
    push_header_card(&mut buf, "PCOUNT", "0");
    push_header_card(&mut buf, "GCOUNT", "1");
    push_header_card(&mut buf, "TFIELDS", &table.columns.len().to_string());
    for (n, (column, width)) in table.columns.iter().zip(&widths).enumerate().map(|(i, c)| (i + 1, c)) {
        let form = match column.values {
            TableValues::Text(_) => format!("{width}A"),
            TableValues::F64(_) => "D".to_string(),
        };
        push_typed_card(&mut buf, &format!("TTYPE{n}"), column.name, ValueType::Text);
        push_typed_card(&mut buf, &format!("TFORM{n}"), &form, ValueType::Text);
        if let Some(unit) = column.unit {
            push_typed_card(&mut buf, &format!("TUNIT{n}"), unit, ValueType::Text);
        }
    }
    push_header_card(&mut buf, "EXTNAME", table.extname);
    push_header_card(&mut buf, "EXTVER", &table.extver.to_string());
    writer.write_all(&buf)?;
    write_header_end(writer, buf.len())?;

    let mut row = Vec::with_capacity(row_width);
    for r in 0..rows {
        row.clear();
        for (column, &width) in table.columns.iter().zip(&widths) {
            match column.values {
                TableValues::Text(values) => {
                    let text = values[r].as_bytes();
                    row.extend_from_slice(text);
                    row.resize(row.len() + width - text.len(), b' ');
                }
                TableValues::F64(values) => row.extend_from_slice(&values[r].to_be_bytes()),
            }
        }
        writer.write_all(&row)?;
    }
    pad_to_block(writer, row_width * rows, 0u8)
}

pub fn write_mef_with_tables(
    path: &str,
    primary_header: Option<&HduHeader>,
    hdus: &[ImageHdu],
    tables: &[BinTableHdu],
) -> Result<()> {
    if hdus.is_empty() {
        bail!("a multi-extension FITS file needs at least one image HDU");
    }
    for hdu in hdus {
        image_layout(&hdu.data).with_context(|| format!("{} extension", hdu.extname))?;
    }
    for table in tables {
        table_rows(table)?;
    }
    write_replacing(path, |writer| {
        let primary = primary_header
            .and_then(|h| filter_header(h, false, true))
            .map(|h| without_structural_cards(&h));
        write_primary_hdu_stub(writer, primary.as_ref())?;
        for hdu in hdus {
            write_image_extension(writer, hdu)?;
        }
        for table in tables {
            write_bintable_extension(writer, table)?;
        }
        Ok(())
    })
}

pub fn write_mef_images(
    path: &str,
    primary_header: Option<&HduHeader>,
    hdus: &[ImageHdu],
) -> Result<()> {
    write_mef_with_tables(path, primary_header, hdus, &[])
}

pub fn write_fits_mono_with_extensions(
    path: &str,
    data: &Array2<f32>,
    header: Option<&HduHeader>,
    extensions: &[ImageHdu],
) -> Result<()> {
    for hdu in extensions {
        image_layout(&hdu.data).with_context(|| format!("{} extension", hdu.extname))?;
    }
    let (rows, cols) = data.dim();
    write_replacing(path, |writer| {
        let mut bytes = 0;
        bytes += write_header_card(writer, "SIMPLE", "T", "FITS standard")?;
        bytes += write_header_card(writer, "BITPIX", "-32", "32-bit float")?;
        bytes += write_header_card(writer, "NAXIS", "2", "2D image")?;
        bytes += write_header_card(writer, "NAXIS1", &cols.to_string(), "width")?;
        bytes += write_header_card(writer, "NAXIS2", &rows.to_string(), "height")?;
        bytes += write_header_card(writer, "EXTEND", "T", "")?;
        bytes += write_header_card(writer, "BZERO", &format!("{:.10E}", 0.0), "")?;
        bytes += write_header_card(writer, "BSCALE", &format!("{:.10E}", 1.0), "")?;
        if let Some(hdr) = header {
            bytes += write_extra_header_cards(writer, hdr, is_layout_card)?;
        }
        bytes += write_provenance(writer, header)?;
        write_header_end(writer, bytes)?;
        let data_bytes = write_array_with_bitpix(writer, data, -32, 0.0, 1.0)?;
        pad_to_block(writer, data_bytes, 0u8)?;
        for hdu in extensions {
            write_image_extension(writer, hdu)?;
        }
        Ok(())
    })
}

pub fn write_fits_rgb_with_extensions(
    path: &str,
    r: &Array2<f32>,
    g: &Array2<f32>,
    b: &Array2<f32>,
    header: Option<&HduHeader>,
    extensions: &[ImageHdu],
) -> Result<()> {
    let (rows, cols) = r.dim();
    if g.dim() != (rows, cols) || b.dim() != (rows, cols) {
        bail!(
            "RGB channel dimension mismatch: R={}x{}, G={}x{}, B={}x{}",
            cols, rows, g.dim().1, g.dim().0, b.dim().1, b.dim().0
        );
    }
    for hdu in extensions {
        image_layout(&hdu.data).with_context(|| format!("{} extension", hdu.extname))?;
    }
    write_replacing(path, |writer| {
        let mut bytes = 0;
        bytes += write_header_card(writer, "SIMPLE", "T", "FITS standard")?;
        bytes += write_header_card(writer, "BITPIX", "-32", "32-bit float")?;
        bytes += write_header_card(writer, "NAXIS", "3", "3D RGB cube")?;
        bytes += write_header_card(writer, "NAXIS1", &cols.to_string(), "width")?;
        bytes += write_header_card(writer, "NAXIS2", &rows.to_string(), "height")?;
        bytes += write_header_card(writer, "NAXIS3", "3", "RGB channels")?;
        bytes += write_header_card(writer, "EXTEND", "T", "")?;
        bytes += write_string_header_card(writer, "CTYPE3", RGB_AXIS_TYPE)?;
        bytes += write_header_card(writer, "BZERO", &format!("{:.10E}", 0.0), "")?;
        bytes += write_header_card(writer, "BSCALE", &format!("{:.10E}", 1.0), "")?;
        if let Some(hdr) = header {
            bytes += write_extra_header_cards(writer, hdr, |key| is_layout_card(key) || key == "CTYPE3")?;
        }
        bytes += write_provenance(writer, header)?;
        write_header_end(writer, bytes)?;
        let mut data_bytes = 0;
        for channel in [r, g, b] {
            let owned = channel.as_standard_layout();
            let slice = owned.as_slice().context("Channel not contiguous")?;
            data_bytes += write_slice_with_bitpix(writer, slice, -32, 0.0, 1.0)?;
        }
        pad_to_block(writer, data_bytes, 0u8)?;
        for hdu in extensions {
            write_image_extension(writer, hdu)?;
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infra::fits::reader::parse_header_at;

    const NULL_VALUE: i64 = -2_147_483_647;

    fn mk_header(pairs: &[(&str, &str)]) -> HduHeader {
        let mut header = HduHeader::empty();
        for (k, v) in pairs {
            header.index.insert(k.to_string(), v.to_string());
            header.cards.push((k.to_string(), v.to_string()));
        }
        header
    }

    #[test]
    fn header_string_and_numeric_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ab_writer_roundtrip.fits");
        let p = path.to_str().unwrap();
        let data = Array2::<f32>::zeros((4, 4));
        let hdr = mk_header(&[
            ("CTYPE1", "RA---TAN"),
            ("CTYPE2", "DEC--TAN"),
            ("RADESYS", "ICRS"),
            ("OBJECT", "M16"),
            ("CRVAL1", "202.4695"),
            ("CRPIX1", "512"),
        ]);
        write_fits_mono(p, &data, Some(&hdr)).unwrap();
        let bytes = std::fs::read(p).unwrap();
        let parsed = parse_header_at(&bytes, 0).unwrap();
        assert_eq!(parsed.header.get("CTYPE1"), Some("RA---TAN"));
        assert_eq!(parsed.header.get("CTYPE2"), Some("DEC--TAN"));
        assert_eq!(parsed.header.get("RADESYS"), Some("ICRS"));
        assert_eq!(parsed.header.get("OBJECT"), Some("M16"));
        assert_eq!(parsed.header.get_f64("CRVAL1"), Some(202.4695));
        assert_eq!(parsed.header.get_i64("CRPIX1"), Some(512));
    }

    #[test]
    fn sip_fit_residual_cards_are_wcs_cards() {
        assert!(is_wcs_card("SIPMXERR") && is_wcs_card("SIPIVERR"));
        assert!(!is_wcs_card("SIPMXER") && !is_wcs_card("SIP"));
        let header = mk_header(&[("CTYPE1", "RA---TAN"), ("SIPMXERR", "0.01"), ("SIPIVERR", "0.02"), ("OBJECT", "M16")]);
        let wcs_only = filter_header(&header, true, false).unwrap();
        assert!(wcs_only.get("SIPMXERR").is_some() && wcs_only.get("SIPIVERR").is_some(), "{:?}", wcs_only.cards);
        assert!(wcs_only.get("OBJECT").is_none());
        let metadata_only = filter_header(&header, false, true).unwrap();
        assert!(metadata_only.get("SIPMXERR").is_none() && metadata_only.get("SIPIVERR").is_none(), "{:?}", metadata_only.cards);
        assert!(metadata_only.get("OBJECT").is_some());
    }

    #[test]
    fn old_style_matrix_cards_are_wcs_cards_so_a_geometry_or_solve_export_never_keeps_them_as_metadata() {
        let old_style = ["PC001001", "PC001002", "PC002001", "PC002002", "CD001001", "CD001002", "CD002001", "CD002002"];
        let not_wcs: Vec<&str> = old_style.iter().copied().filter(|key| !is_wcs_card(key)).collect();
        assert!(not_wcs.is_empty(), "old-style matrix cards not recognised as WCS cards: {not_wcs:?}");
        for key in ["PCOUNT", "PC00", "CD00", "CDATE", "OBJECT"] {
            assert!(!is_wcs_card(key), "{key} is not a WCS card");
        }
        let header = mk_header(&[("CTYPE1", "RA---TAN"), ("CD1_1", "-1e-4"), ("PC001001", "-1."), ("CD002002", "1e-4"), ("OBJECT", "M16")]);
        let metadata_only = filter_header(&header, false, true).unwrap();
        assert_eq!(metadata_only.cards, vec![("OBJECT".to_string(), "M16".to_string())]);
        let wcs_only = filter_header(&header, true, false).unwrap();
        assert!(wcs_only.get("PC001001").is_some() && wcs_only.get("CD002002").is_some() && wcs_only.get("OBJECT").is_none(), "{:?}", wcs_only.cards);
    }

    #[test]
    fn provenance_stamp_is_written() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ab_writer_provenance.fits");
        let p = path.to_str().unwrap();
        let data = Array2::<f32>::zeros((4, 4));
        write_fits_mono(p, &data, None).unwrap();
        let bytes = std::fs::read(p).unwrap();
        let parsed = parse_header_at(&bytes, 0).unwrap();
        assert!(parsed.header.get("PROGRAM").unwrap().starts_with("AstroBurst"));
    }

    #[test]
    fn header_card_bytes_are_valid_fits() {
        let mut buf = Vec::new();
        push_header_card(&mut buf, "CTYPE1", "RA---TAN");
        assert_eq!(buf.len(), 80);
        assert_eq!(&buf[0..6], b"CTYPE1");
        assert_eq!(buf[8], b'=');
        assert_eq!(buf[10], b'\'');
        let s = std::str::from_utf8(&buf).unwrap();
        assert!(s.contains("'RA---TAN'"));

        let mut num = Vec::new();
        push_header_card(&mut num, "CRVAL1", "202.4695");
        assert_eq!(num[8], b'=');
        assert_ne!(num[10], b'\'');
        assert_eq!(&num[22..30], b"202.4695");
    }

    #[test]
    fn a_long_history_entry_continues_on_more_history_cards() {
        let text = "calibrated with the 2026 flat set; background mesh 64 px; cosmic rays rejected at 5 sigma; done";
        assert!(text.len() > 72 && text.len() <= 144);
        for key in ["HISTORY", "COMMENT"] {
            let mut buf = Vec::new();
            push_header_card(&mut buf, key, text);
            assert_eq!(buf.len(), 160, "{key}: a second card carries the rest");
            let cards: Vec<&[u8]> = buf.chunks_exact(80).collect();
            let mut joined = Vec::new();
            for card in &cards {
                assert_eq!(&card[..8], format!("{key:<8}").as_bytes());
                joined.extend_from_slice(&card[8..]);
            }
            assert_eq!(String::from_utf8(joined).unwrap().trim_end(), text, "{key}");
        }
        let mut short = Vec::new();
        push_header_card(&mut short, "HISTORY", "one line");
        assert_eq!(short.len(), 80);
    }

    #[test]
    fn float_cards_set_by_the_application_keep_every_bit_through_a_written_file() {
        let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures").join("fitsio");
        let goldens: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(fixtures.join("astropy_fitsio_goldens.json")).unwrap()).unwrap();
        let values: Vec<f64> = goldens["float_cards"]
            .as_array()
            .expect("scripts/oracle/fitsio_review_goldens.py, astropy 8.0.2")
            .iter()
            .map(|row| f64::from_bits(u64::from_str_radix(row["bits"].as_str().unwrap(), 16).unwrap()))
            .collect();
        let mut header = HduHeader::empty();
        for (n, value) in values.iter().enumerate() {
            header.set_f64(&format!("ABFLT{n:03}"), *value);
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("float_cards.fits");
        write_fits_mono(path.to_str().unwrap(), &Array2::from_elem((2, 2), 1.0f32), Some(&header)).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        if let Some(keep) = std::env::var_os("ASTROBURST_FITSIO_ORACLE_DIR") {
            std::fs::write(std::path::Path::new(&keep).join("float_cards.fits"), &bytes).unwrap();
        }
        let parsed = parse_header_at(&bytes, 0).unwrap();
        assert!(bytes[..parsed.data_start].iter().all(|b| (32..=126).contains(b)), "header bytes stay printable ASCII");
        let written = parsed.header;
        for (n, value) in values.iter().enumerate() {
            let key = format!("ABFLT{n:03}");
            assert_eq!(written.get_f64(&key).map(f64::to_bits), Some(value.to_bits()), "{key} = {:?} for {value:e}", written.get(&key));
            assert_eq!(written.is_string_value(&key), Some(false), "{key}");
        }
    }

    #[test]
    fn setting_a_repeated_keyword_survives_a_write_and_reread() {
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("fitsio")
            .join("duplicate_keys.fits");
        let source = std::fs::read(&fixture).unwrap();
        let mut header = parse_header_at(&source, 0).unwrap().header;
        assert_eq!(header.cards.iter().filter(|(k, _)| k == "BUNIT").count(), 2, "the fixture repeats BUNIT");
        header.set("BUNIT", "uJy".to_string());
        header.set_f64("EXPTIME", 300.0);

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("converted.fits");
        write_fits_mono(path.to_str().unwrap(), &Array2::from_elem((2, 2), 1.0f32), Some(&header)).unwrap();
        let written = parse_header_at(&std::fs::read(&path).unwrap(), 0).unwrap().header;
        assert_eq!(written.get("BUNIT"), Some("uJy"));
        assert_eq!(written.get_f64("EXPTIME"), Some(300.0));
        for key in ["BUNIT", "EXPTIME"] {
            assert_eq!(written.cards.iter().filter(|(k, _)| k == key).count(), 1, "{key} must be written once");
        }
    }

    #[test]
    fn header_card_no_panic_on_long_and_multibyte() {
        let value = "\u{00b5} Cephei \u{00c5}\u{00c5}\u{00c5}\u{00c5} a long value beyond eighty bytes \u{00c5}\u{00c5}\u{00c5}\u{00c5}\u{00c5}\u{00c5}\u{00c5}\u{00c5} extra tail";
        let mut buf = Vec::new();
        push_header_card(&mut buf, "OBJECT", value);
        assert_eq!(buf.len(), 160, "the value continues on a second card");
        assert_eq!(reparsed(&[("OBJECT", value)]).get("OBJECT"), Some(value));
    }

    #[test]
    fn header_card_skips_non_fits_keywords() {
        let mut buf = Vec::new();
        push_header_card(&mut buf, "META_INSTRUMENT_NAME", "WFI");
        push_header_card(&mut buf, "meta.exposure.type", "WFI_IMAGE");
        push_header_card(&mut buf, "ROMAN_ME", "x");
        assert_eq!(buf.len(), 80);
        assert_eq!(&buf[0..8], b"ROMAN_ME");
    }

    #[test]
    fn structural_card_no_panic_on_long_multibyte_comment() {
        let card = build_value_card(
            "BITPIX",
            "16",
            "comment \u{00c5}\u{00c5}\u{00c5} far beyond eighty bytes \u{00c5}\u{00c5}\u{00c5}\u{00c5}\u{00c5}\u{00c5}\u{00c5}\u{00c5}\u{00c5}\u{00c5} tail tail tail tail",
        );
        assert_eq!(card.len(), 80);
    }

    use crate::infra::fits::compress::{decode_compressed_image, decode_compressed_planes};

    fn smooth_test_image(nrows: usize, ncols: usize) -> Array2<f32> {
        Array2::from_shape_fn((nrows, ncols), |(y, x)| {
            let i = (y * ncols + x) as f32;
            100.0 + 10.0 * (i * 0.05).sin()
        })
    }

    fn read_back_mono(path: &str) -> (HduHeader, Array2<f32>) {
        let bytes = std::fs::read(path).unwrap();
        let primary = parse_header_at(&bytes, 0).unwrap();
        assert_eq!(
            primary.header.get("SIMPLE").map(|v| v.trim()),
            Some("T"),
            "must start with a primary HDU"
        );
        let parsed = parse_header_at(&bytes, primary.next_hdu_offset).unwrap();
        let image = decode_compressed_image(&bytes, &parsed.header, parsed.data_start).unwrap();
        (parsed.header, image)
    }

    #[test]
    fn rice_mono_int16_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ab_rice_mono_i16.fits");
        let p = path.to_str().unwrap();
        let data = smooth_test_image(16, 40);

        write_fits_mono_rice(p, &data, None, 16, 16.0).unwrap();
        let (header, decoded) = read_back_mono(p);

        assert_eq!(header.get("ZCMPTYPE"), Some("RICE_1"));
        assert_eq!(header.get("XTENSION"), Some("BINTABLE"));
        assert_eq!(header.get_i64("ZBITPIX"), Some(16));
        assert_eq!(decoded.dim(), data.dim());

        // int16 quantization step is BSCALE; allow a couple of steps of
        // slack for rounding at the clamp boundaries.
        let bscale = header.get_f64("BSCALE").unwrap();
        for (orig, dec) in data.iter().zip(decoded.iter()) {
            assert!(
                (orig - dec).abs() <= (bscale as f32) * 1.5 + 1e-4,
                "orig={orig} dec={dec} bscale={bscale}"
            );
        }
    }

    #[test]
    fn rice_mono_quantized_float_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ab_rice_mono_f32.fits");
        let p = path.to_str().unwrap();
        let data = smooth_test_image(16, 40);

        write_fits_mono_rice(p, &data, None, -32, 16.0).unwrap();
        let (header, decoded) = read_back_mono(p);

        assert_eq!(header.get("ZCMPTYPE"), Some("RICE_1"));
        assert_eq!(header.get("ZQUANTIZ"), Some("SUBTRACTIVE_DITHER_1"));
        assert_eq!(header.get_i64("ZDITHER0"), Some(1));
        assert_eq!(decoded.dim(), data.dim());

        for (orig, dec) in data.iter().zip(decoded.iter()) {
            assert!((orig - dec).abs() < 2.0, "orig={orig} dec={dec}");
        }
    }

    #[test]
    fn rice_mono_nan_roundtrip_both_bitpix() {
        for bitpix in [16i32, -32] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir
                .path()
                .join(format!("ab_rice_mono_nan_{}.fits", bitpix.abs()));
            let p = path.to_str().unwrap();
            let mut data = smooth_test_image(12, 32);
            data[[3, 5]] = f32::NAN;
            data[[10, 20]] = f32::NAN;

            write_fits_mono_rice(p, &data, None, bitpix, 16.0).unwrap();
            let (header, decoded) = read_back_mono(p);

            if bitpix == -32 {
                assert_eq!(header.get_i64("ZBLANK"), Some(NULL_VALUE));
            }
            assert!(decoded[[3, 5]].is_nan(), "bitpix={bitpix}");
            assert!(decoded[[10, 20]].is_nan(), "bitpix={bitpix}");
            let finite_count = decoded.iter().filter(|v| v.is_finite()).count();
            assert_eq!(finite_count, 12 * 32 - 2, "bitpix={bitpix}");
        }
    }

    #[test]
    fn rice_mono_gzip_fallback_for_outlier_tile() {
        // One extreme outlier pixel blows up (max-min)/delta far past i32
        // range while the MAD-based noise estimate (robust to a single
        // spike) stays small -- forces `quantize_tile` to return
        // `Overflow`, exercising the GZIP_COMPRESSED_DATA fallback column.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ab_rice_mono_gzip_fallback.fits");
        let p = path.to_str().unwrap();
        let mut data = smooth_test_image(10, 40);
        data[[4, 20]] = 1.0e15;

        write_fits_mono_rice(p, &data, None, -32, 16.0).unwrap();
        let (header, decoded) = read_back_mono(p);
        assert_eq!(header.get("ZQUANTIZ"), Some("SUBTRACTIVE_DITHER_1"));

        // The fallback row is stored losslessly (raw gzip'd f32 bytes), so
        // it should reconstruct exactly, including the outlier itself.
        for (orig, dec) in data.row(4).iter().zip(decoded.row(4).iter()) {
            assert_eq!(orig, dec, "fallback row should round-trip exactly");
        }
    }

    #[test]
    fn rice_rgb_cube_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ab_rice_rgb.fits");
        let p = path.to_str().unwrap();
        let r = smooth_test_image(10, 24);
        let g = r.mapv(|v| v * 0.5);
        let b = r.mapv(|v| v + 5.0);

        write_fits_rgb_rice(p, &r, &g, &b, None, -32, 16.0).unwrap();

        let bytes = std::fs::read(p).unwrap();
        let primary = parse_header_at(&bytes, 0).unwrap();
        let parsed = parse_header_at(&bytes, primary.next_hdu_offset).unwrap();
        assert_eq!(parsed.header.get_i64("ZNAXIS"), Some(3));
        assert_eq!(parsed.header.get_i64("ZNAXIS3"), Some(3));

        let planes = decode_compressed_planes(&bytes, &parsed.header, parsed.data_start).unwrap();
        assert_eq!(planes.len(), 3);
        for (plane, orig) in planes.iter().zip([&r, &g, &b]) {
            assert_eq!(plane.dim(), orig.dim());
            for (o, d) in orig.iter().zip(plane.iter()) {
                assert!((o - d).abs() < 2.0, "orig={o} dec={d}");
            }
        }
    }

    #[test]
    fn rice_rgb_cube_reloads_through_the_colour_gate() {
        use crate::infra::fits::reader::try_extract_rgb_mmap;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ab_rice_rgb_colour_gate.fits");
        let p = path.to_str().unwrap();
        let r = smooth_test_image(9, 21);
        let g = r.mapv(|v| v * 0.5);
        let b = r.mapv(|v| v + 5.0);
        let spectral = mk_header(&[("CTYPE3", "WAVE"), ("CUNIT3", "um"), ("OBJECT", "M16")]);

        write_fits_rgb_rice(p, &r, &g, &b, Some(&spectral), -32, 16.0).unwrap();

        let bytes = std::fs::read(p).unwrap();
        let primary = parse_header_at(&bytes, 0).unwrap();
        let parsed = parse_header_at(&bytes, primary.next_hdu_offset).unwrap();
        assert_eq!(parsed.header.get("CTYPE3"), Some("RGB"));
        assert_eq!(parsed.header.get("OBJECT"), Some("M16"));

        let file = File::open(p).unwrap();
        let rgb = try_extract_rgb_mmap(&file)
            .unwrap()
            .expect("a compressed RGB cube must come back as a colour image");
        assert_eq!(rgb.r.dim(), r.dim());
        for (orig, decoded) in [(&r, &rgb.r), (&g, &rgb.g), (&b, &rgb.b)] {
            for (o, d) in orig.iter().zip(decoded.iter()) {
                assert!((o - d).abs() < 2.0, "orig={o} dec={d}");
            }
        }
        drop(file);
    }

    #[test]
    fn uncompressed_rgb_cube_marks_its_colour_axis_and_reloads() {
        use crate::infra::fits::reader::try_extract_rgb_mmap;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ab_rgb_colour_axis.fits");
        let p = path.to_str().unwrap();
        let r = smooth_test_image(6, 8);
        let g = r.mapv(|v| v * 2.0);
        let b = r.mapv(|v| v - 1.0);
        let spectral = mk_header(&[("CTYPE3", "WAVE"), ("CUNIT3", "um")]);

        write_fits_rgb(p, &r, &g, &b, Some(&spectral)).unwrap();

        let bytes = std::fs::read(p).unwrap();
        let parsed = parse_header_at(&bytes, 0).unwrap();
        assert_eq!(parsed.header.get("CTYPE3"), Some("RGB"));

        let file = File::open(p).unwrap();
        let rgb = try_extract_rgb_mmap(&file)
            .unwrap()
            .expect("an exported RGB cube must reload as a colour image");
        assert_eq!(rgb.g, g);
        drop(file);
    }

    #[test]
    fn mono_output_never_declares_an_axis_beyond_its_own_naxis() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ab_mono_axis_cards.fits");
        let p = path.to_str().unwrap();
        let data = Array2::<f32>::zeros((4, 5));
        let cube_header = mk_header(&[
            ("NAXIS3", "7"),
            ("NAXIS4", "2"),
            ("OBJECT", "M16"),
        ]);

        write_fits_mono(p, &data, Some(&cube_header)).unwrap();

        let bytes = std::fs::read(p).unwrap();
        let parsed = parse_header_at(&bytes, 0).unwrap();
        assert_eq!(parsed.header.get_i64("NAXIS"), Some(2));
        assert_eq!(parsed.header.get("NAXIS3"), None);
        assert_eq!(parsed.header.get("NAXIS4"), None);
        assert_eq!(parsed.header.get("OBJECT"), Some("M16"));
    }

    fn find_card(bytes: &[u8], key: &str) -> String {
        let mut offset = 0usize;
        while offset + 80 <= bytes.len() {
            let card = &bytes[offset..offset + 80];
            if String::from_utf8_lossy(&card[0..8]).trim() == "END" {
                break;
            }
            if String::from_utf8_lossy(&card[0..8]).trim() == key {
                return String::from_utf8_lossy(card).to_string();
            }
            offset += 80;
        }
        panic!("card {key} not found");
    }

    #[test]
    fn the_colour_marker_is_written_as_a_quoted_fits_string() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ab_rgb_ctype3_encoding.fits");
        let p = path.to_str().unwrap();
        let r = smooth_test_image(4, 6);

        write_fits_rgb(p, &r, &r, &r, None).unwrap();
        let uncompressed = std::fs::read(p).unwrap();
        let card = find_card(&uncompressed, "CTYPE3");
        assert_eq!(&card[8..10], "= ");
        assert_eq!(
            card.as_bytes()[10],
            b'\'',
            "a FITS character value opens with a quote at column 11: {card:?}"
        );
        assert_eq!(card.trim_end(), "CTYPE3  = 'RGB     '");

        let rice_path = dir.path().join("ab_rgb_ctype3_encoding_rice.fits");
        let rp = rice_path.to_str().unwrap();
        write_fits_rgb_rice(rp, &r, &r, &r, None, -32, 16.0).unwrap();
        let compressed = std::fs::read(rp).unwrap();
        let primary = parse_header_at(&compressed, 0).unwrap();
        let rice_card = find_card(&compressed[primary.next_hdu_offset..], "CTYPE3");
        assert_eq!(
            rice_card.trim_end(),
            card.trim_end(),
            "both writers must encode the colour marker identically"
        );
    }

    #[test]
    fn rgb_output_never_declares_a_fourth_axis() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ab_rgb_axis_cards.fits");
        let p = path.to_str().unwrap();
        let r = smooth_test_image(4, 5);
        let ramp_header = mk_header(&[("NAXIS3", "5"), ("NAXIS4", "2"), ("OBJECT", "M16")]);

        write_fits_rgb(p, &r, &r, &r, Some(&ramp_header)).unwrap();

        let bytes = std::fs::read(p).unwrap();
        let parsed = parse_header_at(&bytes, 0).unwrap();
        assert_eq!(parsed.header.get_i64("NAXIS"), Some(3));
        assert_eq!(parsed.header.get_i64("NAXIS3"), Some(3));
        assert_eq!(parsed.header.get("NAXIS4"), None);
        assert_eq!(parsed.header.get("OBJECT"), Some("M16"));
    }

    #[test]
    fn compressed_mono_output_never_declares_an_axis_beyond_its_own_naxis() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ab_rice_mono_axis_cards.fits");
        let p = path.to_str().unwrap();
        let data = smooth_test_image(6, 10);
        let ramp_header = mk_header(&[("NAXIS3", "5"), ("NAXIS4", "2"), ("OBJECT", "M16")]);

        write_fits_mono_rice(p, &data, Some(&ramp_header), -32, 16.0).unwrap();

        let (header, _) = read_back_mono(p);
        assert_eq!(header.get("NAXIS3"), None);
        assert_eq!(header.get("NAXIS4"), None);
        assert_eq!(header.get("OBJECT"), Some("M16"));
    }

    #[test]
    fn a_non_colour_plane_stack_keeps_its_own_third_axis_type() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ab_planes_spectral_axis.fits");
        let p = path.to_str().unwrap();
        let planes = vec![
            smooth_test_image(5, 9),
            smooth_test_image(5, 9).mapv(|v| v * 2.0),
            smooth_test_image(5, 9).mapv(|v| v + 3.0),
        ];
        let spectral = mk_header(&[("CTYPE3", "WAVE"), ("CUNIT3", "um"), ("EXTNAME", "CUBE")]);

        {
            let file = File::create(p).unwrap();
            let mut writer = BufWriter::new(file);
            write_primary_hdu_stub(&mut writer, None).unwrap();
            write_planes_quantized(&mut writer, &planes, Some(&spectral), 16.0).unwrap();
            writer.flush().unwrap();
        }

        let bytes = std::fs::read(p).unwrap();
        let primary = parse_header_at(&bytes, 0).unwrap();
        let parsed = parse_header_at(&bytes, primary.next_hdu_offset).unwrap();
        assert_eq!(parsed.header.get_i64("ZNAXIS3"), Some(3));
        assert_eq!(
            parsed.header.get("CTYPE3"),
            Some("WAVE"),
            "a generic plane stack must not be relabelled as a colour cube"
        );

        let file = File::open(p).unwrap();
        assert!(
            crate::infra::fits::reader::try_extract_rgb_mmap(&file)
                .unwrap()
                .is_none(),
            "a spectral cube must not reload as an RGB composite"
        );
        drop(file);
    }

    #[test]
    fn rice_rejects_unsupported_bitpix() {
        let data = Array2::<f32>::zeros((10, 10));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ab_rice_bad_bitpix.fits");
        let p = path.to_str().unwrap();
        assert!(write_fits_mono_rice(p, &data, None, -64, 16.0).is_err());
    }

    use crate::infra::fits::reader::{
        extract_header_by_index, extract_image_mmap_by_index, extract_int_plane_by_index, list_extensions,
    };

    #[test]
    fn mef_images_round_trip_f32_u32_and_i32_planes_bit_exactly() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mef_images.fits");
        let p = path.to_str().unwrap();

        let mut sci = smooth_test_image(5, 7);
        sci[[1, 2]] = f32::NAN;
        sci[[4, 6]] = -1.5e-3;
        let dq = Array2::from_shape_fn((5, 7), |(y, x)| (y * 7 + x) as u32 * 3);
        let mut dq = dq;
        dq[[0, 0]] = (1u32 << 31) + 5;
        dq[[4, 6]] = u32::MAX;
        let signed = Array2::from_shape_fn((5, 7), |(y, x)| (y * 7 + x) as i32 - 20);
        let mut signed = signed;
        signed[[2, 3]] = i32::MIN;
        signed[[2, 4]] = i32::MAX;

        let sci_header = mk_header(&[
            ("CRPIX1", "3.5"),
            ("BUNIT", "MJy/sr"),
            ("LTV1", "-10"),
            ("NAXIS1", "999"),
            ("BITPIX", "16"),
            ("EXTNAME", "WRONG"),
        ]);
        let primary = mk_header(&[
            ("TELESCOP", "JWST"),
            ("CRVAL1", "150.0"),
            ("NAXIS", "2"),
            ("NAXIS1", "77"),
            ("CHECKSUM", "abc"),
            ("DATASUM", "123"),
            ("XTENSION", "IMAGE"),
            ("ZNAXIS1", "5"),
            ("ZBITPIX", "-32"),
            ("PROGRAM", "01234"),
        ]);

        write_mef_images(
            p,
            Some(&primary),
            &[
                ImageHdu { data: HduData::F32(&sci), header: Some(&sci_header), extname: "SCI", extver: 1 },
                ImageHdu { data: HduData::U32(&dq), header: None, extname: "DQ", extver: 1 },
                ImageHdu { data: HduData::I32(&signed), header: None, extname: "MASK", extver: 2 },
            ],
        )
        .unwrap();

        let file = std::fs::File::open(p).unwrap();
        let exts = list_extensions(&file).unwrap();
        assert_eq!(exts.len(), 4);
        assert_eq!(exts[0].naxis, 0);
        assert!(!exts[0].has_data);
        assert_eq!(exts[1].extname.as_deref(), Some("SCI"));
        assert_eq!(exts[1].extver, Some(1));
        assert_eq!(exts[1].bitpix, -32);
        assert_eq!((exts[1].naxis1, exts[1].naxis2), (7, 5));
        assert_eq!(exts[2].extname.as_deref(), Some("DQ"));
        assert_eq!(exts[2].bitpix, 32);
        assert_eq!(exts[3].extname.as_deref(), Some("MASK"));
        assert_eq!(exts[3].extver, Some(2));

        let primary_back = extract_header_by_index(&file, 0).unwrap();
        assert_eq!(primary_back.get("SIMPLE"), Some("T"));
        assert_eq!(primary_back.get_i64("NAXIS"), Some(0));
        assert_eq!(primary_back.get("EXTEND"), Some("T"));
        assert_eq!(primary_back.get("TELESCOP"), Some("JWST"));
        assert_eq!(primary_back.get("PROGRAM"), Some("01234"));
        assert!(primary_back.get("CRVAL1").is_none());
        assert!(primary_back.get("NAXIS1").is_none());
        assert!(primary_back.get("CHECKSUM").is_none());
        assert!(primary_back.get("DATASUM").is_none());
        assert!(primary_back.get("XTENSION").is_none());
        assert!(primary_back.get("ZNAXIS1").is_none());
        assert!(primary_back.get("ZBITPIX").is_none());

        let sci_back = extract_image_mmap_by_index(&file, 1).unwrap();
        assert_eq!(sci_back.image.dim(), (5, 7));
        for (a, b) in sci.iter().zip(sci_back.image.iter()) {
            assert_eq!(a.to_bits(), b.to_bits());
        }
        let sci_hdr = extract_header_by_index(&file, 1).unwrap();
        assert_eq!(sci_hdr.get("XTENSION"), Some("IMAGE"));
        assert_eq!(sci_hdr.get_i64("BITPIX"), Some(-32));
        assert_eq!(sci_hdr.get_i64("NAXIS1"), Some(7));
        assert_eq!(sci_hdr.get_i64("NAXIS2"), Some(5));
        assert_eq!(sci_hdr.get_i64("PCOUNT"), Some(0));
        assert_eq!(sci_hdr.get_i64("GCOUNT"), Some(1));
        assert_eq!(sci_hdr.get("EXTNAME"), Some("SCI"));
        assert_eq!(sci_hdr.get_i64("EXTVER"), Some(1));
        assert_eq!(sci_hdr.get_f64("CRPIX1"), Some(3.5));
        assert_eq!(sci_hdr.get_f64("LTV1"), Some(-10.0));
        assert_eq!(sci_hdr.get("BUNIT"), Some("MJy/sr"));

        let dq_back = extract_int_plane_by_index(&file, 2).unwrap();
        assert!(!dq_back.signed);
        assert_eq!(dq_back.bits, dq);
        assert_eq!(dq_back.bits[[0, 0]], (1u32 << 31) + 5);
        assert_eq!(dq_back.bits[[4, 6]], u32::MAX);
        let dq_hdr = extract_header_by_index(&file, 2).unwrap();
        assert_eq!(dq_hdr.get_f64("BZERO"), Some(2147483648.0));
        assert_eq!(dq_hdr.get_f64("BSCALE"), Some(1.0));

        let signed_back = extract_int_plane_by_index(&file, 3).unwrap();
        assert!(signed_back.signed);
        for (a, b) in signed.iter().zip(signed_back.bits.iter()) {
            assert_eq!(*a, *b as i32);
        }
        assert_eq!(signed_back.value_at(2, 3), i32::MIN as i64);
        assert_eq!(signed_back.value_at(2, 4), i32::MAX as i64);
        let mask_hdr = extract_header_by_index(&file, 3).unwrap();
        assert!(mask_hdr.get("BZERO").is_none());

        assert_eq!(std::fs::metadata(p).unwrap().len() % FITS_BLOCK_SIZE as u64, 0);
    }

    #[test]
    fn mef_images_rejects_an_empty_hdu_list() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("empty.fits");
        assert!(write_mef_images(path.to_str().unwrap(), None, &[]).is_err());
        assert!(!path.exists());
    }

    fn hdu_keys(bytes: &[u8]) -> Vec<String> {
        let mut keys = Vec::new();
        for card in bytes.chunks_exact(80) {
            let key = String::from_utf8_lossy(&card[0..8]).trim().to_string();
            if key == "END" {
                break;
            }
            keys.push(key);
        }
        keys
    }

    fn card_of(key: &str, value: &str) -> String {
        let mut buf = Vec::new();
        push_header_card(&mut buf, key, value);
        assert_eq!(buf.len(), 80, "{key} = {value:?}");
        String::from_utf8(buf).unwrap()
    }

    fn reparsed(cards: &[(&str, &str)]) -> HduHeader {
        let mut block = Vec::new();
        for (k, v) in cards {
            push_header_card(&mut block, k, v);
        }
        block.extend_from_slice(format!("{:<80}", "END").as_bytes());
        block.resize(FITS_BLOCK_SIZE, b' ');
        parse_header_at(&block, 0).unwrap().header
    }

    #[test]
    fn filter_header_drops_filtered_keys_from_the_lookup_index() {
        let h = mk_header(&[("CRPIX1", "12.5"), ("CTYPE1", "RA---TAN"), ("OBJECT", "M16"), ("BUNIT", "MJy/sr")]);

        let metadata_only = filter_header(&h, false, true).unwrap();
        assert_eq!(metadata_only.get("CRPIX1"), None);
        assert_eq!(metadata_only.get_f64("CRPIX1"), None);
        assert_eq!(metadata_only.get("CTYPE1"), None);
        assert_eq!(metadata_only.get("OBJECT"), Some("M16"));
        assert_eq!(metadata_only.index.len(), metadata_only.cards.len());

        let wcs_only = filter_header(&h, true, false).unwrap();
        assert_eq!(wcs_only.get("OBJECT"), None);
        assert_eq!(wcs_only.get("BUNIT"), None);
        assert_eq!(wcs_only.get_f64("CRPIX1"), Some(12.5));
    }

    #[test]
    fn a_quote_inside_a_string_value_is_doubled_and_reads_back_whole() {
        let card = card_of("OBJECT", "Hubble's Variable Nebula");
        assert!(card.starts_with("OBJECT  = 'Hubble''s Variable Nebula'"), "{card:?}");

        let long_quotes = "'".repeat(40);
        let long_cards = cards_of("OBSERVER", &long_quotes);
        assert_eq!(long_cards.len(), 2, "{long_cards:?}");
        assert_eq!(long_cards[0].trim_end(), format!("OBSERVER= '{}&'", "''".repeat(33)), "a doubled quote is never split");
        assert_eq!(long_cards[1].trim_end(), format!("CONTINUE  '{}'", "''".repeat(7)));

        let fits = format!("{}'", "x".repeat(66));
        let fits_card = card_of("TARGNAME", &fits);
        assert!(fits_card.ends_with("x'''"), "{fits_card:?}");
        let overflows = format!("{}'", "x".repeat(67));
        let overflow_cards = cards_of("TARGNAM2", &overflows);
        assert_eq!(overflow_cards.len(), 2, "{overflow_cards:?}");
        assert_eq!(overflow_cards[0], format!("TARGNAM2= '{}&'", "x".repeat(67)));
        assert_eq!(overflow_cards[1].trim_end(), "CONTINUE  ''''");

        let back = reparsed(&[
            ("OBJECT", "Hubble's Variable Nebula"),
            ("OBSERVER", "O'Brien"),
            ("OBSERVE2", &long_quotes),
            ("TARGNAME", &fits),
            ("TARGNAM2", &overflows),
        ]);
        assert_eq!(back.get("OBJECT"), Some("Hubble's Variable Nebula"));
        assert_eq!(back.get("OBSERVER"), Some("O'Brien"));
        assert_eq!(back.get("OBSERVE2"), Some(long_quotes.as_str()));
        assert_eq!(back.get("TARGNAME"), Some(fits.as_str()));
        assert_eq!(back.get("TARGNAM2"), Some(overflows.as_str()));
    }

    fn cards_of(key: &str, value: &str) -> Vec<String> {
        let mut buf = Vec::new();
        push_header_card(&mut buf, key, value);
        assert_eq!(buf.len() % 80, 0, "{key} = {value:?}");
        buf.chunks(80).map(|card| String::from_utf8(card.to_vec()).unwrap()).collect()
    }

    #[test]
    fn long_string_values_continue_like_astropy() {
        let filters = "F070W,F090W,F115W,F140M,F150W,F162M,F182M,F200W,F210M,F250M,F277W,F300M,F335M,F356W,F360M,F410M,F430M,F444W,F460M,F480M";
        assert_eq!(
            cards_of("FILTERS", filters),
            [
                "FILTERS = 'F070W,F090W,F115W,F140M,F150W,F162M,F182M,F200W,F210M,F250M,F277W,F&'".to_string(),
                format!("{:<80}", "CONTINUE  '300M,F335M,F356W,F360M,F410M,F430M,F444W,F460M,F480M'"),
            ]
        );
        let sentence = "the quick brown fox ".repeat(5).trim_end().to_string();
        assert_eq!(
            cards_of("OBJECT", &sentence),
            [
                format!("{:<80}", "OBJECT  = 'the quick brown fox the quick brown fox the quick brown fox the &'"),
                format!("{:<80}", "CONTINUE  'quick brown fox the quick brown fox'"),
            ],
            "a long value breaks after the last blank that fits, as astropy's _words_group does"
        );
        let edge = "y".repeat(68);
        assert_eq!(cards_of("EDGE", &edge).len(), 1, "68 characters still fit one card");
        let back = reparsed(&[("FILTERS", filters), ("OBJECT", &sentence), ("EDGE", &edge)]);
        assert_eq!(back.get("FILTERS"), Some(filters));
        assert_eq!(back.get("OBJECT"), Some(sentence.as_str()));
        assert_eq!(back.get("EDGE"), Some(edge.as_str()));
    }

    #[test]
    fn hierarch_cards_follow_the_astropy_layout() {
        assert_eq!(card_of("HIERARCH DATASET10", "JWST"), format!("{:<80}", "HIERARCH DATASET10 = 'JWST    '"));
        assert_eq!(card_of("HIERARCH ESO DET DIT", "10.0"), format!("{:<80}", "HIERARCH ESO DET DIT = 10.0"));
        assert_eq!(
            card_of("HIERARCH DATASET10", &"x".repeat(58)),
            format!("HIERARCH DATASET10= '{}'", "x".repeat(58)),
            "one character too long: astropy drops the blank before the equals sign"
        );
        assert!(cards_of("HIERARCH DATASET10", &"x".repeat(59)).is_empty(), "a HIERARCH card that cannot fit is left out");
        assert!(cards_of("HIERARCH BAD=NAME", "JWST").is_empty());
        let back = reparsed(&[("HIERARCH DATASET10", "JWST"), ("HIERARCH ESO DET DIT", "10.0"), ("FILTER10", "F444W")]);
        assert_eq!(back.get("HIERARCH DATASET10"), Some("JWST"));
        assert_eq!(back.get_f64("HIERARCH ESO DET DIT"), Some(10.0));
        assert_eq!(back.get("FILTER10"), Some("F444W"));
        let mut typed = mk_header(&[("HIERARCH ESO DET CHIP", "12")]);
        typed.string_keys = Some(["HIERARCH ESO DET CHIP".to_string()].into_iter().collect());
        let mut chip = Vec::new();
        push_source_card(&mut chip, "HIERARCH ESO DET CHIP", "12", &typed);
        assert_eq!(String::from_utf8(chip).unwrap(), format!("{:<80}", "HIERARCH ESO DET CHIP = '12      '"));
    }

    #[test]
    fn bintable_writer_round_trips() {
        use crate::infra::fits::table::{describe_table, find_bintable, load_bintable, ColumnValues};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("filters_table.fits");
        let p = path.to_str().unwrap();
        let image = smooth_test_image(3, 4);
        let filters = vec!["F444W".to_string(), "F150W".to_string(), "u".to_string()];
        let datasets = vec!["JWST".to_string(), "JWST".to_string(), "LSST".to_string()];
        let kernels = vec![String::new(), "kernel_f150w_to_f444w.fits".to_string(), String::new()];
        let pivots = vec![4.404315, 1.501186, f64::NAN];
        let fluxconv = vec![1.0, 2.5e-7, -3.0];
        let columns = [
            TableColumn { name: "FILTER", unit: None, values: TableValues::Text(&filters) },
            TableColumn { name: "DATASET", unit: None, values: TableValues::Text(&datasets) },
            TableColumn { name: "PIVOT_UM", unit: Some("um"), values: TableValues::F64(&pivots) },
            TableColumn { name: "FLUXCONV", unit: None, values: TableValues::F64(&fluxconv) },
            TableColumn { name: "KERNEL", unit: None, values: TableValues::Text(&kernels) },
        ];
        write_mef_with_tables(
            p,
            Some(&mk_header(&[("TELESCOP", "JWST")])),
            &[ImageHdu { data: HduData::F32(&image), header: None, extname: "SCI", extver: 1 }],
            &[BinTableHdu { columns: &columns, extname: "FILTERS", extver: 1 }],
        )
        .unwrap();
        assert_eq!(std::fs::metadata(p).unwrap().len() % FITS_BLOCK_SIZE as u64, 0);

        let index = find_bintable(p, "FILTERS", 1).unwrap();
        assert_eq!(index, 2);
        let table = load_bintable(p, index).unwrap();
        assert_eq!(table.text_column("FILTER").unwrap(), filters);
        assert_eq!(table.text_column("dataset").unwrap(), datasets);
        assert_eq!(table.text_column("KERNEL").unwrap(), kernels);
        assert!(table.text_column("PIVOT_UM").is_err(), "a float column is not text");
        assert!(table.text_column("PSF_FWHM").is_err());
        let pivot = table.flattened_column("PIVOT_UM").unwrap();
        assert_eq!(pivot.unit.as_deref(), Some("um"));
        let ColumnValues::F64(values) = pivot.values else { panic!("PIVOT_UM is not a float column") };
        assert_eq!(values[..2], pivots[..2]);
        assert!(values[2].is_nan());
        let ColumnValues::F64(conv) = table.flattened_column("FLUXCONV").unwrap().values else { panic!("FLUXCONV is not a float column") };
        assert_eq!(conv, fluxconv);

        let file = File::open(p).unwrap();
        let described = describe_table(&extract_header_by_index(&file, index).unwrap(), index).unwrap();
        assert_eq!(described.n_rows, 3);
        let forms: Vec<&str> = described.columns.iter().map(|c| c.tform.as_str()).collect();
        assert_eq!(forms, ["5A", "4A", "D", "D", "26A"]);
        assert_eq!(extract_header_by_index(&file, 0).unwrap().get("TELESCOP"), Some("JWST"));
        assert_eq!(extract_image_mmap_by_index(&file, 1).unwrap().image, image);

        let ragged = [
            TableColumn { name: "FILTER", unit: None, values: TableValues::Text(&filters) },
            TableColumn { name: "PIVOT_UM", unit: None, values: TableValues::F64(&pivots[..2]) },
        ];
        let refused = dir.path().join("ragged.fits");
        assert!(write_mef_with_tables(
            refused.to_str().unwrap(),
            None,
            &[ImageHdu { data: HduData::F32(&image), header: None, extname: "SCI", extver: 1 }],
            &[BinTableHdu { columns: &ragged, extname: "FILTERS", extver: 1 }],
        )
        .is_err());
    }

    #[test]
    fn cube_extensions_write_naxis3_and_read_back_plane_by_plane() {
        use crate::infra::fits::reader::{extract_image_planes_by_index, extract_int_planes_by_index};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cube_mef.fits");
        let p = path.to_str().unwrap();
        let mut sci: Vec<Array2<f32>> =
            (0..3).map(|z| Array2::from_shape_fn((4, 5), |(y, x)| (z * 100 + y * 10 + x) as f32 + 0.25)).collect();
        sci[1][[2, 3]] = f32::NAN;
        let dq: Vec<Array2<u32>> = (0..3).map(|z| Array2::from_shape_fn((4, 5), |(y, x)| ((z + y + x) as u32 % 4) << 30 | 5)).collect();
        let signed: Vec<Array2<i32>> = (0..3).map(|z| Array2::from_elem((4, 5), -(z as i32) - 1)).collect();
        let header = mk_header(&[("CTYPE3", "FILTER"), ("NAXIS3", "999"), ("BUNIT", "Jy")]);
        write_mef_images(
            p,
            None,
            &[
                ImageHdu { data: HduData::F32Cube(&sci), header: Some(&header), extname: "SCI", extver: 1 },
                ImageHdu { data: HduData::U32Cube(&dq), header: None, extname: "DQ", extver: 1 },
                ImageHdu { data: HduData::I32Cube(&signed), header: None, extname: "MASK", extver: 1 },
            ],
        )
        .unwrap();
        assert_eq!(std::fs::metadata(p).unwrap().len() % FITS_BLOCK_SIZE as u64, 0);

        let file = File::open(p).unwrap();
        let exts = list_extensions(&file).unwrap();
        assert_eq!((exts[1].naxis, exts[1].naxis1, exts[1].naxis2, exts[1].naxis3), (3, 5, 4, 3));
        assert_eq!((exts[2].naxis3, exts[3].naxis3), (3, 3));
        let sci_header = extract_header_by_index(&file, 1).unwrap();
        assert_eq!((sci_header.get("CTYPE3"), sci_header.get_i64("NAXIS3")), (Some("FILTER"), Some(3)));
        let back = extract_image_planes_by_index(&file, 1).unwrap();
        assert_eq!(back.len(), 3);
        for (written, read) in sci.iter().zip(&back) {
            assert!(written.iter().zip(read.iter()).all(|(a, b)| a.to_bits() == b.to_bits()));
        }
        let dq_back = extract_int_planes_by_index(&file, 2).unwrap();
        assert_eq!(dq_back.len(), 3);
        for (written, read) in dq.iter().zip(&dq_back) {
            assert!(!read.signed);
            assert_eq!(&read.bits, written);
        }
        let signed_back = extract_int_planes_by_index(&file, 3).unwrap();
        for (written, read) in signed.iter().zip(&signed_back) {
            assert!(read.signed);
            assert!(written.iter().zip(read.bits.iter()).all(|(&a, &b)| a == b as i32));
        }
        assert!(extract_int_planes_by_index(&file, 1).is_err(), "a float cube is not an integer cube");

        let empty = dir.path().join("empty_cube.fits");
        let no_planes: [Array2<f32>; 0] = [];
        let refused = write_mef_images(
            empty.to_str().unwrap(),
            None,
            &[ImageHdu { data: HduData::F32Cube(&no_planes), header: None, extname: "SCI", extver: 1 }],
        );
        assert!(refused.is_err());
        let ragged = [Array2::<f32>::zeros((4, 5)), Array2::<f32>::zeros((5, 4))];
        let ragged_path = dir.path().join("ragged_cube.fits");
        let refused = write_mef_images(
            ragged_path.to_str().unwrap(),
            None,
            &[ImageHdu { data: HduData::F32Cube(&ragged), header: None, extname: "SCI", extver: 1 }],
        );
        let message = format!("{:#}", refused.unwrap_err());
        assert!(message.contains("SCI") && message.contains("5x4"), "{message}");
        assert!(!ragged_path.exists(), "a refused cube writes no file");
    }

    #[test]
    fn a_primary_cube_holds_every_plane_after_the_extend_card() {
        use crate::infra::fits::reader::extract_image_planes_by_index;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("primary_cube.fits");
        let p = path.to_str().unwrap();
        let planes: Vec<Array2<f32>> = (0..4).map(|z| Array2::from_shape_fn((3, 6), |(y, x)| (z * 7 + y * 3 + x) as f32 * 0.5)).collect();
        let header = mk_header(&[("CTYPE3", "FILTER"), ("NAXIS3", "999"), ("BITPIX", "16"), ("FILTER1", "F444W"), ("HIERARCH DATASET10", "JWST")]);
        write_fits_cube(p, &planes, Some(&header)).unwrap();
        let bytes = std::fs::read(p).unwrap();
        assert_eq!(bytes.len() % FITS_BLOCK_SIZE, 0);
        let keys = hdu_keys(&bytes);
        assert_eq!(keys[..7], ["SIMPLE", "BITPIX", "NAXIS", "NAXIS1", "NAXIS2", "NAXIS3", "EXTEND"]);
        let parsed = parse_header_at(&bytes, 0).unwrap();
        assert_eq!(parsed.header.get_i64("BITPIX"), Some(-32));
        assert_eq!(parsed.header.get_i64("NAXIS3"), Some(4));
        assert_eq!(parsed.header.get("CTYPE3"), Some("FILTER"));
        assert_eq!(parsed.header.get("HIERARCH DATASET10"), Some("JWST"));
        assert!(parsed.header.get("PROGRAM").unwrap().starts_with("AstroBurst"));
        assert_eq!(extract_image_planes_by_index(&File::open(p).unwrap(), 0).unwrap(), planes);

        let empty = dir.path().join("empty_primary_cube.fits");
        assert!(write_fits_cube(empty.to_str().unwrap(), &[], None).is_err());
        let ragged = [Array2::<f32>::zeros((3, 6)), Array2::<f32>::zeros((6, 3))];
        assert!(write_fits_cube(empty.to_str().unwrap(), &ragged, None).is_err());
    }

    #[test]
    fn a_float64_primary_image_keeps_every_bit() {
        use crate::core::cubeprep::psf_io::{decode_planes_f64, image_hdus};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("psf64.fits");
        let p = path.to_str().unwrap();
        let data = Array2::from_shape_fn((5, 7), |(y, x)| ((y * 7 + x) as f64 + 0.1).recip() / 3.0);
        let header = mk_header(&[("PIXSCALE", "0.04"), ("BITPIX", "-32"), ("NAXIS1", "99"), ("FILTER", "F150W")]);
        write_fits_f64(p, &data, Some(&header)).unwrap();
        let bytes = std::fs::read(p).unwrap();
        assert_eq!(bytes.len() % FITS_BLOCK_SIZE, 0);
        assert_eq!(hdu_keys(&bytes)[..5], ["SIMPLE", "BITPIX", "NAXIS", "NAXIS1", "NAXIS2"]);
        let hdus = image_hdus(&bytes, p).unwrap();
        let parsed = &hdus[0].1;
        assert_eq!((parsed.header.get_i64("BITPIX"), parsed.header.get_i64("NAXIS1")), (Some(-64), Some(7)));
        assert_eq!(parsed.header.get_f64("PIXSCALE"), Some(0.04));
        assert_eq!(decode_planes_f64(&bytes, parsed, p).unwrap(), vec![data]);
    }

    #[test]
    fn numeric_values_longer_than_twenty_characters_are_written_whole() {
        let values = [
            "-1.234567890123457E-05",
            "-2.77777777777778E-04",
            "-1.23456789012345E-10",
            "0.000013888888888888889",
        ];
        let cards: Vec<(&str, &str)> =
            ["CD1_1", "CD1_2", "CD2_1", "CD2_2"].into_iter().zip(values).collect();
        let back = reparsed(&cards);
        for (key, text) in cards {
            let card = card_of(key, text);
            assert_ne!(card.as_bytes()[10], b'\'', "{card:?}");
            assert!(card.contains(text), "{card:?}");
            assert_eq!(back.get_f64(key), Some(text.parse::<f64>().unwrap()), "{key}");
        }
    }

    #[test]
    fn strings_that_only_look_numeric_stay_strings_and_real_numbers_stay_numbers() {
        for text in ["01234", "001", "02", "01.001", "-01", "inf", "NaN", "Infinity", "-inf", "1-2", "."] {
            let card = card_of("PROGRAM", text);
            assert_eq!(card.as_bytes()[10], b'\'', "{text:?} must be written as a string: {card:?}");
            assert_eq!(reparsed(&[("PROGRAM", text)]).get("PROGRAM"), Some(text));
        }
        for text in ["1.234D-05", "0.5", "-3", "+7", "0", "5.", ".25", "1E5", "6.02E23", "T", "F"] {
            let card = card_of("EXPTIME", text);
            assert_ne!(card.as_bytes()[10], b'\'', "{text:?} must stay numeric: {card:?}");
            assert_eq!(&card[30 - text.len()..30], text, "{card:?}");
        }
    }

    #[test]
    fn copied_numbers_are_written_with_an_upper_case_exponent_letter_and_unchanged_digits() {
        let cases = [
            ("1.5e-5", "1.5E-5"),
            ("-6.02e+23", "-6.02E+23"),
            ("2.5d-07", "2.5D-07"),
            ("1.5E-5", "1.5E-5"),
            ("1.5D-5", "1.5D-5"),
            ("42", "42"),
            ("-010.00", "-010.00"),
        ];
        for (source, expected) in cases {
            let mut typed = mk_header(&[("EXPTIME", source), ("HIERARCH ESO DET DIT", source)]);
            typed.string_keys = Some(Default::default());
            for header in [mk_header(&[("EXPTIME", source), ("HIERARCH ESO DET DIT", source)]), typed] {
                let mut card = Vec::new();
                push_source_card(&mut card, "EXPTIME", source, &header);
                let card = String::from_utf8(card).unwrap();
                if source == "-010.00" && header.string_keys.is_none() {
                    continue;
                }
                assert_eq!(card, format!("EXPTIME = {expected:>20}{:50}", ""), "{source:?}");
                let mut hierarch = Vec::new();
                push_source_card(&mut hierarch, "HIERARCH ESO DET DIT", source, &header);
                assert_eq!(String::from_utf8(hierarch).unwrap(), format!("{:<80}", format!("HIERARCH ESO DET DIT = {expected}")), "{source:?}");
            }
        }
    }

    #[test]
    fn a_known_source_type_overrides_the_numeric_guess() {
        let cards = [
            ("SEQ_ID", "1"),
            ("VERSION", "6.4"),
            ("FLAGSTR", "T"),
            ("CCD-TEMP", "-010.00"),
            ("OBSNUM", "007"),
            ("EXPTIME", "12.5"),
            ("BINNED", "F"),
            ("BADNUM", "inf"),
            ("BADTEXT", "abc"),
        ];
        let untyped = mk_header(&cards);
        let mut typed = mk_header(&cards);
        typed.string_keys = Some(["SEQ_ID", "VERSION", "FLAGSTR"].into_iter().map(String::from).collect());
        let card = |header: &HduHeader, key: &str| {
            let mut buf = Vec::new();
            push_source_card(&mut buf, key, header.get(key).unwrap(), header);
            assert_eq!(buf.len(), 80, "{key}");
            String::from_utf8(buf).unwrap()
        };

        for key in ["SEQ_ID", "VERSION", "FLAGSTR"] {
            assert_eq!(card(&typed, key).as_bytes()[10], b'\'', "{key}");
            assert_ne!(card(&untyped, key).as_bytes()[10], b'\'', "without source types {key} stays a guess");
        }
        for key in ["CCD-TEMP", "OBSNUM", "EXPTIME", "BINNED"] {
            let value = typed.get(key).unwrap();
            let written = card(&typed, key);
            assert_eq!(&written[30 - value.len()..30], value, "{written:?}");
        }
        for key in ["BADNUM", "BADTEXT"] {
            assert_eq!(card(&typed, key).as_bytes()[10], b'\'', "{key} is not a FITS literal");
        }
        assert_eq!(card(&untyped, "OBSNUM").as_bytes()[10], b'\'');
    }

    fn assert_source_types_kept(header_bytes: &[u8], writer: &str) {
        for key in ["PROGRAM", "OBSERVTN", "EXPOSURE", "VERSION", "FLAGSTR", "BUNIT"] {
            let card = find_card(header_bytes, key);
            assert_eq!(card.as_bytes()[10], b'\'', "{writer}: {key} was a string in the source: {card:?}");
        }
        for (key, text) in [("CCD-TEMP", "-010.00"), ("OBSNUM", "007"), ("EXPTIME", "12.5")] {
            let card = find_card(header_bytes, key);
            assert_eq!(&card[30 - text.len()..30], text, "{writer}: {key} was a number in the source: {card:?}");
        }
    }

    #[test]
    fn every_writer_keeps_the_string_or_number_type_of_a_loaded_header() {
        use crate::infra::fits::reader::extract_image_mmap;
        use crate::infra::fits::reader::test_fixtures::{write_test_mef, HduData as FixtureData, TestHdu};

        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("jwst_like.fits");
        let primary: Vec<(&str, String)> = [
            ("PROGRAM", "'01234   '"),
            ("OBSERVTN", "'001     '"),
            ("EXPOSURE", "'1       '"),
            ("VERSION", "'6.4     '"),
            ("FLAGSTR", "'T       '"),
            ("CCD-TEMP", "-010.00"),
            ("OBSNUM", "007"),
        ]
        .into_iter()
        .map(|(k, v)| (k, v.to_string()))
        .collect();
        let sci = TestHdu {
            extname: Some("SCI"),
            extver: Some(1),
            cols: 6,
            rows: 4,
            data: FixtureData::F32(vec![1.0; 24]),
            extra_cards: vec![("BUNIT", "'MJy/sr  '".into()), ("EXPTIME", "12.5".into())],
        };
        write_test_mef(&source, &primary, &[sci]);
        let loaded = extract_image_mmap(&File::open(&source).unwrap()).unwrap();
        let header = &loaded.header;
        assert_eq!(header.get("PROGRAM"), Some("01234"));
        assert_eq!(header.get("OBSNUM"), Some("007"));
        let data = smooth_test_image(4, 6);

        let mono = dir.path().join("mono.fits");
        write_fits_mono(mono.to_str().unwrap(), &data, Some(header)).unwrap();
        assert_source_types_kept(&std::fs::read(&mono).unwrap(), "mono");

        let rgb = dir.path().join("rgb.fits");
        write_fits_rgb(rgb.to_str().unwrap(), &data, &data, &data, Some(header)).unwrap();
        assert_source_types_kept(&std::fs::read(&rgb).unwrap(), "rgb");

        let metadata_only = filter_header(header, false, true).unwrap();
        let filtered = dir.path().join("filtered.fits");
        write_fits_mono_bitpix(filtered.to_str().unwrap(), &data, Some(&metadata_only), 16).unwrap();
        assert_source_types_kept(&std::fs::read(&filtered).unwrap(), "metadata-only");

        let mono_rice = dir.path().join("mono_rice.fits");
        write_fits_mono_rice(mono_rice.to_str().unwrap(), &data, Some(header), -32, 16.0).unwrap();
        let bytes = std::fs::read(&mono_rice).unwrap();
        let stub = parse_header_at(&bytes, 0).unwrap();
        assert_source_types_kept(&bytes[stub.next_hdu_offset..], "mono rice");

        let rgb_rice = dir.path().join("rgb_rice.fits");
        write_fits_rgb_rice(rgb_rice.to_str().unwrap(), &data, &data, &data, Some(header), 16, 16.0).unwrap();
        let bytes = std::fs::read(&rgb_rice).unwrap();
        let stub = parse_header_at(&bytes, 0).unwrap();
        assert_source_types_kept(&bytes[stub.next_hdu_offset..], "rgb rice");

        let mef = dir.path().join("mef.fits");
        let hdus = [ImageHdu { data: HduData::F32(&data), header: Some(header), extname: "SCI", extver: 1 }];
        write_mef_images(mef.to_str().unwrap(), Some(header), &hdus).unwrap();
        let bytes = std::fs::read(&mef).unwrap();
        assert_source_types_kept(&bytes, "mef primary");
        let primary_hdu = parse_header_at(&bytes, 0).unwrap();
        assert_source_types_kept(&bytes[primary_hdu.next_hdu_offset..], "mef extension");
    }

    #[test]
    fn a_source_program_card_is_not_duplicated_by_the_provenance_stamp() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("program.fits");
        let p = path.to_str().unwrap();
        let data = Array2::<f32>::zeros((4, 4));
        write_fits_mono(p, &data, Some(&mk_header(&[("PROGRAM", "01234")]))).unwrap();
        let bytes = std::fs::read(p).unwrap();
        let keys = hdu_keys(&bytes);
        assert_eq!(keys.iter().filter(|k| *k == "PROGRAM").count(), 1, "{keys:?}");
        assert_eq!(find_card(&bytes, "PROGRAM").trim_end(), "PROGRAM = '01234   '");
        assert!(keys.iter().any(|k| k == "HISTORY"));
    }

    #[test]
    fn bitpix16_exports_keep_a_constant_image_value() {
        for c in [0.0f32, -5.0, 3.7, 70000.0, 1.0e-3, -2.5e6] {
            let dir = tempfile::tempdir().unwrap();
            let data = Array2::from_elem((5, 6), c);

            let plain = dir.path().join("plain16.fits");
            write_fits_mono_bitpix(plain.to_str().unwrap(), &data, None, 16).unwrap();
            let file = File::open(&plain).unwrap();
            let back = extract_image_mmap_by_index(&file, 0).unwrap().image;
            assert!(back.iter().all(|&v| v == c), "BITPIX 16 constant {c} read back as {:?}", back[[0, 0]]);
            drop(file);

            let rice = dir.path().join("rice16.fits");
            write_fits_mono_rice(rice.to_str().unwrap(), &data, None, 16, 16.0).unwrap();
            let (_, decoded) = read_back_mono(rice.to_str().unwrap());
            assert!(decoded.iter().all(|&v| v == c), "Rice int16 constant {c} read back as {:?}", decoded[[0, 0]]);
        }
    }

    #[test]
    fn outputs_drop_the_stale_checksums_and_storage_cards_of_their_source() {
        let source = mk_header(&[
            ("SIMPLE", "T"),
            ("EXTEND", "T"),
            ("XTENSION", "BINTABLE"),
            ("PCOUNT", "1234"),
            ("GCOUNT", "1"),
            ("CHECKSUM", "9aHCA7GB9aGBA7GB"),
            ("DATASUM", "3141592653"),
            ("TFIELDS", "3"),
            ("TTYPE1", "COMPRESSED_DATA"),
            ("TFORM1", "1PB(52)"),
            ("TUNIT1", "adu"),
            ("THEAP", "2880"),
            ("ZIMAGE", "T"),
            ("ZCMPTYPE", "GZIP_2"),
            ("ZBITPIX", "16"),
            ("ZNAXIS1", "999"),
            ("ZTILE1", "999"),
            ("ZQUANTIZ", "NO_DITHER"),
            ("ZSCALE", "0.5"),
            ("ZZERO", "100"),
            ("ZBLANK", "-32768"),
            ("ZHECKSUM", "x"),
            ("ZDATASUM", "0"),
            ("OBJECT", "M16"),
        ]);
        let stale = [
            "SIMPLE", "EXTEND", "XTENSION", "PCOUNT", "GCOUNT", "CHECKSUM", "DATASUM", "TFIELDS", "TTYPE1",
            "TFORM1", "TUNIT1", "THEAP", "ZIMAGE", "ZCMPTYPE", "ZBITPIX", "ZNAXIS1", "ZTILE1", "ZQUANTIZ",
            "ZSCALE", "ZZERO", "ZBLANK", "ZHECKSUM", "ZDATASUM",
        ];
        let dir = tempfile::tempdir().unwrap();
        let data = smooth_test_image(6, 12);

        let mono = dir.path().join("mono.fits");
        write_fits_mono(mono.to_str().unwrap(), &data, Some(&source)).unwrap();
        let keys = hdu_keys(&std::fs::read(&mono).unwrap());
        assert_eq!(keys.iter().filter(|k| *k == "SIMPLE").count(), 1);
        for key in stale.iter().filter(|k| **k != "SIMPLE") {
            assert!(!keys.iter().any(|k| k == key), "plain output kept {key}: {keys:?}");
        }
        assert!(keys.iter().any(|k| k == "OBJECT"));

        let rgb = dir.path().join("rgb.fits");
        write_fits_rgb(rgb.to_str().unwrap(), &data, &data, &data, Some(&source)).unwrap();
        let keys = hdu_keys(&std::fs::read(&rgb).unwrap());
        for key in stale.iter().filter(|k| **k != "SIMPLE") {
            assert!(!keys.iter().any(|k| k == key), "RGB output kept {key}: {keys:?}");
        }

        let rice = dir.path().join("rice.fits");
        write_fits_mono_rice(rice.to_str().unwrap(), &data, Some(&source), -32, 16.0).unwrap();
        let bytes = std::fs::read(&rice).unwrap();
        let primary = parse_header_at(&bytes, 0).unwrap();
        let table_keys = hdu_keys(&bytes[primary.next_hdu_offset..]);
        for key in ["SIMPLE", "EXTEND", "CHECKSUM", "DATASUM", "TUNIT1", "ZSCALE", "ZZERO", "ZBLANK", "ZHECKSUM"] {
            assert!(!table_keys.iter().any(|k| k == key), "compressed output kept {key}: {table_keys:?}");
        }
        for key in ["ZCMPTYPE", "ZBITPIX", "TFIELDS", "ZQUANTIZ"] {
            assert_eq!(table_keys.iter().filter(|k| *k == key).count(), 1, "{key}: {table_keys:?}");
        }
        let (header, decoded) = read_back_mono(rice.to_str().unwrap());
        assert_eq!(header.get("ZCMPTYPE"), Some("RICE_1"));
        assert_eq!(header.get("OBJECT"), Some("M16"));
        assert!(decoded.iter().zip(data.iter()).all(|(d, o)| (d - o).abs() < 2.0));

        let stub = dir.path().join("stub.fits");
        {
            let mut writer = BufWriter::new(File::create(&stub).unwrap());
            write_primary_hdu_stub(&mut writer, Some(&mk_header(&[("CHECKSUM", "x"), ("DATASUM", "7"), ("BZERO", "32768"), ("BLANK", "-1"), ("TELESCOP", "JWST")]))).unwrap();
            writer.flush().unwrap();
        }
        let keys = hdu_keys(&std::fs::read(&stub).unwrap());
        assert_eq!(keys, ["SIMPLE", "BITPIX", "NAXIS", "EXTEND", "TELESCOP"]);
    }

    #[test]
    fn a_quantize_level_that_is_not_a_positive_finite_number_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let data = smooth_test_image(6, 40);
        for q in [0.0, -4.0, f64::NAN, f64::INFINITY] {
            let mono = dir.path().join("q_mono.fits");
            let err = write_fits_mono_rice(mono.to_str().unwrap(), &data, None, -32, q).unwrap_err();
            assert!(err.to_string().contains("quantize_level"), "{err}");
            assert!(!mono.exists());

            let rgb = dir.path().join("q_rgb.fits");
            assert!(write_fits_rgb_rice(rgb.to_str().unwrap(), &data, &data, &data, None, -32, q).is_err());
            assert!(!rgb.exists());
        }
        let int16 = dir.path().join("q_int16.fits");
        write_fits_mono_rice(int16.to_str().unwrap(), &data, None, 16, 0.0).unwrap();
    }

    fn with_values_at_columns_2_and_4(mut data: Array2<f32>, rows: &[(usize, f32)]) -> Array2<f32> {
        for &(row, value) in rows {
            data[[row, 2]] = value;
            data[[row, 4]] = value;
        }
        data
    }

    fn with_nan_for_infinities(data: &Array2<f32>) -> Array2<f32> {
        data.mapv(|v| if v.is_infinite() { f32::NAN } else { v })
    }

    fn assert_infinities_decode_as_nan(original: &Array2<f32>, decoded: &Array2<f32>) {
        assert_eq!(decoded.dim(), original.dim());
        let infinities = original.iter().filter(|v| v.is_infinite()).count();
        assert!(infinities > 0, "the fixture must carry infinities");
        for (index, (o, d)) in original.iter().zip(decoded.iter()).enumerate() {
            if o.is_infinite() {
                assert!(d.is_nan(), "pixel {index}: {o} must decode as NaN, got {d}");
            } else {
                assert!((o - d).abs() < 2.0, "pixel {index}: orig={o} dec={d}");
            }
        }
    }

    fn assert_same_pixels(a: &Array2<f32>, b: &Array2<f32>) {
        assert_eq!(a.dim(), b.dim());
        for (index, (x, y)) in a.iter().zip(b.iter()).enumerate() {
            assert!(x.to_bits() == y.to_bits() || (x.is_nan() && y.is_nan()), "pixel {index}: {x} vs {y}");
        }
    }

    #[test]
    fn quantized_mono_export_with_infinities_stores_them_as_nan() {
        let dir = tempfile::tempdir().unwrap();
        let data = with_values_at_columns_2_and_4(
            smooth_test_image(217, 300),
            &[(100, f32::INFINITY), (150, f32::NEG_INFINITY)],
        );
        let path = dir.path().join("inf_mono.fits");
        write_fits_mono_rice(path.to_str().unwrap(), &data, None, -32, 4.0).unwrap();
        let (_, decoded) = read_back_mono(path.to_str().unwrap());
        assert_infinities_decode_as_nan(&data, &decoded);

        let nan_path = dir.path().join("nan_mono.fits");
        write_fits_mono_rice(nan_path.to_str().unwrap(), &with_nan_for_infinities(&data), None, -32, 4.0).unwrap();
        let (_, from_nan) = read_back_mono(nan_path.to_str().unwrap());
        assert_same_pixels(&decoded, &from_nan);
    }

    #[test]
    fn quantized_rgb_export_with_infinities_stores_them_as_nan() {
        let dir = tempfile::tempdir().unwrap();
        let r = smooth_test_image(217, 300);
        let g = with_values_at_columns_2_and_4(r.mapv(|v| v * 0.5), &[(60, f32::INFINITY)]);
        let b = r.mapv(|v| v + 5.0);
        let path = dir.path().join("inf_rgb.fits");
        write_fits_rgb_rice(path.to_str().unwrap(), &r, &g, &b, None, -32, 4.0).unwrap();

        let bytes = std::fs::read(&path).unwrap();
        let primary = parse_header_at(&bytes, 0).unwrap();
        let parsed = parse_header_at(&bytes, primary.next_hdu_offset).unwrap();
        let planes = decode_compressed_planes(&bytes, &parsed.header, parsed.data_start).unwrap();
        assert_eq!(planes.len(), 3);
        assert_infinities_decode_as_nan(&g, &planes[1]);
        for (plane, original) in [(&planes[0], &r), (&planes[2], &b)] {
            for (o, d) in original.iter().zip(plane.iter()) {
                assert!((o - d).abs() < 2.0, "orig={o} dec={d}");
            }
        }
    }

    #[test]
    fn lossy_mef_export_with_infinities_stores_them_as_nan() {
        use crate::infra::fits::mef_writer::{write_compressed_mef, CompressMode, CompressOptions};
        use crate::infra::fits::reader::test_fixtures::{write_test_mef, HduData, TestHdu};

        let dir = tempfile::tempdir().unwrap();
        let (rows, cols) = (217, 300);
        let sci = with_values_at_columns_2_and_4(smooth_test_image(rows, cols), &[(100, f32::INFINITY)]);
        let err = smooth_test_image(rows, cols).mapv(|v| v * 0.1);
        let source = dir.path().join("inf_source.fits");
        write_test_mef(
            &source,
            &[],
            &[
                TestHdu { extname: Some("SCI"), extver: Some(1), cols, rows, data: HduData::F32(sci.iter().copied().collect()), extra_cards: vec![] },
                TestHdu { extname: Some("ERR"), extver: Some(1), cols, rows, data: HduData::F32(err.iter().copied().collect()), extra_cards: vec![] },
            ],
        );
        let output = dir.path().join("inf_lossy.fits");
        let opts = CompressOptions { mode: CompressMode::Lossy { quantize_level: 4.0 }, drop_extnames: vec![], raw_extnames: vec![] };
        write_compressed_mef(source.to_str().unwrap(), output.to_str().unwrap(), &opts).unwrap();

        let bytes = std::fs::read(&output).unwrap();
        let primary = parse_header_at(&bytes, 0).unwrap();
        let sci_hdu = parse_header_at(&bytes, primary.next_hdu_offset).unwrap();
        assert_eq!(sci_hdu.header.get("EXTNAME"), Some("SCI"));
        let decoded = decode_compressed_image(&bytes, &sci_hdu.header, sci_hdu.data_start).unwrap();
        assert_infinities_decode_as_nan(&sci, &decoded);
    }

    #[test]
    fn lossless_mef_export_keeps_infinities_bit_exact() {
        use crate::infra::fits::mef_writer::{write_compressed_mef, CompressMode, CompressOptions};
        use crate::infra::fits::reader::test_fixtures::{write_test_mef, HduData, TestHdu};

        let dir = tempfile::tempdir().unwrap();
        let (rows, cols) = (40, 60);
        let sci = with_values_at_columns_2_and_4(
            smooth_test_image(rows, cols),
            &[(10, f32::INFINITY), (20, f32::NEG_INFINITY)],
        );
        let source = dir.path().join("inf_lossless_source.fits");
        write_test_mef(
            &source,
            &[],
            &[TestHdu { extname: Some("SCI"), extver: Some(1), cols, rows, data: HduData::F32(sci.iter().copied().collect()), extra_cards: vec![] }],
        );
        let output = dir.path().join("inf_lossless.fits");
        let opts = CompressOptions { mode: CompressMode::Lossless, drop_extnames: vec![], raw_extnames: vec![] };
        write_compressed_mef(source.to_str().unwrap(), output.to_str().unwrap(), &opts).unwrap();

        let bytes = std::fs::read(&output).unwrap();
        let primary = parse_header_at(&bytes, 0).unwrap();
        let sci_hdu = parse_header_at(&bytes, primary.next_hdu_offset).unwrap();
        let decoded = decode_compressed_image(&bytes, &sci_hdu.header, sci_hdu.data_start).unwrap();
        assert_same_pixels(&sci, &decoded);
    }

    const BEYOND_THE_NOISE_RANGE: f32 = 1e38;

    fn assert_refused_as_too_large(result: Result<()>, value: &str, at: &str) {
        let err = format!("{:#}", result.expect_err("a value whose noise estimate overflows must be refused"));
        assert!(
            err.contains(value) && err.contains(at) && err.contains("lossless") && err.contains("16-bit"),
            "{err}"
        );
    }

    #[test]
    fn quantized_mono_export_refuses_values_whose_noise_estimate_overflows() {
        let dir = tempfile::tempdir().unwrap();
        let data = with_values_at_columns_2_and_4(smooth_test_image(217, 300), &[(100, BEYOND_THE_NOISE_RANGE)]);
        let path = dir.path().join("huge_mono.fits");
        let result = write_fits_mono_rice(path.to_str().unwrap(), &data, None, -32, 4.0);
        assert_refused_as_too_large(result, "1e38", "column 2, row 100");
    }

    #[test]
    fn quantized_rgb_export_refuses_values_whose_noise_estimate_overflows() {
        let dir = tempfile::tempdir().unwrap();
        let r = smooth_test_image(217, 300);
        let g = with_values_at_columns_2_and_4(r.clone(), &[(100, BEYOND_THE_NOISE_RANGE)]);
        let path = dir.path().join("huge_rgb.fits");
        let result = write_fits_rgb_rice(path.to_str().unwrap(), &r, &g, &r, None, -32, 4.0);
        assert_refused_as_too_large(result, "1e38", "column 2, row 100 of plane 1");
    }

    #[test]
    fn lossy_mef_export_refuses_values_whose_noise_estimate_overflows() {
        use crate::infra::fits::mef_writer::{write_compressed_mef, CompressMode, CompressOptions};
        use crate::infra::fits::reader::test_fixtures::{write_test_mef, HduData, TestHdu};

        let dir = tempfile::tempdir().unwrap();
        let (rows, cols) = (217, 300);
        let sci = with_values_at_columns_2_and_4(smooth_test_image(rows, cols), &[(100, BEYOND_THE_NOISE_RANGE)]);
        let source = dir.path().join("huge_source.fits");
        write_test_mef(
            &source,
            &[],
            &[TestHdu { extname: Some("SCI"), extver: Some(1), cols, rows, data: HduData::F32(sci.iter().copied().collect()), extra_cards: vec![] }],
        );
        let output = dir.path().join("huge_lossy.fits");
        let opts = CompressOptions { mode: CompressMode::Lossy { quantize_level: 4.0 }, drop_extnames: vec![], raw_extnames: vec![] };
        let result = write_compressed_mef(source.to_str().unwrap(), output.to_str().unwrap(), &opts).map(|_| ());
        assert_refused_as_too_large(result, "1e38", "column 2, row 100");
    }

    fn dir_entries(dir: &std::path::Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_refused_quantized_export_creates_no_file() {
        let dir = tempfile::tempdir().unwrap();
        let data = with_values_at_columns_2_and_4(smooth_test_image(217, 300), &[(100, BEYOND_THE_NOISE_RANGE)]);
        let mono = dir.path().join("refused_mono.fits");
        assert!(write_fits_mono_rice(mono.to_str().unwrap(), &data, None, -32, 4.0).is_err());
        let rgb = dir.path().join("refused_rgb.fits");
        assert!(write_fits_rgb_rice(rgb.to_str().unwrap(), &data, &data, &data, None, -32, 4.0).is_err());
        assert_eq!(dir_entries(dir.path()), Vec::<String>::new());
    }

    #[test]
    fn a_refused_quantized_export_keeps_the_previous_file_at_its_path() {
        let dir = tempfile::tempdir().unwrap();
        let data = with_values_at_columns_2_and_4(smooth_test_image(217, 300), &[(100, BEYOND_THE_NOISE_RANGE)]);
        let mono = dir.path().join("previous_mono.fits");
        let rgb = dir.path().join("previous_rgb.fits");
        for path in [&mono, &rgb] {
            std::fs::write(path, b"previous export").unwrap();
        }
        assert!(write_fits_mono_rice(mono.to_str().unwrap(), &data, None, -32, 4.0).is_err());
        assert!(write_fits_rgb_rice(rgb.to_str().unwrap(), &data, &data, &data, None, -32, 4.0).is_err());
        for path in [&mono, &rgb] {
            assert_eq!(std::fs::read(path).unwrap(), b"previous export", "{}", path.display());
        }
    }

    #[test]
    fn a_refused_lossy_mef_export_creates_no_file_and_keeps_the_previous_one() {
        use crate::infra::fits::mef_writer::{write_compressed_mef, CompressMode, CompressOptions};
        use crate::infra::fits::reader::test_fixtures::{write_test_mef, HduData, TestHdu};

        let dir = tempfile::tempdir().unwrap();
        let (rows, cols) = (217, 300);
        let sci = with_values_at_columns_2_and_4(smooth_test_image(rows, cols), &[(100, BEYOND_THE_NOISE_RANGE)]);
        let source = dir.path().join("source.fits");
        write_test_mef(
            &source,
            &[],
            &[TestHdu { extname: Some("SCI"), extver: Some(1), cols, rows, data: HduData::F32(sci.iter().copied().collect()), extra_cards: vec![] }],
        );
        let opts = CompressOptions { mode: CompressMode::Lossy { quantize_level: 4.0 }, drop_extnames: vec![], raw_extnames: vec![] };

        let fresh = dir.path().join("fresh.fits");
        assert!(write_compressed_mef(source.to_str().unwrap(), fresh.to_str().unwrap(), &opts).is_err());
        assert_eq!(dir_entries(dir.path()), ["source.fits"]);

        let previous = dir.path().join("previous.fits");
        std::fs::write(&previous, b"previous export").unwrap();
        assert!(write_compressed_mef(source.to_str().unwrap(), previous.to_str().unwrap(), &opts).is_err());
        assert_eq!(std::fs::read(&previous).unwrap(), b"previous export");
        assert_eq!(dir_entries(dir.path()), ["previous.fits", "source.fits"]);
    }

    #[test]
    fn quantized_f64_tiles_refuse_values_whose_noise_estimate_overflows() {
        let (rows, cols) = (217, 300);
        let mut pixels: Vec<f64> = smooth_test_image(rows, cols).iter().map(|&v| f64::from(v)).collect();
        for column in [2, 4] {
            pixels[100 * cols + column] = 1e308;
        }
        let result = compressed_image_hdu(
            TilePixels::F64(pixels),
            cols,
            rows,
            1,
            false,
            &rice_quantized(4.0),
            None,
            0.0,
            1.0,
            None,
        )
        .map(|_| ());
        assert_refused_as_too_large(result, "1e308", "column 2, row 100");
    }

    #[test]
    fn quantized_export_keeps_the_largest_values_its_noise_estimate_can_take() {
        let dir = tempfile::tempdir().unwrap();
        let limit = f32::MAX / 16.0;
        let mut data = smooth_test_image(217, 300);
        let extremes: Vec<(usize, usize)> = [100, 150]
            .into_iter()
            .flat_map(|row| [2, 4, 6, 8, 10].map(|column| (row, column)))
            .collect();
        for &(row, column) in &extremes {
            let alternating = if column % 4 == 2 { limit } else { -limit };
            data[[row, column]] = if row == 100 { alternating } else { -alternating };
        }
        let path = dir.path().join("largest_quantizable.fits");
        write_fits_mono_rice(path.to_str().unwrap(), &data, None, -32, 4.0).unwrap();
        let (_, decoded) = read_back_mono(path.to_str().unwrap());
        for &(row, column) in &extremes {
            assert_eq!(decoded[[row, column]], data[[row, column]], "({row}, {column})");
        }
    }

    fn exact_test_image(nrows: usize, ncols: usize) -> Array2<f32> {
        Array2::from_shape_fn((nrows, ncols), |(y, x)| 100.0 + ((y * 7 + x * 13) % 29) as f32 * 0.375 - x as f32 / 3.0)
    }

    fn write_d1_shaped_mef(path: &str) {
        let planes: Vec<Array2<f32>> = (0..6).map(|k| exact_test_image(43, 43).mapv(|v| v + k as f32)).collect();
        let errors: Vec<Array2<f32>> = planes.iter().map(|plane| plane.mapv(|v| v * 0.01)).collect();
        let flags: Vec<Array2<u32>> = (0..6).map(|k| Array2::from_elem((43, 43), k as u32)).collect();
        let filters: Vec<String> = ["F814W", "F150W", "F200W", "F277W", "F356W", "F444W"].iter().map(|s| s.to_string()).collect();
        let datasets: Vec<String> = ["HST", "JWST", "JWST", "JWST", "JWST", "JWST"].iter().map(|s| s.to_string()).collect();
        let pivots = vec![0.8, 1.5, 2.0, 2.77, 3.56, 4.44];
        let columns = [
            TableColumn { name: "FILTER", unit: None, values: TableValues::Text(&filters) },
            TableColumn { name: "DATASET", unit: None, values: TableValues::Text(&datasets) },
            TableColumn { name: "PIVOT_UM", unit: Some("um"), values: TableValues::F64(&pivots) },
        ];
        let sci_header = mk_header(&[("BUNIT", "MJy/sr")]);
        write_mef_with_tables(
            path,
            Some(&mk_header(&[("TELESCOP", "JWST"), ("OBJECT", "D1")])),
            &[
                ImageHdu { data: HduData::F32Cube(&planes), header: Some(&sci_header), extname: "SCI", extver: 1 },
                ImageHdu { data: HduData::F32Cube(&errors), header: None, extname: "ERR", extver: 1 },
                ImageHdu { data: HduData::U32Cube(&flags), header: None, extname: "DQ", extver: 1 },
            ],
            &[BinTableHdu { columns: &columns, extname: "FILTERS", extver: 1 }],
        )
        .unwrap();
    }

    fn sha256_hex_without_version_cards(path: &std::path::Path) -> String {
        use sha2::{Digest, Sha256};
        let mut bytes = std::fs::read(path).unwrap();
        for card in bytes.chunks_exact_mut(80) {
            if card.starts_with(b"PROGRAM = 'AstroBurst ") || card.starts_with(b"HISTORY Processed with AstroBurst ") {
                card.fill(b' ');
            }
        }
        Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn every_writer_produces_the_bytes_pinned_before_the_atomic_replace() {
        let dir = tempfile::tempdir().unwrap();
        let image = exact_test_image(7, 11);
        let green = image.mapv(|v| v * 0.5);
        let blue = image.mapv(|v| v + 1.0);
        let ints = Array2::from_shape_fn((7, 11), |(y, x)| (y * 11 + x) as i32 - 30);
        let doubles = image.mapv(f64::from);
        let planes = vec![image.clone(), green.clone(), blue.clone()];
        let header = mk_header(&[("OBJECT", "M16"), ("CTYPE1", "RA---TAN"), ("CTYPE2", "DEC--TAN"), ("CRVAL1", "202.4695"), ("CRPIX1", "4")]);
        let names = vec!["a".to_string(), "b".to_string()];
        let values = vec![1.5, -2.25];
        let columns = [
            TableColumn { name: "NAME", unit: None, values: TableValues::Text(&names) },
            TableColumn { name: "VALUE", unit: Some("um"), values: TableValues::F64(&values) },
        ];
        let at = |name: &str| dir.path().join(name).to_str().unwrap().to_owned();
        write_fits_mono(&at("mono.fits"), &image, Some(&header)).unwrap();
        write_fits_mono_bitpix(&at("mono16.fits"), &image, Some(&header), 16).unwrap();
        write_fits_mono_int(&at("int32.fits"), &ints, None, 32).unwrap();
        write_fits_rgb(&at("rgb.fits"), &image, &green, &blue, Some(&header)).unwrap();
        write_fits_rgb_bitpix(&at("rgb16.fits"), &image, &green, &blue, None, 16).unwrap();
        write_fits_cube(&at("cube.fits"), &planes, Some(&header)).unwrap();
        write_fits_f64_with_tables(&at("f64.fits"), &doubles, Some(&header), &[BinTableHdu { columns: &columns, extname: "T", extver: 1 }]).unwrap();
        write_fits_mono_rice(&at("rice.fits"), &image, Some(&header), -32, 4.0).unwrap();
        write_fits_rgb_rice(&at("rgb_rice.fits"), &image, &green, &blue, None, 16, 4.0).unwrap();
        write_d1_shaped_mef(&at("mef.fits"));
        let pinned = [
            ("mono.fits", "8fa0a17ae303762e0ed321f74ede74609de43684c49c3f52f2cad1b1136a6a60"),
            ("mono16.fits", "5d50c5f5062a7677ced9b82ae86271da0248ef6073268359452d33174531854b"),
            ("int32.fits", "c4c5b16dc103fdf80ef78084a457b31aa4f7172f9fdff4672c1923976d115b4a"),
            ("rgb.fits", "fb2d7959b3cd495dad6dbc6fd43a29b95377ad09c37b4ee064ff6c21833bc771"),
            ("rgb16.fits", "b8d93dcbc7f2d2fbac35335ef2e4890e7a5e8cd63be440e62349d83cc44d24d9"),
            ("cube.fits", "b555138af83343738893f932d6d13a97a76e00a426346bc023feee59b0170715"),
            ("f64.fits", "0388660ef4e53854a4920d8d7a3a703bbf65be68663efa59e441a319903e3b40"),
            ("rice.fits", "9cc91a3d4ce8025688c852d54de0e30c6938a1fb535695e725f27fc4f393a642"),
            ("rgb_rice.fits", "c944ecd04b44cbf007d5bd00029468f96931c1830d41788943804b08a8070a0a"),
            ("mef.fits", "9d61eec586650bd436d8d975f41759267659cae0e141095aac6096c400a75d7f"),
        ];
        let actual: Vec<(&str, String)> = pinned.iter().map(|(name, _)| (*name, sha256_hex_without_version_cards(&dir.path().join(name)))).collect();
        assert_eq!(std::fs::metadata(dir.path().join("mef.fits")).unwrap().len(), 155_520);
        for ((name, expected), (_, hash)) in pinned.iter().zip(&actual) {
            assert_eq!(hash, expected, "{name}");
        }
    }

    #[test]
    fn a_failing_body_leaves_the_previous_product_intact_and_no_partial_file() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("d1_cube.fits");
        let p = target.to_str().unwrap();
        write_d1_shaped_mef(p);
        let previous = std::fs::read(&target).unwrap();
        assert_eq!(previous.len(), 155_520);
        let error = write_replacing(p, |writer| {
            write_primary_hdu_stub(writer, None)?;
            bail!("No space left on device (os error 28)")
        })
        .unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains(p) && message.contains("No space left on device"), "{message}");
        assert_eq!(std::fs::read(&target).unwrap(), previous);
        assert_eq!(dir_entries(dir.path()), ["d1_cube.fits"]);

        let fresh = dir.path().join("fresh.fits");
        let error = write_replacing(fresh.to_str().unwrap(), |writer| {
            writer.write_all(&[0u8; 4096])?;
            bail!("No space left on device (os error 28)")
        })
        .unwrap_err();
        assert!(format!("{error:#}").contains(fresh.to_str().unwrap()), "{error:#}");
        assert_eq!(dir_entries(dir.path()), ["d1_cube.fits"]);
    }

    #[test]
    fn a_directory_in_place_of_the_target_names_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("product.fits");
        std::fs::create_dir(&target).unwrap();
        let p = target.to_str().unwrap();
        let error = write_fits_mono(p, &smooth_test_image(4, 4), None).unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains(p), "{message}");
        assert!(target.is_dir());
        assert_eq!(dir_entries(dir.path()), ["product.fits"]);
    }

    #[cfg(windows)]
    #[test]
    fn a_rewrite_succeeds_while_the_old_product_is_open_with_share_delete_and_mmap() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("product.fits");
        let p = target.to_str().unwrap();
        write_fits_mono(p, &smooth_test_image(4, 4), None).unwrap();
        let previous = std::fs::read(&target).unwrap();
        let held = File::open(&target).unwrap();
        let mapped = unsafe { memmap2::Mmap::map(&held).unwrap() };
        write_fits_mono(p, &smooth_test_image(4, 4).mapv(|v| v * 2.0), None).unwrap();
        let rewritten = std::fs::read(&target).unwrap();
        assert_ne!(rewritten, previous);
        assert_eq!(&mapped[..], &previous[..]);
        assert_eq!(dir_entries(dir.path()), ["product.fits"]);
        drop(mapped);
        drop(held);
    }

    #[test]
    fn a_body_that_panics_leaves_no_partial_file() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("product.fits");
        let p = target.to_str().unwrap();
        let unwound = std::panic::catch_unwind(|| {
            write_replacing(p, |writer| {
                writer.write_all(&[1u8; FITS_BLOCK_SIZE])?;
                panic!("an indexing bug in a writer body")
            })
        });
        assert!(unwound.is_err());
        assert!(dir_entries(dir.path()).is_empty(), "{:?}", dir_entries(dir.path()));
    }

    fn mono_product_bytes(image: &Array2<f32>) -> Vec<u8> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("reference.fits");
        write_fits_mono(path.to_str().unwrap(), image, None).unwrap();
        std::fs::read(path).unwrap()
    }

    #[test]
    fn a_partial_left_by_a_killed_run_is_kept_and_the_write_takes_the_next_name() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("product.fits");
        let next = PARTIAL_OUTPUTS.load(Ordering::Relaxed);
        let leftovers: Vec<String> = (next..next + 3).map(|n| format!(".product.fits.{}-{n}.partial", std::process::id())).collect();
        for name in &leftovers {
            std::fs::write(dir.path().join(name), b"left by a killed run").unwrap();
        }
        let image = exact_test_image(4, 4);
        write_fits_mono(target.to_str().unwrap(), &image, None).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), mono_product_bytes(&image));
        let mut expected = leftovers.clone();
        expected.push("product.fits".to_string());
        expected.sort();
        assert_eq!(dir_entries(dir.path()), expected);
        for name in &leftovers {
            assert_eq!(std::fs::read(dir.path().join(name)).unwrap(), b"left by a killed run");
        }
    }

    #[test]
    fn a_path_without_a_file_name_is_refused_before_a_partial_is_created() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        let target = dir.path().join("sub").join("..");
        let p = target.to_str().unwrap();
        let error = write_fits_mono(p, &exact_test_image(2, 2), None).unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains(p) && message.contains("has no file name"), "{message}");
        assert_eq!(dir_entries(dir.path()), ["sub"]);
    }

    #[cfg(windows)]
    fn held_without_share_delete(path: &std::path::Path) -> File {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};
        OpenOptions::new().read(true).share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE).open(path).unwrap()
    }

    #[cfg(windows)]
    fn released_after(held: File, delay: Duration) -> std::thread::JoinHandle<()> {
        std::thread::spawn(move || {
            std::thread::sleep(delay);
            drop(held);
        })
    }

    #[cfg(windows)]
    #[test]
    fn a_rename_held_up_for_a_moment_by_a_scanner_on_the_partial_is_retried() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("product.fits");
        let mut scanner = None;
        write_replacing(target.to_str().unwrap(), |writer| {
            writer.write_all(&[7u8; FITS_BLOCK_SIZE])?;
            let partial = dir_entries(dir.path()).into_iter().find(|name| name.ends_with(".partial")).context("no partial file")?;
            scanner = Some(released_after(held_without_share_delete(&dir.path().join(partial)), Duration::from_millis(100)));
            Ok(())
        })
        .unwrap();
        scanner.unwrap().join().unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), [7u8; FITS_BLOCK_SIZE]);
        assert_eq!(dir_entries(dir.path()), ["product.fits"]);
    }

    #[cfg(windows)]
    #[test]
    fn a_compressed_mef_export_waits_for_a_reader_that_holds_the_product_briefly() {
        use crate::infra::fits::mef_writer::{write_compressed_mef, CompressMode, CompressOptions};

        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.fits");
        let target = dir.path().join("product.fits");
        let image = exact_test_image(8, 8);
        write_fits_mono(source.to_str().unwrap(), &image, None).unwrap();
        write_fits_mono(target.to_str().unwrap(), &exact_test_image(4, 4), None).unwrap();
        let reader = released_after(held_without_share_delete(&target), Duration::from_millis(100));
        let options = CompressOptions { mode: CompressMode::Lossless, drop_extnames: vec![], raw_extnames: vec![] };
        write_compressed_mef(source.to_str().unwrap(), target.to_str().unwrap(), &options)
            .expect("the export waits for the reader as every other writer does");
        reader.join().unwrap();
        assert_eq!(dir_entries(dir.path()), ["product.fits", "source.fits"]);
        assert_eq!(crate::infra::fits::reader::load_fits_image(target.to_str().unwrap()).unwrap(), image);
    }

    #[cfg(windows)]
    #[test]
    fn a_rewrite_waits_for_a_reader_that_holds_the_product_briefly_without_share_delete() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("product.fits");
        let p = target.to_str().unwrap();
        write_fits_mono(p, &exact_test_image(4, 4), None).unwrap();
        let reader = released_after(held_without_share_delete(&target), Duration::from_millis(100));
        let image = exact_test_image(4, 4).mapv(|v| v * 2.0);
        write_fits_mono(p, &image, None).unwrap();
        reader.join().unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), mono_product_bytes(&image));
        assert_eq!(dir_entries(dir.path()), ["product.fits"]);
    }

    #[cfg(windows)]
    #[test]
    fn a_rewrite_fails_naming_the_file_while_a_reader_holds_it_without_share_delete() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("product.fits");
        let p = target.to_str().unwrap();
        write_fits_mono(p, &exact_test_image(4, 4), None).unwrap();
        let previous = std::fs::read(&target).unwrap();
        let held = held_without_share_delete(&target);
        let error = write_fits_mono(p, &exact_test_image(4, 4).mapv(|v| v * 2.0), None).unwrap_err();
        drop(held);
        let message = format!("{error:#}");
        assert!(message.contains(p), "{message}");
        assert_eq!(std::fs::read(&target).unwrap(), previous);
        assert_eq!(dir_entries(dir.path()), ["product.fits"]);
    }

    #[cfg(unix)]
    fn mode_of(path: &std::path::Path) -> std::io::Result<u32> {
        use std::os::unix::fs::PermissionsExt;
        Ok(std::fs::metadata(path)?.permissions().mode() & 0o777)
    }

    #[cfg(unix)]
    #[test]
    fn a_temporary_file_rewritten_by_the_writer_stays_owner_only_while_it_is_written() {
        let dir = tempfile::tempdir().unwrap();
        let target = tempfile::NamedTempFile::new_in(dir.path()).unwrap().into_temp_path();
        assert_eq!(mode_of(&target).unwrap(), 0o600);
        let mut while_written = None;
        write_replacing(target.to_str().unwrap(), |writer| {
            writer.write_all(&[7u8; FITS_BLOCK_SIZE])?;
            let partial = dir_entries(dir.path()).into_iter().find(|name| name.ends_with(".partial")).context("no partial file")?;
            while_written = Some(mode_of(&dir.path().join(partial))?);
            Ok(())
        })
        .unwrap();
        assert_eq!(while_written, Some(0o600));
        assert_eq!(mode_of(&target).unwrap(), 0o600);
        assert_eq!(std::fs::read(&target).unwrap(), [7u8; FITS_BLOCK_SIZE]);
    }

    #[cfg(unix)]
    #[test]
    fn a_new_product_gets_the_default_mode_and_a_rewrite_keeps_the_mode_of_the_file_it_replaces() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let plain = dir.path().join("plain.fits");
        File::create(&plain).unwrap();
        let default_mode = mode_of(&plain).unwrap();
        let target = dir.path().join("product.fits");
        let p = target.to_str().unwrap();
        write_fits_mono(p, &exact_test_image(4, 4), None).unwrap();
        assert_eq!(mode_of(&target).unwrap(), default_mode);
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o640)).unwrap();
        write_fits_mono(p, &exact_test_image(4, 4).mapv(|v| v * 2.0), None).unwrap();
        assert_eq!(mode_of(&target).unwrap(), 0o640 & default_mode);
    }
}
