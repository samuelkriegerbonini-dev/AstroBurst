use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{DynamicImage, RgbImage};

use super::preview::decode;
use crate::core::mast::types::{MastCmdError, MastErrorCode};

const CHANNELS: usize = 3;
const WHITE: [u8; CHANNELS] = [255; CHANNELS];
const SMALLEST_AREA_DIVISOR: usize = 2000;
const CERTAIN_AREA_DIVISOR: usize = 200;
const BRIGHT_SURROUND_SUM: u32 = 64 * CHANNELS as u32;

#[derive(Clone, Copy, PartialEq)]
enum Mark {
    Free,
    Area,
    Edge,
    Surround,
    Kept,
}

#[derive(Clone, Copy)]
struct Grid {
    width: usize,
    height: usize,
}

impl Grid {
    fn border(self) -> impl Iterator<Item = usize> {
        let Grid { width, height } = self;
        let rows = (0..width).flat_map(move |x| [x, (height - 1) * width + x]);
        let columns = (0..height).flat_map(move |y| [y * width, y * width + width - 1]);
        rows.chain(columns)
    }

    fn neighbours(self, at: usize) -> impl Iterator<Item = usize> {
        let Grid { width, height } = self;
        let (x, y) = (at % width, at / width);
        let columns = x.saturating_sub(1)..=(x + 1).min(width - 1);
        (y.saturating_sub(1)..=(y + 1).min(height - 1))
            .flat_map(move |row| columns.clone().map(move |column| row * width + column))
            .filter(move |&other| other != at)
    }
}

fn pixel(pixels: &[u8], at: usize) -> &[u8] {
    &pixels[at * CHANNELS..(at + 1) * CHANNELS]
}

fn pixel_mut(pixels: &mut [u8], at: usize) -> &mut [u8] {
    &mut pixels[at * CHANNELS..(at + 1) * CHANNELS]
}

fn is_white(pixels: &[u8], at: usize) -> bool {
    pixel(pixels, at) == WHITE
}

fn white_area(pixels: &[u8], marks: &mut [Mark], grid: Grid, seed: usize) -> Vec<usize> {
    let mut area = vec![seed];
    marks[seed] = Mark::Area;
    let mut next = 0;
    while next < area.len() {
        for other in grid.neighbours(area[next]) {
            if marks[other] == Mark::Free && is_white(pixels, other) {
                marks[other] = Mark::Area;
                area.push(other);
            }
        }
        next += 1;
    }
    area
}

fn ring(inner: &[usize], marks: &mut [Mark], grid: Grid, mark: Mark) -> Vec<usize> {
    let mut found = Vec::new();
    for &at in inner {
        for other in grid.neighbours(at) {
            if marks[other] == Mark::Free {
                marks[other] = mark;
                found.push(other);
            }
        }
    }
    found
}

fn has_dark_surround(pixels: &[u8], marks: &mut [Mark], grid: Grid, edge: &[usize]) -> bool {
    let surround = ring(edge, marks, grid, Mark::Surround);
    let bright = surround
        .iter()
        .filter(|&&at| pixel(pixels, at).iter().map(|&channel| u32::from(channel)).sum::<u32>() >= BRIGHT_SURROUND_SUM)
        .count();
    for &at in &surround {
        marks[at] = Mark::Free;
    }
    bright * 2 <= surround.len()
}

fn remove_white_mix(pixel: &mut [u8]) {
    let white = pixel.iter().copied().min().unwrap_or(0);
    for channel in pixel {
        *channel -= white;
    }
}

fn blank_white_no_data(picture: &mut RgbImage) {
    let grid = Grid { width: picture.width() as usize, height: picture.height() as usize };
    let total = grid.width * grid.height;
    let pixels: &mut [u8] = picture;
    let mut marks = vec![Mark::Free; total];
    for seed in grid.border() {
        if marks[seed] != Mark::Free || !is_white(pixels, seed) {
            continue;
        }
        let area = white_area(pixels, &mut marks, grid, seed);
        let edge = ring(&area, &mut marks, grid, Mark::Edge);
        let no_data = area.len() * SMALLEST_AREA_DIVISOR >= total
            && (area.len() * CERTAIN_AREA_DIVISOR >= total || has_dark_surround(pixels, &mut marks, grid, &edge));
        for &at in &edge {
            marks[at] = Mark::Free;
            if no_data {
                remove_white_mix(pixel_mut(pixels, at));
            }
        }
        for &at in &area {
            marks[at] = if no_data { Mark::Free } else { Mark::Kept };
            if no_data {
                pixel_mut(pixels, at).fill(0);
            }
        }
    }
}

fn on_black(picture: DynamicImage) -> RgbImage {
    if !picture.color().has_alpha() {
        return picture.into_rgb8();
    }
    let source = picture.into_rgba8();
    let mut flat = RgbImage::new(source.width(), source.height());
    for (to, from) in flat.pixels_mut().zip(source.pixels()) {
        let alpha = u16::from(from[CHANNELS]);
        for channel in 0..CHANNELS {
            to[channel] = ((u16::from(from[channel]) * alpha + 127) / 255) as u8;
        }
    }
    flat
}

pub fn clear_white_no_data(bytes: &[u8]) -> Result<Vec<u8>, MastCmdError> {
    let mut picture = on_black(decode(bytes)?);
    blank_white_no_data(&mut picture);
    let mut out = Vec::new();
    picture
        .write_with_encoder(PngEncoder::new_with_quality(&mut out, CompressionType::Default, FilterType::Adaptive))
        .map_err(|_| MastCmdError::new(MastErrorCode::Decode, "quicklook could not be encoded"))?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::ops::Range;

    use image::{ColorType, ImageFormat, Rgba, RgbaImage};

    use super::*;

    const SIDE: u32 = 256;
    const SKY: [u8; 3] = [20, 0, 0];
    const HALO: [u8; 3] = [255, 220, 120];
    const BLACK: [u8; 3] = [0, 0, 0];

    fn opaque(colour: [u8; 3]) -> Rgba<u8> {
        Rgba([colour[0], colour[1], colour[2], 255])
    }

    fn sky() -> RgbaImage {
        RgbaImage::from_pixel(SIDE, SIDE, opaque(SKY))
    }

    fn fill(picture: &mut RgbaImage, columns: Range<u32>, rows: Range<u32>, colour: Rgba<u8>) {
        for y in rows {
            for x in columns.clone() {
                picture.put_pixel(x, y, colour);
            }
        }
    }

    fn png(picture: RgbaImage) -> Vec<u8> {
        let mut out = Vec::new();
        DynamicImage::ImageRgba8(picture).write_to(&mut Cursor::new(&mut out), ImageFormat::Png).unwrap();
        out
    }

    fn cleared(picture: RgbaImage) -> RgbImage {
        let out = image::load_from_memory(&clear_white_no_data(&png(picture)).unwrap()).unwrap();
        assert_eq!(out.color(), ColorType::Rgb8);
        out.into_rgb8()
    }

    #[test]
    fn the_white_area_on_the_border_turns_black_and_its_edge_loses_the_white_mix() {
        let mut picture = sky();
        fill(&mut picture, 0..SIDE, 0..40, opaque(WHITE));
        fill(&mut picture, 0..SIDE, 40..41, Rgba([200, 190, 190, 255]));
        picture.put_pixel(10, 40, Rgba([248, 188, 128, 255]));
        let out = cleared(picture);
        assert_eq!(out.dimensions(), (SIDE, SIDE));
        assert_eq!(out.get_pixel(5, 0).0, BLACK);
        assert_eq!(out.get_pixel(250, 39).0, BLACK);
        assert_eq!(out.get_pixel(5, 40).0, [10, 0, 0]);
        assert_eq!(out.get_pixel(10, 40).0, [120, 60, 0]);
        assert_eq!(out.get_pixel(5, 41).0, SKY);
        assert_eq!(out.get_pixel(128, 200).0, SKY);
    }

    #[test]
    fn a_saturated_star_keeps_its_white_core_inside_the_picture_and_on_the_border() {
        let mut picture = sky();
        fill(&mut picture, 100..106, 100..106, opaque(WHITE));
        fill(&mut picture, 196..214, 0..14, opaque(HALO));
        fill(&mut picture, 200..210, 0..10, opaque(WHITE));
        let out = cleared(picture);
        assert_eq!(out.get_pixel(102, 102).0, WHITE);
        assert_eq!(out.get_pixel(205, 0).0, WHITE);
        assert_eq!(out.get_pixel(205, 9).0, WHITE);
        assert_eq!(out.get_pixel(205, 10).0, HALO);
        assert_eq!(out.get_pixel(199, 5).0, HALO);
    }

    #[test]
    fn a_small_white_corner_next_to_dark_sky_is_cleared_and_a_handful_of_white_pixels_stays() {
        let mut picture = sky();
        fill(&mut picture, 0..8, 246..SIDE, opaque(WHITE));
        fill(&mut picture, 9..12, 250..253, opaque(WHITE));
        fill(&mut picture, 50..53, 253..SIDE, opaque(WHITE));
        let out = cleared(picture);
        assert_eq!(out.get_pixel(0, 255).0, BLACK);
        assert_eq!(out.get_pixel(7, 246).0, BLACK);
        assert_eq!(out.get_pixel(8, 250).0, SKY);
        assert_eq!(out.get_pixel(10, 251).0, WHITE);
        assert_eq!(out.get_pixel(51, 254).0, WHITE);
    }

    #[test]
    fn two_white_areas_on_the_border_are_both_cleared() {
        let mut picture = sky();
        fill(&mut picture, 0..SIDE, 0..30, opaque(WHITE));
        fill(&mut picture, 0..30, 60..SIDE, opaque(WHITE));
        let out = cleared(picture);
        assert_eq!(out.get_pixel(128, 10).0, BLACK);
        assert_eq!(out.get_pixel(10, 200).0, BLACK);
        assert_eq!(out.get_pixel(10, 45).0, SKY);
        assert_eq!(out.get_pixel(128, 128).0, SKY);
    }

    #[test]
    fn a_picture_that_is_all_white_turns_all_black() {
        let out = cleared(RgbaImage::from_pixel(40, 30, opaque(WHITE)));
        assert!(out.pixels().all(|pixel| pixel.0 == BLACK));
    }

    #[test]
    fn transparent_pixels_come_out_black() {
        let mut picture = sky();
        fill(&mut picture, 60..80, 60..80, Rgba([255, 255, 255, 0]));
        picture.put_pixel(120, 120, Rgba([200, 100, 50, 128]));
        let out = cleared(picture);
        assert_eq!(out.get_pixel(70, 70).0, BLACK);
        assert_eq!(out.get_pixel(120, 120).0, [100, 50, 25]);
        assert_eq!(out.get_pixel(10, 10).0, SKY);
    }

    #[test]
    fn clearing_a_cleared_quicklook_changes_nothing() {
        let mut picture = sky();
        fill(&mut picture, 0..SIDE, 0..40, opaque(WHITE));
        fill(&mut picture, 0..SIDE, 40..41, Rgba([200, 190, 190, 255]));
        fill(&mut picture, 100..106, 100..106, opaque(WHITE));
        let once = clear_white_no_data(&png(picture)).unwrap();
        let twice = clear_white_no_data(&once).unwrap();
        assert_eq!(image::load_from_memory(&once).unwrap().into_rgb8(), image::load_from_memory(&twice).unwrap().into_rgb8());
    }

    #[test]
    fn bytes_that_are_not_an_image_are_a_decode_error() {
        assert_eq!(clear_white_no_data(b"<html>oops</html>").unwrap_err().code, MastErrorCode::Decode);
        let mut cut = png(sky());
        cut.truncate(200);
        assert_eq!(clear_white_no_data(&cut).unwrap_err().code, MastErrorCode::Decode);
    }
}
