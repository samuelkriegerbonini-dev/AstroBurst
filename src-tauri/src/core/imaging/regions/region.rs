use ndarray::Array2;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::core::astrometry::celestial::north::{north_turn_deg, turned_by};
use crate::core::astrometry::frames::{fk5_j2000_to_icrs, icrs_to_fk5_j2000};
use crate::core::astrometry::wcs::WcsTransform;
use crate::core::imaging::stats::{finite_slice_stats, is_padding, zero_decision_for_plane, ZeroDecision, ZeroOutcome, ZeroRule};
use crate::math::{exact_mad_mut, exact_median_mut, sigma_clipped_stats};
use crate::types::constants::MAD_TO_SIGMA;
use crate::types::header::HduHeader;

pub const DS9_PIXEL_OFFSET: f64 = 1.0;
pub const PAR_BBOX_PIXELS: usize = 262_144;
pub const MAX_RADIAL_RADIUS: f64 = 4096.0;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "shape", rename_all = "lowercase")]
pub enum RegionShape {
    Circle {
        x: f64,
        y: f64,
        r: f64,
    },
    Ellipse {
        x: f64,
        y: f64,
        rx: f64,
        ry: f64,
        #[serde(default)]
        angle: f64,
    },
    Box {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        #[serde(default)]
        angle: f64,
    },
    Annulus {
        x: f64,
        y: f64,
        r_inner: f64,
        r_outer: f64,
    },
    Polygon {
        points: Vec<[f64; 2]>,
    },
    Line {
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
    },
    Point {
        x: f64,
        y: f64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct PixelBounds {
    pub x0: i64,
    pub y0: i64,
    pub x1: i64,
    pub y1: i64,
}

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum RegionError {
    #[error("invalid region: {0}")]
    Invalid(String),
    #[error("{shape} region contains no finite pixels")]
    Empty { shape: &'static str },
    #[error("{shape} region contains only padding (exact 0) and non-finite pixels")]
    OnlyPadding { shape: &'static str },
    #[error("{shape} region has no pixels left after exclusion (DQ or exclude regions)")]
    AllExcluded { shape: &'static str },
    #[error("sky region requires a WCS on the image, but none is present")]
    WcsRequired,
    #[error("region does not project onto the image")]
    OffImage,
    #[error("every pixel of the {shape} has an ERR that is not a finite positive number")]
    NoUsableError { shape: &'static str },
    #[error("unsupported coordinate system '{0}'")]
    UnsupportedSystem(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct MaskedValues {
    pub values: Vec<f32>,
    pub errors: Vec<f32>,
    pub n_inside: u64,
    pub n_nan: u64,
    pub n_excluded: u64,
    pub n_padding: u64,
    pub n_no_err: u64,
    pub clipped: bool,
}

impl MaskedValues {
    pub fn without_padding(self) -> Self {
        let paired = self.errors.len() == self.values.len();
        let mut values = Vec::with_capacity(self.values.len());
        let mut errors = Vec::with_capacity(if paired { self.errors.len() } else { 0 });
        for (i, &v) in self.values.iter().enumerate() {
            if is_padding(v) {
                continue;
            }
            values.push(v);
            if paired {
                errors.push(self.errors[i]);
            }
        }
        let n_padding = self.n_padding + (self.values.len() - values.len()) as u64;
        MaskedValues { values, errors, n_padding, ..self }
    }

    pub fn without_zero_padding(self, applied: ZeroRule) -> Self {
        if applied == ZeroRule::Padding {
            self.without_padding()
        } else {
            self
        }
    }

    pub fn without_unusable_errors(self) -> Self {
        if self.errors.len() != self.values.len() || self.errors.is_empty() {
            return self;
        }
        let mut values = Vec::with_capacity(self.values.len());
        let mut errors = Vec::with_capacity(self.errors.len());
        for (&v, &e) in self.values.iter().zip(&self.errors) {
            if e.is_finite() && e > 0.0 {
                values.push(v);
                errors.push(e);
            }
        }
        let n_no_err = self.n_no_err + (self.values.len() - values.len()) as u64;
        MaskedValues { values, errors, n_no_err, ..self }
    }
}

fn snap_unit(v: f64) -> f64 {
    if v.abs() < 1e-12 {
        0.0
    } else if (v.abs() - 1.0).abs() < 1e-12 {
        v.signum()
    } else {
        v
    }
}

fn sin_cos_deg(angle_deg: f64) -> (f64, f64) {
    let (s, c) = angle_deg.to_radians().sin_cos();
    (snap_unit(s), snap_unit(c))
}

fn rot_local_to_index(u: f64, v: f64, angle_deg: f64) -> (f64, f64) {
    let (s, c) = sin_cos_deg(angle_deg);
    (u * c - v * s, u * s + v * c)
}

fn rot_index_to_local(dx: f64, dy: f64, angle_deg: f64) -> (f64, f64) {
    let (s, c) = sin_cos_deg(angle_deg);
    (dx * c + dy * s, -dx * s + dy * c)
}

fn extent_bounds(xmin: f64, ymin: f64, xmax: f64, ymax: f64) -> PixelBounds {
    PixelBounds {
        x0: xmin.floor() as i64,
        y0: ymin.floor() as i64,
        x1: xmax.ceil() as i64,
        y1: ymax.ceil() as i64,
    }
}

fn point_extent(points: impl Iterator<Item = (f64, f64)>) -> (f64, f64, f64, f64) {
    let mut xmin = f64::INFINITY;
    let mut ymin = f64::INFINITY;
    let mut xmax = f64::NEG_INFINITY;
    let mut ymax = f64::NEG_INFINITY;
    for (x, y) in points {
        xmin = xmin.min(x);
        ymin = ymin.min(y);
        xmax = xmax.max(x);
        ymax = ymax.max(y);
    }
    (xmin, ymin, xmax, ymax)
}

fn require_finite(name: &str, v: f64) -> Result<(), RegionError> {
    if v.is_finite() {
        Ok(())
    } else {
        Err(RegionError::Invalid(format!("{name} must be finite")))
    }
}

fn require_positive(name: &str, v: f64) -> Result<(), RegionError> {
    require_finite(name, v)?;
    if v > 0.0 {
        Ok(())
    } else {
        Err(RegionError::Invalid(format!("{name} must be > 0, got {v}")))
    }
}

fn nearest_pixel(x: f64, y: f64) -> (i64, i64) {
    (x.round() as i64, y.round() as i64)
}

fn clip_segment(from: (f64, f64), to: (f64, f64), lo: (f64, f64), hi: (f64, f64)) -> Option<(f64, f64)> {
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    let mut t0 = 0.0f64;
    let mut t1 = 1.0f64;
    for (p, q) in [(-dx, from.0 - lo.0), (dx, hi.0 - from.0), (-dy, from.1 - lo.1), (dy, hi.1 - from.1)] {
        if p == 0.0 {
            if q < 0.0 {
                return None;
            }
        } else if p < 0.0 {
            t0 = t0.max(q / p);
        } else {
            t1 = t1.min(q / p);
        }
    }
    (t0 <= t1).then_some((t0, t1))
}

fn clipped_sample_indices(t0: f64, t1: f64, steps: f64, rows: usize, cols: usize) -> std::ops::RangeInclusive<u64> {
    if steps <= 0.0 {
        return 0..=0;
    }
    let first = ((t0 * steps).ceil() - 1.0).max(0.0) as u64;
    let last = ((t1 * steps).floor() + 1.0).min(steps) as u64;
    let cap = 4 * (rows as u64 + cols as u64) + 8;
    first..=last.min(first.saturating_add(cap))
}

fn line_pixels(x1: f64, y1: f64, x2: f64, y2: f64, rows: usize, cols: usize) -> Vec<(i64, i64)> {
    let length = (x2 - x1).hypot(y2 - y1);
    if !length.is_finite() || rows == 0 || cols == 0 {
        return Vec::new();
    }
    let lo = (-0.5, -0.5);
    let hi = (cols as f64 - 0.5, rows as f64 - 0.5);
    let Some((t0, t1)) = clip_segment((x1, y1), (x2, y2), lo, hi) else {
        return Vec::new();
    };
    let steps = length.ceil();
    let mut pixels = Vec::new();
    let mut last: Option<(i64, i64)> = None;
    for i in clipped_sample_indices(t0, t1, steps, rows, cols) {
        let t = if steps > 0.0 { i as f64 / steps } else { 0.0 };
        let p = nearest_pixel(x1 + (x2 - x1) * t, y1 + (y2 - y1) * t);
        if last != Some(p) {
            pixels.push(p);
            last = Some(p);
        }
    }
    pixels
}

struct RowScan {
    values: Vec<f32>,
    errors: Vec<f32>,
    n_inside: u64,
    n_nan: u64,
    n_excluded: u64,
}

impl RowScan {
    fn empty() -> Self {
        Self { values: Vec::new(), errors: Vec::new(), n_inside: 0, n_nan: 0, n_excluded: 0 }
    }

    fn take(&mut self, v: f32, err: Option<f32>, excluded: bool) {
        self.n_inside += 1;
        if excluded {
            self.n_excluded += 1;
        } else if !v.is_finite() {
            self.n_nan += 1;
        } else {
            self.values.push(v);
            if let Some(e) = err {
                self.errors.push(e);
            }
        }
    }

    fn merge(mut self, other: RowScan) -> Self {
        self.values.extend(other.values);
        self.errors.extend(other.errors);
        self.n_inside += other.n_inside;
        self.n_nan += other.n_nan;
        self.n_excluded += other.n_excluded;
        self
    }
}

fn sample_pixels(
    arr: &Array2<f32>,
    err: Option<&Array2<f32>>,
    excluded: Option<&Array2<u8>>,
    pixels: impl Iterator<Item = (i64, i64)>,
) -> RowScan {
    let (rows, cols) = arr.dim();
    let mut scan = RowScan::empty();
    for (px, py) in pixels {
        if px < 0 || py < 0 || px >= cols as i64 || py >= rows as i64 {
            continue;
        }
        let (ux, uy) = (px as usize, py as usize);
        let ex = excluded.is_some_and(|m| m[[uy, ux]] != 0);
        scan.take(arr[[uy, ux]], err.map(|e| e[[uy, ux]]), ex);
    }
    scan
}

impl RegionShape {
    pub fn kind(&self) -> &'static str {
        match self {
            RegionShape::Circle { .. } => "circle",
            RegionShape::Ellipse { .. } => "ellipse",
            RegionShape::Box { .. } => "box",
            RegionShape::Annulus { .. } => "annulus",
            RegionShape::Polygon { .. } => "polygon",
            RegionShape::Line { .. } => "line",
            RegionShape::Point { .. } => "point",
        }
    }

    pub fn validate(&self) -> Result<(), RegionError> {
        match self {
            RegionShape::Circle { x, y, r } => {
                require_finite("x", *x)?;
                require_finite("y", *y)?;
                require_positive("r", *r)
            }
            RegionShape::Ellipse { x, y, rx, ry, angle } => {
                require_finite("x", *x)?;
                require_finite("y", *y)?;
                require_positive("rx", *rx)?;
                require_positive("ry", *ry)?;
                require_finite("angle", *angle)
            }
            RegionShape::Box { x, y, width, height, angle } => {
                require_finite("x", *x)?;
                require_finite("y", *y)?;
                require_positive("width", *width)?;
                require_positive("height", *height)?;
                require_finite("angle", *angle)
            }
            RegionShape::Annulus { x, y, r_inner, r_outer } => {
                require_finite("x", *x)?;
                require_finite("y", *y)?;
                require_finite("r_inner", *r_inner)?;
                require_positive("r_outer", *r_outer)?;
                if *r_inner < 0.0 {
                    return Err(RegionError::Invalid(format!("r_inner must be >= 0, got {r_inner}")));
                }
                if r_inner >= r_outer {
                    return Err(RegionError::Invalid(format!(
                        "r_inner ({r_inner}) must be smaller than r_outer ({r_outer})"
                    )));
                }
                Ok(())
            }
            RegionShape::Polygon { points } => {
                if points.len() < 3 {
                    return Err(RegionError::Invalid(format!(
                        "polygon needs at least 3 points, got {}",
                        points.len()
                    )));
                }
                for p in points {
                    require_finite("polygon vertex", p[0])?;
                    require_finite("polygon vertex", p[1])?;
                }
                Ok(())
            }
            RegionShape::Line { x1, y1, x2, y2 } => {
                require_finite("x1", *x1)?;
                require_finite("y1", *y1)?;
                require_finite("x2", *x2)?;
                require_finite("y2", *y2)
            }
            RegionShape::Point { x, y } => {
                require_finite("x", *x)?;
                require_finite("y", *y)
            }
        }
    }

    pub fn bounds(&self) -> PixelBounds {
        match self {
            RegionShape::Circle { x, y, r } => extent_bounds(x - r, y - r, x + r, y + r),
            RegionShape::Annulus { x, y, r_outer, .. } => {
                extent_bounds(x - r_outer, y - r_outer, x + r_outer, y + r_outer)
            }
            RegionShape::Ellipse { x, y, rx, ry, angle } => {
                let (s, c) = sin_cos_deg(*angle);
                let hx = ((rx * c).powi(2) + (ry * s).powi(2)).sqrt();
                let hy = ((rx * s).powi(2) + (ry * c).powi(2)).sqrt();
                extent_bounds(x - hx, y - hy, x + hx, y + hy)
            }
            RegionShape::Box { x, y, width, height, angle } => {
                let hw = width / 2.0;
                let hh = height / 2.0;
                let corners = [(-hw, -hh), (hw, -hh), (hw, hh), (-hw, hh)].into_iter().map(|(u, v)| {
                    let (dx, dy) = rot_local_to_index(u, v, *angle);
                    (x + dx, y + dy)
                });
                let (xmin, ymin, xmax, ymax) = point_extent(corners);
                extent_bounds(xmin, ymin, xmax, ymax)
            }
            RegionShape::Polygon { points } => {
                let (xmin, ymin, xmax, ymax) = point_extent(points.iter().map(|p| (p[0], p[1])));
                extent_bounds(xmin, ymin, xmax, ymax)
            }
            RegionShape::Line { x1, y1, x2, y2 } => {
                extent_bounds(x1.min(*x2), y1.min(*y2), x1.max(*x2), y1.max(*y2))
            }
            RegionShape::Point { x, y } => extent_bounds(*x, *y, *x, *y),
        }
    }

    pub fn contains(&self, px: f64, py: f64) -> bool {
        match self {
            RegionShape::Circle { x, y, r } => {
                let dx = px - x;
                let dy = py - y;
                dx * dx + dy * dy <= r * r
            }
            RegionShape::Ellipse { x, y, rx, ry, angle } => {
                let (u, v) = rot_index_to_local(px - x, py - y, *angle);
                (u / rx).powi(2) + (v / ry).powi(2) <= 1.0
            }
            RegionShape::Box { x, y, width, height, angle } => {
                let (u, v) = rot_index_to_local(px - x, py - y, *angle);
                u.abs() <= width / 2.0 && v.abs() <= height / 2.0
            }
            RegionShape::Annulus { x, y, r_inner, r_outer } => {
                let dx = px - x;
                let dy = py - y;
                let d2 = dx * dx + dy * dy;
                r_inner * r_inner < d2 && d2 <= r_outer * r_outer
            }
            RegionShape::Polygon { points } => {
                let n = points.len();
                let mut inside = false;
                let mut j = n.wrapping_sub(1);
                for i in 0..n {
                    let (xi, yi) = (points[i][0], points[i][1]);
                    let (xj, yj) = (points[j][0], points[j][1]);
                    if (yi > py) != (yj > py) && px < (xj - xi) * (py - yi) / (yj - yi) + xi {
                        inside = !inside;
                    }
                    j = i;
                }
                inside
            }
            RegionShape::Line { .. } | RegionShape::Point { .. } => false,
        }
    }

    pub fn area(&self) -> f64 {
        match self {
            RegionShape::Circle { r, .. } => std::f64::consts::PI * r * r,
            RegionShape::Ellipse { rx, ry, .. } => std::f64::consts::PI * rx * ry,
            RegionShape::Box { width, height, .. } => width * height,
            RegionShape::Annulus { r_inner, r_outer, .. } => {
                std::f64::consts::PI * (r_outer * r_outer - r_inner * r_inner)
            }
            RegionShape::Polygon { points } => {
                let n = points.len();
                let mut acc = 0.0;
                for i in 0..n {
                    let j = (i + 1) % n;
                    acc += points[i][0] * points[j][1] - points[j][0] * points[i][1];
                }
                acc.abs() / 2.0
            }
            RegionShape::Line { .. } | RegionShape::Point { .. } => 0.0,
        }
    }

    pub fn centre(&self) -> (f64, f64) {
        match self {
            RegionShape::Circle { x, y, .. }
            | RegionShape::Ellipse { x, y, .. }
            | RegionShape::Box { x, y, .. }
            | RegionShape::Annulus { x, y, .. }
            | RegionShape::Point { x, y } => (*x, *y),
            RegionShape::Polygon { points } => {
                if points.is_empty() {
                    return (0.0, 0.0);
                }
                let n = points.len() as f64;
                let sx: f64 = points.iter().map(|p| p[0]).sum();
                let sy: f64 = points.iter().map(|p| p[1]).sum();
                (sx / n, sy / n)
            }
            RegionShape::Line { x1, y1, x2, y2 } => ((x1 + x2) / 2.0, (y1 + y2) / 2.0),
        }
    }

    pub fn translated(&self, dx: f64, dy: f64) -> RegionShape {
        match self.clone() {
            RegionShape::Circle { x, y, r } => RegionShape::Circle { x: x + dx, y: y + dy, r },
            RegionShape::Ellipse { x, y, rx, ry, angle } => {
                RegionShape::Ellipse { x: x + dx, y: y + dy, rx, ry, angle }
            }
            RegionShape::Box { x, y, width, height, angle } => {
                RegionShape::Box { x: x + dx, y: y + dy, width, height, angle }
            }
            RegionShape::Annulus { x, y, r_inner, r_outer } => {
                RegionShape::Annulus { x: x + dx, y: y + dy, r_inner, r_outer }
            }
            RegionShape::Polygon { points } => RegionShape::Polygon {
                points: points.into_iter().map(|p| [p[0] + dx, p[1] + dy]).collect(),
            },
            RegionShape::Line { x1, y1, x2, y2 } => {
                RegionShape::Line { x1: x1 + dx, y1: y1 + dy, x2: x2 + dx, y2: y2 + dy }
            }
            RegionShape::Point { x, y } => RegionShape::Point { x: x + dx, y: y + dy },
        }
    }

    pub fn to_ds9_image(&self) -> RegionShape {
        self.translated(DS9_PIXEL_OFFSET, DS9_PIXEL_OFFSET)
    }

    pub fn from_ds9_image(&self) -> RegionShape {
        self.translated(-DS9_PIXEL_OFFSET, -DS9_PIXEL_OFFSET)
    }

    fn bounds_exceed(&self, rows: usize, cols: usize) -> bool {
        let b = self.bounds();
        b.x0 < 0 || b.y0 < 0 || b.x1 >= cols as i64 || b.y1 >= rows as i64
    }

    pub fn masked_values(&self, arr: &Array2<f32>, excluded: Option<&Array2<u8>>) -> MaskedValues {
        self.masked_values_with_err(arr, None, excluded)
    }

    pub fn masked_values_with_err(
        &self,
        arr: &Array2<f32>,
        err: Option<&Array2<f32>>,
        excluded: Option<&Array2<u8>>,
    ) -> MaskedValues {
        let (rows, cols) = arr.dim();
        let err = err.filter(|e| e.dim() == arr.dim());
        let clipped = self.bounds_exceed(rows, cols);
        let scan = match self {
            RegionShape::Line { x1, y1, x2, y2 } => {
                let pixels = line_pixels(*x1, *y1, *x2, *y2, rows, cols);
                sample_pixels(arr, err, excluded, pixels.into_iter())
            }
            RegionShape::Point { x, y } => {
                sample_pixels(arr, err, excluded, std::iter::once(nearest_pixel(*x, *y)))
            }
            _ => self.scan_lattice(arr, err, excluded),
        };
        MaskedValues {
            values: scan.values,
            errors: scan.errors,
            n_inside: scan.n_inside,
            n_nan: scan.n_nan,
            n_excluded: scan.n_excluded,
            n_padding: 0,
            n_no_err: 0,
            clipped,
        }
    }

    fn scan_lattice(
        &self,
        arr: &Array2<f32>,
        err: Option<&Array2<f32>>,
        excluded: Option<&Array2<u8>>,
    ) -> RowScan {
        let (rows, cols) = arr.dim();
        let b = self.bounds();
        let x0 = b.x0.max(0);
        let y0 = b.y0.max(0);
        let x1 = b.x1.min(cols as i64 - 1);
        let y1 = b.y1.min(rows as i64 - 1);
        if x0 > x1 || y0 > y1 {
            return RowScan::empty();
        }
        let scan_row = |py: i64| {
            let mut scan = RowScan::empty();
            let uy = py as usize;
            let fy = py as f64;
            for px in x0..=x1 {
                if !self.contains(px as f64, fy) {
                    continue;
                }
                let ux = px as usize;
                let ex = excluded.is_some_and(|m| m[[uy, ux]] != 0);
                scan.take(arr[[uy, ux]], err.map(|e| e[[uy, ux]]), ex);
            }
            scan
        };
        let bbox_area = ((x1 - x0 + 1) as usize) * ((y1 - y0 + 1) as usize);
        if bbox_area > PAR_BBOX_PIXELS {
            (y0..=y1)
                .into_par_iter()
                .map(scan_row)
                .reduce(RowScan::empty, RowScan::merge)
        } else {
            (y0..=y1).map(scan_row).fold(RowScan::empty(), RowScan::merge)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ExclusionPaint {
    pub painted: u64,
    pub skipped: usize,
}

pub fn paint_exclusions(mask: &mut Array2<u8>, shapes: &[RegionShape]) -> ExclusionPaint {
    let (rows, cols) = mask.dim();
    let mut painted = 0u64;
    let mut skipped = 0usize;
    for shape in shapes {
        if shape.validate().is_err() {
            skipped += 1;
            continue;
        }
        if matches!(shape, RegionShape::Line { .. } | RegionShape::Point { .. }) {
            continue;
        }
        let b = shape.bounds();
        let x0 = b.x0.max(0);
        let y0 = b.y0.max(0);
        let x1 = b.x1.min(cols as i64 - 1);
        let y1 = b.y1.min(rows as i64 - 1);
        if x0 > x1 || y0 > y1 {
            continue;
        }
        for py in y0..=y1 {
            for px in x0..=x1 {
                if !shape.contains(px as f64, py as f64) {
                    continue;
                }
                let cell = &mut mask[[py as usize, px as usize]];
                if *cell == 0 {
                    *cell = 1;
                    painted += 1;
                }
            }
        }
    }
    ExclusionPaint { painted, skipped }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SigmaClip {
    pub sigma: f32,
    pub maxiters: usize,
}

impl Default for SigmaClip {
    fn default() -> Self {
        Self { sigma: 3.0, maxiters: 5 }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BackgroundEstimate {
    pub median: f64,
    pub sigma: f64,
    pub count: u64,
}

const NET_ERR_TERMS_ERR_PLANE: &str = "err_plane+background_level";
const NET_ERR_TERMS_BACKGROUND_SCATTER: &str = "background_scatter+background_level";

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RegionStats {
    pub count: u64,
    pub n_nan: u64,
    pub n_excluded: u64,
    pub n_padding: u64,
    pub n_no_err: u64,
    pub area: f64,
    pub bounds: PixelBounds,
    pub clipped: bool,
    pub sum: f64,
    pub mean: f64,
    pub median: f64,
    pub mad: f64,
    pub sigma: f64,
    pub std: f64,
    pub min: f64,
    pub max: f64,
    pub clipped_mean: f64,
    pub clipped_median: f64,
    pub clipped_sigma: f64,
    pub n_rejected: u64,
    pub background: Option<BackgroundEstimate>,
    pub net_sum: Option<f64>,
    pub net_err: Option<f64>,
    pub net_err_terms: Option<&'static str>,
    pub net_snr: Option<f64>,
    pub sum_err: Option<f64>,
    pub weighted_mean: Option<f64>,
    pub zero_rule: ZeroOutcome,
}

fn background_estimate(mut values: Vec<f32>) -> Option<BackgroundEstimate> {
    if values.is_empty() {
        return None;
    }
    let count = values.len() as u64;
    let median = exact_median_mut(&mut values);
    let mad = exact_mad_mut(&mut values, median as f32) as f64;
    Some(BackgroundEstimate { median, sigma: mad * MAD_TO_SIGMA, count })
}

fn net_error(background: &BackgroundEstimate, count: u64, sum_err: Option<f64>) -> Option<(f64, &'static str)> {
    let n = count as f64;
    let n_bg = background.count as f64;
    let level_variance = n * n * background.sigma * background.sigma / n_bg;
    let (pixel_variance, terms) = match sum_err {
        Some(err) => (err * err, NET_ERR_TERMS_ERR_PLANE),
        None => (n * background.sigma * background.sigma, NET_ERR_TERMS_BACKGROUND_SCATTER),
    };
    let variance = pixel_variance + level_variance;
    (variance.is_finite() && variance > 0.0).then(|| (variance.sqrt(), terms))
}

fn sample_std(values: &[f32], mean: f64) -> f64 {
    if values.len() < 2 {
        return 0.0;
    }
    let ss: f64 = values
        .iter()
        .map(|&v| {
            let d = v as f64 - mean;
            d * d
        })
        .sum();
    (ss / (values.len() - 1) as f64).sqrt()
}

pub fn region_data_stats(
    arr: &Array2<f32>,
    shape: &RegionShape,
    background: Option<&RegionShape>,
    excluded: Option<&Array2<u8>>,
    err: Option<&Array2<f32>>,
    clip: SigmaClip,
) -> Result<RegionStats, RegionError> {
    let zero = zero_decision_for_plane(ZeroRule::Auto, arr.iter().copied());
    region_data_stats_with_zero_rule(arr, shape, background, excluded, err, clip, zero)
}

pub fn region_data_stats_with_zero_rule(
    arr: &Array2<f32>,
    shape: &RegionShape,
    background: Option<&RegionShape>,
    excluded: Option<&Array2<u8>>,
    err: Option<&Array2<f32>>,
    clip: SigmaClip,
    zero: ZeroDecision,
) -> Result<RegionStats, RegionError> {
    shape.validate()?;
    if let Some(bg) = background {
        bg.validate()?;
    }
    let sample = |s: &RegionShape, e: Option<&Array2<f32>>| {
        s.masked_values_with_err(arr, e, excluded).without_zero_padding(zero.applied).without_unusable_errors()
    };
    let mv = sample(shape, err);
    if mv.values.is_empty() {
        return Err(if mv.n_excluded > 0 {
            RegionError::AllExcluded { shape: shape.kind() }
        } else if mv.n_no_err > 0 {
            RegionError::NoUsableError { shape: shape.kind() }
        } else if mv.n_padding > 0 {
            RegionError::OnlyPadding { shape: shape.kind() }
        } else {
            RegionError::Empty { shape: shape.kind() }
        });
    }
    let bg = match background {
        Some(bg_shape) => Some(
            background_estimate(sample(bg_shape, None).values)
                .ok_or_else(|| RegionError::Invalid("background region is empty".into()))?,
        ),
        None => None,
    };

    let count = mv.values.len() as u64;
    let sum: f64 = mv.values.iter().map(|&v| v as f64).sum();
    let mut sorted = mv.values.clone();
    let base = finite_slice_stats(&mut sorted);
    let std = sample_std(&mv.values, base.mean);

    let mut kept = mv.values.clone();
    let (clipped_median, clipped_sigma) = sigma_clipped_stats(&mut kept, clip.sigma, clip.maxiters);
    let n_rejected = count - kept.len() as u64;
    let clipped_mean = if kept.is_empty() {
        f64::NAN
    } else {
        kept.iter().map(|&v| v as f64).sum::<f64>() / kept.len() as f64
    };

    let net_sum = bg.as_ref().map(|b| sum - b.median * count as f64);
    let (sum_err, weighted_mean) = error_summary(&mv.values, &mv.errors);
    let (net_err, net_err_terms) = bg.as_ref().and_then(|b| net_error(b, count, sum_err)).unzip();
    let net_snr = net_sum.zip(net_err).map(|(net, err)| net / err);

    Ok(RegionStats {
        count,
        n_nan: mv.n_nan,
        n_excluded: mv.n_excluded,
        n_padding: mv.n_padding,
        n_no_err: mv.n_no_err,
        area: shape.area(),
        bounds: shape.bounds(),
        clipped: mv.clipped,
        sum,
        mean: base.mean,
        median: base.median,
        mad: base.mad,
        sigma: base.mad * MAD_TO_SIGMA,
        std,
        min: base.min,
        max: base.max,
        clipped_mean,
        clipped_median,
        clipped_sigma,
        n_rejected,
        background: bg,
        net_sum,
        net_err,
        net_err_terms,
        net_snr,
        sum_err,
        weighted_mean,
        zero_rule: zero.outcome(mv.n_padding, mv.n_nan),
    })
}

fn error_summary(values: &[f32], errors: &[f32]) -> (Option<f64>, Option<f64>) {
    if errors.len() != values.len() || errors.is_empty() {
        return (None, None);
    }
    let mut sum_sq = 0.0f64;
    let mut n_err = 0u64;
    let mut weighted_sum = 0.0f64;
    let mut weight_total = 0.0f64;
    for (&v, &e) in values.iter().zip(errors) {
        if !e.is_finite() || e < 0.0 {
            continue;
        }
        let e = e as f64;
        sum_sq += e * e;
        n_err += 1;
        if e > 0.0 {
            let w = 1.0 / (e * e);
            weighted_sum += w * v as f64;
            weight_total += w;
        }
    }
    if n_err == 0 {
        return (None, None);
    }
    let weighted_mean = (weight_total > 0.0).then(|| weighted_sum / weight_total);
    (Some(sum_sq.sqrt()), weighted_mean)
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RadialBin {
    pub r: u32,
    pub count: u64,
    pub mean: Option<f64>,
    pub median: Option<f64>,
    pub std: Option<f64>,
    pub cumulative_sum: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RadialProfile {
    pub x: f64,
    pub y: f64,
    pub max_radius: f64,
    pub background: Option<BackgroundEstimate>,
    pub bins: Vec<RadialBin>,
    pub zero_rule: ZeroOutcome,
}

#[derive(Debug, Clone, Copy, Default)]
struct ProfileLeftOut {
    zeros: u64,
    nonfinite: u64,
}

impl ProfileLeftOut {
    fn keeps(&mut self, v: f32, applied: ZeroRule) -> bool {
        if !v.is_finite() {
            self.nonfinite += 1;
            false
        } else if applied.leaves_out(v) {
            self.zeros += 1;
            false
        } else {
            true
        }
    }
}

pub fn radial_profile(
    arr: &Array2<f32>,
    x: f64,
    y: f64,
    max_radius: f64,
    background: Option<(f64, f64)>,
    excluded: Option<&Array2<u8>>,
) -> Result<RadialProfile, RegionError> {
    let zero = zero_decision_for_plane(ZeroRule::Auto, arr.iter().copied());
    radial_profile_with_zero_rule(arr, x, y, max_radius, background, excluded, zero)
}

pub fn radial_profile_with_zero_rule(
    arr: &Array2<f32>,
    x: f64,
    y: f64,
    max_radius: f64,
    background: Option<(f64, f64)>,
    excluded: Option<&Array2<u8>>,
    zero: ZeroDecision,
) -> Result<RadialProfile, RegionError> {
    require_finite("x", x)?;
    require_finite("y", y)?;
    if !max_radius.is_finite() || max_radius <= 0.0 || max_radius > MAX_RADIAL_RADIUS {
        return Err(RegionError::Invalid(format!(
            "max_radius must be in (0, {MAX_RADIAL_RADIUS}], got {max_radius}"
        )));
    }
    let bg = match background {
        Some((r_in, r_out)) => {
            let annulus = RegionShape::Annulus { x, y, r_inner: r_in, r_outer: r_out };
            annulus.validate()?;
            let bg_mv = annulus.masked_values(arr, excluded).without_zero_padding(zero.applied);
            Some(
                background_estimate(bg_mv.values)
                    .ok_or_else(|| RegionError::Invalid("background region is empty".into()))?,
            )
        }
        None => None,
    };
    let offset = bg.as_ref().map_or(0.0, |b| b.median);

    let nbins = max_radius.ceil() as usize;
    let mut per_bin: Vec<Vec<f32>> = vec![Vec::new(); nbins];
    let mut left_out = ProfileLeftOut::default();
    let (rows, cols) = arr.dim();
    let b = RegionShape::Circle { x, y, r: max_radius }.bounds();
    let x0 = b.x0.max(0);
    let y0 = b.y0.max(0);
    let x1 = b.x1.min(cols as i64 - 1);
    let y1 = b.y1.min(rows as i64 - 1);
    for py in y0..=y1 {
        for px in x0..=x1 {
            let d = (px as f64 - x).hypot(py as f64 - y);
            let k = d.floor() as usize;
            if k >= nbins {
                continue;
            }
            let (ux, uy) = (px as usize, py as usize);
            if excluded.is_some_and(|m| m[[uy, ux]] != 0) {
                continue;
            }
            let v = arr[[uy, ux]];
            if left_out.keeps(v, zero.applied) {
                per_bin[k].push(v);
            }
        }
    }

    let mut cumulative = 0.0;
    let bins = per_bin
        .into_iter()
        .enumerate()
        .map(|(k, mut vals)| {
            let count = vals.len() as u64;
            if count == 0 {
                return RadialBin { r: k as u32, count, mean: None, median: None, std: None, cumulative_sum: cumulative };
            }
            let sum: f64 = vals.iter().map(|&v| v as f64 - offset).sum();
            cumulative += sum;
            let mean = sum / count as f64;
            let std = sample_std(&vals, mean + offset);
            let median = exact_median_mut(&mut vals) - offset;
            RadialBin {
                r: k as u32,
                count,
                mean: Some(mean),
                median: Some(median),
                std: Some(std),
                cumulative_sum: cumulative,
            }
        })
        .collect();

    Ok(RadialProfile { x, y, max_radius, background: bg, bins, zero_rule: zero.outcome(left_out.zeros, left_out.nonfinite) })
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LineCut {
    pub x1: f64,
    pub y1: f64,
    pub x2: f64,
    pub y2: f64,
    pub length: f64,
    pub n_samples: usize,
    pub distance: Vec<f64>,
    pub xs: Vec<f64>,
    pub ys: Vec<f64>,
    pub values: Vec<Option<f64>>,
}

fn bilinear_base(c: f64, n: usize) -> Option<(usize, f64)> {
    if n < 2 || c < 0.0 || c > (n - 1) as f64 {
        return None;
    }
    if c == (n - 1) as f64 {
        return Some((n - 2, 1.0));
    }
    let c0 = c.floor();
    Some((c0 as usize, c - c0))
}

fn bilinear_sample(arr: &Array2<f32>, excluded: Option<&Array2<u8>>, x: f64, y: f64) -> Option<f64> {
    let (rows, cols) = arr.dim();
    let (x0, fx) = bilinear_base(x, cols)?;
    let (y0, fy) = bilinear_base(y, rows)?;
    let mut corners = [0.0f64; 4];
    for (i, (ux, uy)) in [(x0, y0), (x0 + 1, y0), (x0, y0 + 1), (x0 + 1, y0 + 1)].into_iter().enumerate() {
        if excluded.is_some_and(|m| m[[uy, ux]] != 0) {
            return None;
        }
        let v = arr[[uy, ux]];
        if !v.is_finite() {
            return None;
        }
        corners[i] = v as f64;
    }
    let top = corners[0] * (1.0 - fx) + corners[1] * fx;
    let bottom = corners[2] * (1.0 - fx) + corners[3] * fx;
    Some(top * (1.0 - fy) + bottom * fy)
}

pub fn line_cut(
    arr: &Array2<f32>,
    x1: f64,
    y1: f64,
    x2: f64,
    y2: f64,
    excluded: Option<&Array2<u8>>,
) -> Result<LineCut, RegionError> {
    RegionShape::Line { x1, y1, x2, y2 }.validate()?;
    let length = (x2 - x1).hypot(y2 - y1);
    if !length.is_finite() {
        return Err(RegionError::Invalid("line length is not finite".into()));
    }
    let (rows, cols) = arr.dim();
    let hi = (cols as f64 - 1.0, rows as f64 - 1.0);
    let range = if rows == 0 || cols == 0 { None } else { clip_segment((x1, y1), (x2, y2), (0.0, 0.0), hi) };
    let (t0, t1) = range.ok_or(RegionError::OffImage)?;
    let steps = length.ceil();
    let mut distance = Vec::new();
    let mut xs = Vec::new();
    let mut ys = Vec::new();
    let mut values = Vec::new();
    for i in clipped_sample_indices(t0, t1, steps, rows, cols) {
        let t = if steps > 0.0 { i as f64 / steps } else { 0.0 };
        let sx = x1 + (x2 - x1) * t;
        let sy = y1 + (y2 - y1) * t;
        if !(0.0..=hi.0).contains(&sx) || !(0.0..=hi.1).contains(&sy) {
            continue;
        }
        distance.push(t * length);
        xs.push(sx);
        ys.push(sy);
        values.push(bilinear_sample(arr, excluded, sx, sy));
    }
    let n_samples = values.len();
    Ok(LineCut { x1, y1, x2, y2, length, n_samples, distance, xs, ys, values })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RegionSystem {
    #[default]
    Image,
    Physical,
    Fk5,
    Icrs,
}

impl RegionSystem {
    pub fn parse(name: &str) -> Result<Self, RegionError> {
        match name.trim().to_ascii_lowercase().as_str() {
            "image" => Ok(RegionSystem::Image),
            "physical" => Ok(RegionSystem::Physical),
            "fk5" => Ok(RegionSystem::Fk5),
            "icrs" => Ok(RegionSystem::Icrs),
            other => Err(RegionError::UnsupportedSystem(other.to_string())),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            RegionSystem::Image => "image",
            RegionSystem::Physical => "physical",
            RegionSystem::Fk5 => "fk5",
            RegionSystem::Icrs => "icrs",
        }
    }

    pub fn is_sky(self) -> bool {
        matches!(self, RegionSystem::Fk5 | RegionSystem::Icrs)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PhysicalMap {
    ltm: [[f64; 2]; 2],
    ltv: [f64; 2],
}

impl PhysicalMap {
    pub fn identity() -> Self {
        Self { ltm: [[1.0, 0.0], [0.0, 1.0]], ltv: [0.0, 0.0] }
    }

    pub fn from_header(header: &HduHeader) -> Self {
        let card = |key: &str, default: f64| header.get_f64(key).filter(|v| v.is_finite()).unwrap_or(default);
        let map = Self {
            ltm: [[card("LTM1_1", 1.0), card("LTM1_2", 0.0)], [card("LTM2_1", 0.0), card("LTM2_2", 1.0)]],
            ltv: [card("LTV1", 0.0), card("LTV2", 0.0)],
        };
        if map.det().abs() > 1e-12 {
            map
        } else {
            Self::identity()
        }
    }

    fn det(&self) -> f64 {
        self.ltm[0][0] * self.ltm[1][1] - self.ltm[0][1] * self.ltm[1][0]
    }

    pub(crate) fn scale(&self) -> f64 {
        self.det().abs().sqrt()
    }

    pub fn physical_to_image(&self, x: f64, y: f64) -> (f64, f64) {
        let m = &self.ltm;
        (m[0][0] * x + m[0][1] * y + self.ltv[0], m[1][0] * x + m[1][1] * y + self.ltv[1])
    }

    pub fn image_to_physical(&self, x: f64, y: f64) -> (f64, f64) {
        let m = &self.ltm;
        let (dx, dy) = (x - self.ltv[0], y - self.ltv[1]);
        let det = self.det();
        ((m[1][1] * dx - m[0][1] * dy) / det, (m[0][0] * dy - m[1][0] * dx) / det)
    }
}

pub fn physical_to_image_shape(shape: &RegionShape, map: &PhysicalMap) -> Result<RegionShape, RegionError> {
    linear_shape(shape, map.ltm, map.scale(), &|x, y| Ok(map.physical_to_image(x, y)))
}

pub fn image_to_physical_shape(shape: &RegionShape, map: &PhysicalMap) -> Result<RegionShape, RegionError> {
    let m = &map.ltm;
    let det = map.det();
    let inverse = [[m[1][1] / det, -m[0][1] / det], [-m[1][0] / det, m[0][0] / det]];
    linear_shape(shape, inverse, 1.0 / map.scale(), &|x, y| Ok(map.image_to_physical(x, y)))
}

fn apply_linear(m: &[[f64; 2]; 2], v: [f64; 2]) -> [f64; 2] {
    [m[0][0] * v[0] + m[0][1] * v[1], m[1][0] * v[0] + m[1][1] * v[1]]
}

fn norm(v: [f64; 2]) -> f64 {
    v[0].hypot(v[1])
}

fn orthogonal(u: [f64; 2], v: [f64; 2]) -> bool {
    (u[0] * v[0] + u[1] * v[1]).abs() <= 1e-9 * norm(u) * norm(v)
}

fn same_length(u: [f64; 2], v: [f64; 2]) -> bool {
    (norm(u) - norm(v)).abs() <= 1e-9 * norm(u).max(norm(v))
}

fn mapped_axes(m: &[[f64; 2]; 2], a: f64, b: f64, angle: f64) -> ([f64; 2], [f64; 2]) {
    let (s, c) = angle.to_radians().sin_cos();
    (apply_linear(m, [c * a, s * a]), apply_linear(m, [-s * b, c * b]))
}

fn axis_angle(u: [f64; 2], angle: f64) -> f64 {
    angle + (u[1].atan2(u[0]).to_degrees() - angle + 180.0).rem_euclid(360.0) - 180.0
}

fn ellipse_from_axes(u: [f64; 2], v: [f64; 2], angle: f64) -> (f64, f64, f64) {
    if orthogonal(u, v) {
        return (norm(u), norm(v), axis_angle(u, angle));
    }
    let s11 = u[0] * u[0] + v[0] * v[0];
    let s12 = u[0] * u[1] + v[0] * v[1];
    let s22 = u[1] * u[1] + v[1] * v[1];
    let half_trace = 0.5 * (s11 + s22);
    let spread = (0.25 * (s11 - s22).powi(2) + s12 * s12).sqrt();
    let major = 0.5 * (2.0 * s12).atan2(s11 - s22);
    let (ms, mc) = major.sin_cos();
    ((half_trace + spread).sqrt(), (half_trace - spread).max(0.0).sqrt(), axis_angle([mc, ms], angle))
}

fn linear_shape(
    shape: &RegionShape,
    m: [[f64; 2]; 2],
    mean_scale: f64,
    pos: &dyn Fn(f64, f64) -> Result<(f64, f64), RegionError>,
) -> Result<RegionShape, RegionError> {
    if m == [[1.0, 0.0], [0.0, 1.0]] {
        return convert_shape(shape, pos, &|v| v, &|a| a);
    }
    Ok(match shape {
        RegionShape::Circle { x, y, r } => {
            let (nx, ny) = pos(*x, *y)?;
            let (u, v) = mapped_axes(&m, *r, *r, 0.0);
            if orthogonal(u, v) && same_length(u, v) {
                RegionShape::Circle { x: nx, y: ny, r: norm(u) }
            } else {
                let (rx, ry, angle) = ellipse_from_axes(u, v, 0.0);
                RegionShape::Ellipse { x: nx, y: ny, rx, ry, angle }
            }
        }
        RegionShape::Ellipse { x, y, rx, ry, angle } => {
            let (nx, ny) = pos(*x, *y)?;
            let (u, v) = mapped_axes(&m, *rx, *ry, *angle);
            let (rx, ry, angle) = ellipse_from_axes(u, v, *angle);
            RegionShape::Ellipse { x: nx, y: ny, rx, ry, angle }
        }
        RegionShape::Box { x, y, width, height, angle } => {
            let (nx, ny) = pos(*x, *y)?;
            let (u, v) = mapped_axes(&m, *width, *height, *angle);
            if orthogonal(u, v) {
                RegionShape::Box { x: nx, y: ny, width: norm(u), height: norm(v), angle: axis_angle(u, *angle) }
            } else {
                let corner = |su: f64, sv: f64| [nx + 0.5 * (su * u[0] + sv * v[0]), ny + 0.5 * (su * u[1] + sv * v[1])];
                RegionShape::Polygon { points: vec![corner(-1.0, -1.0), corner(1.0, -1.0), corner(1.0, 1.0), corner(-1.0, 1.0)] }
            }
        }
        RegionShape::Annulus { x, y, r_inner, r_outer } => {
            let (nx, ny) = pos(*x, *y)?;
            let (u, v) = mapped_axes(&m, 1.0, 1.0, 0.0);
            let scale = if orthogonal(u, v) && same_length(u, v) { norm(u) } else { mean_scale };
            RegionShape::Annulus { x: nx, y: ny, r_inner: r_inner * scale, r_outer: r_outer * scale }
        }
        _ => convert_shape(shape, pos, &|v| v, &|a| a)?,
    })
}

pub fn wcs_north_angle_deg(wcs: &WcsTransform) -> f64 {
    let (_, _, _, _, cd, _) = wcs.raw_params();
    turned_by(cd[0][1].atan2(cd[1][1]).to_degrees(), -north_turn_deg(wcs))
}

fn wcs_is_east_right(wcs: &WcsTransform) -> bool {
    let (_, _, _, _, cd, _) = wcs.raw_params();
    cd[0][0] * cd[1][1] - cd[0][1] * cd[1][0] > 0.0
}

fn image_to_sky_angle(angle: f64, north: f64, east_right: bool) -> f64 {
    if east_right {
        180.0 - angle + north
    } else {
        angle + north
    }
}

fn sky_to_image_angle(angle: f64, north: f64, east_right: bool) -> f64 {
    if east_right {
        180.0 - angle + north
    } else {
        angle - north
    }
}

fn sky_scale(wcs: &WcsTransform) -> Result<f64, RegionError> {
    let scale = wcs.pixel_scale_arcsec();
    if scale.is_finite() && scale > 0.0 {
        Ok(scale)
    } else {
        Err(RegionError::Invalid("image WCS has a degenerate pixel scale".into()))
    }
}

fn sky_to_pixel_pos(wcs: &WcsTransform, system: RegionSystem, lon: f64, lat: f64) -> Result<(f64, f64), RegionError> {
    let (ra, dec) = match system {
        RegionSystem::Fk5 => fk5_j2000_to_icrs(lon, lat),
        _ => (lon, lat),
    };
    let (px, py) = wcs.world_to_pixel(ra, dec);
    if px.is_finite() && py.is_finite() {
        Ok((px, py))
    } else {
        Err(RegionError::OffImage)
    }
}

fn pixel_to_sky_pos(wcs: &WcsTransform, system: RegionSystem, px: f64, py: f64) -> Result<(f64, f64), RegionError> {
    let c = wcs.pixel_to_world(px, py);
    if !c.ra.is_finite() || !c.dec.is_finite() {
        return Err(RegionError::OffImage);
    }
    Ok(match system {
        RegionSystem::Fk5 => icrs_to_fk5_j2000(c.ra, c.dec),
        _ => (c.ra, c.dec),
    })
}

fn convert_shape(
    shape: &RegionShape,
    pos: &dyn Fn(f64, f64) -> Result<(f64, f64), RegionError>,
    size: &dyn Fn(f64) -> f64,
    angle: &dyn Fn(f64) -> f64,
) -> Result<RegionShape, RegionError> {
    Ok(match shape {
        RegionShape::Circle { x, y, r } => {
            let (nx, ny) = pos(*x, *y)?;
            RegionShape::Circle { x: nx, y: ny, r: size(*r) }
        }
        RegionShape::Ellipse { x, y, rx, ry, angle: a } => {
            let (nx, ny) = pos(*x, *y)?;
            RegionShape::Ellipse { x: nx, y: ny, rx: size(*rx), ry: size(*ry), angle: angle(*a) }
        }
        RegionShape::Box { x, y, width, height, angle: a } => {
            let (nx, ny) = pos(*x, *y)?;
            RegionShape::Box { x: nx, y: ny, width: size(*width), height: size(*height), angle: angle(*a) }
        }
        RegionShape::Annulus { x, y, r_inner, r_outer } => {
            let (nx, ny) = pos(*x, *y)?;
            RegionShape::Annulus { x: nx, y: ny, r_inner: size(*r_inner), r_outer: size(*r_outer) }
        }
        RegionShape::Polygon { points } => {
            let mut out = Vec::with_capacity(points.len());
            for p in points {
                let (nx, ny) = pos(p[0], p[1])?;
                out.push([nx, ny]);
            }
            RegionShape::Polygon { points: out }
        }
        RegionShape::Line { x1, y1, x2, y2 } => {
            let (nx1, ny1) = pos(*x1, *y1)?;
            let (nx2, ny2) = pos(*x2, *y2)?;
            RegionShape::Line { x1: nx1, y1: ny1, x2: nx2, y2: ny2 }
        }
        RegionShape::Point { x, y } => {
            let (nx, ny) = pos(*x, *y)?;
            RegionShape::Point { x: nx, y: ny }
        }
    })
}

pub fn shape_to_pixel(
    shape: &RegionShape,
    system: RegionSystem,
    wcs: Option<&WcsTransform>,
) -> Result<RegionShape, RegionError> {
    if system == RegionSystem::Physical {
        return Err(RegionError::UnsupportedSystem(system.name().into()));
    }
    if !system.is_sky() {
        return Ok(shape.clone());
    }
    let wcs = wcs.ok_or(RegionError::WcsRequired)?;
    let scale = sky_scale(wcs)?;
    let north = wcs_north_angle_deg(wcs);
    let east_right = wcs_is_east_right(wcs);
    convert_shape(
        shape,
        &|lon, lat| sky_to_pixel_pos(wcs, system, lon, lat),
        &|arcsec| arcsec / scale,
        &|a| sky_to_image_angle(a, north, east_right),
    )
}

pub fn shape_to_sky(
    shape: &RegionShape,
    system: RegionSystem,
    wcs: Option<&WcsTransform>,
) -> Result<RegionShape, RegionError> {
    if system == RegionSystem::Physical {
        return Err(RegionError::UnsupportedSystem(system.name().into()));
    }
    if !system.is_sky() {
        return Ok(shape.clone());
    }
    let wcs = wcs.ok_or(RegionError::WcsRequired)?;
    let scale = sky_scale(wcs)?;
    let north = wcs_north_angle_deg(wcs);
    let east_right = wcs_is_east_right(wcs);
    convert_shape(
        shape,
        &|px, py| pixel_to_sky_pos(wcs, system, px, py),
        &|px| px * scale,
        &|a| image_to_sky_angle(a, north, east_right),
    )
}

pub const MIN_SB_BIN_WIDTH: f64 = 0.5;
pub const MAX_SB_BIN_WIDTH: f64 = 64.0;
pub const MAX_SB_ELLIPTICITY: f64 = 0.95;
pub const PETROSIAN_ETA: f64 = 0.2;
const MAJOR_AXIS_SWAP_DEG: f64 = 90.0;
const AXIS_ANGLE_PERIOD_DEG: f64 = 180.0;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EllipticalBin {
    pub sma_inner: f64,
    pub sma_outer: f64,
    pub sma: f64,
    pub count: u64,
    pub cumulative_count: u64,
    pub mean: Option<f64>,
    pub median: Option<f64>,
    pub std: Option<f64>,
    pub cumulative_sum: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EllipticalProfile {
    pub x: f64,
    pub y: f64,
    pub sma_max: f64,
    pub ellipticity: f64,
    pub angle_deg: f64,
    pub bin_width: f64,
    pub background: Option<BackgroundEstimate>,
    pub bins: Vec<EllipticalBin>,
    pub zero_rule: ZeroOutcome,
}

fn wrap_axis_angle_deg(deg: f64) -> f64 {
    let wrapped = deg.rem_euclid(AXIS_ANGLE_PERIOD_DEG);
    if wrapped >= AXIS_ANGLE_PERIOD_DEG {
        0.0
    } else {
        wrapped
    }
}

fn major_axis(first: f64, second: f64, angle: f64) -> (f64, f64, f64) {
    if first >= second {
        (first, second, wrap_axis_angle_deg(angle))
    } else {
        (second, first, wrap_axis_angle_deg(angle + MAJOR_AXIS_SWAP_DEG))
    }
}

pub fn major_axis_angle_deg(shape: &RegionShape) -> Option<f64> {
    let (major, minor, angle) = match shape {
        RegionShape::Ellipse { rx, ry, angle, .. } => major_axis(*rx, *ry, *angle),
        RegionShape::Box { width, height, angle, .. } => major_axis(*width, *height, *angle),
        _ => return None,
    };
    (major > minor).then_some(angle)
}

pub fn ellipse_geometry(shape: &RegionShape) -> Result<(f64, f64, f64, f64, f64), RegionError> {
    shape.validate()?;
    match shape {
        RegionShape::Circle { x, y, r } => {
            if *r > MAX_RADIAL_RADIUS {
                return Err(RegionError::Invalid(format!(
                    "circle radius r must be at most {MAX_RADIAL_RADIUS} px for a surface-brightness profile, got {r} px"
                )));
            }
            Ok((*x, *y, *r, 0.0, 0.0))
        }
        RegionShape::Ellipse { x, y, rx, ry, angle } => {
            let (sma, minor, axis_angle) = major_axis(*rx, *ry, *angle);
            if sma > MAX_RADIAL_RADIUS {
                return Err(RegionError::Invalid(format!(
                    "ellipse semi-major axis (the larger of rx = {rx} and ry = {ry}) must be at most {MAX_RADIAL_RADIUS} px for a surface-brightness profile, got {sma} px"
                )));
            }
            let ellipticity = 1.0 - minor / sma;
            if ellipticity > MAX_SB_ELLIPTICITY {
                return Err(RegionError::Invalid(format!(
                    "ellipse rx = {rx}, ry = {ry} is too elongated for a surface-brightness profile: ellipticity 1 - minor/major = {ellipticity:.3} exceeds {MAX_SB_ELLIPTICITY}"
                )));
            }
            Ok((*x, *y, sma, ellipticity, axis_angle))
        }
        other => Err(RegionError::Invalid(format!(
            "surface-brightness profile needs a circle or ellipse region, got {}",
            other.kind()
        ))),
    }
}

pub fn background_from_shape(
    arr: &Array2<f32>,
    shape: &RegionShape,
    excluded: Option<&Array2<u8>>,
    applied: ZeroRule,
) -> Result<BackgroundEstimate, RegionError> {
    shape.validate()?;
    let mv = shape.masked_values(arr, excluded).without_zero_padding(applied);
    background_estimate(mv.values).ok_or_else(|| RegionError::Invalid("background region is empty".into()))
}

#[allow(clippy::too_many_arguments)]
pub fn elliptical_profile(
    arr: &Array2<f32>,
    x: f64,
    y: f64,
    sma_max: f64,
    ellipticity: f64,
    angle_deg: f64,
    bin_width: f64,
    background: Option<&RegionShape>,
    excluded: Option<&Array2<u8>>,
) -> Result<EllipticalProfile, RegionError> {
    let zero = zero_decision_for_plane(ZeroRule::Auto, arr.iter().copied());
    elliptical_profile_with_zero_rule(arr, x, y, sma_max, ellipticity, angle_deg, bin_width, background, excluded, zero)
}

#[allow(clippy::too_many_arguments)]
pub fn elliptical_profile_with_zero_rule(
    arr: &Array2<f32>,
    x: f64,
    y: f64,
    sma_max: f64,
    ellipticity: f64,
    angle_deg: f64,
    bin_width: f64,
    background: Option<&RegionShape>,
    excluded: Option<&Array2<u8>>,
    zero: ZeroDecision,
) -> Result<EllipticalProfile, RegionError> {
    require_finite("x", x)?;
    require_finite("y", y)?;
    require_finite("angle", angle_deg)?;
    if !sma_max.is_finite() || sma_max <= 0.0 || sma_max > MAX_RADIAL_RADIUS {
        return Err(RegionError::Invalid(format!("sma_max must be in (0, {MAX_RADIAL_RADIUS}], got {sma_max}")));
    }
    if !ellipticity.is_finite() || !(0.0..=MAX_SB_ELLIPTICITY).contains(&ellipticity) {
        return Err(RegionError::Invalid(format!(
            "ellipticity must be in [0, {MAX_SB_ELLIPTICITY}], got {ellipticity}"
        )));
    }
    if !bin_width.is_finite() || !(MIN_SB_BIN_WIDTH..=MAX_SB_BIN_WIDTH).contains(&bin_width) {
        return Err(RegionError::Invalid(format!(
            "bin_width must be in [{MIN_SB_BIN_WIDTH}, {MAX_SB_BIN_WIDTH}] px, got {bin_width}"
        )));
    }
    let bg = background.map(|shape| background_from_shape(arr, shape, excluded, zero.applied)).transpose()?;
    let offset = bg.as_ref().map_or(0.0, |b| b.median);
    let axis_ratio = 1.0 - ellipticity;

    let nbins = ((sma_max / bin_width).ceil() as usize).max(1);
    let mut per_bin: Vec<Vec<f32>> = vec![Vec::new(); nbins];
    let mut left_out = ProfileLeftOut::default();
    let (rows, cols) = arr.dim();
    let b = RegionShape::Ellipse { x, y, rx: sma_max, ry: sma_max, angle: 0.0 }.bounds();
    let x0 = b.x0.max(0);
    let y0 = b.y0.max(0);
    let x1 = b.x1.min(cols as i64 - 1);
    let y1 = b.y1.min(rows as i64 - 1);
    for py in y0..=y1 {
        for px in x0..=x1 {
            let (u, v) = rot_index_to_local(px as f64 - x, py as f64 - y, angle_deg);
            let r_ell = u.hypot(v / axis_ratio);
            if r_ell > sma_max {
                continue;
            }
            let k = ((r_ell / bin_width).floor() as usize).min(nbins - 1);
            let (ux, uy) = (px as usize, py as usize);
            if excluded.is_some_and(|m| m[[uy, ux]] != 0) {
                continue;
            }
            let value = arr[[uy, ux]];
            if left_out.keeps(value, zero.applied) {
                per_bin[k].push(value);
            }
        }
    }

    let mut cumulative_sum = 0.0;
    let mut cumulative_count = 0u64;
    let bins = per_bin
        .into_iter()
        .enumerate()
        .map(|(k, mut vals)| {
            let sma_inner = k as f64 * bin_width;
            let sma_outer = ((k + 1) as f64 * bin_width).min(sma_max);
            let sma = 0.5 * (sma_inner + sma_outer);
            let count = vals.len() as u64;
            cumulative_count += count;
            if count == 0 {
                return EllipticalBin {
                    sma_inner,
                    sma_outer,
                    sma,
                    count,
                    cumulative_count,
                    mean: None,
                    median: None,
                    std: None,
                    cumulative_sum,
                };
            }
            let sum: f64 = vals.iter().map(|&v| v as f64 - offset).sum();
            cumulative_sum += sum;
            let mean = sum / count as f64;
            let std = (count > 1).then(|| sample_std(&vals, mean + offset));
            let median = exact_median_mut(&mut vals) - offset;
            EllipticalBin {
                sma_inner,
                sma_outer,
                sma,
                count,
                cumulative_count,
                mean: Some(mean),
                median: Some(median),
                std,
                cumulative_sum,
            }
        })
        .collect();

    Ok(EllipticalProfile {
        x,
        y,
        sma_max,
        ellipticity,
        angle_deg,
        bin_width,
        background: bg,
        bins,
        zero_rule: zero.outcome(left_out.zeros, left_out.nonfinite),
    })
}

pub fn encircled_radius_from_bins(bins: &[EllipticalBin], fraction: f64) -> Option<f64> {
    let total = bins.last()?.cumulative_sum;
    if total.is_nan() || total <= 0.0 || !fraction.is_finite() || fraction <= 0.0 || fraction > 1.0 {
        return None;
    }
    let mut prev_radius = 0.0;
    let mut prev_fraction = 0.0;
    for bin in bins {
        let enclosed = bin.cumulative_sum / total;
        if enclosed >= fraction {
            let span = enclosed - prev_fraction;
            let t = if span > 0.0 { (fraction - prev_fraction) / span } else { 1.0 };
            return Some(prev_radius + t * (bin.sma_outer - prev_radius));
        }
        prev_radius = bin.sma_outer;
        prev_fraction = enclosed;
    }
    None
}

fn petrosian_eta(bins: &[EllipticalBin], index: usize) -> Option<f64> {
    let bin = &bins[index];
    let mean = bin.mean?;
    let (prev_sum, prev_count) = match index.checked_sub(1) {
        Some(p) => (bins[p].cumulative_sum, bins[p].cumulative_count),
        None => (0.0, 0),
    };
    let interior_count = prev_count + bin.cumulative_count;
    if interior_count == 0 {
        return None;
    }
    let interior_mean = (prev_sum + bin.cumulative_sum) / interior_count as f64;
    (interior_mean > 0.0).then(|| mean / interior_mean)
}

pub fn petrosian_radius(bins: &[EllipticalBin], eta: f64) -> Option<f64> {
    if !eta.is_finite() || eta <= 0.0 {
        return None;
    }
    let mut previous: Option<(f64, f64)> = None;
    for index in 0..bins.len() {
        let Some(ratio) = petrosian_eta(bins, index) else { continue };
        let sma = bins[index].sma;
        if ratio < eta {
            let (prev_sma, prev_ratio) = previous?;
            let span = prev_ratio - ratio;
            let t = if span > 0.0 { (prev_ratio - eta) / span } else { 1.0 };
            return Some(prev_sma + t * (sma - prev_sma));
        }
        previous = Some((sma, ratio));
    }
    None
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::collections::HashMap;

    use crate::types::header::HduHeader;

    pub fn make_header(pairs: &[(&str, &str)]) -> HduHeader {
        let mut index = HashMap::new();
        let mut cards = Vec::new();
        for &(k, v) in pairs {
            index.insert(k.to_string(), v.to_string());
            cards.push((k.to_string(), v.to_string()));
        }
        HduHeader { cards, index, string_keys: None }
    }

    pub fn wcs_cards(cd: [[f64; 2]; 2]) -> Vec<(String, String)> {
        vec![
            ("NAXIS1".to_string(), "100".to_string()),
            ("NAXIS2".to_string(), "100".to_string()),
            ("CRPIX1".to_string(), "50.5".to_string()),
            ("CRPIX2".to_string(), "50.5".to_string()),
            ("CRVAL1".to_string(), "150.0".to_string()),
            ("CRVAL2".to_string(), "2.0".to_string()),
            ("CD1_1".to_string(), format!("{:.12e}", cd[0][0])),
            ("CD1_2".to_string(), format!("{:.12e}", cd[0][1])),
            ("CD2_1".to_string(), format!("{:.12e}", cd[1][0])),
            ("CD2_2".to_string(), format!("{:.12e}", cd[1][1])),
            ("CTYPE1".to_string(), "RA---TAN".to_string()),
            ("CTYPE2".to_string(), "DEC--TAN".to_string()),
        ]
    }

    pub fn north_up_cd() -> [[f64; 2]; 2] {
        let s = 1.0 / 3600.0;
        [[-s, 0.0], [0.0, s]]
    }

    pub fn rotated_cd(deg: f64) -> [[f64; 2]; 2] {
        let s = 1.0 / 3600.0;
        let (sn, cs) = deg.to_radians().sin_cos();
        [[-cs * s, -sn * s], [-sn * s, cs * s]]
    }

    pub fn header_with_cd(cd: [[f64; 2]; 2]) -> HduHeader {
        let cards = wcs_cards(cd);
        let pairs: Vec<(&str, &str)> = cards.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        make_header(&pairs)
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::{header_with_cd, north_up_cd, rotated_cd};
    use super::*;
    use crate::core::analysis::photometry::{measure_star_full, PhotometryConfig};

    fn circle(x: f64, y: f64, r: f64) -> RegionShape {
        RegionShape::Circle { x, y, r }
    }

    fn zeros(rows: usize, cols: usize) -> Array2<f32> {
        Array2::zeros((rows, cols))
    }

    fn brute_count(shape: &RegionShape, rows: usize, cols: usize) -> u64 {
        let mut n = 0;
        for y in 0..rows {
            for x in 0..cols {
                if shape.contains(x as f64, y as f64) {
                    n += 1;
                }
            }
        }
        n
    }

    fn pixel_set(shape: &RegionShape, rows: usize, cols: usize) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        for y in 0..rows {
            for x in 0..cols {
                if shape.contains(x as f64, y as f64) {
                    out.push((x, y));
                }
            }
        }
        out
    }

    #[test]
    fn paint_exclusions_marks_the_lattice_inside_each_shape_once_and_skips_lines_and_points() {
        let disc = circle(20.0, 20.0, 5.0);
        let expected = disc.masked_values(&zeros(64, 64), None).n_inside;
        let painted = |mask: &Array2<u8>| mask.iter().filter(|&&v| v != 0).count() as u64;

        let mut mask = Array2::<u8>::zeros((64, 64));
        assert_eq!(paint_exclusions(&mut mask, std::slice::from_ref(&disc)), ExclusionPaint { painted: expected, skipped: 0 });
        assert_eq!(painted(&mask), expected);
        assert!(pixel_set(&disc, 64, 64).iter().all(|&(x, y)| mask[[y, x]] == 1));
        assert_eq!(paint_exclusions(&mut mask, std::slice::from_ref(&disc)).painted, 0);
        assert_eq!(paint_exclusions(&mut mask, &[circle(500.0, 500.0, 3.0)]).painted, 0);
        let line = RegionShape::Line { x1: 0.0, y1: 0.0, x2: 40.0, y2: 40.0 };
        let point = RegionShape::Point { x: 40.0, y: 40.0 };
        assert_eq!(paint_exclusions(&mut mask, &[line, point]), ExclusionPaint { painted: 0, skipped: 0 });
        assert_eq!(painted(&mask), expected);

        let edge = circle(0.0, 0.0, 3.0);
        let mut corner = Array2::<u8>::zeros((64, 64));
        let clamped = edge.masked_values(&zeros(64, 64), None).n_inside;
        assert_eq!(paint_exclusions(&mut corner, &[edge, disc]).painted, clamped + expected);
    }

    #[test]
    fn paint_exclusions_skips_invalid_shapes_counts_them_and_still_paints_the_valid_ones() {
        let disc = circle(20.0, 20.0, 5.0);
        let expected = disc.masked_values(&zeros(64, 64), None).n_inside;
        let invalid = [
            circle(10.0, 10.0, 0.0),
            RegionShape::Annulus { x: 10.0, y: 10.0, r_inner: 6.0, r_outer: 6.0 },
            RegionShape::Polygon { points: vec![[1.0, 1.0], [5.0, 5.0]] },
            RegionShape::Box { x: 10.0, y: 10.0, width: 0.0, height: 4.0, angle: 0.0 },
            circle(f64::NAN, 1.0, 2.0),
        ];
        for shape in &invalid {
            assert!(shape.validate().is_err(), "{shape:?}");
        }

        let mut untouched = Array2::<u8>::zeros((64, 64));
        assert_eq!(paint_exclusions(&mut untouched, &invalid), ExclusionPaint { painted: 0, skipped: invalid.len() });
        assert!(untouched.iter().all(|&v| v == 0));

        let mut mixed = Array2::<u8>::zeros((64, 64));
        let mut shapes = invalid[..2].to_vec();
        shapes.push(disc.clone());
        shapes.push(invalid[2].clone());
        assert_eq!(paint_exclusions(&mut mixed, &shapes), ExclusionPaint { painted: expected, skipped: 3 });
        assert_eq!(mixed.iter().filter(|&&v| v != 0).count() as u64, expected);
    }

    #[test]
    fn ds9_circle_counts_at_integer_centre() {
        let arr = zeros(32, 32);
        let mv = circle(10.0, 10.0, 5.0).masked_values(&arr, None);
        assert_eq!(mv.n_inside, 81);
        assert_eq!(mv.values.len(), 81);
        assert!(!mv.clipped);
        let mv = circle(10.0, 10.0, 2.0).masked_values(&arr, None);
        assert_eq!(mv.n_inside, 13);
    }

    #[test]
    fn annulus_count_is_difference_of_circles() {
        let arr = zeros(32, 32);
        let ann = RegionShape::Annulus { x: 10.0, y: 10.0, r_inner: 2.0, r_outer: 5.0 };
        assert_eq!(ann.masked_values(&arr, None).n_inside, 68);
        let outer = circle(10.0, 10.0, 5.0).masked_values(&arr, None).n_inside;
        let inner = circle(10.0, 10.0, 2.0).masked_values(&arr, None).n_inside;
        assert_eq!((outer, inner), (81, 13));
        for r_inner in 1..5 {
            let ri = r_inner as f64;
            let ann = RegionShape::Annulus { x: 10.0, y: 10.0, r_inner: ri, r_outer: 5.0 };
            let inner = circle(10.0, 10.0, ri).masked_values(&arr, None).n_inside;
            let outer = circle(10.0, 10.0, 5.0).masked_values(&arr, None).n_inside;
            assert_eq!(ann.masked_values(&arr, None).n_inside, outer - inner, "r_inner {ri}");
        }
    }

    #[test]
    fn half_pixel_centre_matches_brute_force_and_differs_from_integer_centre() {
        let arr = zeros(32, 32);
        let c = circle(10.5, 10.5, 5.0);
        let mv = c.masked_values(&arr, None);
        assert_ne!(mv.n_inside, 81);
        assert_eq!(mv.n_inside, brute_count(&c, 32, 32));
    }

    #[test]
    fn circle_at_origin_is_clipped() {
        let arr = zeros(10, 10);
        let mv = circle(0.0, 0.0, 2.0).masked_values(&arr, None);
        assert_eq!(mv.n_inside, 6);
        assert!(mv.clipped);
    }

    #[test]
    fn box_counts_and_rotation_by_90_transposes() {
        let arr = zeros(32, 32);
        let b0 = RegionShape::Box { x: 10.0, y: 10.0, width: 4.0, height: 2.0, angle: 0.0 };
        let b90 = RegionShape::Box { x: 10.0, y: 10.0, width: 4.0, height: 2.0, angle: 90.0 };
        assert_eq!(b0.masked_values(&arr, None).n_inside, 15);
        assert_eq!(b90.masked_values(&arr, None).n_inside, 15);
        let s0 = pixel_set(&b0, 32, 32);
        let mut s90: Vec<(usize, usize)> = pixel_set(&b90, 32, 32).into_iter().map(|(x, y)| (y, x)).collect();
        s90.sort();
        let mut s0 = s0;
        s0.sort();
        assert_eq!(s0, s90);
    }

    #[test]
    fn ellipse_matches_circle_and_rotated_axes_swap() {
        let e = RegionShape::Ellipse { x: 10.0, y: 10.0, rx: 5.0, ry: 5.0, angle: 0.0 };
        assert_eq!(pixel_set(&e, 32, 32), pixel_set(&circle(10.0, 10.0, 5.0), 32, 32));
        let a = RegionShape::Ellipse { x: 10.0, y: 10.0, rx: 5.0, ry: 2.0, angle: 90.0 };
        let b = RegionShape::Ellipse { x: 10.0, y: 10.0, rx: 2.0, ry: 5.0, angle: 0.0 };
        assert_eq!(pixel_set(&a, 32, 32), pixel_set(&b, 32, 32));
    }

    #[test]
    fn polygon_square_and_concave_counts() {
        let arr = zeros(16, 16);
        let sq = RegionShape::Polygon { points: vec![[0.5, 0.5], [4.5, 0.5], [4.5, 4.5], [0.5, 4.5]] };
        assert_eq!(sq.masked_values(&arr, None).n_inside, 16);
        let l = RegionShape::Polygon {
            points: vec![[0.5, 0.5], [8.5, 0.5], [8.5, 3.5], [3.5, 3.5], [3.5, 8.5], [0.5, 8.5]],
        };
        let mv = l.masked_values(&arr, None);
        assert_eq!(mv.n_inside, brute_count(&l, 16, 16));
        assert_eq!(mv.n_inside, 8 * 3 + 3 * 5);
    }

    #[test]
    fn line_and_point_sampling() {
        let mut arr = zeros(8, 8);
        for y in 0..8 {
            for x in 0..8 {
                arr[[y, x]] = x as f32;
            }
        }
        let line = RegionShape::Line { x1: 0.0, y1: 3.0, x2: 5.0, y2: 3.0 };
        let mv = line.masked_values(&arr, None);
        assert_eq!(mv.values, vec![0.0, 1.0, 2.0, 3.0, 4.0, 5.0]);
        assert_eq!(mv.n_inside, 6);
        arr[[3, 3]] = 42.0;
        let p = RegionShape::Point { x: 3.4, y: 2.6 };
        let mv = p.masked_values(&arr, None);
        assert_eq!(mv.values, vec![42.0]);
        assert_eq!(mv.n_inside, 1);
    }

    #[test]
    fn masked_values_categories_partition_inside() {
        let mut arr = zeros(16, 16);
        arr[[8, 8]] = f32::NAN;
        let mut ex = Array2::<u8>::zeros((16, 16));
        ex[[8, 9]] = 1;
        let mv = circle(8.0, 8.0, 2.0).masked_values(&arr, Some(&ex));
        assert_eq!(mv.n_inside, 13);
        assert_eq!(mv.n_nan, 1);
        assert_eq!(mv.n_excluded, 1);
        assert_eq!(mv.values.len() as u64 + mv.n_nan + mv.n_excluded, mv.n_inside);
    }

    #[test]
    fn large_bbox_uses_parallel_path_with_same_result() {
        let arr = zeros(600, 600);
        let c = circle(300.0, 300.0, 280.0);
        let mv = c.masked_values(&arr, None);
        let area = (c.bounds().x1 - c.bounds().x0 + 1) * (c.bounds().y1 - c.bounds().y0 + 1);
        assert!(area as usize > PAR_BBOX_PIXELS);
        assert_eq!(mv.n_inside, brute_count(&c, 600, 600));
    }

    #[test]
    fn validate_rejects_bad_shapes() {
        assert!(matches!(circle(1.0, 1.0, 0.0).validate(), Err(RegionError::Invalid(_))));
        assert!(matches!(circle(1.0, 1.0, -1.0).validate(), Err(RegionError::Invalid(_))));
        let ann = RegionShape::Annulus { x: 0.0, y: 0.0, r_inner: 5.0, r_outer: 5.0 };
        assert!(matches!(ann.validate(), Err(RegionError::Invalid(_))));
        let poly = RegionShape::Polygon { points: vec![[0.0, 0.0], [1.0, 1.0]] };
        assert!(matches!(poly.validate(), Err(RegionError::Invalid(_))));
        assert!(matches!(circle(f64::NAN, 1.0, 1.0).validate(), Err(RegionError::Invalid(_))));
        let bx = RegionShape::Box { x: 0.0, y: 0.0, width: 1.0, height: 0.0, angle: 0.0 };
        assert!(bx.validate().is_err());
        assert!(circle(1.0, 1.0, 1.0).validate().is_ok());
    }

    #[test]
    fn bounds_of_rotated_box_match_corners_and_areas() {
        let b = RegionShape::Box { x: 10.0, y: 10.0, width: 4.0, height: 4.0, angle: 45.0 };
        let half = 2.0 * std::f64::consts::SQRT_2;
        let pb = b.bounds();
        assert_eq!(pb.x0, (10.0 - half).floor() as i64);
        assert_eq!(pb.x1, (10.0 + half).ceil() as i64);
        assert_eq!(pb.y0, (10.0 - half).floor() as i64);
        assert_eq!(pb.y1, (10.0 + half).ceil() as i64);
        assert_eq!((pb.x0, pb.x1), (7, 13));
        assert!((circle(0.0, 0.0, 5.0).area() - std::f64::consts::PI * 25.0).abs() < 1e-12);
        let ann = RegionShape::Annulus { x: 0.0, y: 0.0, r_inner: 2.0, r_outer: 5.0 };
        assert!((ann.area() - std::f64::consts::PI * 21.0).abs() < 1e-12);
        let sq = RegionShape::Polygon { points: vec![[0.5, 0.5], [4.5, 0.5], [4.5, 4.5], [0.5, 4.5]] };
        assert!((sq.area() - 16.0).abs() < 1e-12);
        assert_eq!(RegionShape::Line { x1: 0.0, y1: 0.0, x2: 1.0, y2: 1.0 }.area(), 0.0);
    }

    #[test]
    fn ds9_offset_round_trip_only_moves_positions() {
        let e = RegionShape::Ellipse { x: 1.0, y: 2.0, rx: 3.0, ry: 4.0, angle: 30.0 };
        let d = e.to_ds9_image();
        assert_eq!(d, RegionShape::Ellipse { x: 2.0, y: 3.0, rx: 3.0, ry: 4.0, angle: 30.0 });
        assert_eq!(d.from_ds9_image(), e);
        let p = RegionShape::Polygon { points: vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]] };
        assert_eq!(p.to_ds9_image().from_ds9_image(), p);
        let l = RegionShape::Line { x1: 0.0, y1: 0.0, x2: 3.0, y2: 4.0 };
        assert_eq!(l.to_ds9_image(), RegionShape::Line { x1: 1.0, y1: 1.0, x2: 4.0, y2: 5.0 });
    }

    #[test]
    fn serde_round_trip_and_defaults() {
        let b: RegionShape = serde_json::from_str(r#"{"shape":"box","x":1,"y":2,"width":3,"height":4}"#).unwrap();
        assert_eq!(b, RegionShape::Box { x: 1.0, y: 2.0, width: 3.0, height: 4.0, angle: 0.0 });
        let all = vec![
            circle(10.0, 20.0, 5.0),
            RegionShape::Ellipse { x: 1.0, y: 2.0, rx: 3.0, ry: 4.0, angle: 30.0 },
            RegionShape::Box { x: 1.0, y: 2.0, width: 3.0, height: 4.0, angle: 30.0 },
            RegionShape::Annulus { x: 1.0, y: 2.0, r_inner: 1.0, r_outer: 2.0 },
            RegionShape::Polygon { points: vec![[1.0, 2.0], [3.0, 4.0], [5.0, 6.0]] },
            RegionShape::Line { x1: 0.0, y1: 1.0, x2: 2.0, y2: 3.0 },
            RegionShape::Point { x: 1.0, y: 2.0 },
        ];
        for s in all {
            let j = serde_json::to_string(&s).unwrap();
            assert!(j.contains(&format!("\"shape\":\"{}\"", s.kind())), "{j}");
            let back: RegionShape = serde_json::from_str(&j).unwrap();
            assert_eq!(back, s);
        }
        let j = serde_json::to_value(circle(10.0, 20.0, 5.0)).unwrap();
        assert_eq!(j, serde_json::json!({"shape":"circle","x":10.0,"y":20.0,"r":5.0}));
        assert!(serde_json::from_str::<RegionShape>(r#"{"shape":"hexagon","x":1,"y":2}"#).is_err());
    }

    fn known_4x4() -> Array2<f32> {
        let mut arr = Array2::from_elem((6, 6), -100.0f32);
        for y in 0..4 {
            for x in 0..4 {
                arr[[y + 1, x + 1]] = (y * 4 + x + 1) as f32;
            }
        }
        arr
    }

    fn whole() -> RegionShape {
        RegionShape::Box { x: 2.5, y: 2.5, width: 4.0, height: 4.0, angle: 0.0 }
    }

    #[test]
    fn region_stats_known_values() {
        let arr = known_4x4();
        let s = region_data_stats(&arr, &whole(), None, None, None, SigmaClip::default()).unwrap();
        assert_eq!(s.count, 16);
        assert_eq!(s.n_nan, 0);
        assert_eq!(s.sum, 136.0);
        assert_eq!(s.mean, 8.5);
        assert_eq!(s.median, 8.5);
        assert_eq!(s.mad, 4.0);
        assert!((s.sigma - 4.0 * MAD_TO_SIGMA).abs() < 1e-12);
        assert!((s.std - (22.666666666666668f64).sqrt()).abs() < 1e-9);
        assert_eq!(s.min, 1.0);
        assert_eq!(s.max, 16.0);
        assert_eq!(s.area, 16.0);
        assert!(!s.clipped);
        assert_eq!(s.n_rejected, 0);
        assert!(s.background.is_none() && s.net_sum.is_none() && s.net_snr.is_none());
    }

    #[test]
    fn region_stats_counts_nan_and_excluded_separately() {
        let mut arr = known_4x4();
        arr[[1, 1]] = f32::NAN;
        let s = region_data_stats(&arr, &whole(), None, None, None, SigmaClip::default()).unwrap();
        assert_eq!(s.count, 15);
        assert_eq!(s.n_nan, 1);
        assert_eq!(s.sum, 135.0);
        let mut ex = Array2::<u8>::zeros((6, 6));
        ex[[4, 4]] = 1;
        ex[[3, 3]] = 7;
        let s = region_data_stats(&arr, &whole(), None, Some(&ex), None, SigmaClip::default()).unwrap();
        assert_eq!(s.count, 13);
        assert_eq!(s.n_excluded, 2);
        assert_eq!(s.max, 15.0);
        assert_eq!(s.sum, 135.0 - 16.0 - 11.0);
    }

    #[test]
    fn region_stats_name_the_exclusion_when_every_pixel_is_masked() {
        let arr = known_4x4();
        let mut ex = Array2::<u8>::zeros((6, 6));
        for y in 1..5 {
            for x in 1..5 {
                ex[[y, x]] = 1;
            }
        }
        assert_eq!(
            region_data_stats(&arr, &whole(), None, Some(&ex), None, SigmaClip::default()),
            Err(RegionError::AllExcluded { shape: "box" })
        );
        let mut padded = arr.clone();
        padded[[2, 2]] = 0.0;
        assert_eq!(
            region_data_stats(&padded, &whole(), None, Some(&ex), None, SigmaClip::default()),
            Err(RegionError::AllExcluded { shape: "box" })
        );
        let nan = Array2::from_elem((6, 6), f32::NAN);
        assert_eq!(
            region_data_stats(&nan, &whole(), None, None, None, SigmaClip::default()),
            Err(RegionError::Empty { shape: "box" })
        );
        assert_eq!(
            RegionError::AllExcluded { shape: "circle" }.to_string(),
            "circle region has no pixels left after exclusion (DQ or exclude regions)"
        );
    }

    #[test]
    fn region_stats_with_err_plane_reports_sum_err_and_weighted_mean() {
        let arr = known_4x4();
        let err = Array2::from_elem((6, 6), 0.5f32);
        let s = region_data_stats(&arr, &whole(), None, None, Some(&err), SigmaClip::default()).unwrap();
        assert!((s.sum_err.unwrap() - 0.5 * 4.0).abs() < 1e-9, "sum_err={:?}", s.sum_err);
        assert!((s.weighted_mean.unwrap() - s.mean).abs() < 1e-9, "weighted_mean={:?}", s.weighted_mean);
        assert_eq!(s.count, 16);
        assert_eq!(s.sum, 136.0);

        let mut varied = err.clone();
        varied[[1, 1]] = 2.0;
        let s = region_data_stats(&arr, &whole(), None, None, Some(&varied), SigmaClip::default()).unwrap();
        assert!((s.sum_err.unwrap() - (15.0f64 * 0.25 + 4.0).sqrt()).abs() < 1e-9);
        let expected_weighted = (4.0 * 135.0 + 0.25) / (15.0 * 4.0 + 0.25);
        assert!((s.weighted_mean.unwrap() - expected_weighted).abs() < 1e-9, "{:?}", s.weighted_mean);

        let mut nan_err = err.clone();
        nan_err[[2, 2]] = f32::NAN;
        let s = region_data_stats(&arr, &whole(), None, None, Some(&nan_err), SigmaClip::default()).unwrap();
        assert!((s.sum_err.unwrap() - 0.5 * 15f64.sqrt()).abs() < 1e-9);
        assert!((s.weighted_mean.unwrap() - (136.0 - 6.0) / 15.0).abs() < 1e-9);
        assert_eq!((s.count, s.n_no_err, s.sum), (15, 1, 130.0));

        let mut zero_err = err.clone();
        zero_err[[1, 1]] = 0.0;
        let s = region_data_stats(&arr, &whole(), None, None, Some(&zero_err), SigmaClip::default()).unwrap();
        assert!((s.sum_err.unwrap() - 0.5 * 15f64.sqrt()).abs() < 1e-9);
        assert!((s.weighted_mean.unwrap() - 135.0 / 15.0).abs() < 1e-9);

        let mut nan_arr = known_4x4();
        nan_arr[[1, 1]] = f32::NAN;
        let mut ex = Array2::<u8>::zeros((6, 6));
        ex[[4, 4]] = 1;
        let s = region_data_stats(&nan_arr, &whole(), None, Some(&ex), Some(&err), SigmaClip::default()).unwrap();
        assert_eq!(s.count, 14);
        assert!((s.sum_err.unwrap() - 0.5 * 14f64.sqrt()).abs() < 1e-9);
        assert!((s.weighted_mean.unwrap() - s.mean).abs() < 1e-9);

        let wrong = Array2::from_elem((3, 3), 0.5f32);
        let s = region_data_stats(&arr, &whole(), None, None, Some(&wrong), SigmaClip::default()).unwrap();
        assert!(s.sum_err.is_none() && s.weighted_mean.is_none());

        let all_nan_err = Array2::from_elem((6, 6), f32::NAN);
        assert!(matches!(
            region_data_stats(&arr, &whole(), None, None, Some(&all_nan_err), SigmaClip::default()),
            Err(RegionError::NoUsableError { .. })
        ));

        let point = RegionShape::Point { x: 2.0, y: 2.0 };
        let s = region_data_stats(&arr, &point, None, None, Some(&err), SigmaClip::default()).unwrap();
        assert_eq!(s.sum_err, Some(0.5));
        assert_eq!(s.weighted_mean, Some(s.mean));
    }

    #[test]
    fn pixels_whose_error_is_not_a_finite_positive_number_are_left_out_and_counted() {
        let arr = Array2::from_elem((10, 10), 1.0f32);
        let mut err = Array2::from_elem((10, 10), 1.0f32);
        for x in 0..10 {
            err[[0, x]] = f32::NAN;
        }
        err[[1, 0]] = f32::INFINITY;
        err[[1, 1]] = -1.0;
        err[[1, 2]] = 0.0;
        let frame = RegionShape::Box { x: 4.5, y: 4.5, width: 10.0, height: 10.0, angle: 0.0 };
        let s = region_data_stats(&arr, &frame, None, None, Some(&err), SigmaClip::default()).unwrap();
        assert_eq!(s.count, 87, "a pixel without a usable error stayed in the sum");
        assert_eq!(s.sum, 87.0);
        assert!((s.sum_err.unwrap() - 87f64.sqrt()).abs() < 1e-12, "{:?}", s.sum_err);
        assert_eq!(s.n_no_err, 13);
        let without_err = region_data_stats(&arr, &frame, None, None, None, SigmaClip::default()).unwrap();
        assert_eq!((without_err.count, without_err.n_no_err), (100, 0));
    }

    #[test]
    fn region_stats_clips_outlier() {
        let mut arr = Array2::from_elem((8, 8), 10.0f32);
        for y in 0..8 {
            for x in 0..8 {
                arr[[y, x]] = 10.0 + ((x * 7 + y * 3) % 5) as f32 * 0.1;
            }
        }
        let clean_sum = arr.iter().map(|&v| v as f64).sum::<f64>() - arr[[4, 4]] as f64;
        let clean_mean = clean_sum / 63.0;
        arr[[4, 4]] = 1000.0;
        let region = RegionShape::Box { x: 3.5, y: 3.5, width: 8.0, height: 8.0, angle: 0.0 };
        let s = region_data_stats(&arr, &region, None, None, None, SigmaClip::default()).unwrap();
        assert_eq!(s.n_rejected, 1);
        assert!((s.clipped_mean - clean_mean).abs() < 1e-6, "{} vs {clean_mean}", s.clipped_mean);
        assert!(s.clipped_sigma < 1.0);
    }

    #[test]
    fn region_stats_reports_no_clipped_mean_when_every_pixel_is_rejected() {
        let arr = known_4x4();
        let s = region_data_stats(&arr, &whole(), None, None, None, SigmaClip { sigma: -1.0, maxiters: 5 }).unwrap();
        assert_eq!(s.n_rejected, 16);
        assert!(s.clipped_mean.is_nan(), "clipped_mean {}", s.clipped_mean);
        let j = serde_json::to_value(&s).unwrap();
        assert!(j["clipped_mean"].is_null(), "{j}");
        assert!(j["clipped_median"].is_null() && j["clipped_sigma"].is_null(), "{j}");
        assert_eq!(j["mean"], 8.5);
    }

    #[test]
    fn without_padding_moves_exact_zeros_out_and_keeps_errors_aligned() {
        let arr = Array2::from_shape_vec((1, 5), vec![0.0, -1.0, f32::NAN, 0.0, 3.0]).unwrap();
        let err = Array2::from_shape_vec((1, 5), vec![9.0, 1.0, 9.0, 9.0, 3.0]).unwrap();
        let line = RegionShape::Line { x1: 0.0, y1: 0.0, x2: 4.0, y2: 0.0 };
        let all = line.masked_values_with_err(&arr, Some(&err), None);
        assert_eq!((all.values.len(), all.n_padding), (4, 0));
        let mv = all.without_padding();
        assert_eq!(mv.values, vec![-1.0, 3.0]);
        assert_eq!(mv.errors, vec![1.0, 3.0]);
        assert_eq!((mv.n_inside, mv.n_nan, mv.n_padding), (5, 1, 2));
        let no_err = line.masked_values(&arr, None).without_padding();
        assert_eq!(no_err.values, vec![-1.0, 3.0]);
        assert!(no_err.errors.is_empty());
    }

    fn drizzled_edge() -> Array2<f32> {
        Array2::from_shape_fn((12, 12), |(y, x)| if x < 6 { 0.0 } else { ((x + 2 * y) % 5) as f32 - 2.5 })
    }

    fn brute_values(arr: &Array2<f32>, shape: &RegionShape, keep: impl Fn(f32) -> bool) -> Vec<f32> {
        let (rows, cols) = arr.dim();
        pixel_set(shape, rows, cols).into_iter().map(|(x, y)| arr[[y, x]]).filter(|v| keep(*v)).collect()
    }

    #[test]
    fn region_data_stats_excludes_padding_and_keeps_negative_data() {
        let arr = drizzled_edge();
        let full = RegionShape::Box { x: 5.5, y: 5.5, width: 12.0, height: 12.0, angle: 0.0 };
        let s = region_data_stats(&arr, &full, None, None, None, SigmaClip::default()).unwrap();
        let mut data = brute_values(&arr, &full, |v| v != 0.0);
        assert_eq!(data.len(), 72);
        let expected = finite_slice_stats(&mut data);
        assert_eq!((s.count, s.n_padding, s.n_nan), (72, 72, 0));
        assert_eq!(s.min, -2.5);
        assert_eq!(s.max, 1.5);
        assert_eq!(s.median, expected.median);
        assert!((s.mean - expected.mean).abs() < 1e-12, "{} vs {}", s.mean, expected.mean);
        assert_ne!(s.median, 0.0);
    }

    #[test]
    fn zero_rule_auto_keeps_the_zeros_of_a_poisson_count_image_in_region_statistics() {
        use crate::core::imaging::stats::zero_rule_fixture::{assert_close, case};
        let counts = case("poisson_counts");
        let want = counts.expected("region", "auto");
        let s = region_data_stats(&counts.image, &counts.circle(), None, None, None, SigmaClip::default()).unwrap();
        assert_eq!((s.count, s.n_padding, s.n_nan), (want.count, want.zeros_left_out, 0), "zeros of a count image are data");
        assert_close("mean", s.mean, want.mean);
        assert_eq!(s.median, want.median);
        assert_close("sum", s.sum, want.sum);
    }

    #[test]
    fn zero_rule_auto_leaves_out_the_zero_border_of_a_float_mosaic_in_region_statistics() {
        use crate::core::imaging::stats::zero_rule_fixture::{assert_close, case};
        let mosaic = case("zero_border_mosaic");
        let want = mosaic.expected("region", "auto");
        let s = region_data_stats(&mosaic.image, &mosaic.circle(), None, None, None, SigmaClip::default()).unwrap();
        assert_eq!((s.count, s.n_padding, s.n_nan), (want.count, want.zeros_left_out, 0));
        assert_close("mean", s.mean, want.mean);
        assert_eq!(s.median, want.median);
        let inside_border = circle(2.0, 12.0, 2.0);
        assert_eq!(
            region_data_stats(&mosaic.image, &inside_border, None, None, None, SigmaClip::default()),
            Err(RegionError::OnlyPadding { shape: "circle" })
        );
    }

    #[test]
    fn region_data_stats_background_and_errors_skip_padding() {
        let arr = drizzled_edge();
        let src = circle(8.0, 6.0, 1.5);
        let bg = RegionShape::Annulus { x: 8.0, y: 6.0, r_inner: 2.0, r_outer: 5.0 };
        let s = region_data_stats(&arr, &src, Some(&bg), None, None, SigmaClip::default()).unwrap();
        let b = s.background.clone().expect("background");
        let mut ring = brute_values(&arr, &bg, |v| v != 0.0);
        assert!(brute_values(&arr, &bg, |v| v == 0.0).len() > 10);
        assert_eq!(b.count, ring.len() as u64);
        assert_eq!(b.median, exact_median_mut(&mut ring));

        let err = Array2::from_shape_fn((12, 12), |(_, x)| if x < 6 { 1000.0f32 } else { 0.5 });
        let full = RegionShape::Box { x: 5.5, y: 5.5, width: 12.0, height: 12.0, angle: 0.0 };
        let s = region_data_stats(&arr, &full, None, None, Some(&err), SigmaClip::default()).unwrap();
        assert!((s.sum_err.unwrap() - 0.5 * 72f64.sqrt()).abs() < 1e-9, "sum_err {:?}", s.sum_err);
        assert!((s.weighted_mean.unwrap() - s.mean).abs() < 1e-9);

        let inside_padding = circle(2.0, 6.0, 1.0);
        assert_eq!(
            region_data_stats(&arr, &inside_padding, None, None, None, SigmaClip::default()),
            Err(RegionError::OnlyPadding { shape: "circle" })
        );
        let nan = Array2::from_elem((6, 6), f32::NAN);
        assert_eq!(
            region_data_stats(&nan, &whole(), None, None, None, SigmaClip::default()),
            Err(RegionError::Empty { shape: "box" })
        );
    }

    #[test]
    fn region_stats_with_background_annulus() {
        let mut arr = Array2::from_elem((32, 32), 5.0f32);
        for y in 0..32 {
            for x in 0..32 {
                arr[[y, x]] = 5.0 + ((x + y) % 3) as f32;
            }
        }
        let src = circle(16.0, 16.0, 3.0);
        let bg = RegionShape::Annulus { x: 16.0, y: 16.0, r_inner: 6.0, r_outer: 10.0 };
        let s = region_data_stats(&arr, &src, Some(&bg), None, None, SigmaClip::default()).unwrap();
        let b = s.background.clone().expect("background");
        let bg_mv = bg.masked_values(&arr, None);
        assert_eq!(b.count, bg_mv.values.len() as u64);
        let net = s.sum - b.median * s.count as f64;
        assert!((s.net_sum.unwrap() - net).abs() < 1e-9);
        assert!(b.sigma > 0.0);
        let n = s.count as f64;
        let net_err = (n * b.sigma * b.sigma + n * n * b.sigma * b.sigma / b.count as f64).sqrt();
        assert!((s.net_err.unwrap() - net_err).abs() < 1e-9);
        assert!((s.net_snr.unwrap() - net / net_err).abs() < 1e-9);
    }

    fn source_on_a_three_level_sky() -> Array2<f32> {
        Array2::from_shape_fn((32, 32), |(y, x)| {
            let sky = 5.0 + ((x + y) % 3) as f32;
            let dx = x as f64 - 16.0;
            let dy = y as f64 - 16.0;
            if dx * dx + dy * dy <= 9.0 { sky + 20.0 } else { sky }
        })
    }

    #[test]
    fn net_snr_includes_the_background_level_error() {
        let arr = source_on_a_three_level_sky();
        let src = circle(16.0, 16.0, 3.0);
        let bg = RegionShape::Annulus { x: 16.0, y: 16.0, r_inner: 6.0, r_outer: 10.0 };
        let s = region_data_stats(&arr, &src, Some(&bg), None, None, SigmaClip::default()).unwrap();
        let b = s.background.clone().expect("background");
        assert_eq!((s.count, b.count, b.median), (29, 204, 6.0));
        assert!((b.sigma - 1.4826).abs() < 1e-12, "sigma {}", b.sigma);
        assert_eq!(s.net_sum, Some(585.0));
        let snr = s.net_snr.unwrap();
        assert!(
            (snr - 68.559_871_439_690_55).abs() < 1e-9,
            "net_snr {snr}: 585 / sqrt(29 sigma^2 + 29^2 sigma^2 / 204) is 68.5599; the pixel noise alone gives 73.2711"
        );
        assert!((s.net_err.unwrap() - 8.532_688_112_091_95).abs() < 1e-9, "net_err {:?}", s.net_err);
        assert_eq!(s.net_err_terms, Some(NET_ERR_TERMS_BACKGROUND_SCATTER));
        assert_eq!(s.sum_err, None);

        let err = Array2::from_elem((32, 32), 1.0f32);
        let s = region_data_stats(&arr, &src, Some(&bg), None, Some(&err), SigmaClip::default()).unwrap();
        assert!((s.sum_err.unwrap() - 29f64.sqrt()).abs() < 1e-12, "sum_err {:?}", s.sum_err);
        assert!(
            (s.net_err.unwrap() - 6.169_423_504_529_033).abs() < 1e-9,
            "net_err {:?}: sqrt(29 + 29^2 sigma^2 / 204) is 6.1694; the ERR plane alone gives 5.3852",
            s.net_err
        );
        assert!((s.net_snr.unwrap() - 94.822_474_023_795_89).abs() < 1e-9, "net_snr {:?}", s.net_snr);
        assert_eq!(s.net_err_terms, Some(NET_ERR_TERMS_ERR_PLANE));
    }

    #[test]
    fn net_error_is_absent_without_a_background_and_without_any_noise_estimate() {
        let src = circle(16.0, 16.0, 3.0);
        let bg = RegionShape::Annulus { x: 16.0, y: 16.0, r_inner: 6.0, r_outer: 10.0 };
        let err = Array2::from_elem((32, 32), 0.5f32);

        let arr = source_on_a_three_level_sky();
        let unlinked = region_data_stats(&arr, &src, None, None, Some(&err), SigmaClip::default()).unwrap();
        assert!(unlinked.sum_err.is_some());
        assert_eq!((unlinked.net_sum, unlinked.net_err, unlinked.net_err_terms, unlinked.net_snr), (None, None, None, None));

        let flat = Array2::from_elem((32, 32), 5.0f32);
        let scatterless = region_data_stats(&flat, &src, Some(&bg), None, None, SigmaClip::default()).unwrap();
        assert_eq!(scatterless.background.as_ref().map(|b| b.sigma), Some(0.0));
        assert_eq!(scatterless.net_sum, Some(0.0));
        assert_eq!((scatterless.net_err, scatterless.net_err_terms, scatterless.net_snr), (None, None, None));

        let from_err_plane = region_data_stats(&flat, &src, Some(&bg), None, Some(&err), SigmaClip::default()).unwrap();
        assert_eq!(from_err_plane.net_err, from_err_plane.sum_err);
        assert_eq!(from_err_plane.net_err_terms, Some(NET_ERR_TERMS_ERR_PLANE));
        assert_eq!(from_err_plane.net_snr, Some(0.0));
    }

    fn star_on_a_three_level_sky() -> Array2<f32> {
        Array2::from_shape_fn((64, 64), |(y, x)| {
            let dx = x as f64 - 32.0;
            let dy = y as f64 - 32.0;
            let star = 5000.0 * (-(dx * dx + dy * dy) / 8.0).exp();
            (100.0 + ((x + y) % 3) as f64 + star) as f32
        })
    }

    fn relative_gap(measured: f64, reference: f64) -> f64 {
        (measured / reference - 1.0).abs()
    }

    #[test]
    fn a_circle_with_a_linked_annulus_reports_the_flux_error_of_aperture_photometry_up_to_edge_pixels() {
        let arr = star_on_a_three_level_sky();
        let src = circle(32.0, 32.0, 6.0);
        let bg = RegionShape::Annulus { x: 32.0, y: 32.0, r_inner: 12.0, r_outer: 18.0 };
        let cfg = PhotometryConfig { aperture_radius: Some(6.0), sky_annulus: Some((12.0, 18.0)), ..PhotometryConfig::default() };

        let region = region_data_stats(&arr, &src, Some(&bg), None, None, SigmaClip::default()).unwrap();
        let star = measure_star_full(&arr, None, None, None, 32.0, 32.0, &cfg).unwrap();
        assert!(!star.err_used);
        let (net, net_err, net_snr) = (region.net_sum.unwrap(), region.net_err.unwrap(), region.net_snr.unwrap());
        assert!(relative_gap(net, star.net_flux) < 0.01, "net flux: region {net}, photometry {}", star.net_flux);
        assert!(relative_gap(net_err, star.flux_err) < 0.01, "error from the sky scatter: region {net_err}, photometry {}", star.flux_err);
        assert!(relative_gap(net_snr, star.snr) < 0.01, "snr: region {net_snr}, photometry {}", star.snr);

        let err = Array2::from_elem((64, 64), 2.0f32);
        let region = region_data_stats(&arr, &src, Some(&bg), None, Some(&err), SigmaClip::default()).unwrap();
        let star = measure_star_full(&arr, Some(&err), None, None, 32.0, 32.0, &cfg).unwrap();
        assert!(star.err_used);
        let net_err = region.net_err.unwrap();
        assert!(relative_gap(net_err, star.flux_err) < 0.04, "error from the ERR plane: region {net_err}, photometry {}", star.flux_err);
    }

    #[test]
    fn region_stats_empty_and_empty_background_error() {
        let arr = known_4x4();
        let off = circle(100.0, 100.0, 2.0);
        assert_eq!(
            region_data_stats(&arr, &off, None, None, None, SigmaClip::default()),
            Err(RegionError::Empty { shape: "circle" })
        );
        let nan = Array2::from_elem((6, 6), f32::NAN);
        assert!(matches!(
            region_data_stats(&nan, &whole(), None, None, None, SigmaClip::default()),
            Err(RegionError::Empty { shape: "box" })
        ));
        let bg = RegionShape::Annulus { x: 100.0, y: 100.0, r_inner: 1.0, r_outer: 2.0 };
        assert_eq!(
            region_data_stats(&arr, &whole(), Some(&bg), None, None, SigmaClip::default()),
            Err(RegionError::Invalid("background region is empty".into()))
        );
        let s = region_data_stats(&arr, &RegionShape::Point { x: 1.0, y: 1.0 }, None, None, None, SigmaClip::default()).unwrap();
        assert_eq!(s.count, 1);
        assert_eq!(s.std, 0.0);
    }

    #[test]
    fn radial_profile_on_constant_image() {
        let arr = Array2::from_elem((32, 32), 7.0f32);
        let p = radial_profile(&arr, 16.0, 16.0, 5.0, None, None).unwrap();
        assert_eq!(p.bins.len(), 5);
        assert_eq!(p.bins[0].count, 1);
        assert_eq!(p.bins[1].count, 8);
        for b in &p.bins {
            assert_eq!(b.mean, Some(7.0));
            assert_eq!(b.median, Some(7.0));
        }
        assert!((p.bins[4].cumulative_sum - 7.0 * p.bins.iter().map(|b| b.count as f64).sum::<f64>()).abs() < 1e-9);
        let p = radial_profile(&arr, 16.0, 16.0, 5.0, Some((6.0, 9.0)), None).unwrap();
        let bg = p.background.expect("background");
        assert_eq!(bg.median, 7.0);
        for b in &p.bins {
            assert_eq!(b.mean, Some(0.0));
            assert_eq!(b.cumulative_sum, 0.0);
        }
    }

    #[test]
    fn radial_profile_gaussian_is_non_increasing_and_validates() {
        let mut arr = zeros(64, 64);
        for y in 0..64 {
            for x in 0..64 {
                let d2 = (x as f64 - 32.0).powi(2) + (y as f64 - 32.0).powi(2);
                arr[[y, x]] = (100.0 * (-d2 / 18.0).exp()) as f32;
            }
        }
        let p = radial_profile(&arr, 32.0, 32.0, 10.0, None, None).unwrap();
        for k in 1..5 {
            assert!(p.bins[k].mean.unwrap() <= p.bins[k - 1].mean.unwrap(), "bin {k}");
        }
        assert!(p.bins[0].std.is_some());
        assert!(radial_profile(&arr, 32.0, 32.0, 0.0, None, None).is_err());
        assert!(radial_profile(&arr, 32.0, 32.0, MAX_RADIAL_RADIUS + 1.0, None, None).is_err());
        assert!(radial_profile(&arr, 32.0, 32.0, f64::NAN, None, None).is_err());
        assert!(radial_profile(&arr, 32.0, 32.0, 3.0, Some((5.0, 4.0)), None).is_err());
        let far = radial_profile(&arr, 200.0, 200.0, 3.0, None, None).unwrap();
        assert!(far.bins.iter().all(|b| b.count == 0 && b.mean.is_none()));
    }

    #[test]
    fn line_cut_horizontal_and_bilinear_plane() {
        let mut arr = zeros(8, 8);
        for y in 0..8 {
            for x in 0..8 {
                arr[[y, x]] = x as f32;
            }
        }
        let lc = line_cut(&arr, 0.0, 3.0, 5.0, 3.0, None).unwrap();
        assert_eq!(lc.n_samples, 6);
        assert_eq!(lc.values, (0..6).map(|i| Some(i as f64)).collect::<Vec<_>>());
        assert_eq!(lc.distance, (0..6).map(|i| i as f64).collect::<Vec<_>>());
        let mut plane = zeros(8, 8);
        for y in 0..8 {
            for x in 0..8 {
                plane[[y, x]] = (2 * x + 3 * y) as f32;
            }
        }
        let lc = line_cut(&plane, 0.5, 0.25, 6.7, 5.9, None).unwrap();
        for (i, v) in lc.values.iter().enumerate() {
            let expected = 2.0 * lc.xs[i] + 3.0 * lc.ys[i];
            assert!((v.unwrap() - expected).abs() < 1e-5, "sample {i}");
        }
        let lc = line_cut(&plane, 7.0, 7.0, 7.0, 7.0, None).unwrap();
        assert_eq!(lc.n_samples, 1);
        assert_eq!(lc.values, vec![Some(35.0)]);
    }

    #[test]
    fn line_cut_keeps_only_on_image_samples_and_excluded_become_none() {
        let arr = Array2::from_elem((8, 8), 1.0f32);
        let lc = line_cut(&arr, 4.0, 4.0, 10.0, 4.0, None).unwrap();
        let close = |a: &[f64], b: &[f64]| a.len() == b.len() && a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-9);
        assert_eq!(lc.length, 6.0);
        assert_eq!(lc.n_samples, 4);
        assert!(close(&lc.distance, &[0.0, 1.0, 2.0, 3.0]), "{:?}", lc.distance);
        assert!(close(&lc.xs, &[4.0, 5.0, 6.0, 7.0]), "{:?}", lc.xs);
        assert!(lc.values.iter().all(|v| *v == Some(1.0)));
        let entering = line_cut(&arr, -3.0, 2.0, 3.0, 2.0, None).unwrap();
        assert!(close(&entering.distance, &[3.0, 4.0, 5.0, 6.0]), "{:?}", entering.distance);
        assert_eq!(line_cut(&arr, 20.0, 20.0, 30.0, 25.0, None), Err(RegionError::OffImage));
        let mut ex = Array2::<u8>::zeros((8, 8));
        ex[[4, 2]] = 1;
        let lc = line_cut(&arr, 0.0, 4.0, 4.0, 4.0, Some(&ex)).unwrap();
        assert_eq!(lc.values, vec![Some(1.0), None, None, Some(1.0), Some(1.0)]);
        let lc = line_cut(&arr, 0.0, 4.0, 4.0, 4.0, None).unwrap();
        assert!(lc.values.iter().all(|v| *v == Some(1.0)));
        assert!(line_cut(&arr, f64::NAN, 0.0, 1.0, 1.0, None).is_err());
    }

    #[test]
    fn far_line_endpoints_are_clipped_before_sampling() {
        let arr = Array2::from_shape_fn((64, 64), |(y, x)| (y * 64 + x) as f32);
        let huge = RegionShape::Line { x1: 1.0, y1: 1.0, x2: 1e12, y2: 1e12 }.masked_values(&arr, None);
        let short = RegionShape::Line { x1: 1.0, y1: 1.0, x2: 70.0, y2: 70.0 }.masked_values(&arr, None);
        assert_eq!(huge.n_inside, 63);
        assert_eq!(huge.values, short.values);
        let backwards = RegionShape::Line { x1: -1e12, y1: 10.0, x2: 5.0, y2: 10.0 }.masked_values(&arr, None);
        assert_eq!(backwards.values, (0..=5).map(|x| (10 * 64 + x) as f32).collect::<Vec<_>>());
        let lc = line_cut(&arr, 4.25, 4.0, 1e7, 4.0, None).unwrap();
        assert_eq!(lc.n_samples, 59);
        assert!((lc.xs[58] - 62.25).abs() < 1e-5, "{}", lc.xs[58]);
        assert!((lc.distance[58] - 58.0).abs() < 1e-5);
        let lc = line_cut(&arr, 4.0, 4.0, 1e15, 1e15, None).unwrap();
        assert!(lc.n_samples > 0 && lc.n_samples < 100, "{}", lc.n_samples);
    }

    #[test]
    fn system_parse_and_names() {
        assert_eq!(RegionSystem::parse("image").unwrap(), RegionSystem::Image);
        assert_eq!(RegionSystem::parse("PHYSICAL").unwrap(), RegionSystem::Physical);
        assert_eq!(RegionSystem::parse("fk5").unwrap(), RegionSystem::Fk5);
        assert_eq!(RegionSystem::parse(" Icrs ").unwrap(), RegionSystem::Icrs);
        assert_eq!(RegionSystem::parse("galactic"), Err(RegionError::UnsupportedSystem("galactic".into())));
        assert!(RegionSystem::Fk5.is_sky() && !RegionSystem::Image.is_sky() && !RegionSystem::Physical.is_sky());
        assert_eq!(RegionSystem::Icrs.name(), "icrs");
        assert_eq!(RegionSystem::Physical.name(), "physical");
        assert_eq!(serde_json::to_string(&RegionSystem::Fk5).unwrap(), "\"fk5\"");
        assert_eq!(RegionSystem::default(), RegionSystem::Image);
        let circle = RegionShape::Circle { x: 1.0, y: 1.0, r: 1.0 };
        assert_eq!(
            shape_to_pixel(&circle, RegionSystem::Physical, None),
            Err(RegionError::UnsupportedSystem("physical".into()))
        );
    }

    #[test]
    fn physical_map_applies_ltv_and_ltm() {
        let header = super::test_support::make_header(&[("LTV1", "-100"), ("LTV2", "-40.5"), ("LTM1_1", "0.5"), ("LTM2_2", "0.5")]);
        let map = PhysicalMap::from_header(&header);
        let (ix, iy) = map.physical_to_image(300.0, 181.0);
        assert!((ix - 50.0).abs() < 1e-12 && (iy - 50.0).abs() < 1e-12, "({ix},{iy})");
        let (px, py) = map.image_to_physical(ix, iy);
        assert!((px - 300.0).abs() < 1e-12 && (py - 181.0).abs() < 1e-12);
        let circle = RegionShape::Circle { x: 300.0, y: 181.0, r: 8.0 };
        let image = physical_to_image_shape(&circle, &map).unwrap();
        assert_eq!(image, RegionShape::Circle { x: 50.0, y: 50.0, r: 4.0 });
        assert_eq!(image_to_physical_shape(&image, &map).unwrap(), circle);
        assert_eq!(PhysicalMap::from_header(&super::test_support::make_header(&[])), PhysicalMap::identity());
        let degenerate = super::test_support::make_header(&[("LTM1_1", "0"), ("LTM2_2", "0")]);
        assert_eq!(PhysicalMap::from_header(&degenerate), PhysicalMap::identity());
    }

    fn ellipse_form(rx: f64, ry: f64, angle: f64) -> [f64; 3] {
        let (s, c) = angle.to_radians().sin_cos();
        [rx * rx * c * c + ry * ry * s * s, (rx * rx - ry * ry) * s * c, rx * rx * s * s + ry * ry * c * c]
    }

    #[test]
    fn flipped_physical_axis_mirrors_box_and_ellipse_angles() {
        let map = PhysicalMap::from_header(&super::test_support::make_header(&[("LTM1_1", "-1"), ("LTV1", "101")]));
        let physical_box = RegionShape::Box { x: 40.0, y: 20.0, width: 10.0, height: 4.0, angle: 30.0 };
        let RegionShape::Box { x, y, width, height, angle } = physical_to_image_shape(&physical_box, &map).unwrap() else {
            panic!("box must stay a box under a flip");
        };
        assert!((x - 61.0).abs() < 1e-12 && (y - 20.0).abs() < 1e-12, "({x},{y})");
        assert!((width - 10.0).abs() < 1e-12 && (height - 4.0).abs() < 1e-12, "{width} x {height}");
        assert!(same_axis(angle, 150.0), "box angle {angle}");
        let back = image_to_physical_shape(&RegionShape::Box { x, y, width, height, angle }, &map).unwrap();
        let RegionShape::Box { angle: back_angle, .. } = &back else { panic!("{back:?}") };
        assert!(same_axis(*back_angle, 30.0), "round trip angle {back_angle}");

        let physical_ellipse = RegionShape::Ellipse { x: 40.0, y: 20.0, rx: 6.0, ry: 3.0, angle: 30.0 };
        let RegionShape::Ellipse { rx, ry, angle, .. } = physical_to_image_shape(&physical_ellipse, &map).unwrap() else {
            panic!("ellipse must stay an ellipse");
        };
        assert!((rx - 6.0).abs() < 1e-12 && (ry - 3.0).abs() < 1e-12);
        assert!(same_axis(angle, 150.0), "ellipse angle {angle}");
    }

    #[test]
    fn anisotropic_binning_scales_each_physical_axis() {
        let map = PhysicalMap::from_header(&super::test_support::make_header(&[("LTM1_1", "0.5"), ("LTM2_2", "1")]));
        let axis_box = RegionShape::Box { x: 40.0, y: 20.0, width: 20.0, height: 10.0, angle: 0.0 };
        assert_eq!(
            physical_to_image_shape(&axis_box, &map).unwrap(),
            RegionShape::Box { x: 20.0, y: 20.0, width: 10.0, height: 10.0, angle: 0.0 }
        );
        assert_eq!(
            physical_to_image_shape(&RegionShape::Circle { x: 40.0, y: 20.0, r: 8.0 }, &map).unwrap(),
            RegionShape::Ellipse { x: 20.0, y: 20.0, rx: 4.0, ry: 8.0, angle: 0.0 }
        );

        let rotated_box = RegionShape::Box { x: 40.0, y: 20.0, width: 20.0, height: 10.0, angle: 30.0 };
        let RegionShape::Polygon { points } = physical_to_image_shape(&rotated_box, &map).unwrap() else {
            panic!("a rotated box under anisotropic binning is a parallelogram");
        };
        let (s, c) = 30f64.to_radians().sin_cos();
        let corner = |su: f64, sv: f64| {
            let px = 40.0 + 0.5 * (su * 20.0 * c - sv * 10.0 * s);
            let py = 20.0 + 0.5 * (su * 20.0 * s + sv * 10.0 * c);
            map.physical_to_image(px, py)
        };
        for (p, (su, sv)) in points.iter().zip([(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)]) {
            let (ex, ey) = corner(su, sv);
            assert!((p[0] - ex).abs() < 1e-9 && (p[1] - ey).abs() < 1e-9, "{p:?} vs ({ex},{ey})");
        }

        let image_ellipse = RegionShape::Ellipse { x: 20.0, y: 20.0, rx: 6.0, ry: 3.0, angle: 30.0 };
        let physical = image_to_physical_shape(&image_ellipse, &map).unwrap();
        let RegionShape::Ellipse { rx, ry, angle, .. } = physical_to_image_shape(&physical, &map).unwrap() else {
            panic!("ellipse must stay an ellipse");
        };
        let (got, want) = (ellipse_form(rx, ry, angle), ellipse_form(6.0, 3.0, 30.0));
        assert!(got.iter().zip(want).all(|(g, w)| (g - w).abs() < 1e-9), "{got:?} vs {want:?}");
    }

    fn east_right_cd(deg: f64) -> [[f64; 2]; 2] {
        let s = 1.0 / 3600.0;
        let (sn, cs) = deg.to_radians().sin_cos();
        [[cs * s, -sn * s], [sn * s, cs * s]]
    }

    fn true_sky_angle(cd: [[f64; 2]; 2], image_angle: f64) -> f64 {
        let (s, c) = image_angle.to_radians().sin_cos();
        let xi = cd[0][0] * c + cd[0][1] * s;
        let eta = cd[1][0] * c + cd[1][1] * s;
        eta.atan2(-xi).to_degrees()
    }

    fn same_axis(a: f64, b: f64) -> bool {
        let d = (a - b).rem_euclid(180.0);
        d < 1e-9 || 180.0 - d < 1e-9
    }

    #[test]
    fn east_right_header_mirrors_box_and_ellipse_angles() {
        for (rotation, image_angle) in [(0.0, 30.0), (30.0, 10.0), (-55.0, 120.0)] {
            let cd = east_right_cd(rotation);
            let wcs = WcsTransform::from_header(&header_with_cd(cd)).unwrap();
            let expected = true_sky_angle(cd, image_angle);
            for shape in [
                RegionShape::Box { x: 50.0, y: 50.0, width: 10.0, height: 4.0, angle: image_angle },
                RegionShape::Ellipse { x: 50.0, y: 50.0, rx: 10.0, ry: 4.0, angle: image_angle },
            ] {
                let sky = shape_to_sky(&shape, RegionSystem::Icrs, Some(&wcs)).unwrap();
                let sky_angle = match sky {
                    RegionShape::Box { angle, .. } | RegionShape::Ellipse { angle, .. } => angle,
                    other => panic!("{other:?}"),
                };
                assert!(same_axis(sky_angle, expected), "rot {rotation} img {image_angle}: {sky_angle} vs {expected}");
                let back = shape_to_pixel(&sky, RegionSystem::Icrs, Some(&wcs)).unwrap();
                let back_angle = match back {
                    RegionShape::Box { angle, .. } | RegionShape::Ellipse { angle, .. } => angle,
                    other => panic!("{other:?}"),
                };
                assert!(same_axis(back_angle, image_angle), "round trip {back_angle} vs {image_angle}");
            }
        }
        let flipped = WcsTransform::from_header(&header_with_cd(east_right_cd(0.0))).unwrap();
        let sky = shape_to_sky(
            &RegionShape::Box { x: 50.0, y: 50.0, width: 10.0, height: 4.0, angle: 30.0 },
            RegionSystem::Fk5,
            Some(&flipped),
        )
        .unwrap();
        match sky {
            RegionShape::Box { angle, .. } => assert!((angle - 150.0).abs() < 1e-9, "{angle}"),
            other => panic!("{other:?}"),
        }
        let rotated = WcsTransform::from_header(&header_with_cd(rotated_cd(30.0))).unwrap();
        for image_angle in [0.0, 15.0, 100.0] {
            let sky = shape_to_sky(
                &RegionShape::Box { x: 50.0, y: 50.0, width: 10.0, height: 4.0, angle: image_angle },
                RegionSystem::Icrs,
                Some(&rotated),
            )
            .unwrap();
            if let RegionShape::Box { angle, .. } = sky {
                assert!(same_axis(angle, true_sky_angle(rotated_cd(30.0), image_angle)), "{angle}");
            }
        }
    }

    #[test]
    fn north_up_header_maps_crval_to_crpix() {
        let wcs = WcsTransform::from_header(&header_with_cd(north_up_cd())).unwrap();
        assert!(wcs_north_angle_deg(&wcs).abs() < 1e-12);
        let sky = RegionShape::Circle { x: 150.0, y: 2.0, r: 3.5 };
        let px = shape_to_pixel(&sky, RegionSystem::Icrs, Some(&wcs)).unwrap();
        match px {
            RegionShape::Circle { x, y, r } => {
                assert!((x - 49.5).abs() < 1e-6, "x {x}");
                assert!((y - 49.5).abs() < 1e-6, "y {y}");
                assert!((r - 3.5).abs() < 1e-9, "r {r}");
            }
            other => panic!("{other:?}"),
        }
        let sky_box = RegionShape::Box { x: 150.0, y: 2.0, width: 10.0, height: 5.0, angle: 20.0 };
        match shape_to_pixel(&sky_box, RegionSystem::Icrs, Some(&wcs)).unwrap() {
            RegionShape::Box { width, height, angle, .. } => {
                assert!((width - 10.0).abs() < 1e-9 && (height - 5.0).abs() < 1e-9);
                assert!((angle - 20.0).abs() < 1e-12);
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(shape_to_pixel(&sky, RegionSystem::Image, None).unwrap(), sky);
    }

    fn assert_shape_close(a: &RegionShape, b: &RegionShape, pos_tol: f64, ang_tol: f64) {
        match (a, b) {
            (
                RegionShape::Box { x, y, width, height, angle },
                RegionShape::Box { x: x2, y: y2, width: w2, height: h2, angle: a2 },
            ) => {
                assert!((x - x2).abs() < pos_tol && (y - y2).abs() < pos_tol, "{a:?} vs {b:?}");
                assert!((width - w2).abs() < pos_tol && (height - h2).abs() < pos_tol, "{a:?} vs {b:?}");
                assert!((angle - a2).abs() < ang_tol, "{a:?} vs {b:?}");
            }
            (
                RegionShape::Ellipse { x, y, rx, ry, angle },
                RegionShape::Ellipse { x: x2, y: y2, rx: rx2, ry: ry2, angle: a2 },
            ) => {
                assert!((x - x2).abs() < pos_tol && (y - y2).abs() < pos_tol, "{a:?} vs {b:?}");
                assert!((rx - rx2).abs() < pos_tol && (ry - ry2).abs() < pos_tol, "{a:?} vs {b:?}");
                assert!((angle - a2).abs() < ang_tol, "{a:?} vs {b:?}");
            }
            (RegionShape::Polygon { points }, RegionShape::Polygon { points: p2 }) => {
                assert_eq!(points.len(), p2.len());
                for (p, q) in points.iter().zip(p2) {
                    assert!((p[0] - q[0]).abs() < pos_tol && (p[1] - q[1]).abs() < pos_tol, "{a:?} vs {b:?}");
                }
            }
            _ => panic!("shape kinds differ: {a:?} vs {b:?}"),
        }
    }

    #[test]
    fn rotated_header_round_trips_through_fk5_and_icrs() {
        let wcs = WcsTransform::from_header(&header_with_cd(rotated_cd(30.0))).unwrap();
        let north = wcs_north_angle_deg(&wcs);
        assert!((north.abs() - 30.0).abs() < 1e-9, "north {north}");
        let shapes = vec![
            RegionShape::Box { x: 40.0, y: 60.0, width: 12.0, height: 6.0, angle: 15.0 },
            RegionShape::Ellipse { x: 55.25, y: 45.75, rx: 8.0, ry: 3.0, angle: 100.0 },
            RegionShape::Polygon { points: vec![[10.0, 10.0], [80.0, 12.0], [40.0, 70.0]] },
        ];
        for s in &shapes {
            for system in [RegionSystem::Fk5, RegionSystem::Icrs] {
                let sky = shape_to_sky(s, system, Some(&wcs)).unwrap();
                let back = shape_to_pixel(&sky, system, Some(&wcs)).unwrap();
                assert_shape_close(s, &back, 1e-6, 1e-9);
            }
        }
        let fk5 = shape_to_sky(&shapes[0], RegionSystem::Fk5, Some(&wcs)).unwrap();
        let icrs = shape_to_sky(&shapes[0], RegionSystem::Icrs, Some(&wcs)).unwrap();
        if let (RegionShape::Box { x: xa, y: ya, .. }, RegionShape::Box { x: xb, y: yb, .. }) = (&fk5, &icrs) {
            let sep = crate::core::astrometry::wcs::angular_separation(*xa, *ya, *xb, *yb) * 3600.0;
            assert!(sep > 0.0 && sep < 0.1, "fk5/icrs separation {sep} arcsec");
        } else {
            panic!("expected boxes");
        }
    }

    #[test]
    fn sky_conversion_errors() {
        let sky = RegionShape::Circle { x: 150.0, y: 2.0, r: 3.5 };
        assert_eq!(shape_to_pixel(&sky, RegionSystem::Fk5, None), Err(RegionError::WcsRequired));
        assert_eq!(shape_to_sky(&sky, RegionSystem::Icrs, None), Err(RegionError::WcsRequired));
        let wcs = WcsTransform::from_header(&header_with_cd(north_up_cd())).unwrap();
        let far = RegionShape::Circle { x: 330.0, y: -2.0, r: 3.5 };
        assert_eq!(shape_to_pixel(&far, RegionSystem::Icrs, Some(&wcs)), Err(RegionError::OffImage));
    }

    const SB_FRAME: usize = 256;
    const SB_CENTRE: f64 = 128.0;
    const SB_SCALE_LENGTH: f64 = 12.0;
    const SB_PEAK: f64 = 1000.0;
    const SB_AXIS_RATIO: f64 = 0.6;
    const SB_ANGLE_DEG: f64 = 30.0;
    const R50_PER_SCALE_LENGTH: f64 = 1.678;
    const PETROSIAN_PER_EFFECTIVE_RADIUS: f64 = 2.16;

    fn exponential_disk(axis_ratio: f64, angle_deg: f64) -> Array2<f32> {
        Array2::from_shape_fn((SB_FRAME, SB_FRAME), |(y, x)| {
            let (u, v) = rot_index_to_local(x as f64 - SB_CENTRE, y as f64 - SB_CENTRE, angle_deg);
            let r_ell = u.hypot(v / axis_ratio);
            (SB_PEAK * (-r_ell / SB_SCALE_LENGTH).exp()) as f32
        })
    }

    fn inclined_disk_profile(shape: &RegionShape) -> EllipticalProfile {
        let arr = exponential_disk(SB_AXIS_RATIO, SB_ANGLE_DEG);
        let (x, y, sma, e, angle) = ellipse_geometry(shape).unwrap();
        elliptical_profile(&arr, x, y, sma, e, angle, 1.0, None, None).unwrap()
    }

    #[test]
    fn elliptical_profile_recovers_the_scale_length_of_an_inclined_exponential_disk() {
        let sma_max = 64.0;
        let shape = RegionShape::Ellipse {
            x: SB_CENTRE,
            y: SB_CENTRE,
            rx: sma_max,
            ry: sma_max * SB_AXIS_RATIO,
            angle: SB_ANGLE_DEG,
        };
        let profile = inclined_disk_profile(&shape);
        assert_eq!(profile.bins.len(), 64);
        assert!((profile.ellipticity - (1.0 - SB_AXIS_RATIO)).abs() < 1e-12);
        assert_eq!(profile.angle_deg, SB_ANGLE_DEG);

        let fit: Vec<(f64, f64)> = profile
            .bins
            .iter()
            .filter(|b| b.sma >= 4.0 && b.sma <= 60.0)
            .map(|b| (b.sma, b.mean.unwrap().ln()))
            .collect();
        let n = fit.len() as f64;
        let mean_x = fit.iter().map(|p| p.0).sum::<f64>() / n;
        let mean_y = fit.iter().map(|p| p.1).sum::<f64>() / n;
        let sxy: f64 = fit.iter().map(|p| (p.0 - mean_x) * (p.1 - mean_y)).sum();
        let sxx: f64 = fit.iter().map(|p| (p.0 - mean_x).powi(2)).sum();
        let h = -sxx / sxy;
        assert!((h - SB_SCALE_LENGTH).abs() / SB_SCALE_LENGTH < 0.02, "fitted scale length {h}");

        for b in profile.bins.iter().filter(|b| b.sma > 3.0) {
            let expected = SB_PEAK * (-b.sma / SB_SCALE_LENGTH).exp();
            let mean = b.mean.unwrap();
            assert!((mean - expected).abs() / expected < 0.01, "sma {} mean {mean} expected {expected}", b.sma);
            assert!(b.count > 0 && b.cumulative_count >= b.count);
        }
        let last = profile.bins.last().unwrap();
        assert_eq!(last.cumulative_count, profile.bins.iter().map(|b| b.count).sum::<u64>());
    }

    #[test]
    fn ellipse_geometry_swaps_the_axes_so_a_tall_ellipse_gives_the_same_bins() {
        let sma_max = 64.0;
        let wide = RegionShape::Ellipse {
            x: SB_CENTRE,
            y: SB_CENTRE,
            rx: sma_max,
            ry: sma_max * SB_AXIS_RATIO,
            angle: SB_ANGLE_DEG,
        };
        let tall = RegionShape::Ellipse {
            x: SB_CENTRE,
            y: SB_CENTRE,
            rx: sma_max * SB_AXIS_RATIO,
            ry: sma_max,
            angle: SB_ANGLE_DEG - 90.0,
        };
        assert_eq!(ellipse_geometry(&wide).unwrap(), ellipse_geometry(&tall).unwrap());
        assert_eq!(inclined_disk_profile(&wide).bins, inclined_disk_profile(&tall).bins);
        assert_eq!(
            ellipse_geometry(&RegionShape::Circle { x: 1.0, y: 2.0, r: 3.0 }).unwrap(),
            (1.0, 2.0, 3.0, 0.0, 0.0)
        );
    }

    #[test]
    fn encircled_and_petrosian_radii_of_a_pure_exponential_match_the_analytic_multiples() {
        let arr = exponential_disk(1.0, 0.0);
        let sma_max = 8.0 * SB_SCALE_LENGTH;
        let profile = elliptical_profile(&arr, SB_CENTRE, SB_CENTRE, sma_max, 0.0, 0.0, 1.0, None, None).unwrap();
        let r50 = encircled_radius_from_bins(&profile.bins, 0.5).unwrap();
        let expected_r50 = R50_PER_SCALE_LENGTH * SB_SCALE_LENGTH;
        assert!((r50 - expected_r50).abs() / expected_r50 < 0.03, "r50 {r50} expected {expected_r50}");
        let petrosian = petrosian_radius(&profile.bins, PETROSIAN_ETA).unwrap();
        let expected_petrosian = PETROSIAN_PER_EFFECTIVE_RADIUS * expected_r50;
        assert!(
            (petrosian - expected_petrosian).abs() / expected_petrosian < 0.03,
            "petrosian {petrosian} expected {expected_petrosian}"
        );
        let r80 = encircled_radius_from_bins(&profile.bins, 0.8).unwrap();
        let r90 = encircled_radius_from_bins(&profile.bins, 0.9).unwrap();
        assert!(r50 < r80 && r80 < r90 && r90 < sma_max, "{r50} {r80} {r90}");
        assert_eq!(encircled_radius_from_bins(&profile.bins, 0.0), None);
        assert_eq!(encircled_radius_from_bins(&profile.bins, 1.5), None);
        assert_eq!(encircled_radius_from_bins(&[], 0.5), None);
    }

    #[test]
    fn elliptical_profile_drops_excluded_pixels_from_the_count_but_not_the_mean() {
        let arr = Array2::<f32>::from_elem((64, 64), 5.0);
        let excluded = Array2::from_shape_fn((64, 64), |(y, x)| u8::from((x + y) % 3 == 0));
        let full = elliptical_profile(&arr, 32.0, 32.0, 10.0, 0.2, 45.0, 2.0, None, None).unwrap();
        let masked = elliptical_profile(&arr, 32.0, 32.0, 10.0, 0.2, 45.0, 2.0, None, Some(&excluded)).unwrap();
        assert_eq!(full.bins.len(), 5);
        assert_eq!(masked.bins.len(), 5);
        for (a, b) in full.bins.iter().zip(&masked.bins) {
            assert!(b.count < a.count, "bin {} count {} vs {}", a.sma, b.count, a.count);
            assert_eq!(a.mean, Some(5.0));
            assert_eq!(b.mean, Some(5.0));
            assert_eq!(b.median, Some(5.0));
            assert_eq!(b.std, Some(0.0));
            assert_eq!(a.sma_outer - a.sma_inner, 2.0);
        }
        assert_eq!(petrosian_radius(&full.bins, PETROSIAN_ETA), None);
        let empty = elliptical_profile(&Array2::<f32>::zeros((0, 0)), 3.0, 3.0, 4.0, 0.0, 0.0, 1.0, None, None).unwrap();
        assert!(empty.bins.iter().all(|b| b.count == 0 && b.mean.is_none()));
        assert_eq!(encircled_radius_from_bins(&empty.bins, 0.5), None);
    }

    #[test]
    fn elliptical_profile_subtracts_the_median_of_any_background_region() {
        let arr = Array2::from_shape_fn((64, 64), |(y, x)| if (x as f64 - 32.0).hypot(y as f64 - 32.0) < 6.0 { 12.0 } else { 2.0 });
        let bg = RegionShape::Box { x: 10.0, y: 10.0, width: 8.0, height: 8.0, angle: 0.0 };
        let profile = elliptical_profile(&arr, 32.0, 32.0, 4.0, 0.0, 0.0, 1.0, Some(&bg), None).unwrap();
        assert_eq!(profile.background.as_ref().map(|b| b.median), Some(2.0));
        assert!(profile.bins.iter().all(|b| b.mean == Some(10.0) && b.median == Some(10.0)));
        let off = RegionShape::Circle { x: 500.0, y: 500.0, r: 2.0 };
        let err = elliptical_profile(&arr, 32.0, 32.0, 4.0, 0.0, 0.0, 1.0, Some(&off), None).unwrap_err();
        assert_eq!(err, RegionError::Invalid("background region is empty".into()));
    }

    #[test]
    fn elliptical_profile_refuses_out_of_range_bin_widths_and_ellipse_geometry_refuses_boxes() {
        let arr = Array2::<f32>::from_elem((16, 16), 1.0);
        for bin_width in [0.25, 100.0, f64::NAN] {
            let err = elliptical_profile(&arr, 8.0, 8.0, 5.0, 0.0, 0.0, bin_width, None, None).unwrap_err();
            assert!(err.to_string().contains("bin_width must be in [0.5, 64] px"), "{err}");
        }
        for ellipticity in [-0.1, 0.96, f64::INFINITY] {
            let err = elliptical_profile(&arr, 8.0, 8.0, 5.0, ellipticity, 0.0, 1.0, None, None).unwrap_err();
            assert!(err.to_string().contains("ellipticity must be in [0, 0.95]"), "{err}");
        }
        assert!(elliptical_profile(&arr, 8.0, 8.0, 0.0, 0.0, 0.0, 1.0, None, None).is_err());
        assert!(elliptical_profile(&arr, 8.0, 8.0, MAX_RADIAL_RADIUS + 1.0, 0.0, 0.0, 1.0, None, None).is_err());
        assert!(elliptical_profile(&arr, f64::NAN, 8.0, 5.0, 0.0, 0.0, 1.0, None, None).is_err());
        assert!(elliptical_profile(&arr, 8.0, 8.0, 5.0, 0.0, f64::NAN, 1.0, None, None).is_err());
        let boxed = RegionShape::Box { x: 8.0, y: 8.0, width: 4.0, height: 2.0, angle: 0.0 };
        let err = ellipse_geometry(&boxed).unwrap_err();
        assert!(err.to_string().contains("needs a circle or ellipse region, got box"), "{err}");
        assert!(ellipse_geometry(&RegionShape::Ellipse { x: 8.0, y: 8.0, rx: 0.0, ry: 2.0, angle: 0.0 }).is_err());
        assert_eq!(petrosian_radius(&[], PETROSIAN_ETA), None);
    }

    #[test]
    fn elliptical_profile_ends_at_the_drawn_ellipse_when_sma_max_is_not_a_multiple_of_the_bin_width() {
        let arr = Array2::<f32>::from_elem((64, 64), 1.0);
        let inside = circle(32.0, 32.0, 10.0).masked_values(&arr, None).values.len() as u64;
        let profile = elliptical_profile(&arr, 32.0, 32.0, 10.0, 0.0, 0.0, 4.0, None, None).unwrap();
        assert_eq!(profile.bins.len(), 3);
        let last = profile.bins.last().unwrap();
        assert_eq!((last.sma_inner, last.sma_outer, last.sma), (8.0, 10.0, 9.0));
        assert_eq!(last.cumulative_count, inside);
        assert_eq!(last.cumulative_sum, inside as f64);

        let on_boundary = circle(32.0, 32.0, 12.0).masked_values(&arr, None).values.len() as u64;
        let exact = elliptical_profile(&arr, 32.0, 32.0, 12.0, 0.0, 0.0, 4.0, None, None).unwrap();
        assert_eq!(exact.bins.last().unwrap().cumulative_count, on_boundary);

        let disk = exponential_disk(SB_AXIS_RATIO, SB_ANGLE_DEG);
        let sma_max = 33.0;
        let profile =
            elliptical_profile(&disk, SB_CENTRE, SB_CENTRE, sma_max, 1.0 - SB_AXIS_RATIO, SB_ANGLE_DEG, 32.0, None, None)
                .unwrap();
        let last = profile.bins.last().unwrap();
        assert_eq!((last.sma_outer, last.sma), (sma_max, 32.5));
        let expected = SB_PEAK * (-last.sma / SB_SCALE_LENGTH).exp();
        let mean = last.mean.unwrap();
        assert!((mean - expected).abs() / expected < 0.02, "last bin at sma {} has mean {mean}, expected {expected}", last.sma);
        assert!(encircled_radius_from_bins(&profile.bins, 0.9).unwrap() <= sma_max);
    }

    #[test]
    fn elliptical_profile_skips_zero_padding_in_bins_and_background_like_region_stats() {
        let arr = Array2::from_shape_fn((64, 64), |(_, x)| if x >= 40 { 0.0f32 } else { 100.5 });
        let bg = RegionShape::Box { x: 40.0, y: 20.0, width: 20.0, height: 20.0, angle: 0.0 };
        let region_bg = region_data_stats(&arr, &bg, Some(&bg), None, None, SigmaClip::default()).unwrap().background.unwrap();
        assert_eq!((region_bg.median, region_bg.count), (100.5, 210));

        let raw = elliptical_profile(&arr, 36.0, 40.0, 8.0, 0.0, 0.0, 1.0, None, None).unwrap();
        assert!(raw.bins.iter().all(|b| b.mean == Some(100.5)), "{:?}", raw.bins);
        let valid = circle(36.0, 40.0, 8.0).masked_values(&arr, None).without_padding().values.len() as u64;
        assert_eq!(raw.bins.last().unwrap().cumulative_count, valid);

        let subtracted = elliptical_profile(&arr, 36.0, 40.0, 8.0, 0.0, 0.0, 1.0, Some(&bg), None).unwrap();
        assert_eq!(subtracted.background, Some(region_bg));
        assert!(subtracted.bins.iter().all(|b| b.mean == Some(0.0) && b.cumulative_sum == 0.0));

        let all_padding = RegionShape::Box { x: 55.0, y: 20.0, width: 6.0, height: 6.0, angle: 0.0 };
        assert_eq!(
            elliptical_profile(&arr, 36.0, 40.0, 8.0, 0.0, 0.0, 1.0, Some(&all_padding), None).unwrap_err(),
            RegionError::Invalid("background region is empty".into())
        );
    }

    #[test]
    fn zero_rule_profiles_follow_the_region_rule_of_the_plane() {
        let counts = Array2::from_shape_fn((64, 64), |(_, x)| if x >= 40 { 0.0f32 } else { 100.0 });
        let inside = circle(36.0, 40.0, 8.0).masked_values(&counts, None);
        let zeros_inside = inside.values.iter().filter(|v| **v == 0.0).count() as u64;
        assert!(zeros_inside > 0);
        let measured = elliptical_profile(&counts, 36.0, 40.0, 8.0, 0.0, 0.0, 1.0, None, None).unwrap();
        assert_eq!(measured.bins.last().unwrap().cumulative_count, inside.values.len() as u64, "zeros of an integer image stay in the bins");
        assert_eq!(measured.zero_rule, ZeroOutcome { requested: ZeroRule::Auto, applied: ZeroRule::Data, zeros_left_out: 0, nonfinite_left_out: 0 });
        let total: f64 = inside.values.iter().map(|&v| v as f64).sum();
        assert_eq!(measured.bins.last().unwrap().cumulative_sum, total);

        let padded = counts.mapv(|v| if v == 0.0 { 0.0 } else { 100.5 });
        let profile = elliptical_profile(&padded, 36.0, 40.0, 8.0, 0.0, 0.0, 1.0, None, None).unwrap();
        assert_eq!(profile.zero_rule.applied, ZeroRule::Padding);
        assert_eq!(profile.zero_rule.zeros_left_out, zeros_inside);
        let forced = elliptical_profile_with_zero_rule(&padded, 36.0, 40.0, 8.0, 0.0, 0.0, 1.0, None, None, ZeroDecision::forced(ZeroRule::Data)).unwrap();
        assert_eq!(forced.bins.last().unwrap().cumulative_count, inside.values.len() as u64);

        let radial = radial_profile(&counts, 40.0, 32.0, 6.0, None, None).unwrap();
        assert!(radial.bins.iter().all(|b| b.count > 0), "{:?}", radial.bins);
        assert_eq!(radial.zero_rule.applied, ZeroRule::Data);
        let radial_padded = radial_profile(&padded, 40.0, 32.0, 6.0, None, None).unwrap();
        assert_eq!(radial_padded.zero_rule.applied, ZeroRule::Padding);
        assert!(radial_padded.zero_rule.zeros_left_out > 0);
    }

    #[test]
    fn zero_rule_region_statistics_report_the_rule_and_a_forced_rule_overrides_auto() {
        use crate::core::imaging::stats::zero_rule_fixture::{assert_close, case};
        for (name, forced, other) in [("poisson_counts", ZeroRule::Padding, "padding"), ("zero_border_mosaic", ZeroRule::Data, "data")] {
            let golden = case(name);
            let auto = region_data_stats(&golden.image, &golden.circle(), None, None, None, SigmaClip::default()).unwrap();
            let want = golden.expected("region", "auto");
            assert_eq!(auto.zero_rule.applied.name(), golden.auto_applied);
            assert_eq!(auto.zero_rule.zeros_left_out, want.zeros_left_out);
            assert_eq!(auto.zero_rule.zeros_left_out, auto.n_padding);
            let s = region_data_stats_with_zero_rule(&golden.image, &golden.circle(), None, None, None, SigmaClip::default(), ZeroDecision::forced(forced))
                .unwrap();
            let want = golden.expected("region", other);
            assert_eq!((s.count, s.n_padding), (want.count, want.zeros_left_out), "{name} forced {other}");
            assert_close(&format!("{name} mean"), s.mean, want.mean);
            assert_eq!(s.median, want.median);
            assert_eq!(s.zero_rule, ZeroOutcome { requested: forced, applied: forced, zeros_left_out: want.zeros_left_out, nonfinite_left_out: 0 });
        }
        let nan = Array2::from_elem((6, 6), f32::NAN);
        assert_eq!(region_data_stats(&nan, &circle(3.0, 3.0, 2.0), None, None, None, SigmaClip::default()), Err(RegionError::Empty { shape: "circle" }));
    }

    #[test]
    fn radial_profile_skips_zero_padding_in_bins_and_background_like_region_stats() {
        let arr = Array2::from_shape_fn((64, 64), |(_, x)| if x >= 40 { 0.0f32 } else { 100.5 });
        let annulus = RegionShape::Annulus { x: 40.0, y: 32.0, r_inner: 8.0, r_outer: 12.0 };
        let region_bg = region_data_stats(&arr, &circle(30.0, 32.0, 2.0), Some(&annulus), None, None, SigmaClip::default())
            .unwrap()
            .background
            .unwrap();
        assert_eq!(region_bg.median, 100.5);

        let raw = radial_profile(&arr, 40.0, 32.0, 6.0, None, None).unwrap();
        assert_eq!((raw.bins[0].count, raw.bins[0].mean), (0, None));
        assert!(raw.bins.iter().skip(1).all(|b| b.count > 0 && b.mean == Some(100.5)), "{:?}", raw.bins);

        let subtracted = radial_profile(&arr, 40.0, 32.0, 6.0, Some((8.0, 12.0)), None).unwrap();
        assert_eq!(subtracted.background, Some(region_bg));
        assert!(subtracted.bins.iter().skip(1).all(|b| b.mean == Some(0.0)), "{:?}", subtracted.bins);
    }

    #[test]
    fn elliptical_profile_leaves_the_std_of_a_single_pixel_bin_undefined() {
        let arr = Array2::<f32>::from_elem((21, 21), 2.0);
        let profile = elliptical_profile(&arr, 10.0, 10.0, 5.0, 0.0, 0.0, 1.0, None, None).unwrap();
        assert_eq!(profile.bins[0].count, 1);
        assert_eq!(profile.bins[0].mean, Some(2.0));
        assert_eq!(profile.bins[0].std, None);
        assert!(profile.bins[1].count > 1);
        assert_eq!(profile.bins[1].std, Some(0.0));
    }

    #[test]
    fn ellipse_geometry_reports_the_major_axis_angle_within_half_a_turn() {
        let tall = RegionShape::Ellipse { x: 8.0, y: 8.0, rx: 8.0, ry: 16.0, angle: 300.0 };
        assert_eq!(ellipse_geometry(&tall).unwrap(), (8.0, 8.0, 16.0, 0.5, 30.0));
        let imported = RegionShape::Ellipse { x: 8.0, y: 8.0, rx: 16.0, ry: 8.0, angle: -5.0 };
        assert_eq!(ellipse_geometry(&imported).unwrap().4, 175.0);
        let half_turn = RegionShape::Ellipse { x: 8.0, y: 8.0, rx: 16.0, ry: 8.0, angle: 180.0 };
        assert_eq!(ellipse_geometry(&half_turn).unwrap().4, 0.0);
        let just_below_zero = RegionShape::Ellipse { x: 8.0, y: 8.0, rx: 16.0, ry: 8.0, angle: -1e-15 };
        let wrapped = ellipse_geometry(&just_below_zero).unwrap().4;
        assert!((0.0..180.0).contains(&wrapped), "{wrapped}");
    }

    #[test]
    fn elliptical_profile_of_a_subnormal_radius_has_one_bin_instead_of_none() {
        let arr = Array2::<f32>::from_elem((8, 8), 1.0);
        let profile = elliptical_profile(&arr, 4.0, 4.0, f64::from_bits(1), 0.0, 0.0, MAX_SB_BIN_WIDTH, None, None).unwrap();
        assert_eq!(profile.bins.len(), 1);
        assert_eq!(profile.bins[0].count, 1);
    }

    const NORTH_ORACLE: &str = "scripts/oracle/wcs_review_goldens.py, astropy 8.0.2";
    const NORTH_REFERENCE_PIXEL: (f64, f64) = (29.0, 69.0);
    const NORTH_IMAGE_ANGLE_DEG: f64 = 25.0;
    const NORTH_TOLERANCE_DEG: f64 = 1e-7;
    const NORTH_DEFAULT_POLE_ROWS: usize = 2;

    type RegionNorthCase = (&'static str, (&'static str, &'static str), [&'static str; 4], &'static [(&'static str, &'static str)], bool, [f64; 2]);

    const REGION_NORTH_CASES: &[RegionNorthCase] = &[
        ("TAN", ("150.0", "2.2"), ["-0.0090630778703665", "-0.004226182617406995", "-0.004226182617406995", "0.0090630778703665"], &[("LONPOLE", "180.0")], false, [114.9999999999449, -1.868593532675962e-13]),
        ("CAR", ("30.0", "40.0"), ["0.007660444431189781", "0.006427876096865392", "-0.006427876096865392", "0.007660444431189781"], &[("LONPOLE", "0.0")], true, [129.99999999998138, -164.9999999999195]),
        ("CAR", ("30.0", "40.0"), ["-0.01", "0.0", "0.0", "0.01"], &[("LONPOLE", "30.0")], false, [118.97673223107313, -3.976732231194242]),
        ("CAR", ("187.25", "-20.0"), ["0.007660444431189781", "0.006427876096865392", "-0.006427876096865392", "0.007660444431189781"], &[("LONPOLE", "-120.0"), ("LATPOLE", "-90.0")], true, [-89.08074256179695, -24.08074256191483]),
        ("MER", ("30.0", "40.0"), ["-0.01", "0.0", "0.0", "0.01"], &[("LONPOLE", "30.0")], false, [118.97673223100453, -3.9767322312118702]),
        ("COO", ("30.0", "40.0"), ["-0.01", "0.0", "0.0", "0.01"], &[("PV2_1", "45.0"), ("PV2_2", "25.0"), ("LONPOLE", "90.0")], false, [122.95483532676596, -7.954835326717022]),
        ("ZEA", ("30.0", "40.0"), ["-0.01", "0.0", "0.0", "0.01"], &[("LONPOLE", "150.0")], false, [120.00000000000436, -5.0000000000067795]),
        ("SIN", ("30.0", "40.0"), ["0.007660444431189781", "0.006427876096865392", "-0.006427876096865392", "0.007660444431189781"], &[("LONPOLE", "120.0")], true, [70.00000000001371, 135.00000000000045]),
        ("TAN", ("150.0", "2.2"), ["-0.01", "0.0", "0.0", "0.01"], &[("LONPOLE", "170.0")], false, [99.99999999996814, 14.99999999998825]),
        ("CAR", ("12.5", "75.0"), ["-0.0090630778703665", "-0.004226182617406995", "-0.004226182617406995", "0.0090630778703665"], &[("LONPOLE", "10.0")], false, [156.15217983508163, -41.15217983514425]),
    ];

    fn describe_north_case(case: &RegionNorthCase) -> String {
        let (projection, crval, matrix, extra, _, _) = case;
        format!("{projection} at CRVAL ({}, {}), CD {matrix:?}, {extra:?}", crval.0, crval.1)
    }

    fn north_case_wcs(case: &RegionNorthCase) -> WcsTransform {
        let (projection, crval, matrix, extra, _, _) = case;
        let (ctype1, ctype2) = (format!("RA---{projection}"), format!("DEC--{projection}"));
        let mut cards = vec![
            ("NAXIS1", "100"),
            ("NAXIS2", "100"),
            ("CTYPE1", ctype1.as_str()),
            ("CTYPE2", ctype2.as_str()),
            ("CRPIX1", "30.0"),
            ("CRPIX2", "70.0"),
            ("CRVAL1", crval.0),
            ("CRVAL2", crval.1),
            ("CD1_1", matrix[0]),
            ("CD1_2", matrix[1]),
            ("CD2_1", matrix[2]),
            ("CD2_2", matrix[3]),
        ];
        cards.extend(extra.iter().copied());
        WcsTransform::from_header(&super::test_support::make_header(&cards)).unwrap_or_else(|error| panic!("{}: no WCS: {error:#}", describe_north_case(case)))
    }

    fn turn_gap_deg(a: f64, b: f64) -> f64 {
        ((a - b + 180.0).rem_euclid(360.0) - 180.0).abs()
    }

    fn north_angle_astropy_measures_deg(case: &RegionNorthCase) -> f64 {
        let north_from_x = case.5[0];
        if case.4 {
            north_from_x - 90.0
        } else {
            90.0 - north_from_x
        }
    }

    fn angle_of(shape: &RegionShape) -> f64 {
        match shape {
            RegionShape::Box { angle, .. } | RegionShape::Ellipse { angle, .. } => *angle,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_north_angle_of_a_header_with_a_turned_pole_is_the_one_astropy_measures_on_the_sky() {
        let mut disagreements = Vec::new();
        for case in &REGION_NORTH_CASES[NORTH_DEFAULT_POLE_ROWS..] {
            let north = wcs_north_angle_deg(&north_case_wcs(case));
            let expected = north_angle_astropy_measures_deg(case);
            let gap = turn_gap_deg(north, expected);
            if !(gap < NORTH_TOLERANCE_DEG) {
                disagreements.push(format!("{}: north angle {north} deg, astropy {expected} deg, {gap:e} deg apart", describe_north_case(case)));
            }
        }
        assert!(disagreements.is_empty(), "{} disagreements with {NORTH_ORACLE}:\n{}", disagreements.len(), disagreements.join("\n"));
    }

    #[test]
    fn a_header_with_the_default_pole_keeps_the_north_angle_of_its_matrix_bit_for_bit() {
        for case in &REGION_NORTH_CASES[..NORTH_DEFAULT_POLE_ROWS] {
            let (cd12, cd22) = (case.2[1].parse::<f64>().unwrap(), case.2[3].parse::<f64>().unwrap());
            let from_the_matrix = cd12.atan2(cd22).to_degrees();
            let north = wcs_north_angle_deg(&north_case_wcs(case));
            assert_eq!(north.to_bits(), from_the_matrix.to_bits(), "{}: {north} vs {from_the_matrix}", describe_north_case(case));
            let gap = turn_gap_deg(from_the_matrix, north_angle_astropy_measures_deg(case));
            assert!(gap < 1e-9, "{}: the matrix north angle is {gap:e} deg from {NORTH_ORACLE}", describe_north_case(case));
        }
    }

    #[test]
    fn box_and_ellipse_angles_on_a_header_with_a_turned_pole_follow_the_sky_as_astropy_maps_it() {
        let (x, y) = NORTH_REFERENCE_PIXEL;
        let mut disagreements = Vec::new();
        for case in REGION_NORTH_CASES {
            let wcs = north_case_wcs(case);
            for shape in [
                RegionShape::Box { x, y, width: 12.0, height: 5.0, angle: NORTH_IMAGE_ANGLE_DEG },
                RegionShape::Ellipse { x, y, rx: 6.0, ry: 2.5, angle: NORTH_IMAGE_ANGLE_DEG },
            ] {
                let sky = shape_to_sky(&shape, RegionSystem::Icrs, Some(&wcs)).unwrap();
                let gap = turn_gap_deg(angle_of(&sky), case.5[1]);
                if !(gap < NORTH_TOLERANCE_DEG) {
                    disagreements.push(format!("{}: {shape:?} has sky angle {} deg, astropy {} deg, {gap:e} deg apart", describe_north_case(case), angle_of(&sky), case.5[1]));
                }
                let back = shape_to_pixel(&sky, RegionSystem::Icrs, Some(&wcs)).unwrap();
                assert!(turn_gap_deg(angle_of(&back), NORTH_IMAGE_ANGLE_DEG) < 1e-9, "{}: round trip {back:?}", describe_north_case(case));
            }
        }
        assert!(disagreements.is_empty(), "{} disagreements with {NORTH_ORACLE}:\n{}", disagreements.len(), disagreements.join("\n"));
    }
}
