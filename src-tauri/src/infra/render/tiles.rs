use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use ndarray::Array2;
use rayon::prelude::*;

pub const MIN_TILE_SIZE: usize = 64;
pub const MAX_TILE_SIZE: usize = 1024;
pub const TILE_OVERLAP: usize = 1;

#[derive(Debug, Clone)]
pub struct TileParams {
    pub tile_size: usize,
}

fn validated_tile_size(params: &TileParams) -> Result<usize> {
    let size = params.tile_size;
    if !(MIN_TILE_SIZE..=MAX_TILE_SIZE).contains(&size) {
        anyhow::bail!("tile_size must be between {MIN_TILE_SIZE} and {MAX_TILE_SIZE} pixels, got {size}");
    }
    Ok(size)
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct TileLevel {
    pub level: usize,
    pub width: usize,
    pub height: usize,
    pub cols: usize,
    pub rows: usize,
    pub scale_factor: f64,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct TilePyramid {
    pub tile_size: usize,
    pub tile_overlap: usize,
    pub original_width: usize,
    pub original_height: usize,
    pub levels: Vec<TileLevel>,
    pub base_dir: String,
}

fn tile_span(index: usize, tile_size: usize, len: usize) -> (usize, usize) {
    let start = (index * tile_size).saturating_sub(if index > 0 { TILE_OVERLAP } else { 0 });
    let end = ((index + 1) * tile_size + TILE_OVERLAP).min(len);
    (start, end.max(start))
}

fn tile_image_side(tile_size: usize) -> usize {
    tile_size + 2 * TILE_OVERLAP
}

fn downsample_2x(data: &Array2<f32>) -> Array2<f32> {
    let (rows, cols) = data.dim();
    let new_rows = (rows + 1) / 2;
    let new_cols = (cols + 1) / 2;
    let src = data.as_slice().expect("contiguous");

    let pixels: Vec<f32> = (0..new_rows)
        .into_par_iter()
        .flat_map_iter(move |ny| {
            let y0 = ny * 2;
            let y1 = (y0 + 1).min(rows - 1);
            (0..new_cols).map(move |nx| {
                let x0 = nx * 2;
                let x1 = (x0 + 1).min(cols - 1);
                let a = src[y0 * cols + x0];
                let b = src[y0 * cols + x1];
                let c = src[y1 * cols + x0];
                let d = src[y1 * cols + x1];
                let mut sum = 0.0f64;
                let mut count = 0u32;
                if a.is_finite() { sum += a as f64; count += 1; }
                if b.is_finite() { sum += b as f64; count += 1; }
                if c.is_finite() { sum += c as f64; count += 1; }
                if d.is_finite() { sum += d as f64; count += 1; }
                if count > 0 { (sum / count as f64) as f32 } else { 0.0 }
            })
        })
        .collect();

    Array2::from_shape_vec((new_rows, new_cols), pixels).unwrap()
}

fn render_tile(
    data: &Array2<f32>,
    tile_x: usize,
    tile_y: usize,
    tile_size: usize,
    global_min: f32,
    global_max: f32,
    output_path: &str,
) -> Result<()> {
    let (rows, cols) = data.dim();
    let src = data.as_slice().expect("contiguous");

    let (x_start, x_end) = tile_span(tile_x, tile_size, cols);
    let (y_start, y_end) = tile_span(tile_y, tile_size, rows);

    let tile_w = x_end - x_start;
    let tile_h = y_end - y_start;

    if tile_w == 0 || tile_h == 0 {
        return Ok(());
    }

    let range = if global_max > global_min { global_max - global_min } else { 1.0 };
    let inv_range = 255.0 / range;

    let side = tile_image_side(tile_size);
    let mut buf = vec![0u8; side * side];

    for dy in 0..tile_h {
        let src_row = (y_start + dy) * cols;
        let dst_row = dy * side;
        for dx in 0..tile_w {
            let v = src[src_row + x_start + dx];
            buf[dst_row + dx] = if v.is_finite() {
                ((v - global_min) * inv_range).round().clamp(0.0, 255.0) as u8
            } else {
                0
            };
        }
    }

    save_tile_mono(&buf, side, output_path)
}

fn save_tile_mono(buf: &[u8], tile_size: usize, output_path: &str) -> Result<()> {
    if let Some(parent) = Path::new(output_path).parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("Failed to create tile dir {:?}", parent))?;
    }

    let file = fs::File::create(output_path)
        .with_context(|| format!("Failed to create tile {}", output_path))?;
    let bw = std::io::BufWriter::new(file);
    let encoder = image::codecs::png::PngEncoder::new_with_quality(
        bw,
        image::codecs::png::CompressionType::Fast,
        image::codecs::png::FilterType::NoFilter,
    );
    use image::ImageEncoder;
    encoder.write_image(buf, tile_size as u32, tile_size as u32, image::ExtendedColorType::L8)
        .with_context(|| format!("Failed to encode tile {}", output_path))?;
    Ok(())
}

fn compute_num_levels(width: usize, height: usize, tile_size: usize) -> usize {
    let max_dim = width.max(height) as f64;
    let ts = tile_size as f64;

    if max_dim <= ts {
        return 1;
    }

    let levels = (max_dim / ts).log2().ceil() as usize + 1;
    levels.max(1)
}

pub fn generate_tile_pyramid(
    normalized: &Array2<f32>,
    output_dir: &str,
    params: &TileParams,
) -> Result<TilePyramid> {
    let (orig_rows, orig_cols) = normalized.dim();
    let tile_size = validated_tile_size(params)?;
    let num_levels = compute_num_levels(orig_cols, orig_rows, tile_size);

    let (global_min, global_max) = (0.0f32, 1.0f32);

    fs::create_dir_all(output_dir)
        .with_context(|| format!("Failed to create tile output dir {}", output_dir))?;

    let max_level = num_levels - 1;

    let mut pyramid_stack: Vec<std::borrow::Cow<Array2<f32>>> = Vec::with_capacity(num_levels);
    pyramid_stack.push(std::borrow::Cow::Borrowed(normalized));

    for _ in 1..num_levels {
        let prev = pyramid_stack.last().unwrap();
        pyramid_stack.push(std::borrow::Cow::Owned(downsample_2x(prev)));
    }

    let mut levels = Vec::with_capacity(num_levels);

    for level in 0..num_levels {
        let stack_idx = max_level - level;
        let level_data = &pyramid_stack[stack_idx];

        let (level_rows, level_cols) = level_data.dim();
        let tile_cols = (level_cols + tile_size - 1) / tile_size;
        let tile_rows = (level_rows + tile_size - 1) / tile_size;

        let factor = 1usize << (max_level - level);
        let scale_factor = 1.0 / factor as f64;

        let level_dir = format!("{}/{}", output_dir, level);
        fs::create_dir_all(&level_dir)
            .with_context(|| format!("Failed to create level dir {}", level_dir))?;

        let tile_coords: Vec<(usize, usize)> = (0..tile_rows)
            .flat_map(|ty| (0..tile_cols).map(move |tx| (tx, ty)))
            .collect();

        tile_coords.par_iter().try_for_each(|&(tx, ty)| -> Result<()> {
            let tile_path = format!("{}/{}_{}.png", level_dir, tx, ty);
            render_tile(
                &*level_data,
                tx,
                ty,
                tile_size,
                global_min,
                global_max,
                &tile_path,
            )
        })?;

        levels.push(TileLevel {
            level,
            width: level_cols,
            height: level_rows,
            cols: tile_cols,
            rows: tile_rows,
            scale_factor,
        });
    }

    Ok(TilePyramid {
        tile_size,
        tile_overlap: TILE_OVERLAP,
        original_width: orig_cols,
        original_height: orig_rows,
        levels,
        base_dir: output_dir.to_string(),
    })
}

fn render_tile_rgb_stf(
    r: &[f32],
    g: &[f32],
    b: &[f32],
    cols: usize,
    tile_x: usize,
    tile_y: usize,
    tile_size: usize,
    rows: usize,
    fn_r: &(dyn Fn(f32) -> u8 + Send + Sync),
    fn_g: &(dyn Fn(f32) -> u8 + Send + Sync),
    fn_b: &(dyn Fn(f32) -> u8 + Send + Sync),
    output_path: &str,
) -> Result<()> {
    let (x_start, x_end) = tile_span(tile_x, tile_size, cols);
    let (y_start, y_end) = tile_span(tile_y, tile_size, rows);

    let tile_w = x_end - x_start;
    let tile_h = y_end - y_start;

    if tile_w == 0 || tile_h == 0 {
        return Ok(());
    }

    let side = tile_image_side(tile_size);
    let mut buf = vec![0u8; side * side * 3];

    for dy in 0..tile_h {
        let src_row = (y_start + dy) * cols;
        let dst_row = dy * side;
        for dx in 0..tile_w {
            let si = src_row + x_start + dx;
            let di = (dst_row + dx) * 3;
            buf[di] = fn_r(r[si]);
            buf[di + 1] = fn_g(g[si]);
            buf[di + 2] = fn_b(b[si]);
        }
    }

    save_tile_rgb(&buf, side, output_path)
}

fn save_tile_rgb(buf: &[u8], tile_size: usize, output_path: &str) -> Result<()> {
    if let Some(parent) = Path::new(output_path).parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("Failed to create tile dir {:?}", parent))?;
    }

    let file = fs::File::create(output_path)
        .with_context(|| format!("Failed to create tile {}", output_path))?;
    let bw = std::io::BufWriter::new(file);
    let encoder = image::codecs::png::PngEncoder::new_with_quality(
        bw,
        image::codecs::png::CompressionType::Fast,
        image::codecs::png::FilterType::NoFilter,
    );
    use image::ImageEncoder;
    encoder.write_image(buf, tile_size as u32, tile_size as u32, image::ExtendedColorType::Rgb8)
        .with_context(|| format!("Failed to encode tile {}", output_path))?;
    Ok(())
}

pub fn generate_tile_pyramid_rgb_stf(
    r: &Array2<f32>,
    g: &Array2<f32>,
    b: &Array2<f32>,
    output_dir: &str,
    params: &TileParams,
    fn_r: impl Fn(f32) -> u8 + Send + Sync,
    fn_g: impl Fn(f32) -> u8 + Send + Sync,
    fn_b: impl Fn(f32) -> u8 + Send + Sync,
) -> Result<TilePyramid> {
    let (orig_rows, orig_cols) = r.dim();
    if g.dim() != r.dim() || b.dim() != r.dim() {
        anyhow::bail!(
            "RGB channels have mismatched dimensions: r={:?} g={:?} b={:?}",
            r.dim(),
            g.dim(),
            b.dim()
        );
    }
    let tile_size = validated_tile_size(params)?;
    let num_levels = compute_num_levels(orig_cols, orig_rows, tile_size);

    fs::create_dir_all(output_dir)
        .with_context(|| format!("Failed to create tile output dir {}", output_dir))?;

    let max_level = num_levels - 1;

    let mut stack_r: Vec<std::borrow::Cow<Array2<f32>>> = Vec::with_capacity(num_levels);
    let mut stack_g: Vec<std::borrow::Cow<Array2<f32>>> = Vec::with_capacity(num_levels);
    let mut stack_b: Vec<std::borrow::Cow<Array2<f32>>> = Vec::with_capacity(num_levels);
    stack_r.push(std::borrow::Cow::Borrowed(r));
    stack_g.push(std::borrow::Cow::Borrowed(g));
    stack_b.push(std::borrow::Cow::Borrowed(b));

    for _ in 1..num_levels {
        let pr = stack_r.last().unwrap();
        let pg = stack_g.last().unwrap();
        let pb = stack_b.last().unwrap();
        let (dr, (dg, db)) = rayon::join(
            || downsample_2x(pr),
            || rayon::join(
                || downsample_2x(pg),
                || downsample_2x(pb),
            ),
        );
        stack_r.push(std::borrow::Cow::Owned(dr));
        stack_g.push(std::borrow::Cow::Owned(dg));
        stack_b.push(std::borrow::Cow::Owned(db));
    }

    let mut levels = Vec::with_capacity(num_levels);

    for level in 0..num_levels {
        let stack_idx = max_level - level;
        let lr = &stack_r[stack_idx];
        let lg = &stack_g[stack_idx];
        let lb = &stack_b[stack_idx];

        let (level_rows, level_cols) = lr.dim();
        let tile_cols = (level_cols + tile_size - 1) / tile_size;
        let tile_rows = (level_rows + tile_size - 1) / tile_size;
        let factor = 1usize << (max_level - level);
        let scale_factor = 1.0 / factor as f64;

        let level_dir = format!("{}/{}", output_dir, level);
        fs::create_dir_all(&level_dir)
            .with_context(|| format!("Failed to create level dir {}", level_dir))?;

        let tile_coords: Vec<(usize, usize)> = (0..tile_rows)
            .flat_map(|ty| (0..tile_cols).map(move |tx| (tx, ty)))
            .collect();

        let r_sl = lr.as_slice().context("red channel is not contiguous")?;
        let g_sl = lg.as_slice().context("green channel is not contiguous")?;
        let b_sl = lb.as_slice().context("blue channel is not contiguous")?;
        tile_coords.par_iter().try_for_each(|&(tx, ty)| -> Result<()> {
            let tile_path = format!("{}/{}_{}.png", level_dir, tx, ty);
            render_tile_rgb_stf(
                r_sl, g_sl, b_sl, level_cols,
                tx, ty, tile_size, level_rows,
                &fn_r, &fn_g, &fn_b,
                &tile_path,
            )
        })?;

        levels.push(TileLevel {
            level,
            width: level_cols,
            height: level_rows,
            cols: tile_cols,
            rows: tile_rows,
            scale_factor,
        });
    }

    Ok(TilePyramid {
        tile_size,
        tile_overlap: TILE_OVERLAP,
        original_width: orig_cols,
        original_height: orig_rows,
        levels,
        base_dir: output_dir.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_compute_num_levels() {
        assert_eq!(compute_num_levels(256, 256, 256), 1);
        assert_eq!(compute_num_levels(512, 512, 256), 2);
        assert_eq!(compute_num_levels(1024, 1024, 256), 3);
        let levels = compute_num_levels(14000, 14000, 256);
        assert!(levels >= 6 && levels <= 8);
    }

    #[test]
    fn test_downsample_2x_identity_dim() {
        let data = Array2::from_shape_vec((4, 4), vec![1.0; 16]).unwrap();
        let result = downsample_2x(&data);
        assert_eq!(result.dim(), (2, 2));
    }

    #[test]
    fn test_downsample_2x_values() {
        let data = Array2::from_shape_vec(
            (4, 4),
            vec![
                1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0, 11.0, 12.0, 13.0, 14.0,
                15.0, 16.0,
            ],
        )
            .unwrap();
        let result = downsample_2x(&data);
        assert_eq!(result.dim(), (2, 2));
        assert!((result[[0, 0]] - 3.5).abs() < 1e-4);
        assert!((result[[1, 1]] - 13.5).abs() < 1e-4);
    }

    #[test]
    fn test_downsample_2x_non_divisible() {
        let data = Array2::<f32>::ones((5, 5));
        let result = downsample_2x(&data);
        assert_eq!(result.dim(), (3, 3));
    }

    #[test]
    fn test_generate_tile_pyramid() {
        let data = Array2::from_shape_vec(
            (512, 512),
            (0..512 * 512).map(|i| (i as f32) / (512.0 * 512.0)).collect(),
        )
            .unwrap();

        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_str().unwrap();

        let params = TileParams { tile_size: 256 };
        let pyramid = generate_tile_pyramid(&data, dir, &params).unwrap();

        assert_eq!(pyramid.original_width, 512);
        assert_eq!(pyramid.original_height, 512);
        assert_eq!(pyramid.levels.len(), 2);
        assert_eq!(pyramid.levels[0].cols, 1);
        assert_eq!(pyramid.levels[0].rows, 1);
        assert_eq!(pyramid.levels[1].cols, 2);
        assert_eq!(pyramid.levels[1].rows, 2);

        assert!(Path::new(&format!("{}/0/0_0.png", dir)).exists());
        assert!(Path::new(&format!("{}/1/0_0.png", dir)).exists());
        assert!(Path::new(&format!("{}/1/1_1.png", dir)).exists());
    }

    #[test]
    fn test_tile_size_outside_the_supported_range_is_an_error_not_a_panic() {
        let data = Array2::from_elem((300, 300), 0.5f32);
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().to_str().unwrap();
        for size in [0usize, 1, MIN_TILE_SIZE - 1, MAX_TILE_SIZE + 1, 65536] {
            let err = generate_tile_pyramid(&data, out, &TileParams { tile_size: size })
                .expect_err("out-of-range tile size must be rejected");
            assert!(err.to_string().contains("tile_size"), "{err}");
            let rgb = generate_tile_pyramid_rgb_stf(
                &data, &data, &data, out, &TileParams { tile_size: size },
                |_| 0, |_| 0, |_| 0,
            );
            assert!(rgb.is_err(), "rgb tile size {size} must be rejected");
        }
        assert!(generate_tile_pyramid(&data, out, &TileParams { tile_size: MIN_TILE_SIZE }).is_ok());
    }

    #[test]
    fn test_rgb_pyramid_uses_the_stf_functions() {
        let r = Array2::from_elem((70, 70), 0.1f32);
        let g = Array2::from_elem((70, 70), 0.2f32);
        let b = Array2::from_elem((70, 70), 0.3f32);
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().to_str().unwrap();
        let pyramid = generate_tile_pyramid_rgb_stf(
            &r, &g, &b, out, &TileParams { tile_size: 64 },
            |v| (v * 100.0) as u8, |v| (v * 100.0) as u8, |v| (v * 100.0) as u8,
        )
        .unwrap();
        assert_eq!(pyramid.levels.len(), 2);
        let tile = image::open(format!("{}/1/0_0.png", out)).unwrap().into_rgb8();
        assert_eq!(tile.get_pixel(0, 0).0, [10, 20, 30]);

        let small = Array2::from_elem((10, 10), 0.3f32);
        assert!(generate_tile_pyramid_rgb_stf(
            &r, &g, &small, out, &TileParams { tile_size: 64 },
            |_| 0, |_| 0, |_| 0,
        )
        .is_err());
    }

    #[test]
    fn test_mono_tiles_map_stf_unit_range_directly() {
        let mut data = Array2::from_elem((256, 256), 0.25f32);
        data[[3, 5]] = 1.0;
        data[[7, 9]] = f32::NAN;

        let dir = tempfile::tempdir().unwrap();
        let dir_str = dir.path().to_str().unwrap();

        let params = TileParams { tile_size: 256 };
        let pyramid = generate_tile_pyramid(&data, dir_str, &params).unwrap();
        assert_eq!(pyramid.levels.len(), 1);

        let tile = image::open(format!("{}/0/0_0.png", dir_str)).unwrap().into_luma8();
        assert_eq!(tile.get_pixel(0, 0).0[0], 64);
        assert_eq!(tile.get_pixel(5, 3).0[0], 255);
        assert_eq!(tile.get_pixel(9, 7).0[0], 0);
    }

    fn column_plus_row_ramp() -> Array2<f32> {
        Array2::from_shape_fn((128, 128), |(y, x)| (x + y) as f32 / 255.0)
    }

    fn luma_at(dir: &str, tile: &str, x: u32, y: u32) -> Option<u8> {
        let image = image::open(format!("{dir}/1/{tile}.png")).unwrap().into_luma8();
        image.get_pixel_checked(x, y).map(|p| p.0[0])
    }

    #[test]
    fn deep_zoom_tiles_for_display_carry_one_pixel_of_each_neighbour() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().to_str().unwrap();
        let pyramid = generate_tile_pyramid(&column_plus_row_ramp(), out, &TileParams { tile_size: 64 }).unwrap();
        assert_eq!(serde_json::to_value(&pyramid).unwrap()["tile_overlap"], 1);
        assert_eq!(luma_at(out, "1_0", 0, 0), Some(63), "tile 1 must start at column 63, one pixel before its own first column");
        assert_eq!(luma_at(out, "1_0", 1, 0), Some(64));
        assert_eq!(luma_at(out, "0_0", 64, 0), Some(64), "tile 0 must end with column 64 of its right neighbour");
        assert_eq!(luma_at(out, "0_0", 0, 64), Some(64), "tile 0 must end with row 64 of the tile below");
        assert_eq!(luma_at(out, "1_1", 0, 0), Some(126));
    }

    #[test]
    fn rgb_deep_zoom_tiles_for_display_carry_one_pixel_of_each_neighbour() {
        let data = column_plus_row_ramp();
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().to_str().unwrap();
        let to_u8 = |v: f32| (v * 255.0).round() as u8;
        let pyramid = generate_tile_pyramid_rgb_stf(&data, &data, &data, out, &TileParams { tile_size: 64 }, to_u8, to_u8, to_u8).unwrap();
        assert_eq!(serde_json::to_value(&pyramid).unwrap()["tile_overlap"], 1);
        let tile = image::open(format!("{out}/1/1_1.png")).unwrap().into_rgb8();
        assert_eq!(tile.get_pixel_checked(0, 0).map(|p| p.0), Some([126, 126, 126]));
        let first = image::open(format!("{out}/1/0_0.png")).unwrap().into_rgb8();
        assert_eq!(first.get_pixel_checked(64, 64).map(|p| p.0), Some([128, 128, 128]));
    }
}
