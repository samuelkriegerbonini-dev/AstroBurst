use std::collections::{HashMap, VecDeque};

use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{DynamicImage, RgbImage};

use super::preview::decode;
use crate::core::mast::types::{MastCmdError, MastErrorCode};

const CHANNELS: usize = 3;
const WHITE: [u8; CHANNELS] = [255; CHANNELS];
const SMALLEST_AREA_DIVISOR: usize = 2000;
const WIDE_AREA_DIVISOR: usize = 200;
const BRIGHT_SURROUND_SUM: u32 = 64 * CHANNELS as u32;
const SATURATED_RIM_SUM: u32 = 200 * CHANNELS as u32;
const DARK_RIM_SUM: u32 = 128 * CHANNELS as u32;
const RIM_WINDOW: usize = 2;
const SHORTEST_RUN_DIVISOR: f64 = 40.0;
const SHORTEST_RUN_FLOOR: usize = 4;
const SPAN_SLACK: f64 = 1e-9;
const PNG_HEADER_END: usize = 33;
const CLEARED_BY: &[u8] = b"Software\0AstroBurst no-data rule 2";

#[derive(Clone, Copy, PartialEq)]
enum Mark {
    Free,
    Area,
    Edge,
    Surround,
    Kept,
    Cleared,
}

#[derive(Clone, Copy, PartialEq)]
enum Rim {
    Saturated,
    Dark,
    Between,
}

struct Run {
    saturated: bool,
    extent: usize,
}

type RowSpans = Vec<Option<(usize, usize)>>;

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

    fn window(self, at: usize, reach: usize) -> impl Iterator<Item = usize> {
        let Grid { width, height } = self;
        let (x, y) = (at % width, at / width);
        let columns = x.saturating_sub(reach)..=(x + reach).min(width - 1);
        (y.saturating_sub(reach)..=(y + reach).min(height - 1)).flat_map(move |row| columns.clone().map(move |column| row * width + column))
    }

    fn neighbours(self, at: usize) -> impl Iterator<Item = usize> {
        self.window(at, 1).filter(move |&other| other != at)
    }

    fn reach(self, from: usize, to: usize) -> usize {
        let across = (from % self.width).abs_diff(to % self.width);
        let down = (from / self.width).abs_diff(to / self.width);
        across.max(down)
    }

    fn shortest_run(self) -> usize {
        let side = (self.width + self.height) as f64 / 2.0;
        ((side / SHORTEST_RUN_DIVISOR).round() as usize).max(SHORTEST_RUN_FLOOR)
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

fn brightness(pixels: &[u8], at: usize) -> u32 {
    pixel(pixels, at).iter().map(|&channel| u32::from(channel)).sum()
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

fn has_dark_surround(pixels: &[u8], surround: &[usize]) -> bool {
    let bright = surround.iter().filter(|&&at| brightness(pixels, at) >= BRIGHT_SURROUND_SUM).count();
    bright * 2 <= surround.len()
}

fn rim_level(pixels: &[u8], marks: &[Mark], grid: Grid, at: usize) -> Rim {
    let (mut sum, mut count) = (0, 0);
    for other in grid.window(at, RIM_WINDOW) {
        if marks[other] == Mark::Surround {
            sum += brightness(pixels, other);
            count += 1;
        }
    }
    if sum >= SATURATED_RIM_SUM * count {
        Rim::Saturated
    } else if sum < DARK_RIM_SUM * count {
        Rim::Dark
    } else {
        Rim::Between
    }
}

fn long_runs(grid: Grid, surround: &[usize], levels: &[Rim]) -> (HashMap<usize, usize>, Vec<Run>) {
    let slots: HashMap<usize, usize> = surround.iter().enumerate().map(|(slot, &at)| (at, slot)).collect();
    let shortest = grid.shortest_run();
    let mut seen = vec![false; surround.len()];
    let mut run_of = HashMap::new();
    let mut runs = Vec::new();
    for start in 0..surround.len() {
        if seen[start] || levels[start] == Rim::Between {
            continue;
        }
        seen[start] = true;
        let mut members = vec![start];
        let mut next = 0;
        while next < members.len() {
            for other in grid.neighbours(surround[members[next]]) {
                if let Some(&slot) = slots.get(&other) {
                    if !seen[slot] && levels[slot] == levels[start] {
                        seen[slot] = true;
                        members.push(slot);
                    }
                }
            }
            next += 1;
        }
        if members.len() < shortest {
            continue;
        }
        let columns = members.iter().map(|&slot| surround[slot] % grid.width);
        let rows = members.iter().map(|&slot| surround[slot] / grid.width);
        let across = columns.clone().max().unwrap_or(0) - columns.min().unwrap_or(0) + 1;
        let down = rows.clone().max().unwrap_or(0) - rows.min().unwrap_or(0) + 1;
        for &slot in &members {
            run_of.insert(surround[slot], runs.len());
        }
        runs.push(Run { saturated: levels[start] == Rim::Saturated, extent: across.max(down) });
    }
    (run_of, runs)
}

fn convex_outline(mut points: Vec<(i64, i64)>) -> Vec<(i64, i64)> {
    fn turn(origin: (i64, i64), a: (i64, i64), b: (i64, i64)) -> i64 {
        (a.0 - origin.0) * (b.1 - origin.1) - (a.1 - origin.1) * (b.0 - origin.0)
    }
    fn extend(chain: &mut Vec<(i64, i64)>, floor: usize, point: (i64, i64)) {
        while chain.len() >= floor + 2 && turn(chain[chain.len() - 2], chain[chain.len() - 1], point) <= 0 {
            chain.pop();
        }
        chain.push(point);
    }
    points.sort_unstable();
    points.dedup();
    if points.len() < 3 {
        return points;
    }
    let mut chain = Vec::with_capacity(points.len() + 1);
    for &point in &points {
        extend(&mut chain, 0, point);
    }
    let floor = chain.len() - 1;
    for &point in points.iter().rev().skip(1) {
        extend(&mut chain, floor, point);
    }
    chain.pop();
    chain
}

fn row_spans(outline: &[(i64, i64)], height: usize) -> RowSpans {
    let mut left = vec![f64::INFINITY; height];
    let mut right = vec![f64::NEG_INFINITY; height];
    for (index, &(ax, ay)) in outline.iter().enumerate() {
        let (bx, by) = outline[(index + 1) % outline.len()];
        for y in ay.min(by)..=ay.max(by) {
            let crossings = if ay == by { [ax as f64, bx as f64] } else { [ax as f64 + (y - ay) as f64 * (bx - ax) as f64 / (by - ay) as f64; 2] };
            for x in crossings {
                left[y as usize] = left[y as usize].min(x);
                right[y as usize] = right[y as usize].max(x);
            }
        }
    }
    left.iter()
        .zip(&right)
        .map(|(&from, &to)| {
            let (from, to) = ((from - SPAN_SLACK).ceil(), (to + SPAN_SLACK).floor());
            (from <= to).then_some((from as usize, to as usize))
        })
        .collect()
}

fn data_outlines(pixels: &[u8], grid: Grid, edge: &[usize]) -> Vec<RowSpans> {
    let mut seen = vec![false; grid.width * grid.height];
    let mut outlines = Vec::new();
    for &start in edge {
        if seen[start] {
            continue;
        }
        seen[start] = true;
        let mut ends = vec![(usize::MAX, 0); grid.height];
        let mut queue = vec![start];
        while let Some(at) = queue.pop() {
            let (x, y) = (at % grid.width, at / grid.width);
            ends[y] = (ends[y].0.min(x), ends[y].1.max(x));
            for other in grid.neighbours(at) {
                if !seen[other] && !is_white(pixels, other) {
                    seen[other] = true;
                    queue.push(other);
                }
            }
        }
        let corners = ends
            .iter()
            .enumerate()
            .filter(|(_, &(from, to))| from <= to)
            .flat_map(|(y, &(from, to))| [(from as i64, y as i64), (to as i64, y as i64)])
            .collect();
        outlines.push(row_spans(&convex_outline(corners), grid.height));
    }
    outlines
}

fn nearest_run_pixel(marks: &[Mark], grid: Grid, surround: &[usize], run_of: &HashMap<usize, usize>, runs: &[Run]) -> Vec<u32> {
    let mut nearest = vec![0u32; marks.len()];
    let mut queue = VecDeque::new();
    for saturated in [false, true] {
        for &at in surround {
            if run_of.get(&at).is_some_and(|&run| runs[run].saturated == saturated) {
                nearest[at] = at as u32 + 1;
                queue.push_back(at);
            }
        }
    }
    while let Some(at) = queue.pop_front() {
        for other in grid.neighbours(at) {
            if nearest[other] == 0 && matches!(marks[other], Mark::Area | Mark::Edge) {
                nearest[other] = nearest[at];
                queue.push_back(other);
            }
        }
    }
    nearest
}

fn saturated_part(pixels: &[u8], marks: &[Mark], grid: Grid, area: &[usize], edge: &[usize], surround: &[usize]) -> Vec<usize> {
    let levels: Vec<Rim> = surround.iter().map(|&at| rim_level(pixels, marks, grid, at)).collect();
    let saturated = levels.iter().filter(|&&level| level == Rim::Saturated).count();
    if saturated > 0 && saturated * 4 >= surround.len() * 3 {
        return area.to_vec();
    }
    let (run_of, runs) = long_runs(grid, surround, &levels);
    if !runs.iter().any(|run| run.saturated) {
        return Vec::new();
    }
    let outlines = data_outlines(pixels, grid, edge);
    let nearest = nearest_run_pixel(marks, grid, surround, &run_of, &runs);
    area.iter()
        .copied()
        .filter(|&at| {
            let Some(from) = (nearest[at] as usize).checked_sub(1) else { return false };
            let run = &runs[run_of[&from]];
            let (x, y) = (at % grid.width, at / grid.width);
            run.saturated && grid.reach(at, from) <= run.extent && outlines.iter().any(|spans| spans[y].is_some_and(|(left, right)| (left..=right).contains(&x)))
        })
        .collect()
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
    let mut marks = vec![Mark::Free; total];
    let mut cleared = Vec::new();
    let mut mixed = Vec::new();
    let pixels: &[u8] = picture.as_raw();
    for seed in grid.border() {
        if marks[seed] != Mark::Free || !is_white(pixels, seed) {
            continue;
        }
        let area = white_area(pixels, &mut marks, grid, seed);
        if area.len() * SMALLEST_AREA_DIVISOR < total {
            for &at in &area {
                marks[at] = Mark::Kept;
            }
            continue;
        }
        let edge = ring(&area, &mut marks, grid, Mark::Edge);
        let surround = ring(&edge, &mut marks, grid, Mark::Surround);
        let saturated = if area.len() * WIDE_AREA_DIVISOR >= total {
            saturated_part(pixels, &marks, grid, &area, &edge, &surround)
        } else if has_dark_surround(pixels, &surround) {
            Vec::new()
        } else {
            area.clone()
        };
        for &at in &area {
            marks[at] = Mark::Cleared;
        }
        for &at in &saturated {
            marks[at] = Mark::Kept;
        }
        cleared.extend(area.iter().copied().filter(|&at| marks[at] == Mark::Cleared));
        mixed.extend(edge.iter().copied().filter(|&at| grid.neighbours(at).any(|other| marks[other] == Mark::Cleared)));
        for &at in edge.iter().chain(&surround) {
            marks[at] = Mark::Free;
        }
    }
    let pixels: &mut [u8] = picture;
    for at in cleared {
        pixel_mut(pixels, at).fill(0);
    }
    for at in mixed {
        remove_white_mix(pixel_mut(pixels, at));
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

fn cleared_by_chunk() -> Vec<u8> {
    let mut body = b"tEXt".to_vec();
    body.extend_from_slice(CLEARED_BY);
    let mut check = flate2::Crc::new();
    check.update(&body);
    let mut chunk = (CLEARED_BY.len() as u32).to_be_bytes().to_vec();
    chunk.extend_from_slice(&body);
    chunk.extend_from_slice(&check.sum().to_be_bytes());
    chunk
}

pub fn is_cleared(png_head: &[u8]) -> bool {
    let chunk = cleared_by_chunk();
    png_head.get(PNG_HEADER_END..PNG_HEADER_END + chunk.len()) == Some(chunk.as_slice())
}

pub fn clear_white_no_data(bytes: &[u8]) -> Result<Vec<u8>, MastCmdError> {
    let mut picture = on_black(decode(bytes)?);
    blank_white_no_data(&mut picture);
    let mut out = Vec::new();
    picture
        .write_with_encoder(PngEncoder::new_with_quality(&mut out, CompressionType::Default, FilterType::Adaptive))
        .map_err(|_| MastCmdError::new(MastErrorCode::Decode, "quicklook could not be encoded"))?;
    out.splice(PNG_HEADER_END..PNG_HEADER_END, cleared_by_chunk());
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
    const GLOW: [u8; 3] = [255, 255, 200];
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

    fn disc(picture: &mut RgbaImage, centre: (i64, i64), radius: i64, colour: Rgba<u8>) {
        for y in 0..i64::from(SIDE) {
            for x in 0..i64::from(SIDE) {
                if (x - centre.0).pow(2) + (y - centre.1).pow(2) <= radius * radius {
                    picture.put_pixel(x as u32, y as u32, colour);
                }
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
    fn a_saturated_core_on_the_picture_border_stays_white() {
        let mut picture = sky();
        disc(&mut picture, (128, 0), 52, opaque(GLOW));
        disc(&mut picture, (128, 0), 40, opaque(WHITE));
        let out = cleared(picture);
        assert_eq!(out.get_pixel(128, 0).0, WHITE);
        assert_eq!(out.get_pixel(128, 30).0, WHITE);
        assert_eq!(out.get_pixel(100, 10).0, WHITE);
        assert_eq!(out.get_pixel(128, 45).0, GLOW);
        assert_eq!(out.get_pixel(128, 100).0, SKY);
    }

    #[test]
    fn a_saturated_core_cut_by_the_no_data_edge_keeps_its_white_on_the_data_side() {
        let mut picture = sky();
        disc(&mut picture, (128, 200), 42, opaque(GLOW));
        disc(&mut picture, (128, 200), 30, opaque(WHITE));
        fill(&mut picture, 0..SIDE, 200..SIDE, opaque(WHITE));
        let out = cleared(picture);
        assert_eq!(out.get_pixel(128, 185).0, WHITE);
        assert_eq!(out.get_pixel(128, 198).0, WHITE);
        assert_eq!(out.get_pixel(110, 190).0, WHITE);
        assert_eq!(out.get_pixel(128, 165).0, GLOW);
        assert_eq!(out.get_pixel(128, 215).0, BLACK);
        assert_eq!(out.get_pixel(10, 240).0, BLACK);
        assert_eq!(out.get_pixel(250, 201).0, BLACK);
        assert_eq!(out.get_pixel(10, 199).0, SKY);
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
    fn a_cleared_quicklook_carries_the_rule_that_cleared_it() {
        let served = png(sky());
        assert!(!is_cleared(&served));
        let kept = clear_white_no_data(&served).unwrap();
        assert!(is_cleared(&kept));
        assert!(is_cleared(&kept[..200]));
        assert!(!is_cleared(&kept[..40]));
        let mut plain = Vec::new();
        image::load_from_memory(&kept).unwrap().write_to(&mut Cursor::new(&mut plain), ImageFormat::Png).unwrap();
        assert!(!is_cleared(&plain));
    }

    #[test]
    fn bytes_that_are_not_an_image_are_a_decode_error() {
        assert_eq!(clear_white_no_data(b"<html>oops</html>").unwrap_err().code, MastErrorCode::Decode);
        let mut cut = png(sky());
        cut.truncate(200);
        assert_eq!(clear_white_no_data(&cut).unwrap_err().code, MastErrorCode::Decode);
    }
}
