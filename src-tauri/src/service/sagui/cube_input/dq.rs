use std::collections::BTreeMap;
use ndarray::Array2;
use serde_json::json;
use crate::core::cubeprep::cube::{dq_table_of, Cube, CubePlane};
use crate::core::imaging::dq_flags::{bits_present, DqTable};
use crate::service::sagui::types::PlaneDqFlags;

fn all_finite(cube: &Cube) -> Vec<bool> {
    let (height, width) = cube.dims();
    (0..height * width).map(|i| cube.planes.iter().all(|p| p[(i / width, i % width)].is_finite())).collect()
}

pub(in crate::service::sagui) fn plane_dq_table(cube: &Cube, plane: &CubePlane) -> DqTable {
    dq_table_of(plane).or_else(|| DqTable::select(&cube.header))
}

fn flag_name(table: DqTable, bit: u32) -> String {
    table.decode(bit).into_iter().next().unwrap_or_default()
}

fn flagged_finite(plane: &Array2<u32>, finite: &[bool], bits: u32, table: DqTable) -> Vec<(String, u32, usize)> {
    let present = bits_present(plane) & bits;
    (0..32).map(|n| 1u32 << n).filter(|bit| present & bit != 0).filter_map(|bit| {
        let count = plane.iter().enumerate().filter(|(i, &value)| finite[*i] && value & bit != 0).count();
        (count > 0).then(|| (flag_name(table, bit), bit, count))
    }).collect()
}

fn flagged_finite_counts(plane: &Array2<u32>, finite: &[bool], bits: u32, table: DqTable) -> BTreeMap<String, usize> {
    flagged_finite(plane, finite, bits, table).into_iter().map(|(name, _, count)| (name, count)).collect()
}

pub const SAGUI_DEFAULT_DQ_MASK: u32 = 1;
pub(in crate::service::sagui) const DQ_TABLE_KEYS: [&str; 4] = ["jwst", "roman", "hst", "unknown"];
pub(in crate::service::sagui) const DQ_TABLE_KEY_ERROR: &str = "dq_exclude_by_table accepts only the DQ tables jwst, roman, hst and unknown";

pub(in crate::service::sagui) fn dq_table_key(table: DqTable) -> &'static str {
    match table {
        DqTable::Unknown => "unknown",
        named => named.label(),
    }
}

pub(in crate::service::sagui) fn valid_dq_table_keys(by_table: &BTreeMap<String, u32>) -> bool {
    by_table.keys().all(|key| DQ_TABLE_KEYS.contains(&key.as_str()))
}

pub(in crate::service::sagui) fn plane_masks(cube: &Cube, bits: u32, by_table: &BTreeMap<String, u32>) -> Vec<u32> {
    cube.filters.iter().map(|filter| by_table.get(dq_table_key(plane_dq_table(cube, filter))).copied().unwrap_or(bits)).collect()
}

fn removed_finite(plane: &Array2<u32>, finite: &[bool], mask: u32) -> usize {
    plane.iter().enumerate().filter(|(i, &value)| finite[*i] && value & mask != 0).count()
}

pub(in crate::service::sagui) fn dq_flag_counts(cube: &Cube) -> Vec<PlaneDqFlags> {
    let Some(dq) = &cube.dq else { return Vec::new() };
    let finite = all_finite(cube);
    dq.planes.iter().zip(&cube.filters).map(|(plane, filter)| {
        let table = plane_dq_table(cube, filter);
        let flagged = flagged_finite(plane, &finite, u32::MAX, table);
        PlaneDqFlags {
            filter: filter.filter.clone(),
            table: table.label(),
            flagged_finite: flagged.iter().map(|(name, _, count)| (name.clone(), *count)).collect(),
            flag_bits: flagged.into_iter().map(|(name, bit, _)| (name, bit)).collect(),
            mask: SAGUI_DEFAULT_DQ_MASK,
            removed_by_mask: removed_finite(plane, &finite, SAGUI_DEFAULT_DQ_MASK),
        }
    }).collect()
}

pub(in crate::service::sagui) fn apply_dq_policy(cube: &Cube, flags: &mut [PlaneDqFlags], masks: &[u32]) {
    let Some(dq) = &cube.dq else { return };
    let finite = all_finite(cube);
    for ((entry, plane), &mask) in flags.iter_mut().zip(&dq.planes).zip(masks) {
        entry.mask = mask;
        entry.removed_by_mask = removed_finite(plane, &finite, mask);
    }
}

pub(in crate::service::sagui) fn dq_exclusion_report(cube: &Cube, bits: u32, eligible: &[bool]) -> (serde_json::Value, Vec<String>) {
    dq_exclusion_report_by_table(cube, bits, &BTreeMap::new(), eligible)
}

pub(in crate::service::sagui) fn dq_exclusion_report_by_table(cube: &Cube, bits: u32, by_table: &BTreeMap<String, u32>, eligible: &[bool]) -> (serde_json::Value, Vec<String>) {
    let finite = all_finite(cube);
    let finite_pixels = finite.iter().filter(|&&f| f).count();
    let available = eligible.iter().filter(|&&valid| valid).count();
    let masks = plane_masks(cube, bits, by_table);
    let mut warnings = Vec::new();
    let planes: Vec<serde_json::Value> = cube.dq.as_ref().map(|dq| dq.planes.iter().zip(&cube.filters).zip(&masks).map(|((plane, filter), &mask)| {
        let table = plane_dq_table(cube, filter);
        let removed = removed_finite(plane, &finite, mask);
        let flags = flagged_finite_counts(plane, &finite, mask, table);
        if removed > 0 {
            let detail = flags.iter().map(|(name, count)| format!("{name} {count}")).collect::<Vec<_>>().join(", ");
            warnings.push(format!("{}: DQ policy 0x{mask:08x} removes {removed} finite pixel{} ({detail})", filter.filter, if removed == 1 { "" } else { "s" }));
        }
        let mut entry = json!({ "filter": filter.filter, "table": table.label(), "removed_pixels": removed, "flags": flags });
        if !by_table.is_empty() { entry["mask"] = json!(mask); }
        entry
    }).collect()).unwrap_or_default();
    let mut report = json!({ "bits": bits, "finite_pixels": finite_pixels, "excluded_pixels": finite_pixels - available, "planes": planes });
    if !by_table.is_empty() { report["bits_by_table"] = json!(by_table); }
    (report, warnings)
}

pub(in crate::service::sagui) fn eligible(cube: &Cube, bits: u32) -> Vec<bool> {
    eligible_by_plane(cube, &vec![bits; cube.planes.len()])
}

pub(in crate::service::sagui) fn eligible_by_plane(cube: &Cube, masks: &[u32]) -> Vec<bool> {
    let (height, width) = cube.dims();
    (0..height * width).map(|i| cube.planes.iter().all(|p| p[(i / width, i % width)].is_finite()) && cube.dq.as_ref().is_none_or(|dq| dq.planes.iter().zip(masks).all(|(p, &mask)| p[(i / width, i % width)] & mask == 0))).collect()
}
