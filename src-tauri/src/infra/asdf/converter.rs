use std::borrow::Cow;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;

use rayon::prelude::*;
use serde_yaml::Value;

use super::blocks::check_memory;
use super::parser::{AsdfError, AsdfFile, FileOrigin};
use super::tree::{checked_len, f16_bits_to_f32, untag, ArraySource, ByteOrder, DType, NdArrayMeta, WcsInfo};
use crate::core::astrometry::gwcs::{
    classify_wcs_node, find_wcs_node, fit_pipeline_tan_sip, parse_gwcs, SipFit, SipFitOptions, WcsNodeClass,
};
use crate::core::stacking::memory::{effective_memory, MemoryInfo};
use crate::types::image::IntPlane;

enum PixelLayout {
    Planar,
    Interleaved,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PixelRequest {
    All,
    Plane(usize),
    HeaderOnly,
}

struct PlaneView {
    offset: usize,
    shape: [usize; 2],
    strides: [isize; 2],
}

const F32_BYTES: u64 = 4;
const WCS_CACHE_CAPACITY: usize = 16;

type WcsCacheKey = (FileOrigin, Option<(usize, usize)>);

static WCS_CACHE: Mutex<Vec<(WcsCacheKey, AsdfWcs)>> = Mutex::new(Vec::new());

#[derive(Debug, Clone, PartialEq)]
pub struct AsdfArrayInfo {
    pub key: String,
    pub shape: Vec<usize>,
    pub dtype: DType,
    pub bitpix: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlaneGeometry {
    pub height: usize,
    pub width: usize,
    pub plane_count: usize,
}

pub fn plane_geometry(shape: &[usize]) -> PlaneGeometry {
    let (height, width, plane_count, _) = AsdfImage::interpret_shape(shape);
    PlaneGeometry { height, width, plane_count }
}

pub fn is_interleaved_layout(shape: &[usize]) -> bool {
    matches!(AsdfImage::interpret_shape(shape).3, PixelLayout::Interleaved)
}

pub fn shape_label(shape: &[usize]) -> String {
    shape
        .iter()
        .map(usize::to_string)
        .collect::<Vec<String>>()
        .join("x")
}

pub fn bitpix_for_dtype(d: &DType) -> i64 {
    match d {
        DType::Int8 | DType::UInt8 | DType::Bool8 => 8,
        DType::Int16 | DType::UInt16 => 16,
        DType::Int32 | DType::UInt32 => 32,
        DType::Int64 | DType::UInt64 => 64,
        DType::Float16 | DType::Float32 => -32,
        DType::Float64 => -64,
        DType::Complex64 | DType::Complex128 => 0,
    }
}

fn array_info_at(node: &Value, key: String) -> Option<AsdfArrayInfo> {
    let meta = AsdfImage::try_meta_or_wrapped(node).ok().flatten()?;
    if meta.shape.len() < 2 {
        return None;
    }
    let bitpix = bitpix_for_dtype(&meta.dtype);
    Some(AsdfArrayInfo { key, shape: meta.shape, dtype: meta.dtype, bitpix })
}

pub fn auto_data_key(asdf: &AsdfFile) -> Option<String> {
    AsdfImage::find_data_array(&asdf.tree)
        .ok()
        .flatten()
        .map(|(key, _)| key)
}

pub fn list_arrays(asdf: &AsdfFile) -> Vec<AsdfArrayInfo> {
    let mut out = Vec::new();
    let Some(mapping) = untag(&asdf.tree).as_mapping() else {
        return out;
    };
    for (k, v) in mapping.iter() {
        let Some(key) = k.as_str() else { continue };
        if let Some(info) = array_info_at(v, key.to_string()) {
            out.push(info);
        }
    }
    if let Some(roman) = asdf.tree.get("roman").and_then(|r| untag(r).as_mapping()) {
        for (k, v) in roman.iter() {
            let Some(key) = k.as_str() else { continue };
            if let Some(info) = array_info_at(v, format!("roman.{}", key)) {
                out.push(info);
            }
        }
    }
    if let Some(key) = auto_data_key(asdf).filter(|k| !out.iter().any(|a| &a.key == k)) {
        if let Some(info) = AsdfImage::node_at(&asdf.tree, &key).and_then(|n| array_info_at(n, key.clone())) {
            out.push(info);
        }
    }
    out
}

#[derive(Debug, Clone)]
pub enum AsdfWcs {
    Tan(WcsInfo),
    Gwcs { fit: SipFit, key: String, frame_note: Option<String> },
    None(Option<String>),
}

#[derive(Debug)]
pub struct AsdfImage {
    pub width: usize,
    pub height: usize,
    pub channels: usize,
    pub shape: Vec<usize>,
    pub data: Vec<f32>,
    pub wcs: AsdfWcs,
    pub metadata: HashMap<String, String>,
    pub unit: Option<String>,
    pub dtype: Option<DType>,
    pub loaded_plane: Option<usize>,
}

impl AsdfImage {
    pub fn from_file(asdf: &AsdfFile) -> Result<Self, AsdfError> {
        Self::from_file_with(asdf, PixelRequest::All)
    }

    pub fn describe_file(asdf: &AsdfFile) -> Result<Self, AsdfError> {
        Self::from_file_with(asdf, PixelRequest::HeaderOnly)
    }

    fn from_file_with(asdf: &AsdfFile, request: PixelRequest) -> Result<Self, AsdfError> {
        match Self::find_data_array(&asdf.tree)? {
            Some((key, meta)) => Self::from_array(asdf, &key, meta, request),
            None => Ok(Self::empty(
                Self::resolve_wcs(asdf, None),
                Self::extract_metadata(&asdf.tree, ""),
            )),
        }
    }

    fn resolve_wcs(asdf: &AsdfFile, naxis: Option<(usize, usize)>) -> AsdfWcs {
        let Some(origin) = asdf.origin() else {
            return Self::fit_wcs(asdf, naxis);
        };
        let key: WcsCacheKey = (origin.clone(), naxis);
        {
            let mut cache = WCS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(position) = cache.iter().position(|(cached, _)| *cached == key) {
                let hit = cache.remove(position);
                let wcs = hit.1.clone();
                cache.push(hit);
                return wcs;
            }
        }
        let wcs = Self::fit_wcs(asdf, naxis);
        let mut cache = WCS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if cache.len() >= WCS_CACHE_CAPACITY {
            cache.remove(0);
        }
        cache.push((key, wcs.clone()));
        wcs
    }

    fn science_grid(asdf: &AsdfFile) -> Option<(String, usize, usize)> {
        let (key, mut meta) = Self::find_data_array(&asdf.tree).ok().flatten()?;
        Self::resolve_streamed(asdf, &mut meta).ok()?;
        let (height, width, _, _) = Self::interpret_shape(&meta.shape);
        Some((key, width, height))
    }

    fn wcs_for_array(asdf: &AsdfFile, key: &str, width: usize, height: usize) -> AsdfWcs {
        match Self::science_grid(asdf) {
            Some((science_key, science_width, science_height))
                if science_key != key && (science_width, science_height) != (width, height) =>
            {
                AsdfWcs::None(None)
            }
            _ => Self::resolve_wcs(asdf, Some((width, height))),
        }
    }

    fn fit_wcs(asdf: &AsdfFile, naxis: Option<(usize, usize)>) -> AsdfWcs {
        if let Some(wcs) = WcsInfo::from_yaml(&asdf.tree) {
            return AsdfWcs::Tan(wcs);
        }
        let arrays = |node: &Value| Self::float_values(asdf, node);
        let reason = match WcsInfo::from_gwcs(&asdf.tree, &|node| arrays(node).map(|(_, values)| values)) {
            Ok(Some(wcs)) => return AsdfWcs::Tan(wcs),
            Ok(None) => None,
            Err(reason) => Some(reason),
        };
        let Some((key, node)) = find_wcs_node(&asdf.tree) else {
            return AsdfWcs::None(reason);
        };
        if matches!(classify_wcs_node(node), WcsNodeClass::NotImaging2D(_)) {
            return AsdfWcs::None(reason);
        }
        let pipeline = match parse_gwcs(node, &arrays, &key.0) {
            Ok(pipeline) => pipeline,
            Err(e) => return AsdfWcs::None(reason.or_else(|| Some(format!("{e:#}")))),
        };
        match fit_pipeline_tan_sip(&pipeline, &SipFitOptions::default(), naxis) {
            Ok(fit) => AsdfWcs::Gwcs { fit, key: key.0, frame_note: pipeline.frame_note().map(str::to_string) },
            Err(e) => AsdfWcs::None(Some(format!("{e:#}"))),
        }
    }

    pub(crate) fn float_values(asdf: &AsdfFile, node: &Value) -> Option<(Vec<usize>, Vec<f64>)> {
        let mut meta = NdArrayMeta::from_yaml(node).ok()?;
        let index = match &meta.source {
            ArraySource::Inline(values) => return Some((meta.shape.clone(), values.clone())),
            ArraySource::Block(index) => *index,
        };
        let block = asdf.block_data(index).ok()?;
        meta.resolve_streamed_shape(block.len()).ok()?;
        let raw = Self::gather_array_bytes(&block, &meta).ok()?;
        let order = meta.byteorder;
        let values = match meta.dtype {
            DType::Float64 => raw.chunks_exact(8).map(|c| Self::read_f64(c, order)).collect(),
            DType::Float16 => raw.chunks_exact(2).map(|c| f64::from(Self::read_f16(c, order))).collect(),
            DType::Float32 => raw
                .chunks_exact(4)
                .map(|c| f64::from(Self::read_f32(c, order)))
                .collect(),
            _ => return None,
        };
        Some((meta.shape, values))
    }

    fn empty(wcs: AsdfWcs, metadata: HashMap<String, String>) -> Self {
        Self {
            width: 0,
            height: 0,
            channels: 0,
            shape: Vec::new(),
            data: Vec::new(),
            wcs,
            metadata,
            unit: None,
            dtype: None,
            loaded_plane: None,
        }
    }

    fn node_at<'a>(tree: &'a Value, key: &str) -> Option<&'a Value> {
        let mut node = tree;
        for part in key.split('.') {
            node = untag(node).as_mapping()?.get(Value::String(part.to_string()))?;
        }
        Some(node)
    }

    fn extract_unit(tree: &Value, key: &str) -> Option<String> {
        let node = Self::node_at(tree, key)?;
        let unit = untag(node)
            .as_mapping()?
            .get(Value::String("unit".to_string()))?;
        let text = match untag(unit) {
            Value::String(s) => s.trim().to_string(),
            Value::Number(n) => n.to_string(),
            _ => return None,
        };
        (!text.is_empty()).then_some(text)
    }

    fn resolve_streamed(asdf: &AsdfFile, meta: &mut NdArrayMeta) -> Result<(), AsdfError> {
        let index = match &meta.source {
            ArraySource::Block(index) if meta.streamed_first_dim => *index,
            _ => return Ok(()),
        };
        meta.resolve_streamed_shape(asdf.block_len(index)?)
    }

    fn decode_budget(key: &str, shape: &[usize], elements: usize) -> Result<(), AsdfError> {
        check_memory(
            || format!("Decoding ASDF array '{}' [{}]", key, shape_label(shape)),
            (elements as u64).saturating_mul(F32_BYTES),
            effective_memory(),
        )
    }

    fn from_array(asdf: &AsdfFile, key: &str, mut meta: NdArrayMeta, request: PixelRequest) -> Result<Self, AsdfError> {
        Self::resolve_streamed(asdf, &mut meta)?;
        let total = checked_len(&meta.shape, meta.byte_size_per_element())? / meta.byte_size_per_element().max(1);
        let (height, width, channels, layout) = Self::interpret_shape(&meta.shape);
        let plane_len = width.saturating_mul(height);

        let (data, loaded_plane) = match request {
            PixelRequest::HeaderOnly => (Vec::new(), None),
            PixelRequest::All => {
                let mut pixels: Vec<f32> = match &meta.source {
                    ArraySource::Inline(values) => values.iter().map(|&v| v as f32).collect(),
                    ArraySource::Block(index) => {
                        Self::decode_budget(key, &meta.shape, total)?;
                        let block = asdf.block_data(*index)?;
                        let raw = Self::gather_array_bytes(&block, &meta)?;
                        Self::to_f32_pixels(&raw, &meta)
                    }
                };
                if pixels.len() < total {
                    return Err(AsdfError::ShapeMismatch { got: pixels.len(), expected: total });
                }
                pixels.truncate(total);
                let data = match layout {
                    PixelLayout::Interleaved if channels > 1 => Self::deinterleave(&pixels, width, height, channels),
                    _ => pixels,
                };
                (data, None)
            }
            PixelRequest::Plane(plane) => {
                let mut pixels = match &meta.source {
                    ArraySource::Inline(values) => Self::inline_plane(values, &meta.shape, plane)?,
                    ArraySource::Block(index) => {
                        Self::decode_budget(key, &meta.shape, plane_len)?;
                        let block = asdf.block_data(*index)?;
                        let raw = Self::gather_plane_bytes(&block, &meta, plane)?;
                        Self::to_f32_pixels(&raw, &meta)
                    }
                };
                if pixels.len() < plane_len {
                    return Err(AsdfError::ShapeMismatch { got: pixels.len(), expected: plane_len });
                }
                pixels.truncate(plane_len);
                (pixels, Some(plane))
            }
        };

        Ok(Self {
            width,
            height,
            channels,
            data,
            wcs: Self::wcs_for_array(asdf, key, width, height),
            metadata: Self::extract_metadata(&asdf.tree, key),
            unit: Self::extract_unit(&asdf.tree, key),
            dtype: Some(meta.dtype.clone()),
            loaded_plane,
            shape: meta.shape,
        })
    }

    fn keyed_meta(asdf: &AsdfFile, key: &str) -> Result<NdArrayMeta, AsdfError> {
        let node = Self::node_at(&asdf.tree, key)
            .ok_or_else(|| AsdfError::MissingField(key.to_string()))?;
        Self::try_meta_or_wrapped(node)?.ok_or_else(|| AsdfError::MissingField(key.to_string()))
    }

    pub(crate) fn array_meta(asdf: &AsdfFile, key: &str) -> Result<NdArrayMeta, AsdfError> {
        let mut meta = Self::keyed_meta(asdf, key)?;
        Self::resolve_streamed(asdf, &mut meta)?;
        checked_len(&meta.shape, meta.byte_size_per_element())?;
        Ok(meta)
    }

    pub fn load_array(asdf: &AsdfFile, key: &str) -> Result<Self, AsdfError> {
        Self::from_array(asdf, key, Self::keyed_meta(asdf, key)?, PixelRequest::All)
    }

    pub fn load_array_plane(asdf: &AsdfFile, key: &str, plane: usize) -> Result<Self, AsdfError> {
        Self::from_array(asdf, key, Self::keyed_meta(asdf, key)?, PixelRequest::Plane(plane))
    }

    pub fn describe_array(asdf: &AsdfFile, key: &str) -> Result<Self, AsdfError> {
        Self::from_array(asdf, key, Self::keyed_meta(asdf, key)?, PixelRequest::HeaderOnly)
    }

    fn mask_value(value: i128, key: &str) -> Result<u32, AsdfError> {
        u32::try_from(value).map_err(|_| {
            AsdfError::UnsupportedDtype(format!(
                "64 bit mask '{key}' holds the value {value}, which does not fit 32 bits"
            ))
        })
    }

    fn inline_mask_value(value: f64, key: &str) -> Result<u32, AsdfError> {
        if value.fract() == 0.0 && (0.0..=f64::from(u32::MAX)).contains(&value) {
            return Ok(value as u32);
        }
        Err(AsdfError::UnsupportedDtype(format!(
            "64 bit mask '{key}' holds the value {value}, which does not fit 32 bits"
        )))
    }

    fn wide_mask_bits(raw: &[u8], meta: &NdArrayMeta, key: &str) -> Result<Vec<u32>, AsdfError> {
        let signed = meta.dtype == DType::Int64;
        raw.chunks_exact(8)
            .map(|c| {
                let b: [u8; 8] = c.try_into().unwrap_or([0u8; 8]);
                let value = match (signed, meta.byteorder) {
                    (true, ByteOrder::Big) => i128::from(i64::from_be_bytes(b)),
                    (true, ByteOrder::Little) => i128::from(i64::from_le_bytes(b)),
                    (false, ByteOrder::Big) => i128::from(u64::from_be_bytes(b)),
                    (false, ByteOrder::Little) => i128::from(u64::from_le_bytes(b)),
                };
                Self::mask_value(value, key)
            })
            .collect()
    }

    pub fn load_array_int(asdf: &AsdfFile, key: &str) -> Result<Option<IntPlane>, AsdfError> {
        let mut meta = Self::keyed_meta(asdf, key)?;
        let signed = match meta.dtype {
            DType::Int8 | DType::Int16 | DType::Int32 => true,
            DType::UInt8 | DType::UInt16 | DType::UInt32 | DType::Bool8 | DType::Int64 | DType::UInt64 => false,
            _ => return Ok(None),
        };
        let wide = matches!(meta.dtype, DType::Int64 | DType::UInt64);
        Self::resolve_streamed(asdf, &mut meta)?;
        checked_len(&meta.shape, meta.byte_size_per_element())?;
        if meta.shape.len() < 2 {
            return Ok(None);
        }
        let geometry = plane_geometry(&meta.shape);
        if geometry.plane_count > 1 && is_interleaved_layout(&meta.shape) {
            return Ok(None);
        }
        let (height, width) = (geometry.height, geometry.width);
        let expected = width * height;
        let bits: Vec<u32> = match &meta.source {
            ArraySource::Inline(values) => values
                .iter()
                .take(expected)
                .map(|&v| match (wide, signed) {
                    (true, _) => Self::inline_mask_value(v, key),
                    (false, true) => Ok(v as i64 as u32),
                    (false, false) => Ok(v as u32),
                })
                .collect::<Result<Vec<u32>, AsdfError>>()?,
            ArraySource::Block(index) => {
                let block = asdf.block_data(*index)?;
                let raw = Self::gather_plane_bytes(&block, &meta, 0)?;
                if wide {
                    Self::wide_mask_bits(&raw, &meta, key)?
                } else {
                    match Self::to_int_pixels(&raw, &meta) {
                        Some((bits, _)) => bits,
                        None => return Ok(None),
                    }
                }
            }
        };
        if bits.len() < expected {
            return Err(AsdfError::ShapeMismatch { got: bits.len(), expected });
        }
        let mut plane = bits;
        plane.truncate(expected);
        let arr = ndarray::Array2::from_shape_vec((height, width), plane)
            .map_err(|_| AsdfError::ShapeMismatch { got: expected, expected })?;
        Ok(Some(IntPlane { bits: arr, signed }))
    }

    pub fn array_exists(tree: &Value, key: &str) -> bool {
        Self::node_at(tree, key)
            .and_then(|n| Self::try_meta_or_wrapped(n).ok().flatten())
            .is_some()
    }

    fn to_int_pixels(raw: &[u8], meta: &NdArrayMeta) -> Option<(Vec<u32>, bool)> {
        let order = meta.byteorder;
        macro_rules! decode_int {
            ($n:literal, $ty:ty, $signed:expr) => {{
                let v: Vec<u32> = raw
                    .chunks_exact($n)
                    .map(|c| {
                        let b: [u8; $n] = c.try_into().unwrap_or([0u8; $n]);
                        let x = match order {
                            ByteOrder::Big => <$ty>::from_be_bytes(b),
                            ByteOrder::Little => <$ty>::from_le_bytes(b),
                        };
                        x as i64 as u32
                    })
                    .collect();
                Some((v, $signed))
            }};
        }
        match &meta.dtype {
            DType::Int8 => Some((raw.iter().map(|&c| c as i8 as i32 as u32).collect(), true)),
            DType::UInt8 => Some((raw.iter().map(|&c| c as u32).collect(), false)),
            DType::Bool8 => Some((raw.iter().map(|&c| (c != 0) as u32).collect(), false)),
            DType::Int16 => decode_int!(2, i16, true),
            DType::UInt16 => decode_int!(2, u16, false),
            DType::Int32 => decode_int!(4, i32, true),
            DType::UInt32 => decode_int!(4, u32, false),
            _ => None,
        }
    }

    pub fn has_image(&self) -> bool {
        self.width > 0 && self.height > 0
    }

    pub fn plane_count(&self) -> usize {
        self.channels
    }

    fn plane_bounds(&self, index: usize) -> Option<(usize, usize)> {
        if !self.has_image() || index >= self.channels.max(1) {
            return None;
        }
        let size = self.width.checked_mul(self.height)?;
        let slot = match self.loaded_plane {
            Some(held) if held == index => 0,
            Some(_) => return None,
            None => index,
        };
        let start = slot.checked_mul(size)?;
        let end = start.checked_add(size)?;
        (end <= self.data.len()).then_some((start, end))
    }

    pub fn plane(&self, index: usize) -> Option<ndarray::Array2<f32>> {
        let (start, end) = self.plane_bounds(index)?;
        ndarray::Array2::from_shape_vec((self.height, self.width), self.data[start..end].to_vec()).ok()
    }

    pub fn into_plane(mut self, index: usize) -> Option<ndarray::Array2<f32>> {
        let (start, end) = self.plane_bounds(index)?;
        self.data.truncate(end);
        self.data.drain(..start);
        ndarray::Array2::from_shape_vec((self.height, self.width), self.data).ok()
    }

    fn find_data_array(tree: &Value) -> Result<Option<(String, NdArrayMeta)>, AsdfError> {
        let candidates = ["data", "sci", "SCI", "science", "image"];

        if let Some(mapping) = tree.as_mapping() {
            for key in &candidates {
                if let Some(node) = mapping.get(Value::String(key.to_string())) {
                    if let Some(meta) = Self::try_meta_or_wrapped(node)? {
                        return Ok(Some((key.to_string(), meta)));
                    }
                }
            }
        }

        if let Some(roman) = tree.get("roman") {
            let roman_paths = ["data", "science", "sci"];
            for rp in &roman_paths {
                if let Some(node) = roman.get(*rp) {
                    if let Some(meta) = Self::try_meta_or_wrapped(node)? {
                        return Ok(Some((format!("roman.{}", rp), meta)));
                    }
                }
            }
        }

        if let Some(mapping) = tree.as_mapping() {
            for (k, v) in mapping.iter() {
                let Some(key) = k.as_str().filter(|s| Self::addressable(s)) else {
                    continue;
                };
                if let Some(found) = Self::deep_find_ndarray(v, key.to_string(), 0)? {
                    return Ok(Some(found));
                }
            }
        }

        Ok(None)
    }

    fn addressable(key: &str) -> bool {
        !key.is_empty() && !key.contains('.')
    }

    fn try_meta_or_wrapped(node: &Value) -> Result<Option<NdArrayMeta>, AsdfError> {
        if let Some(meta) = Self::try_meta(node, true)? {
            return Ok(Some(meta));
        }
        for wrapper in ["data", "value"] {
            if let Some(inner) = node.get(wrapper) {
                if let Some(meta) = Self::try_meta(inner, true)? {
                    return Ok(Some(meta));
                }
            }
        }
        Ok(None)
    }

    fn try_meta(node: &Value, strict: bool) -> Result<Option<NdArrayMeta>, AsdfError> {
        let is_block_array = node.get("source").is_some() && node.get("shape").is_some();
        let is_inline_array = node
            .get("data")
            .map(|d| d.as_sequence().is_some())
            .unwrap_or(false)
            && node.get("source").is_none();
        if !is_block_array && !is_inline_array {
            return Ok(None);
        }
        match NdArrayMeta::from_yaml(node) {
            Ok(meta) => Ok(Some(meta)),
            Err(e) if strict => Err(e),
            Err(_) => Ok(None),
        }
    }

    fn deep_find_ndarray(
        node: &Value,
        path: String,
        depth: usize,
    ) -> Result<Option<(String, NdArrayMeta)>, AsdfError> {
        if depth > 4 {
            return Ok(None);
        }
        if let Some(meta) = Self::try_meta(node, false)? {
            return Ok(Some((path, meta)));
        }
        if node.get("unit").is_some() {
            if let Some(meta) = node.get("value").map(|v| Self::try_meta(v, false)).transpose()?.flatten() {
                return Ok(Some((path, meta)));
            }
        }
        if let Some(mapping) = node.as_mapping() {
            for (k, v) in mapping.iter() {
                let Some(key) = k.as_str().filter(|s| Self::addressable(s)) else {
                    continue;
                };
                if let Some(found) = Self::deep_find_ndarray(v, format!("{path}.{key}"), depth + 1)? {
                    return Ok(Some(found));
                }
            }
        }
        Ok(None)
    }

    pub(crate) fn gather_array_bytes<'a>(block: &'a [u8], meta: &NdArrayMeta) -> Result<Cow<'a, [u8]>, AsdfError> {
        Self::gather_elements_within(
            block,
            &meta.shape,
            meta.byte_size_per_element(),
            meta.offset,
            &meta.effective_strides(),
            effective_memory(),
        )
    }

    fn plane_view(meta: &NdArrayMeta, plane: usize) -> Result<PlaneView, AsdfError> {
        let rank = meta.shape.len();
        let strides = meta.effective_strides();
        let (height, width, planes, layout) = Self::interpret_shape(&meta.shape);
        if plane >= planes.max(1) {
            return Err(AsdfError::ShapeMismatch { got: plane, expected: planes });
        }
        let mut offset = meta.offset as i128;
        let element = meta.byte_size_per_element().max(1) as isize;
        let view = match (rank, layout) {
            (0, _) => ([1, 1], [element, element]),
            (1, _) => ([1, width], [strides[0].saturating_mul(width as isize), strides[0]]),
            (3, PixelLayout::Interleaved) => {
                offset += plane as i128 * strides[2] as i128;
                ([height, width], [strides[0], strides[1]])
            }
            _ => {
                let mut rest = plane;
                for axis in (0..rank - 2).rev() {
                    let length = meta.shape[axis].max(1);
                    offset += (rest % length) as i128 * strides[axis] as i128;
                    rest /= length;
                }
                ([height, width], [strides[rank - 2], strides[rank - 1]])
            }
        };
        let offset = usize::try_from(offset).map_err(|_| AsdfError::ShapeMismatch { got: 0, expected: width.saturating_mul(height) })?;
        Ok(PlaneView { offset, shape: view.0, strides: view.1 })
    }

    pub(crate) fn gather_plane_bytes<'a>(
        block: &'a [u8],
        meta: &NdArrayMeta,
        plane: usize,
    ) -> Result<Cow<'a, [u8]>, AsdfError> {
        let view = Self::plane_view(meta, plane)?;
        Self::gather_elements_within(
            block,
            &view.shape,
            meta.byte_size_per_element(),
            view.offset,
            &view.strides,
            effective_memory(),
        )
    }

    pub(crate) fn sample_bytes<'a>(
        block: &'a [u8],
        meta: &NdArrayMeta,
        plane: usize,
        row: usize,
        column: usize,
    ) -> Result<&'a [u8], AsdfError> {
        let view = Self::plane_view(meta, plane)?;
        let element = meta.byte_size_per_element().max(1);
        let position = view.offset as i128 + row as i128 * view.strides[0] as i128 + column as i128 * view.strides[1] as i128;
        usize::try_from(position)
            .ok()
            .and_then(|start| block.get(start..start.checked_add(element)?))
            .ok_or(AsdfError::ShapeMismatch { got: block.len() / element, expected: plane.saturating_add(1) })
    }

    fn inline_index(shape: &[usize], plane: usize, row: usize, column: usize) -> Option<usize> {
        let (height, width, planes, layout) = Self::interpret_shape(shape);
        if plane >= planes.max(1) || row >= height || column >= width {
            return None;
        }
        let within = row.checked_mul(width)?.checked_add(column)?;
        match layout {
            PixelLayout::Interleaved if planes > 1 => within.checked_mul(planes)?.checked_add(plane),
            _ => plane.checked_mul(width.checked_mul(height)?)?.checked_add(within),
        }
    }

    pub(crate) fn inline_sample(values: &[f64], shape: &[usize], plane: usize, row: usize, column: usize) -> Result<f32, AsdfError> {
        Self::inline_index(shape, plane, row, column)
            .and_then(|index| values.get(index))
            .map(|&v| v as f32)
            .ok_or(AsdfError::ShapeMismatch { got: values.len(), expected: plane.saturating_add(1) })
    }

    pub(crate) fn inline_plane(values: &[f64], shape: &[usize], plane: usize) -> Result<Vec<f32>, AsdfError> {
        let (height, width, planes, _) = Self::interpret_shape(shape);
        if plane >= planes.max(1) {
            return Err(AsdfError::ShapeMismatch { got: plane, expected: planes });
        }
        let mut out = Vec::with_capacity(width.saturating_mul(height).min(values.len()));
        for row in 0..height {
            for column in 0..width {
                out.push(Self::inline_sample(values, shape, plane, row, column)?);
            }
        }
        Ok(out)
    }

    pub(crate) fn gather_elements_within<'a>(
        block: &'a [u8],
        shape: &[usize],
        element_size: usize,
        offset: usize,
        strides: &[isize],
        memory: Option<MemoryInfo>,
    ) -> Result<Cow<'a, [u8]>, AsdfError> {
        let elem = element_size.max(1);
        let expected = checked_len(shape, elem)?;
        let count = expected / elem;

        if strides == NdArrayMeta::contiguous_strides(shape, elem).as_slice()
            && offset <= block.len()
        {
            let end = offset.saturating_add(expected).min(block.len());
            let usable = ((end - offset) / elem) * elem;
            return Ok(Cow::Borrowed(&block[offset..offset + usable]));
        }

        check_memory(
            || format!("Reading a strided view [{}] of a {}-byte block", shape_label(shape), block.len()),
            expected as u64,
            memory,
        )?;
        let ndim = shape.len();
        let mut out = Vec::with_capacity(expected.min(block.len()));
        let mut idx = vec![0usize; ndim];
        for _ in 0..count {
            let mut pos = offset as isize;
            for axis in 0..ndim {
                pos = pos.saturating_add((idx[axis] as isize).saturating_mul(strides[axis]));
            }
            if pos < 0 {
                break;
            }
            let start = pos as usize;
            let end = start.saturating_add(elem);
            if end > block.len() {
                break;
            }
            out.extend_from_slice(&block[start..end]);
            for axis in (0..ndim).rev() {
                idx[axis] += 1;
                if idx[axis] < shape[axis] {
                    break;
                }
                idx[axis] = 0;
            }
        }
        Ok(Cow::Owned(out))
    }

    fn read_f16(c: &[u8], order: ByteOrder) -> f32 {
        let b = [c[0], c[1]];
        f16_bits_to_f32(match order {
            ByteOrder::Big => u16::from_be_bytes(b),
            ByteOrder::Little => u16::from_le_bytes(b),
        })
    }

    fn read_f32(c: &[u8], order: ByteOrder) -> f32 {
        let b = [c[0], c[1], c[2], c[3]];
        match order {
            ByteOrder::Big => f32::from_be_bytes(b),
            ByteOrder::Little => f32::from_le_bytes(b),
        }
    }

    fn read_f64(c: &[u8], order: ByteOrder) -> f64 {
        let b = [c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]];
        match order {
            ByteOrder::Big => f64::from_be_bytes(b),
            ByteOrder::Little => f64::from_le_bytes(b),
        }
    }

    fn decode_par<F>(raw: &[u8], elem: usize, f: F) -> Vec<f32>
    where
        F: Fn(&[u8]) -> f32 + Sync + Send,
    {
        const PAR_MIN_ELEMS: usize = 1 << 16;
        if raw.len() / elem.max(1) >= PAR_MIN_ELEMS {
            raw.par_chunks_exact(elem).map(|c| f(c)).collect()
        } else {
            raw.chunks_exact(elem).map(|c| f(c)).collect()
        }
    }

    pub(crate) fn to_f32_pixels(raw: &[u8], meta: &NdArrayMeta) -> Vec<f32> {
        let order = meta.byteorder;

        macro_rules! decode {
            ($n:literal, $ty:ty) => {
                Self::decode_par(raw, $n, |c| {
                    let b: [u8; $n] = c.try_into().unwrap();
                    (match order {
                        ByteOrder::Big => <$ty>::from_be_bytes(b),
                        ByteOrder::Little => <$ty>::from_le_bytes(b),
                    }) as f32
                })
            };
        }

        match &meta.dtype {
            DType::Int8 => Self::decode_par(raw, 1, |c| c[0] as i8 as f32),
            DType::UInt8 => Self::decode_par(raw, 1, |c| c[0] as f32),
            DType::Bool8 => Self::decode_par(raw, 1, |c| (c[0] != 0) as u8 as f32),
            DType::Int16 => decode!(2, i16),
            DType::UInt16 => decode!(2, u16),
            DType::Int32 => decode!(4, i32),
            DType::UInt32 => decode!(4, u32),
            DType::Int64 => decode!(8, i64),
            DType::UInt64 => decode!(8, u64),
            DType::Float16 => Self::decode_par(raw, 2, |c| Self::read_f16(c, order)),
            DType::Float32 => Self::decode_par(raw, 4, |c| Self::read_f32(c, order)),
            DType::Float64 => Self::decode_par(raw, 8, |c| Self::read_f64(c, order) as f32),
            DType::Complex64 => Self::decode_par(raw, 8, |c| {
                Self::read_f32(&c[0..4], order).hypot(Self::read_f32(&c[4..8], order))
            }),
            DType::Complex128 => Self::decode_par(raw, 16, |c| {
                (Self::read_f64(&c[0..8], order).hypot(Self::read_f64(&c[8..16], order))) as f32
            }),
        }
    }

    fn deinterleave(data: &[f32], width: usize, height: usize, channels: usize) -> Vec<f32> {
        let plane = width * height;
        let mut out = vec![0.0f32; data.len()];
        for i in 0..plane {
            for c in 0..channels {
                out[c * plane + i] = data[i * channels + c];
            }
        }
        out
    }

    fn interpret_shape(shape: &[usize]) -> (usize, usize, usize, PixelLayout) {
        match shape.len() {
            0 => (1, 1, 1, PixelLayout::Planar),
            1 => (1, shape[0], 1, PixelLayout::Planar),
            2 => (shape[0], shape[1], 1, PixelLayout::Planar),
            3 if shape[0] <= 4 => (shape[1], shape[2], shape[0], PixelLayout::Planar),
            3 if shape[2] <= 4 => (shape[0], shape[1], shape[2], PixelLayout::Interleaved),
            3 => (shape[1], shape[2], shape[0], PixelLayout::Planar),
            n => (
                shape[n - 2],
                shape[n - 1],
                shape[..n - 2].iter().fold(1usize, |planes, &axis| planes.saturating_mul(axis)),
                PixelLayout::Planar,
            ),
        }
    }

    fn extract_metadata(tree: &Value, data_key: &str) -> HashMap<String, String> {
        let mut map = HashMap::new();

        if let Some(meta) = tree.get("meta") {
            Self::flatten_yaml(meta, "meta", &mut map);
        }

        if let Some(header) = tree.get("header") {
            Self::flatten_yaml(header, "header", &mut map);
        }

        if let Some(roman_meta) = tree.get("roman").and_then(|r| r.get("meta")) {
            Self::flatten_yaml(roman_meta, "roman.meta", &mut map);
        }

        map.insert("ASDF_DATA_KEY".into(), data_key.to_string());

        map
    }

    fn flatten_yaml(val: &Value, prefix: &str, out: &mut HashMap<String, String>) {
        match untag(val) {
            Value::Mapping(m) => {
                for (k, v) in m.iter() {
                    let key_str = k.as_str().unwrap_or("?");
                    let full_key = if prefix.is_empty() {
                        key_str.to_string()
                    } else {
                        format!("{}.{}", prefix, key_str)
                    };
                    Self::flatten_yaml(v, &full_key, out);
                }
            }
            Value::String(s) => {
                out.insert(prefix.to_string(), s.clone());
            }
            Value::Number(n) => {
                out.insert(prefix.to_string(), n.to_string());
            }
            Value::Bool(b) => {
                out.insert(prefix.to_string(), b.to_string());
            }
            _ => {}
        }
    }
}

pub fn is_asdf_file<P: AsRef<Path>>(path: P) -> bool {
    let path = path.as_ref();

    if let Some(ext) = path.extension() {
        let ext = ext.to_string_lossy().to_lowercase();
        if ext == "asdf" {
            return true;
        }
    }

    if let Ok(mut f) = std::fs::File::open(path) {
        use std::io::Read;
        let mut buf = [0u8; 5];
        if f.read_exact(&mut buf).is_ok() {
            return &buf == b"#ASDF";
        }
    }

    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::tree::NdArrayMeta;

    fn fixtures_dir() -> (std::path::PathBuf, bool) {
        match std::env::var("ASDF_FIXTURES") {
            Ok(d) => (std::path::PathBuf::from(d), true),
            Err(_) => (
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("tests")
                    .join("fixtures")
                    .join("asdf"),
                false,
            ),
        }
    }

    const EXTERNAL_ONLY_FIXTURES: [&str; 2] = ["10_multi_array_telescope.asdf", "15_large_uncompressed.asdf"];

    fn block(flags: u32, compression: &[u8; 4], data: &[u8], data_size: usize, extra_alloc: usize, extra_header: usize) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&[0xd3, 0x42, 0x4c, 0x4b]);
        let header_size = 48 + extra_header;
        out.extend_from_slice(&(header_size as u16).to_be_bytes());
        out.extend_from_slice(&flags.to_be_bytes());
        out.extend_from_slice(compression);
        let allocated = if flags & 1 != 0 { 0 } else { data.len() + extra_alloc };
        let used = if flags & 1 != 0 { 0 } else { data.len() };
        out.extend_from_slice(&(allocated as u64).to_be_bytes());
        out.extend_from_slice(&(used as u64).to_be_bytes());
        out.extend_from_slice(&(data_size as u64).to_be_bytes());
        out.extend_from_slice(&[0u8; 16]);
        out.extend(std::iter::repeat(0u8).take(extra_header));
        out.extend_from_slice(data);
        out.extend(std::iter::repeat(0u8).take(extra_alloc));
        out
    }

    fn raw_block(data: &[u8]) -> Vec<u8> {
        block(0, b"\0\0\0\0", data, data.len(), 0, 0)
    }

    fn asdf_bytes(tree_yaml: &str, blocks: &[Vec<u8>]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"#ASDF 1.0.0\n#ASDF_STANDARD 1.5.0\n%YAML 1.1\n%TAG ! tag:stsci.edu:asdf/\n--- !core/asdf-1.1.0\n");
        out.extend_from_slice(tree_yaml.as_bytes());
        out.extend_from_slice(b"...\n");
        for b in blocks {
            out.extend_from_slice(b);
        }
        out
    }

    fn f32_le(values: &[f32]) -> Vec<u8> {
        values.iter().flat_map(|v| v.to_le_bytes()).collect()
    }

    fn load_bytes(bytes: Vec<u8>) -> Result<AsdfImage, AsdfError> {
        let file = AsdfFile::from_bytes(bytes)?;
        AsdfImage::from_file(&file)
    }

    const TREE_2X3: &str = "data: !core/ndarray-1.0.0\n  source: 0\n  datatype: float32\n  byteorder: little\n  shape: [2, 3]\n";

    #[test]
    fn synthetic_minimal_image_loads() {
        let img = load_bytes(asdf_bytes(TREE_2X3, &[raw_block(&f32_le(&[0., 1., 2., 3., 4., 5.]))])).unwrap();
        assert_eq!((img.height, img.width, img.channels), (2, 3, 1));
        assert_eq!(img.data, vec![0., 1., 2., 3., 4., 5.]);
    }

    #[test]
    fn crlf_line_endings_accepted() {
        let mut out = Vec::new();
        out.extend_from_slice(b"#ASDF 1.0.0\r\n#ASDF_STANDARD 1.5.0\r\n%YAML 1.1\r\n--- !core/asdf-1.1.0\r\n");
        out.extend_from_slice(TREE_2X3.replace('\n', "\r\n").as_bytes());
        out.extend_from_slice(b"...\r\n");
        out.extend_from_slice(&raw_block(&f32_le(&[1., 1., 1., 1., 1., 1.])));
        let img = load_bytes(out).unwrap();
        assert_eq!(img.data.iter().sum::<f32>(), 6.0);
    }

    #[test]
    fn missing_asdf_standard_line_accepted() {
        let mut out = Vec::new();
        out.extend_from_slice(b"#ASDF 1.0.0\n%YAML 1.1\n--- !core/asdf-1.1.0\n");
        out.extend_from_slice(TREE_2X3.as_bytes());
        out.extend_from_slice(b"...\n");
        out.extend_from_slice(&raw_block(&f32_le(&[2.; 6])));
        let file = AsdfFile::from_bytes(out).unwrap();
        assert_eq!(AsdfImage::from_file(&file).unwrap().data.len(), 6);
    }

    #[test]
    fn tree_without_directives_or_document_marker_line_2() {
        let mut out = Vec::new();
        out.extend_from_slice(b"#ASDF 1.0.0\n--- !core/asdf-1.1.0\n");
        out.extend_from_slice(TREE_2X3.as_bytes());
        out.extend_from_slice(b"...\n");
        out.extend_from_slice(&raw_block(&f32_le(&[3.; 6])));
        assert_eq!(load_bytes(out).unwrap().data.len(), 6);
    }

    #[test]
    fn block_index_at_eof_is_ignored() {
        let mut bytes = asdf_bytes(TREE_2X3, &[raw_block(&f32_le(&[1., 2., 3., 4., 5., 6.]))]);
        bytes.extend_from_slice(b"#ASDF BLOCK INDEX\n%YAML 1.1\n---\n- 200\n...\n");
        let file = AsdfFile::from_bytes(bytes).unwrap();
        assert_eq!(file.blocks.len(), 1);
        assert_eq!(AsdfImage::from_file(&file).unwrap().data.iter().sum::<f32>(), 21.0);
    }

    #[test]
    fn padding_with_spaces_after_tree_is_skipped() {
        let mut out = Vec::new();
        out.extend_from_slice(b"#ASDF 1.0.0\n#ASDF_STANDARD 1.5.0\n%YAML 1.1\n--- !core/asdf-1.1.0\n");
        out.extend_from_slice(TREE_2X3.as_bytes());
        out.extend_from_slice(b"...\n");
        out.extend(std::iter::repeat(b' ').take(37));
        out.extend_from_slice(&raw_block(&f32_le(&[1.; 6])));
        assert_eq!(load_bytes(out).unwrap().data.len(), 6);
    }

    #[test]
    fn header_size_larger_than_48_and_allocated_padding() {
        let tree = "data: !core/ndarray-1.0.0\n  source: 1\n  datatype: float32\n  byteorder: little\n  shape: [2, 3]\n";
        let first = block(0, b"\0\0\0\0", &f32_le(&[9.; 4]), 16, 24, 8);
        let second = block(0, b"\0\0\0\0", &f32_le(&[1., 2., 3., 4., 5., 6.]), 24, 0, 16);
        let file = AsdfFile::from_bytes(asdf_bytes(tree, &[first, second])).unwrap();
        assert_eq!(file.blocks.len(), 2);
        assert_eq!(file.blocks[0].header.header_size, 56);
        let img = AsdfImage::from_file(&file).unwrap();
        assert_eq!(img.data, vec![1., 2., 3., 4., 5., 6.]);
    }

    #[test]
    fn streamed_block_extends_to_eof() {
        let tree = "data: !core/ndarray-1.0.0\n  source: 0\n  datatype: float32\n  byteorder: little\n  shape: ['*', 4]\n";
        let streamed = block(1, b"\0\0\0\0", &f32_le(&[1.; 12]), 0, 0, 0);
        let img = load_bytes(asdf_bytes(tree, &[streamed])).unwrap();
        assert_eq!((img.height, img.width), (3, 4));
        assert_eq!(img.data.iter().sum::<f32>(), 12.0);
    }

    #[test]
    fn negative_strides_reverse_rows() {
        let tree = "data: !core/ndarray-1.0.0\n  source: 0\n  datatype: float32\n  byteorder: little\n  shape: [2, 3]\n  offset: 12\n  strides: [-12, 4]\n";
        let img = load_bytes(asdf_bytes(tree, &[raw_block(&f32_le(&[0., 1., 2., 3., 4., 5.]))])).unwrap();
        assert_eq!(img.data, vec![3., 4., 5., 0., 1., 2.]);
    }

    #[test]
    fn column_view_with_strides() {
        let tree = "data: !core/ndarray-1.0.0\n  source: 0\n  datatype: float32\n  byteorder: little\n  shape: [3]\n  offset: 4\n  strides: [12]\n";
        let img = load_bytes(asdf_bytes(tree, &[raw_block(&f32_le(&[0., 1., 2., 3., 4., 5., 6., 7., 8.]))])).unwrap();
        assert_eq!(img.data, vec![1., 4., 7.]);
    }

    #[test]
    fn external_source_fails_loudly() {
        let tree = "data: !core/ndarray-1.0.0\n  source: file0.asdf\n  datatype: float32\n  byteorder: little\n  shape: [2, 3]\n";
        match load_bytes(asdf_bytes(tree, &[])) {
            Err(AsdfError::ExternalBlock(uri)) => assert_eq!(uri, "file0.asdf"),
            other => panic!("expected ExternalBlock error, got {:?}", other.map(|i| i.data)),
        }
    }

    #[test]
    fn inline_data_array_loads() {
        let tree = "data: !core/ndarray-1.0.0\n  data: [[1, 2], [3, 4]]\n  datatype: float32\n";
        let img = load_bytes(asdf_bytes(tree, &[])).unwrap();
        assert_eq!((img.height, img.width), (2, 2));
        assert_eq!(img.data, vec![1., 2., 3., 4.]);
    }

    #[test]
    fn plain_ndarray_node_has_no_unit() {
        let img = load_bytes(asdf_bytes(TREE_2X3, &[raw_block(&f32_le(&[1.; 6]))])).unwrap();
        assert_eq!(img.unit, None);
    }

    #[test]
    fn quantity_tagged_data_node_yields_unit() {
        let tree = "data: !unit/quantity-1.1.0\n  value: !core/ndarray-1.0.0\n    data: [[1, 2], [3, 4]]\n    datatype: float32\n  unit: !unit/unit-1.0.0 DN / s\n";
        let img = load_bytes(asdf_bytes(tree, &[])).unwrap();
        assert_eq!((img.height, img.width), (2, 2));
        assert_eq!(img.data, vec![1., 2., 3., 4.]);
        assert_eq!(img.metadata.get("ASDF_DATA_KEY").map(String::as_str), Some("data"));
        assert_eq!(img.unit.as_deref(), Some("DN / s"));
    }

    #[test]
    fn try_meta_or_wrapped_unwraps_data_and_value_containers() {
        let inline: Value = serde_yaml::from_str("data: [[1, 2], [3, 4]]\ndatatype: float32\n").unwrap();
        assert_eq!(AsdfImage::try_meta_or_wrapped(&inline).unwrap().unwrap().shape, vec![2, 2]);

        let wrapped_data: Value =
            serde_yaml::from_str("data:\n  data: [[1, 2, 3]]\n  datatype: float32\n").unwrap();
        assert_eq!(AsdfImage::try_meta_or_wrapped(&wrapped_data).unwrap().unwrap().shape, vec![1, 3]);

        let wrapped_value: Value =
            serde_yaml::from_str("value:\n  data: [[1], [2], [3]]\n  datatype: float32\nunit: electron\n").unwrap();
        assert_eq!(AsdfImage::try_meta_or_wrapped(&wrapped_value).unwrap().unwrap().shape, vec![3, 1]);

        let scalar: Value = serde_yaml::from_str("value: 7\nunit: electron\n").unwrap();
        assert!(AsdfImage::try_meta_or_wrapped(&scalar).unwrap().is_none());
    }

    #[test]
    fn roman_quantity_node_yields_unit_through_dotted_key() {
        let tree = "roman:\n  meta:\n    instrument: {name: WFI}\n  data: !unit/quantity-1.1.0\n    value: !core/ndarray-1.0.0\n      data: [[5, 6], [7, 8]]\n      datatype: float32\n    unit: electron\n";
        let img = load_bytes(asdf_bytes(tree, &[])).unwrap();
        assert_eq!(img.metadata.get("ASDF_DATA_KEY").map(String::as_str), Some("roman.data"));
        assert_eq!(img.unit.as_deref(), Some("electron"));
    }

    #[test]
    fn empty_unit_is_treated_as_absent() {
        let tree = "data: !unit/quantity-1.1.0\n  value: !core/ndarray-1.0.0\n    data: [[1, 2], [3, 4]]\n    datatype: float32\n  unit: '  '\n";
        let img = load_bytes(asdf_bytes(tree, &[])).unwrap();
        assert_eq!(img.unit, None);
    }

    #[test]
    fn zlib_block_decompressed() {
        use std::io::Write;
        let payload = f32_le(&[7., 7., 7., 7., 7., 7.]);
        let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        enc.write_all(&payload).unwrap();
        let compressed = enc.finish().unwrap();
        let b = block(0, b"zlib", &compressed, payload.len(), 0, 0);
        let img = load_bytes(asdf_bytes(TREE_2X3, &[b])).unwrap();
        assert_eq!(img.data.iter().sum::<f32>(), 42.0);
    }

    #[test]
    fn unused_block_with_unknown_compression_does_not_block_load() {
        let tree = "data: !core/ndarray-1.0.0\n  source: 0\n  datatype: float32\n  byteorder: little\n  shape: [2, 3]\nother: !core/ndarray-1.0.0\n  source: 1\n  datatype: float32\n  byteorder: little\n  shape: [2]\n";
        let good = raw_block(&f32_le(&[1., 2., 3., 4., 5., 6.]));
        let odd = block(0, b"blsc", &[1, 2, 3, 4, 5, 6, 7, 8], 8, 0, 0);
        let file = AsdfFile::from_bytes(asdf_bytes(tree, &[good, odd])).unwrap();
        assert_eq!(file.blocks.len(), 2);
        assert!(matches!(file.block_data(1), Err(AsdfError::UnsupportedCompression(_))));
        assert_eq!(AsdfImage::from_file(&file).unwrap().data.iter().sum::<f32>(), 21.0);
    }

    #[test]
    fn uint16_big_endian_decoded() {
        let tree = "data: !core/ndarray-1.0.0\n  source: 0\n  datatype: uint16\n  byteorder: big\n  shape: [1, 3]\n";
        let payload: Vec<u8> = [1u16, 256, 65535].iter().flat_map(|v| v.to_be_bytes()).collect();
        let img = load_bytes(asdf_bytes(tree, &[raw_block(&payload)])).unwrap();
        assert_eq!(img.data, vec![1., 256., 65535.]);
    }

    #[test]
    fn cube_keeps_every_plane_and_reports_the_plane_count() {
        let tree = "data: !core/ndarray-1.0.0\n  source: 0\n  datatype: float32\n  byteorder: little\n  shape: [5, 2, 6]\n";
        let values: Vec<f32> = (0..60).map(|i| i as f32).collect();
        let img = load_bytes(asdf_bytes(tree, &[raw_block(&f32_le(&values))])).unwrap();
        assert_eq!((img.height, img.width), (2, 6));
        assert_eq!(img.plane_count(), 5);
        assert_eq!(img.shape, vec![5, 2, 6]);
        assert_eq!(img.data, values, "every plane must survive the load");

        let first = img.plane(0).expect("plane 1 of 5");
        assert_eq!(first.dim(), (2, 6));
        assert_eq!(first.as_slice().unwrap(), &values[..12]);
        let last = img.plane(4).expect("plane 5 of 5");
        assert_eq!(last.as_slice().unwrap(), &values[48..]);
        assert!(img.plane(5).is_none(), "there is no sixth plane");

        let owned = img.into_plane(3).expect("plane 4 of 5");
        assert_eq!(owned.as_slice().unwrap(), &values[36..48]);
    }

    #[test]
    fn into_plane_declines_an_image_without_pixels() {
        let tree = "meta:\n  instrument: {name: WFI}\n";
        let file = AsdfFile::from_bytes(asdf_bytes(tree, &[])).unwrap();
        let empty = AsdfImage::from_file(&file).unwrap();
        assert!(!empty.has_image());
        assert!(empty.plane(0).is_none());
        assert!(empty.into_plane(0).is_none());
    }

    #[test]
    fn plane_geometry_counts_planes_for_every_layout() {
        let single = |height, width| PlaneGeometry { height, width, plane_count: 1 };
        assert_eq!(plane_geometry(&[2, 6]), single(2, 6));
        assert_eq!(plane_geometry(&[1, 2, 6]), single(2, 6));
        assert_eq!(plane_geometry(&[8, 6, 1]), single(8, 6));
        assert_eq!(plane_geometry(&[1, 1, 2, 6]), single(2, 6));
        assert_eq!(plane_geometry(&[5, 2, 6]), PlaneGeometry { height: 2, width: 6, plane_count: 5 });
        assert_eq!(plane_geometry(&[3, 2, 6]), PlaneGeometry { height: 2, width: 6, plane_count: 3 });
        assert_eq!(plane_geometry(&[8, 6, 3]), PlaneGeometry { height: 8, width: 6, plane_count: 3 });
        assert_eq!(plane_geometry(&[7, 2, 2, 6]), PlaneGeometry { height: 2, width: 6, plane_count: 14 });
        assert_eq!(shape_label(&[6, 4096, 4096]), "6x4096x4096");
    }

    #[test]
    fn load_array_int_takes_the_first_plane_of_a_planar_cube_and_declines_interleaved() {
        let tree = "dq: !core/ndarray-1.0.0\n  source: 0\n  datatype: uint32\n  byteorder: little\n  shape: [5, 2, 6]\nflat: !core/ndarray-1.0.0\n  source: 0\n  datatype: uint32\n  byteorder: little\n  shape: [2, 3]\nwoven: !core/ndarray-1.0.0\n  source: 0\n  datatype: uint32\n  byteorder: little\n  shape: [5, 4, 3]\n";
        let bits: Vec<u8> = (0..60u32).flat_map(|v| v.to_le_bytes()).collect();
        let file = AsdfFile::from_bytes(asdf_bytes(tree, &[raw_block(&bits)])).unwrap();

        let dq = AsdfImage::load_array_int(&file, "dq").unwrap().unwrap();
        assert_eq!(dq.bits.dim(), (2, 6));
        assert_eq!(dq.bits.as_slice().unwrap(), &(0..12u32).collect::<Vec<u32>>()[..]);

        let flat = AsdfImage::load_array_int(&file, "flat").unwrap().unwrap();
        assert_eq!(flat.bits.dim(), (2, 3));

        assert!(
            AsdfImage::load_array_int(&file, "woven").unwrap().is_none(),
            "an interleaved multi-channel mask cannot be sliced without de-interleaving"
        );
    }

    #[test]
    fn roman_layout_resolves_data_and_gwcs_and_tagged_meta() {
        let tree = "roman: !<asdf://stsci.edu/datamodels/roman/tags/wfi_image-1.0.0>\n  meta:\n    exposure: !<asdf://stsci.edu/datamodels/roman/tags/exposure-1.0.0>\n      exposure_time: 107.0\n    instrument: {name: WFI, detector: WFI01}\n    wcs:\n      steps:\n        - transform: {transform_type: Shift, offset: -2043.5}\n        - transform: {transform_type: Shift, offset: -2043.5}\n        - frame: {name: world}\n  data: !core/ndarray-1.0.0\n    source: 0\n    datatype: float32\n    byteorder: little\n    shape: [2, 3]\n";
        let img = load_bytes(asdf_bytes(tree, &[raw_block(&f32_le(&[1.; 6]))])).unwrap();
        assert_eq!(img.metadata.get("ASDF_DATA_KEY").map(String::as_str), Some("roman.data"));
        assert_eq!(img.metadata.get("roman.meta.exposure.exposure_time").map(String::as_str), Some("107.0"));
        assert_eq!(img.metadata.get("roman.meta.instrument.name").map(String::as_str), Some("WFI"));
        let AsdfWcs::None(Some(note)) = img.wcs else {
            panic!("two shifts carry no sky position and the refusal keeps its reason: {:?}", img.wcs);
        };
        assert!(note.contains("celestial reference"), "{note}");
    }

    #[test]
    fn gwcs_affine_matrix_stored_in_a_block_is_read_from_the_block() {
        let tree = "data: !core/ndarray-1.0.0\n  source: 0\n  datatype: float32\n  byteorder: little\n  shape: [2, 3]\nwcs:\n  steps:\n    - transform: !transform/compose-1.2.0\n        forward:\n          - !transform/shift-1.2.0 {offset: -9.0}\n          - !transform/shift-1.2.0 {offset: -4.0}\n          - !transform/affine-1.3.0\n              matrix: !core/ndarray-1.0.0 {source: 1, datatype: float64, byteorder: big, shape: [2, 2]}\n          - !transform/scale-1.2.0 {factor: 0.001}\n          - !transform/scale-1.2.0 {factor: 0.001}\n          - !transform/gnomonic-1.2.0 {direction: pix2sky}\n          - !transform/rotate3d-1.3.0 {phi: 150.0, theta: 2.5, psi: 180.0, direction: native2celestial}\n    - frame: world\n      transform: null\n";
        let matrix: Vec<u8> = [0.6f64, -0.8, 0.8, 0.6].iter().flat_map(|v| v.to_be_bytes()).collect();
        let img = load_bytes(asdf_bytes(tree, &[raw_block(&f32_le(&[1.; 6])), raw_block(&matrix)])).unwrap();
        let AsdfWcs::Tan(wcs) = img.wcs else {
            panic!("block-backed matrix resolves to exact TAN cards: {:?}", img.wcs);
        };
        assert_eq!(wcs.pc, [[0.6, -0.8], [0.8, 0.6]]);
        assert_eq!(wcs.crpix, [10.0, 5.0]);
        assert_eq!(wcs.crval, [150.0, 2.5]);
        assert_eq!(wcs.cdelt, [0.001, 0.001]);
    }

    #[test]
    fn nested_array_is_keyed_by_its_full_dotted_path() {
        let tree = "products:\n  sci:\n    data: !core/ndarray-1.0.0\n      data: [[1, 2], [3, 4]]\n      datatype: float32\n    flux: !unit/quantity-1.1.0\n      value: !core/ndarray-1.0.0\n        data: [[5, 6], [7, 8]]\n        datatype: float32\n      unit: MJy/sr\n";
        let file = AsdfFile::from_bytes(asdf_bytes(tree, &[])).unwrap();
        assert_eq!(auto_data_key(&file).as_deref(), Some("products.sci.data"));
        let auto = AsdfImage::from_file(&file).unwrap();
        assert_eq!(auto.metadata.get("ASDF_DATA_KEY").map(String::as_str), Some("products.sci.data"));
        let again = AsdfImage::load_array(&file, "products.sci.data").unwrap();
        assert_eq!(again.data, auto.data);
        let listed: Vec<String> = list_arrays(&file).into_iter().map(|a| a.key).collect();
        assert_eq!(listed, vec!["products.sci.data".to_string()]);

        let quantity_tree = "products:\n  sci:\n    flux: !unit/quantity-1.1.0\n      value: !core/ndarray-1.0.0\n        data: [[5, 6], [7, 8]]\n        datatype: float32\n      unit: MJy/sr\n";
        let file = AsdfFile::from_bytes(asdf_bytes(quantity_tree, &[])).unwrap();
        assert_eq!(auto_data_key(&file).as_deref(), Some("products.sci.flux"));
        let img = AsdfImage::from_file(&file).unwrap();
        assert_eq!(img.unit.as_deref(), Some("MJy/sr"));
        assert_eq!(AsdfImage::load_array(&file, "products.sci.flux").unwrap().data, vec![5., 6., 7., 8.]);
    }

    #[test]
    fn truncated_block_is_error() {
        let mut bytes = asdf_bytes(TREE_2X3, &[raw_block(&f32_le(&[1.; 6]))]);
        bytes.truncate(bytes.len() - 5);
        assert!(matches!(AsdfFile::from_bytes(bytes), Err(AsdfError::BlockTruncated)));
    }

    #[test]
    fn short_block_is_shape_mismatch() {
        let bytes = asdf_bytes(TREE_2X3, &[raw_block(&f32_le(&[1.; 4]))]);
        assert!(matches!(load_bytes(bytes), Err(AsdfError::ShapeMismatch { got: 4, expected: 6 })));
    }

    #[test]
    fn zero_strides_over_a_tiny_block_are_refused_before_allocating() {
        let budget = MemoryInfo { physical_available: 1 << 20, commit_available: 1 << 20 };
        let block = [0u8; 8];
        let result = AsdfImage::gather_elements_within(&block, &[2048, 2048], 8, 0, &[0, 0], Some(budget));
        match result {
            Err(AsdfError::TooLarge { needed, available, .. }) => {
                assert!(needed >= 2048 * 2048 * 8, "{needed}");
                assert_eq!(available, 1 << 20);
            }
            other => panic!("a 32 MiB broadcast of an 8 byte block must not fit a 1 MiB budget, got {:?}", other.map(|b| b.len())),
        }
        let small = AsdfImage::gather_elements_within(&block, &[4, 4], 8, 0, &[0, 0], Some(budget)).unwrap();
        assert_eq!(small.len(), 16 * 8, "a broadcast view that fits is still read");
    }

    #[test]
    fn overflowing_shape_is_an_error_not_a_panic() {
        let tree = "data: !core/ndarray-1.0.0\n  source: 0\n  datatype: float32\n  byteorder: little\n  shape: [2147483648, 2147483648, 4]\n";
        let file = AsdfFile::from_bytes(asdf_bytes(tree, &[raw_block(&f32_le(&[1.; 4]))])).unwrap();
        let result = AsdfImage::load_array(&file, "data");
        assert!(matches!(result, Err(AsdfError::ShapeOverflow(_))), "{:?}", result.map(|i| i.data.len()));
        let result = AsdfImage::load_array_int(&file, "data");
        assert!(result.is_ok(), "a float array is declined before its size matters: {:?}", result.map(|p| p.is_some()));
    }

    #[test]
    fn overflowing_streamed_shape_is_an_error() {
        let tree = "data: !core/ndarray-1.0.0\n  source: 0\n  datatype: float64\n  byteorder: little\n  shape: ['*', 2305843009213693952]\n";
        let streamed = block(1, b"\0\0\0\0", &f32_le(&[1.; 12]), 0, 0, 0);
        let file = AsdfFile::from_bytes(asdf_bytes(tree, &[streamed])).unwrap();
        let result = AsdfImage::load_array(&file, "data");
        assert!(matches!(result, Err(AsdfError::ShapeOverflow(_))), "{:?}", result.map(|i| i.data.len()));
    }

    #[test]
    fn opening_one_plane_of_a_cube_decodes_one_plane() {
        let (n, h, w) = (64usize, 512usize, 512usize);
        let value = |i: usize| ((i / (h * w)) * 100 + i % 7) as u16;
        let tree = format!("data: !core/ndarray-1.0.0\n  source: 0\n  datatype: uint16\n  byteorder: little\n  shape: [{n}, {h}, {w}]\n");
        let raw: Vec<u8> = (0..n * h * w).flat_map(|i| value(i).to_le_bytes()).collect();
        let file = AsdfFile::from_bytes(asdf_bytes(&tree, &[raw_block(&raw)])).unwrap();
        drop(raw);

        let third = AsdfImage::load_array_plane(&file, "data", 2).unwrap();
        assert_eq!(third.data.len(), h * w, "only the requested plane is decoded");
        assert_eq!(third.plane_count(), n);
        assert_eq!(third.shape, vec![n, h, w]);
        let plane = third.plane(2).expect("the requested plane is the one held");
        for (r, c) in [(0, 0), (0, w - 1), (h / 2, 3), (h - 1, w - 1)] {
            assert_eq!(plane[[r, c]], f32::from(value(2 * h * w + r * w + c)), "({r}, {c})");
        }
        assert!(third.plane(0).is_none(), "a plane that was not decoded is not served from another plane's pixels");
        assert!(matches!(AsdfImage::load_array_plane(&file, "data", n), Err(AsdfError::ShapeMismatch { .. })));
    }

    #[test]
    fn one_plane_of_an_interleaved_or_strided_cube_matches_the_full_decode() {
        let tree = "woven: !core/ndarray-1.0.0\n  source: 0\n  datatype: float32\n  byteorder: little\n  shape: [5, 4, 3]\nflipped: !core/ndarray-1.0.0\n  source: 0\n  datatype: float32\n  byteorder: little\n  shape: [5, 2, 6]\n  offset: 192\n  strides: [-48, 24, 4]\n";
        let values: Vec<f32> = (0..60).map(|i| i as f32).collect();
        let file = AsdfFile::from_bytes(asdf_bytes(tree, &[raw_block(&f32_le(&values))])).unwrap();
        for key in ["woven", "flipped"] {
            let full = AsdfImage::load_array(&file, key).unwrap();
            for index in 0..full.plane_count() {
                let one = AsdfImage::load_array_plane(&file, key, index).unwrap();
                assert_eq!(one.plane(index), full.plane(index), "{key} plane {index}");
                assert_eq!(one.data.len(), full.width * full.height, "{key} plane {index}");
            }
        }
    }

    #[test]
    fn a_64_bit_mask_keeps_its_bits_or_is_refused() {
        let tree = "dq: !core/ndarray-1.0.0\n  source: 0\n  datatype: int64\n  byteorder: little\n  shape: [1, 2]\nwide: !core/ndarray-1.0.0\n  source: 1\n  datatype: uint64\n  byteorder: big\n  shape: [1, 2]\n";
        let dq: Vec<u8> = [2147483649i64, 1].iter().flat_map(|v| v.to_le_bytes()).collect();
        let wide: Vec<u8> = [1u64 << 40, 0].iter().flat_map(|v| v.to_be_bytes()).collect();
        let file = AsdfFile::from_bytes(asdf_bytes(tree, &[raw_block(&dq), raw_block(&wide)])).unwrap();
        let plane = AsdfImage::load_array_int(&file, "dq")
            .unwrap()
            .expect("a 64 bit mask whose values fit 32 bits is an integer plane");
        assert_eq!(plane.bits.as_slice().unwrap(), &[0x8000_0001, 1]);
        assert_eq!(plane.value_at(0, 0), 2147483649, "bit 0 of 2^31 + 1 survives; f32 would round it away");
        match AsdfImage::load_array_int(&file, "wide") {
            Err(AsdfError::UnsupportedDtype(reason)) => assert!(reason.contains("wide") && reason.contains("32 bits"), "{reason}"),
            other => panic!("a mask value above 32 bits must be refused by name, got {:?}", other.map(|p| p.is_some())),
        }
    }

    #[test]
    fn source_minus_one_names_the_streamed_block() {
        let tree = "other: !core/ndarray-1.0.0\n  source: 0\n  datatype: float32\n  byteorder: little\n  shape: [2]\ndata: !core/ndarray-1.0.0\n  source: -1\n  datatype: float32\n  byteorder: little\n  shape: ['*', 2]\n";
        let streamed = block(1, b"\0\0\0\0", &f32_le(&[1., 2., 3., 4., 5., 6., 7., 8.]), 0, 0, 0);
        let img = load_bytes(asdf_bytes(tree, &[raw_block(&f32_le(&[9., 9.])), streamed])).unwrap();
        assert_eq!((img.height, img.width), (4, 2));
        assert_eq!(img.data, vec![1., 2., 3., 4., 5., 6., 7., 8.]);

        let no_stream = "data: !core/ndarray-1.0.0\n  source: -1\n  datatype: float32\n  byteorder: little\n  shape: ['*', 2]\n";
        let result = load_bytes(asdf_bytes(no_stream, &[raw_block(&f32_le(&[1., 2.]))]));
        assert!(matches!(result, Err(AsdfError::BlockOutOfRange(_))), "{:?}", result.map(|i| i.data.len()));
    }

    #[test]
    fn asdf_reference_suite() {
        let (dir, external) = fixtures_dir();

        let no_image = [
            "01_minimal_no_arrays.asdf",
            "11_deep_nested_meta.asdf",
            "13_unicode_strings.asdf",
        ];

        let primary_sum: &[(&str, f64)] = &[
            ("02_single_float32.asdf", 120.0),
            ("05_compress_zlib.asdf", 32839.671875),
            ("06_compress_bzip2.asdf", 32760.8125),
            ("07_compress_lz4.asdf", 32691.3203125),
            ("08_highly_compressible_zlib.asdf", 100.0),
            ("10_multi_array_telescope.asdf", 524284.5),
            ("15_large_uncompressed.asdf", 2096870.875),
        ];

        let all = [
            "01_minimal_no_arrays.asdf",
            "02_single_float32.asdf",
            "03_dtypes_all.asdf",
            "04_byteorder_big.asdf",
            "05_compress_zlib.asdf",
            "06_compress_bzip2.asdf",
            "07_compress_lz4.asdf",
            "08_highly_compressible_zlib.asdf",
            "09_shapes_nd.asdf",
            "10_multi_array_telescope.asdf",
            "11_deep_nested_meta.asdf",
            "12_shared_view.asdf",
            "13_unicode_strings.asdf",
            "14_special_floats.asdf",
            "15_large_uncompressed.asdf",
        ];

        let mut failures = Vec::new();

        for name in all {
            if !external && EXTERNAL_ONLY_FIXTURES.contains(&name) {
                continue;
            }
            let path = dir.join(name);
            if !path.exists() {
                eprintln!("FAIL {} (fixture missing from {})", name, dir.display());
                failures.push(name);
                continue;
            }
            match AsdfFile::open(&path).and_then(|file| AsdfImage::from_file(&file)) {
                Ok(img) => {
                    if no_image.contains(&name) && img.has_image() {
                        eprintln!(
                            "FAIL {} (expected no image, got {}x{})",
                            name, img.width, img.height
                        );
                        failures.push(name);
                        continue;
                    }
                    if let Some((_, expected)) = primary_sum.iter().find(|(n, _)| *n == name) {
                        let sum: f64 = img
                            .data
                            .iter()
                            .filter(|v| v.is_finite())
                            .map(|&v| v as f64)
                            .sum();
                        let tol = (expected.abs() * 1e-3).max(1e-3);
                        if (sum - expected).abs() > tol {
                            eprintln!("FAIL {} (sum {} expected {})", name, sum, expected);
                            failures.push(name);
                            continue;
                        }
                        eprintln!("PASS {} (load + sum {:.4})", name, sum);
                    } else {
                        eprintln!("PASS {} (load)", name);
                    }
                }
                Err(e) => {
                    eprintln!("FAIL {} (load error: {})", name, e);
                    failures.push(name);
                }
            }
        }

        assert!(
            failures.is_empty(),
            "ASDF reference suite failures: {:?}",
            failures
        );
    }

    #[test]
    fn asdf_view_offset_strides() {
        let (dir, _) = fixtures_dir();
        let path = dir.join("12_shared_view.asdf");
        let asdf = AsdfFile::open(&path).expect("open 12_shared_view.asdf");

        let cases: &[(&str, f64)] = &[
            ("full", 4950.0),
            ("first_half", 1225.0),
            ("strided", 2450.0),
        ];

        let mut failures = Vec::new();
        for (key, expected) in cases {
            let node = asdf.tree.get(*key).expect("array node present");
            let meta = NdArrayMeta::from_yaml(node).expect("parse ndarray meta");
            let index = match meta.source {
                ArraySource::Block(i) => i,
                ArraySource::Inline(_) => panic!("fixture arrays are block-backed"),
            };
            let block = asdf.block_data(index).expect("source block present");
            let raw = AsdfImage::gather_array_bytes(&block, &meta).unwrap();
            let pixels = AsdfImage::to_f32_pixels(&raw, &meta);
            let sum: f64 = pixels.iter().map(|&v| v as f64).sum();
            if (sum - expected).abs() > 1e-6 || pixels.len() != meta.shape.iter().product::<usize>() {
                eprintln!(
                    "FAIL view {} (len {} sum {} expected {})",
                    key,
                    pixels.len(),
                    sum,
                    expected
                );
                failures.push(*key);
            } else {
                eprintln!("PASS view {} (len {} sum {})", key, pixels.len(), sum);
            }
        }

        assert!(failures.is_empty(), "ASDF view failures: {:?}", failures);
    }

    const MULTI_TREE: &str = "meta:\n  telescope: JWST\ndata: !core/ndarray-1.0.0\n  source: 0\n  datatype: float32\n  byteorder: little\n  shape: [2, 3]\ndq: !core/ndarray-1.0.0\n  source: 1\n  datatype: uint32\n  byteorder: big\n  shape: [2, 3]\nerr: !core/ndarray-1.0.0\n  source: 0\n  datatype: float32\n  byteorder: little\n  shape: [2, 3]\nwave: !core/ndarray-1.0.0\n  source: 0\n  datatype: float32\n  byteorder: little\n  shape: [6]\nroman:\n  meta:\n    instrument: {name: WFI}\n  dq: !core/ndarray-1.0.0\n    source: 2\n    datatype: int16\n    byteorder: little\n    shape: [2, 3]\n";

    fn multi_file() -> AsdfFile {
        let dq: Vec<u8> = [0u32, 0x8000_0001, 3, 0, 0, 0].iter().flat_map(|v| v.to_be_bytes()).collect();
        let rdq: Vec<u8> = [-5i16, 7, 0, 0, 0, 0].iter().flat_map(|v| v.to_le_bytes()).collect();
        let blocks = vec![raw_block(&f32_le(&[1., 2., 3., 4., 5., 6.])), raw_block(&dq), raw_block(&rdq)];
        AsdfFile::from_bytes(asdf_bytes(MULTI_TREE, &blocks)).unwrap()
    }

    #[test]
    fn list_arrays_reports_rank2_arrays_in_tree_order() {
        let file = multi_file();
        let arrays = list_arrays(&file);
        let keys: Vec<&str> = arrays.iter().map(|a| a.key.as_str()).collect();
        assert_eq!(keys, vec!["data", "dq", "err", "roman.dq"]);
        assert_eq!(arrays[1].bitpix, 32);
        assert_eq!(arrays[1].dtype, DType::UInt32);
        assert_eq!(arrays[1].shape, vec![2, 3]);
        assert_eq!(arrays[3].bitpix, 16);
        assert_eq!(arrays[0].bitpix, -32);
    }

    #[test]
    fn load_array_by_dotted_key() {
        let file = multi_file();
        let dq = AsdfImage::load_array(&file, "dq").unwrap();
        assert_eq!((dq.height, dq.width), (2, 3));
        assert_eq!(dq.data[1], 0x8000_0001u32 as f32);
        assert_eq!(dq.metadata.get("ASDF_DATA_KEY").map(String::as_str), Some("dq"));
        let rdq = AsdfImage::load_array(&file, "roman.dq").unwrap();
        assert_eq!(rdq.data, vec![-5., 7., 0., 0., 0., 0.]);
        assert_eq!(rdq.metadata.get("ASDF_DATA_KEY").map(String::as_str), Some("roman.dq"));
        assert!(matches!(AsdfImage::load_array(&file, "nope"), Err(AsdfError::MissingField(k)) if k == "nope"));
        assert!(matches!(AsdfImage::load_array(&file, "meta"), Err(AsdfError::MissingField(_))));
    }

    #[test]
    fn load_array_int_decodes_integer_dtypes_losslessly() {
        let file = multi_file();
        let dq = AsdfImage::load_array_int(&file, "dq").unwrap().unwrap();
        assert!(!dq.signed);
        assert_eq!(dq.bits.dim(), (2, 3));
        assert_eq!(dq.bits[[0, 1]], 0x8000_0001);
        assert_eq!(dq.value_at(0, 1), 2147483649);
        assert_eq!(dq.bits[[0, 2]], 3);

        let rdq = AsdfImage::load_array_int(&file, "roman.dq").unwrap().unwrap();
        assert!(rdq.signed);
        assert_eq!(rdq.value_at(0, 0), -5);
        assert_eq!(rdq.value_at(0, 1), 7);

        assert!(AsdfImage::load_array_int(&file, "data").unwrap().is_none());
        assert!(matches!(AsdfImage::load_array_int(&file, "missing"), Err(AsdfError::MissingField(_))));
    }

    #[test]
    fn load_array_int_little_endian_uint32_and_bool8() {
        let tree = "dq: !core/ndarray-1.0.0\n  source: 0\n  datatype: uint32\n  byteorder: little\n  shape: [1, 2]\nmask: !core/ndarray-1.0.0\n  source: 1\n  datatype: bool8\n  shape: [1, 3]\n";
        let dq: Vec<u8> = [0x8000_0001u32, 2].iter().flat_map(|v| v.to_le_bytes()).collect();
        let file = AsdfFile::from_bytes(asdf_bytes(tree, &[raw_block(&dq), raw_block(&[0, 1, 5])])).unwrap();
        let p = AsdfImage::load_array_int(&file, "dq").unwrap().unwrap();
        assert_eq!(p.bits[[0, 0]], 0x8000_0001);
        assert_eq!(p.bits[[0, 1]], 2);
        let m = AsdfImage::load_array_int(&file, "mask").unwrap().unwrap();
        assert!(!m.signed);
        assert_eq!(m.bits.as_slice().unwrap(), &[0, 1, 1]);
    }

    #[test]
    fn load_array_int_inline_source_casts_values() {
        let tree = "dq: !core/ndarray-1.0.0\n  data: [[0, 3], [1, 0]]\n  datatype: uint32\n";
        let file = AsdfFile::from_bytes(asdf_bytes(tree, &[])).unwrap();
        let p = AsdfImage::load_array_int(&file, "dq").unwrap().unwrap();
        assert_eq!(p.bits.as_slice().unwrap(), &[0, 3, 1, 0]);
    }

    #[test]
    fn load_array_int_inline_keeps_low_bits_above_two_to_the_24() {
        let tree = "dq: !core/ndarray-1.0.0\n  data: [[2147483649, 16777217], [4294967295, 1]]\n  datatype: uint32\nsdq: !core/ndarray-1.0.0\n  data: [[-2147483647, 16777217]]\n  datatype: int32\n";
        let file = AsdfFile::from_bytes(asdf_bytes(tree, &[])).unwrap();
        let p = AsdfImage::load_array_int(&file, "dq").unwrap().unwrap();
        assert_eq!(p.bits.as_slice().unwrap(), &[0x8000_0001, 16_777_217, u32::MAX, 1]);
        assert_eq!(p.value_at(0, 0), 2147483649);
        let s = AsdfImage::load_array_int(&file, "sdq").unwrap().unwrap();
        assert!(s.signed);
        assert_eq!(s.value_at(0, 0), -2147483647);
        assert_eq!(s.value_at(0, 1), 16_777_217);
    }

    #[test]
    fn bitpix_for_dtype_table() {
        assert_eq!(bitpix_for_dtype(&DType::Int8), 8);
        assert_eq!(bitpix_for_dtype(&DType::UInt8), 8);
        assert_eq!(bitpix_for_dtype(&DType::Bool8), 8);
        assert_eq!(bitpix_for_dtype(&DType::Int16), 16);
        assert_eq!(bitpix_for_dtype(&DType::UInt16), 16);
        assert_eq!(bitpix_for_dtype(&DType::Int32), 32);
        assert_eq!(bitpix_for_dtype(&DType::UInt32), 32);
        assert_eq!(bitpix_for_dtype(&DType::Int64), 64);
        assert_eq!(bitpix_for_dtype(&DType::UInt64), 64);
        assert_eq!(bitpix_for_dtype(&DType::Float16), -32);
        assert_eq!(bitpix_for_dtype(&DType::Float32), -32);
        assert_eq!(bitpix_for_dtype(&DType::Float64), -64);
        assert_eq!(bitpix_for_dtype(&DType::Complex64), 0);
        assert_eq!(bitpix_for_dtype(&DType::Complex128), 0);
    }

    const FLOAT16_TREE: &str = "f16_le: !core/ndarray-1.0.0\n  source: 0\n  datatype: float16\n  byteorder: little\n  shape: [2, 3]\nf16_be: !core/ndarray-1.0.0\n  source: 1\n  datatype: float16\n  byteorder: big\n  shape: [2, 3]\nf16_special: !core/ndarray-1.0.0\n  source: 2\n  datatype: '<f2'\n  shape: [2, 4]\nroman:\n  var_rnoise: !core/ndarray-1.0.0\n    source: 0\n    datatype: float16\n    byteorder: little\n    shape: [2, 3]\n  var_flat: !core/ndarray-1.0.0\n    source: 1\n    datatype: float16\n    byteorder: big\n    shape: [2, 3]\n";

    const F16_PLANE_BITS: [u16; 6] = [0x3C00, 0x3092, 0xC000, 0x7BFF, 0x3555, 0x0400];
    const F16_PLANE_VALUES: [f32; 6] = [1.0, 0.142822265625, -2.0, 65504.0, 0.333251953125, 6.103515625e-5];
    const F16_SPECIAL_BITS: [u16; 8] = [0x7C00, 0xFC00, 0x7E00, 0x7BFF, 0x0400, 0x0001, 0x8000, 0x3555];

    fn float16_file() -> AsdfFile {
        let le: Vec<u8> = F16_PLANE_BITS.iter().flat_map(|b| b.to_le_bytes()).collect();
        let be: Vec<u8> = F16_PLANE_BITS.iter().flat_map(|b| b.to_be_bytes()).collect();
        let special: Vec<u8> = F16_SPECIAL_BITS.iter().flat_map(|b| b.to_le_bytes()).collect();
        AsdfFile::from_bytes(asdf_bytes(FLOAT16_TREE, &[raw_block(&le), raw_block(&be), raw_block(&special)])).unwrap()
    }

    #[test]
    fn float16_blocks_decode_to_f32_in_both_byte_orders() {
        let file = float16_file();
        for key in ["f16_le", "f16_be", "roman.var_rnoise", "roman.var_flat"] {
            let plane = AsdfImage::load_array(&file, key).unwrap_or_else(|e| panic!("{key}: {e}"));
            assert_eq!((plane.height, plane.width, plane.channels), (2, 3, 1), "{key}");
            assert_eq!(plane.data, F16_PLANE_VALUES, "{key}");
            assert!(AsdfImage::load_array_int(&file, key).unwrap().is_none(), "{key} is a float plane, not an integer plane");
        }
        assert_eq!(AsdfImage::load_array(&file, "f16_le").unwrap().data[1], 0.142822265625, "1/7 rounded to binary16");

        let special = AsdfImage::load_array(&file, "f16_special").unwrap().data;
        assert_eq!(special.len(), 8);
        assert_eq!((special[0], special[1]), (f32::INFINITY, f32::NEG_INFINITY));
        assert!(special[2].is_nan());
        assert_eq!(&special[3..6], &[65504.0, 6.103515625e-5, 5.960464477539063e-8]);
        assert!(special[6] == 0.0 && special[6].is_sign_negative(), "{}", special[6]);
        assert_eq!(special[7], 0.333251953125);

        for key in ["f16_le", "f16_be", "f16_special"] {
            let node = AsdfImage::node_at(&file.tree, key).unwrap();
            let (shape, values) = AsdfImage::float_values(&file, node).unwrap_or_else(|| panic!("{key}: float_values"));
            let widened: Vec<f64> = AsdfImage::load_array(&file, key).unwrap().data.iter().map(|&v| f64::from(v)).collect();
            assert_eq!(shape.iter().product::<usize>(), values.len(), "{key}");
            for (i, (got, expected)) in values.iter().zip(&widened).enumerate() {
                assert!(got == expected || (got.is_nan() && expected.is_nan()), "{key}[{i}]: {got} vs {expected}");
                assert_eq!(got.is_sign_negative(), expected.is_sign_negative(), "{key}[{i}] sign");
            }
        }

        let listed: Vec<(String, i64, DType)> = list_arrays(&file).into_iter().map(|a| (a.key, a.bitpix, a.dtype)).collect();
        let expected: Vec<(String, i64, DType)> = ["f16_le", "f16_be", "f16_special", "roman.var_rnoise", "roman.var_flat"]
            .iter()
            .map(|k| (k.to_string(), -32, DType::Float16))
            .collect();
        assert_eq!(listed, expected);
    }

    #[test]
    fn array_exists_checks_dotted_keys() {
        let file = multi_file();
        assert!(AsdfImage::array_exists(&file.tree, "dq"));
        assert!(AsdfImage::array_exists(&file.tree, "roman.dq"));
        assert!(AsdfImage::array_exists(&file.tree, "wave"));
        assert!(!AsdfImage::array_exists(&file.tree, "roman.err"));
        assert!(!AsdfImage::array_exists(&file.tree, "meta"));
        assert!(!AsdfImage::array_exists(&file.tree, "nothing"));
    }

    #[test]
    fn to_f32_pixels_parallel_matches_sequential() {
        let n = 100_000usize;
        let mut raw = Vec::with_capacity(n * 4);
        for i in 0..n {
            raw.extend_from_slice(&(i as f32).to_le_bytes());
        }
        let meta = NdArrayMeta {
            source: ArraySource::Block(0),
            shape: vec![n],
            streamed_first_dim: false,
            dtype: DType::Float32,
            byteorder: ByteOrder::Little,
            offset: 0,
            strides: None,
        };
        let px = AsdfImage::to_f32_pixels(&raw, &meta);
        assert_eq!(px.len(), n);
        assert_eq!(px[0], 0.0);
        assert_eq!(px[1], 1.0);
        assert_eq!(px[n - 1], (n - 1) as f32);
        let sum: f64 = px.iter().map(|&v| v as f64).sum();
        let expected: f64 = (0..n).map(|i| i as f64).sum();
        assert_eq!(sum, expected);
    }

    fn science_value(i: usize) -> f32 {
        (i % 1000) as f32 * 0.5 + 0.25
    }

    fn error_value(i: usize) -> f32 {
        (i % 17) as f32 * 0.125
    }

    #[test]
    fn multi_array_telescope_file_loads_the_science_array_and_its_metadata() {
        let (h, w) = (256usize, 256usize);
        let n = h * w;
        let tree = format!(
            "meta:\n  telescope: JWST\n  instrument: {{name: NIRCAM, detector: NRCALONG}}\n  exposure: {{exposure_time: 1288.4}}\nerr: !core/ndarray-1.0.0\n  source: 0\n  datatype: float32\n  byteorder: little\n  shape: [{h}, {w}]\ndata: !core/ndarray-1.0.0\n  source: 1\n  datatype: float32\n  byteorder: big\n  shape: [{h}, {w}]\ndq: !core/ndarray-1.0.0\n  source: 2\n  datatype: uint32\n  byteorder: little\n  shape: [{h}, {w}]\n"
        );
        let err: Vec<u8> = (0..n).flat_map(|i| error_value(i).to_le_bytes()).collect();
        let sci: Vec<u8> = (0..n).flat_map(|i| science_value(i).to_be_bytes()).collect();
        let dq: Vec<u8> = (0..n as u32).flat_map(|i| (i % 3).to_le_bytes()).collect();
        let file = AsdfFile::from_bytes(asdf_bytes(&tree, &[raw_block(&err), raw_block(&sci), raw_block(&dq)])).unwrap();

        let keys: Vec<String> = list_arrays(&file).into_iter().map(|a| a.key).collect();
        assert_eq!(keys, vec!["err", "data", "dq"]);

        let img = AsdfImage::from_file(&file).unwrap();
        assert_eq!((img.height, img.width, img.channels), (h, w, 1));
        assert_eq!(img.metadata.get("ASDF_DATA_KEY").map(String::as_str), Some("data"));
        assert_eq!(img.metadata.get("meta.telescope").map(String::as_str), Some("JWST"));
        assert_eq!(img.metadata.get("meta.instrument.name").map(String::as_str), Some("NIRCAM"));
        assert_eq!(img.metadata.get("meta.exposure.exposure_time").map(String::as_str), Some("1288.4"));
        let expected: f64 = (0..n).map(|i| science_value(i) as f64).sum();
        assert_eq!(img.data.iter().map(|&v| v as f64).sum::<f64>(), expected);
        for i in [0, 1, w, n / 2 + 7, n - 1] {
            assert_eq!(img.data[i], science_value(i), "pixel {i}");
        }

        let e = AsdfImage::load_array(&file, "err").unwrap();
        let expected_err: f64 = (0..n).map(|i| error_value(i) as f64).sum();
        assert_eq!(e.data.iter().map(|&v| v as f64).sum::<f64>(), expected_err);
        let q = AsdfImage::load_array_int(&file, "dq").unwrap().unwrap();
        assert_eq!(q.bits[[h - 1, w - 1]], ((n - 1) % 3) as u32);
    }

    #[test]
    fn large_uncompressed_file_opened_from_disk_decodes_every_pixel_in_place() {
        let (h, w) = (1536usize, 2048usize);
        let value = |r: usize, c: usize| ((r * 7 + c * 13) % 4096) as f32 / 4096.0;
        let mut raw = Vec::with_capacity(h * w * 4);
        for r in 0..h {
            for c in 0..w {
                raw.extend_from_slice(&value(r, c).to_le_bytes());
            }
        }
        let tree = format!("data: !core/ndarray-1.0.0\n  source: 0\n  datatype: float32\n  byteorder: little\n  shape: [{h}, {w}]\n");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("large_uncompressed.asdf");
        std::fs::write(&path, asdf_bytes(&tree, &[raw_block(&raw)])).unwrap();
        drop(raw);

        let file = AsdfFile::open(&path).unwrap();
        let img = AsdfImage::from_file(&file).unwrap();
        assert_eq!((img.height, img.width, img.channels), (h, w, 1));
        assert_eq!(img.data.len(), h * w);
        let expected: f64 = (0..h).flat_map(|r| (0..w).map(move |c| (r, c))).map(|(r, c)| value(r, c) as f64).sum();
        assert_eq!(img.data.iter().map(|&v| v as f64).sum::<f64>(), expected);
        for (r, c) in [(0, 0), (0, w - 1), (h - 1, 0), (h / 2, w / 3), (h - 1, w - 1)] {
            assert_eq!(img.data[r * w + c], value(r, c), "pixel ({r},{c})");
        }
    }

    #[test]
    fn a_distorted_gwcs_resolves_to_a_fitted_tan_sip() {
        let file = AsdfFile::from_bytes(test_fixtures::nircam_gwcs_with_inline_data()).unwrap();
        let img = AsdfImage::from_file(&file).unwrap();
        assert_eq!((img.width, img.height), (4, 4));
        let AsdfWcs::Gwcs { fit, key, .. } = &img.wcs else {
            panic!("a polynomial distortion chain is fitted, not refused: {:?}", img.wcs);
        };
        assert_eq!(key, "wcs");
        assert_eq!((fit.a_order, fit.ap_order), (5, Some(5)));
        assert_eq!(fit.crpix, [1024.5, 1024.5]);
        assert!(((fit.max_err_px - 9.220195712301538e-9) / 9.220195712301538e-9).abs() <= 0.1, "max_err_px {} vs gwcs 1.0.3 9.2202e-9", fit.max_err_px);
        let inv = fit.inv_err_px.expect("inverse fitted");
        assert!(((inv - 3.593143551386226e-4) / 3.593143551386226e-4).abs() <= 1e-4, "inv_err_px {inv} vs gwcs 1.0.3 3.5931e-4");
    }

    #[test]
    fn a_second_header_request_of_a_file_reuses_its_sip_fit_instead_of_fitting_again() {
        use crate::infra::asdf::asdf_bridge::{asdf_plane_header, ASDF_WCS_NOTE_CARD};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nircam_gwcs.asdf");
        std::fs::write(&path, test_fixtures::nircam_gwcs_with_inline_data()).unwrap();
        let entries_of_file = || {
            WCS_CACHE.lock().unwrap_or_else(|e| e.into_inner()).iter().filter(|(key, _)| key.0.path == path).count()
        };

        let first = asdf_plane_header(&path, None).unwrap();
        assert_eq!(first.get("A_ORDER"), Some("5"), "the first header request did not fit TAN-SIP");
        assert_eq!(entries_of_file(), 1, "the fit of the first header request was not kept");
        let held = "held in the fit cache";
        for (key, wcs) in WCS_CACHE.lock().unwrap_or_else(|e| e.into_inner()).iter_mut() {
            if key.0.path == path {
                *wcs = AsdfWcs::None(Some(held.to_string()));
            }
        }

        let second = asdf_plane_header(&path, None).unwrap();
        assert_eq!(second.get(ASDF_WCS_NOTE_CARD), Some(held), "the second header request fitted the gWCS again");
        assert_eq!(second.get("A_ORDER"), None);
        assert_eq!(entries_of_file(), 1);
    }

    const ROMAN_SIDECAR_WITH_TABULAR: &str = "roman:
  wcs_l2: !<tag:stsci.edu:gwcs/wcs-1.4.0>
    name: ''
    steps:
    - !<tag:stsci.edu:gwcs/step-1.3.0>
      frame: !<tag:stsci.edu:gwcs/frame2d-1.2.0>
        axes_names: [x, y]
        axes_order: [0, 1]
        axis_physical_types: ['custom:x', 'custom:y']
        name: detector
        unit: [!unit/unit-1.0.0 pixel, !unit/unit-1.0.0 pixel]
      transform: !transform/concatenate-1.4.0
        forward:
        - !transform/tabular-1.2.0 {inputs: [x], outputs: [y]}
        - !transform/identity-1.2.0 {inputs: [x0], n_dims: 1, outputs: [x0]}
        inputs: [x0, x1]
        outputs: [y0, y1]
    - !<tag:stsci.edu:gwcs/step-1.3.0>
      frame: !<tag:stsci.edu:gwcs/celestial_frame-1.2.0>
        axes_names: [lon, lat]
        axes_order: [0, 1]
        axis_physical_types: [pos.eq.ra, pos.eq.dec]
        name: world
        reference_frame: !<tag:astropy.org:astropy/coordinates/frames/icrs-1.1.0>
          frame_attributes: {}
        unit: [!unit/unit-1.0.0 deg, !unit/unit-1.0.0 deg]
      transform: null
";

    #[test]
    fn an_unsupported_gwcs_that_only_the_evaluator_finds_keeps_its_reason() {
        use crate::core::astrometry::gwcs::test_support::real_syntax;
        let file = AsdfFile::from_bytes(real_syntax(ROMAN_SIDECAR_WITH_TABULAR).into_bytes()).unwrap();
        let img = AsdfImage::from_file(&file).unwrap();
        let AsdfWcs::None(reason) = &img.wcs else {
            panic!("a tabular step cannot be fitted: {:?}", img.wcs);
        };
        let reason = reason.as_deref().expect("the evaluator's refusal is kept when the TAN converter has no opinion");
        assert!(reason.contains("'tabular'") && reason.contains("is not supported by the evaluator"), "{reason}");
    }
}

#[cfg(test)]
pub(crate) mod test_fixtures {
    use crate::core::astrometry::gwcs::test_support::fixtures_dir;

    pub(crate) fn nircam_gwcs_with_inline_data() -> Vec<u8> {
        let bytes = std::fs::read(fixtures_dir().join("wcs_jwst_nircam_cal300.asdf")).unwrap();
        let end = bytes.windows(4).position(|w| w == b"\n...").expect("YAML document end") + 1;
        let data = b"data: !core/ndarray-1.0.0\n  data: [[1, 2, 3, 4], [5, 6, 7, 8], [9, 10, 11, 12], [13, 14, 15, 16]]\n  datatype: float32\n";
        [&bytes[..end], data, &bytes[end..]].concat()
    }
}
