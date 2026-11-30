import json
import math
import platform
import re
import sys
from pathlib import Path

import astropy
import numpy
import reproject
from astropy.wcs import WCS
from reproject import reproject_exact

DEFAULT_OUTPUT = Path(__file__).resolve().parents[2] / "src-tauri/tests/fixtures/stacking/drizzle_affine_golden.json"
FWHM_PER_SIGMA = 2.0 * math.sqrt(2.0 * math.log(2.0))
STAR_FWHM = 1.5
FIT_RADIUS = 8
FIT_FLOOR = 0.2
COVERED_WEIGHT = 0.05
REPROJECT_TOLERANCE = 1e-6
MOMENT_TOLERANCE = 1e-3
NOISE_MARGIN = 6
PIXEL_DEGREES = 1e-4

FIELD_STARS = [
    (7.3, 8.6, 4200.0),
    (22.8, 6.1, 6100.0),
    (15.45, 16.2, 9000.0),
    (8.9, 23.7, 5200.0),
    (24.15, 22.4, 7300.0),
]
SMALL_STARS = [(6.4, 7.7, 5000.0), (16.2, 8.3, 8000.0), (11.6, 15.9, 6500.0)]


def identity():
    return [1.0, 0.0, 0.0, 0.0, 1.0, 0.0]


def turned(size, degrees, shift, magnification=1.0):
    centre = (size - 1) * 0.5
    sin = math.sin(math.radians(degrees)) * magnification
    cos = math.cos(math.radians(degrees)) * magnification
    return [
        cos,
        -sin,
        centre - cos * centre + sin * centre + shift[0],
        sin,
        cos,
        centre - sin * centre - cos * centre + shift[1],
    ]


def half_turn(size, shift):
    centre = (size - 1) * 0.5
    return [-1.0, 0.0, 2.0 * centre + shift[0], 0.0, -1.0, 2.0 * centre + shift[1]]


def apply(transform, x, y):
    a, b, tx, c, d, ty = transform
    return a * x + b * y + tx, c * x + d * y + ty


def determinant(transform):
    return transform[0] * transform[4] - transform[1] * transform[3]


def inverse(transform):
    a, b, tx, c, d, ty = transform
    det = determinant(transform)
    return [d / det, -b / det, (b * ty - d * tx) / det, -c / det, a / det, (c * tx - a * ty) / det]


def render_frame(size, stars, transform, fwhm):
    sigma = fwhm / FWHM_PER_SIGMA
    ys, xs = numpy.mgrid[0:size, 0:size].astype(float)
    frame = numpy.zeros((size, size))
    for x, y, flux in stars:
        fx, fy = apply(transform, x, y)
        r2 = (xs - fx) ** 2 + (ys - fy) ** 2
        frame += (flux / (2.0 * math.pi * sigma * sigma)) * numpy.exp(-r2 / (2.0 * sigma * sigma))
    return frame.astype(numpy.float32)


def clip_to_box(polygon, x_lo, x_hi, y_lo, y_hi):
    for axis, bound, keep_above in ((0, x_lo, True), (0, x_hi, False), (1, y_lo, True), (1, y_hi, False)):
        clipped = []
        for k, point in enumerate(polygon):
            following = polygon[(k + 1) % len(polygon)]
            here = point[axis] - bound if keep_above else bound - point[axis]
            there = following[axis] - bound if keep_above else bound - following[axis]
            if here >= 0.0:
                clipped.append(point)
            if (here >= 0.0) != (there >= 0.0):
                t = here / (here - there)
                clipped.append((point[0] + t * (following[0] - point[0]), point[1] + t * (following[1] - point[1])))
        polygon = clipped
        if len(polygon) < 3:
            return []
    return polygon


def polygon_area(polygon):
    twice = 0.0
    for k, (x0, y0) in enumerate(polygon):
        x1, y1 = polygon[(k + 1) % len(polygon)]
        twice += x0 * y1 - x1 * y0
    return abs(twice) * 0.5


def drizzle_square(frames, transforms, scale, pixfrac, minimum_overlap=0.0):
    rows, cols = frames[0].shape
    out_rows, out_cols = math.ceil(rows * scale), math.ceil(cols * scale)
    value_sum = numpy.zeros((out_rows, out_cols))
    weight_sum = numpy.zeros((out_rows, out_cols))
    square_sum = numpy.zeros((out_rows, out_cols))
    half = pixfrac * 0.5
    for frame, transform in zip(frames, transforms):
        output_area_per_frame_area = scale * scale / abs(determinant(transform))
        for oy in range(out_rows):
            for ox in range(out_cols):
                quad = [
                    apply(transform, (ox + i) / scale - 0.5, (oy + j) / scale - 0.5)
                    for i, j in ((0, 0), (1, 0), (1, 1), (0, 1))
                ]
                x_lo, x_hi = min(p[0] for p in quad), max(p[0] for p in quad)
                y_lo, y_hi = min(p[1] for p in quad), max(p[1] for p in quad)
                for iy in range(max(0, math.ceil(y_lo - half)), min(rows - 1, math.floor(y_hi + half)) + 1):
                    for ix in range(max(0, math.ceil(x_lo - half)), min(cols - 1, math.floor(x_hi + half)) + 1):
                        value = float(frame[iy, ix])
                        if not math.isfinite(value):
                            continue
                        overlap = clip_to_box(quad, ix - half, ix + half, iy - half, iy + half)
                        weight = polygon_area(overlap) * output_area_per_frame_area if overlap else 0.0
                        if weight > minimum_overlap:
                            value_sum[oy, ox] += value * weight
                            weight_sum[oy, ox] += weight
                            square_sum[oy, ox] += weight * weight
    return value_sum, weight_sum, square_sum


def lanczos3(x):
    if abs(x) < 1e-12:
        return 1.0
    if abs(x) >= 3.0:
        return 0.0
    return math.sin(math.pi * x) / (math.pi * x) * math.sin(math.pi * x / 3.0) / (math.pi * x / 3.0)


def drizzle_lanczos3(frames, transforms, scale, minimum_weight=0.0):
    rows, cols = frames[0].shape
    out_rows, out_cols = math.ceil(rows * scale), math.ceil(cols * scale)
    value_sum = numpy.zeros((out_rows, out_cols))
    weight_sum = numpy.zeros((out_rows, out_cols))
    for frame, transform in zip(frames, transforms):
        to_reference = inverse(transform)
        for iy in range(rows):
            for ix in range(cols):
                value = float(frame[iy, ix])
                rx, ry = apply(to_reference, ix, iy)
                cx, cy = (rx + 0.5) * scale, (ry + 0.5) * scale
                for oy in range(max(0, math.floor(cy - 3.0 * scale)), min(out_rows - 1, math.ceil(cy + 3.0 * scale)) + 1):
                    wy = lanczos3((oy + 0.5 - cy) / scale)
                    if wy == 0.0:
                        continue
                    for ox in range(max(0, math.floor(cx - 3.0 * scale)), min(out_cols - 1, math.ceil(cx + 3.0 * scale)) + 1):
                        weight = lanczos3((ox + 0.5 - cx) / scale) * wy
                        if abs(weight) > minimum_weight:
                            value_sum[oy, ox] += value * weight
                            weight_sum[oy, ox] += weight
    return value_sum, weight_sum


def tangent_wcs(crpix, cd):
    wcs = WCS(naxis=2)
    wcs.wcs.ctype = ["RA---TAN", "DEC--TAN"]
    wcs.wcs.crval = [10.0, 0.0]
    wcs.wcs.crpix = [crpix[0] + 1.0, crpix[1] + 1.0]
    wcs.wcs.cd = cd
    return wcs


def reproject_pixfrac_one(frames, transforms, scale):
    rows, cols = frames[0].shape
    out_shape = (math.ceil(rows * scale), math.ceil(cols * scale))
    centre = ((cols - 1) * 0.5, (rows - 1) * 0.5)
    reference_cd = numpy.array([[-PIXEL_DEGREES, 0.0], [0.0, PIXEL_DEGREES]])
    output = tangent_wcs(((centre[0] + 0.5) * scale - 0.5, (centre[1] + 0.5) * scale - 0.5), reference_cd / scale)
    value_sum = numpy.zeros(out_shape)
    weight_sum = numpy.zeros(out_shape)
    for frame, transform in zip(frames, transforms):
        a, b, _, c, d, _ = transform
        frame_cd = reference_cd @ numpy.linalg.inv(numpy.array([[a, b], [c, d]]))
        frame_wcs = tangent_wcs(apply(transform, *centre), frame_cd)
        values, footprint = reproject_exact((frame.astype(float), frame_wcs), output, shape_out=out_shape, parallel=False)
        covered = footprint > 0.0
        value_sum[covered] += values[covered] * footprint[covered]
        weight_sum += footprint
    return value_sum, weight_sum


def finalize(value_sum, weight_sum):
    image = numpy.full(value_sum.shape, numpy.nan)
    covered = weight_sum > 1e-6
    image[covered] = value_sum[covered] / weight_sum[covered]
    return image


def output_position(x, y, scale):
    return (x + 0.5) * scale - 0.5, (y + 0.5) * scale - 0.5


def fitted_star(image, x, y):
    cx, cy = int(round(x)), int(round(y))
    rows, cols = image.shape
    window = [
        (px, py, float(image[py, px]))
        for py in range(max(0, cy - FIT_RADIUS), min(rows, cy + FIT_RADIUS + 1))
        for px in range(max(0, cx - FIT_RADIUS), min(cols, cx + FIT_RADIUS + 1))
        if math.isfinite(float(image[py, px]))
    ]
    peak = max(v for _, _, v in window)
    core = [(px - cx, py - cy, v) for px, py, v in window if v > FIT_FLOOR * peak]
    design = numpy.array([[1.0, dx, dy, dx * dx + dy * dy] for dx, dy, _ in core])
    weights = numpy.array([v for _, _, v in core])
    logs = numpy.log(weights)
    solution, *_ = numpy.linalg.lstsq(design * weights[:, None], logs * weights, rcond=None)
    sigma = math.sqrt(-1.0 / (2.0 * solution[3]))
    return {"fwhm": sigma * FWHM_PER_SIGMA, "flux": sum(v for _, _, v in window)}


def star_moments(image, x, y):
    cx, cy = int(round(x)), int(round(y))
    window = [
        (px, py, float(image[py, px]))
        for py in range(cy - FIT_RADIUS, cy + FIT_RADIUS + 1)
        for px in range(cx - FIT_RADIUS, cx + FIT_RADIUS + 1)
    ]
    flux = sum(v for _, _, v in window)
    mean_x = sum(px * v for px, _, v in window) / flux
    mean_y = sum(py * v for _, py, v in window) / flux
    spread = sum(((px - mean_x) ** 2 + (py - mean_y) ** 2) * v for px, py, v in window) / flux
    return mean_x, mean_y, spread * 0.5


def rounded(image):
    return [None if not math.isfinite(v) else float(f"{v:.7g}") for v in image.ravel()]


def star_metrics(image, stars, scale):
    fitted = [fitted_star(image, *output_position(x, y, scale)) for x, y, _ in stars]
    return {
        "fitted_fwhm_output_px": [star["fwhm"] for star in fitted],
        "window_flux_over_scale_squared": [star["flux"] / (scale * scale) for star in fitted],
    }


def half_pixel_lattice_moments(image, stars, scale, star_fwhm):
    variance = (scale * star_fwhm / FWHM_PER_SIGMA) ** 2 + 0.25
    centroids = [list(output_position(x, y, scale)) for x, y, _ in stars]
    for (x, y), (mean_x, mean_y, measured) in zip(centroids, (star_moments(image, x, y) for x, y in centroids)):
        if max(abs(mean_x - x), abs(mean_y - y)) > MOMENT_TOLERANCE or abs(measured / variance - 1.0) > MOMENT_TOLERANCE:
            raise SystemExit(f"the drizzled star at ({x}, {y}) has centroid ({mean_x}, {mean_y}) and variance {measured}, expected {variance}")
    return {"analytic_centroid_output_px": centroids, "analytic_variance_output_px2": variance}


def square_case(name, size, stars, transforms, scale, pixfrac):
    frames = [render_frame(size, stars, transform, STAR_FWHM) for transform in transforms]
    value_sum, weight_sum, _ = drizzle_square(frames, transforms, scale, pixfrac)
    image = finalize(value_sum, weight_sum)
    cut_sum, cut_weight, _ = drizzle_square(frames, transforms, scale, pixfrac, minimum_overlap=1e-4)
    cut = finalize(cut_sum, cut_weight)
    compared = weight_sum >= COVERED_WEIGHT
    case = {
        "name": name,
        "kernel": "square",
        "size": size,
        "scale": scale,
        "pixfrac": pixfrac,
        "star_fwhm": STAR_FWHM,
        "stars": [list(star) for star in stars],
        "transforms": transforms,
        "expected": rounded(image),
        "largest_change_from_ignoring_overlaps_below_1e-4": float(numpy.nanmax(numpy.abs(cut - image)[compared])),
        "peak": float(numpy.nanmax(image)),
    }
    return case, frames, image, value_sum, weight_sum


def cases():
    documents = []

    dithers = [
        turned(32, 0.0, (0.0, 0.0)),
        turned(32, 0.35, (0.5, 0.0)),
        turned(32, -0.5, (0.0, 0.5)),
        turned(32, 0.2, (0.5, 0.5)),
    ]
    case, _, image, _, _ = square_case("dithers_with_small_rotations", 32, FIELD_STARS, dithers, 2.0, 0.5)
    case.update(star_metrics(image, FIELD_STARS, 2.0))
    documents.append(case)

    pair = [identity(), half_turn(32, (0.5, 0.5))]
    case, _, image, _, _ = square_case("half_turn_pair", 32, FIELD_STARS, pair, 2.0, 0.5)
    case.update(star_metrics(image, FIELD_STARS, 2.0))
    case.update(half_pixel_lattice_moments(image, FIELD_STARS, 2.0, STAR_FWHM))
    documents.append(case)

    wide = [identity(), turned(24, 33.0, (1.3, -0.7)), turned(24, -12.0, (-0.4, 0.9), magnification=1.03)]
    case, frames, image, value_sum, weight_sum = square_case("pixfrac_one_wide_rotations", 24, SMALL_STARS, wide, 2.0, 1.0)
    reference_sum, reference_weight = reproject_pixfrac_one(frames, wide, 2.0)
    covered = (weight_sum >= COVERED_WEIGHT) & (reference_weight >= COVERED_WEIGHT)
    reference = finalize(reference_sum, reference_weight)
    value_gap = float(numpy.max(numpy.abs(reference - image)[covered]) / numpy.nanmax(image))
    weight_gap = float(numpy.max(numpy.abs(reference_weight - weight_sum)))
    if value_gap > REPROJECT_TOLERANCE or weight_gap > REPROJECT_TOLERANCE:
        raise SystemExit(f"reproject_exact disagrees with the polygon drizzle: values {value_gap}, weights {weight_gap}")
    case["reproject_exact_largest_value_gap_over_peak"] = value_gap
    case["reproject_exact_largest_weight_gap"] = weight_gap
    documents.append(case)

    lanczos_transforms = [identity(), half_turn(24, (0.5, 0.5)), turned(24, 7.0, (0.25, -0.25))]
    frames = [render_frame(24, SMALL_STARS, transform, 2.4) for transform in lanczos_transforms]
    value_sum, weight_sum = drizzle_lanczos3(frames, lanczos_transforms, 2.0)
    image = finalize(value_sum, weight_sum)
    cut = finalize(*drizzle_lanczos3(frames, lanczos_transforms, 2.0, minimum_weight=1e-4))
    compared = weight_sum >= COVERED_WEIGHT
    documents.append(
        {
            "name": "lanczos3_ignores_pixfrac",
            "kernel": "lanczos3",
            "size": 24,
            "scale": 2.0,
            "pixfrac": 0.5,
            "star_fwhm": 2.4,
            "stars": [list(star) for star in SMALL_STARS],
            "transforms": lanczos_transforms,
            "expected": rounded(image),
            "largest_change_from_ignoring_weights_below_1e-4": float(numpy.nanmax(numpy.abs(cut - image)[compared])),
            "peak": float(numpy.nanmax(image)),
        }
    )
    return documents


def noise_prediction(name, size, transforms, scale, pixfrac):
    frames = [numpy.ones((size, size), dtype=numpy.float32) for _ in transforms]
    _, weight_sum, square_sum = drizzle_square(frames, transforms, scale, pixfrac)
    interior = (slice(NOISE_MARGIN, -NOISE_MARGIN), slice(NOISE_MARGIN, -NOISE_MARGIN))
    variance = square_sum[interior] / weight_sum[interior] ** 2
    return {
        "name": name,
        "size": size,
        "scale": scale,
        "pixfrac": pixfrac,
        "transforms": transforms,
        "margin_output_px": NOISE_MARGIN,
        "predicted_sigma_for_unit_noise": float(math.sqrt(variance.mean())),
    }


def noise_cases():
    return [
        noise_prediction(
            "half_pixel_dithers_of_half_turned_frames",
            64,
            [identity(), half_turn(64, (0.5, 0.0)), half_turn(64, (0.0, 0.5)), half_turn(64, (0.5, 0.5))],
            2.0,
            0.5,
        ),
        noise_prediction(
            "dithers_with_rotations_and_a_half_turn",
            64,
            [identity(), turned(64, 0.4, (0.5, 0.0)), half_turn(64, (0.0, 0.5)), turned(64, -0.3, (0.5, 0.5))],
            2.0,
            0.5,
        ),
    ]


def main():
    output = Path(sys.argv[1]) if len(sys.argv) > 1 else DEFAULT_OUTPUT
    document = {
        "generator": "scripts/oracle/drizzle_affine_oracle.py",
        "tool": f"numpy {numpy.__version__}, reproject {reproject.__version__}, astropy {astropy.__version__}, python {platform.python_version()}",
        "method": "Fruchter and Hook (2002, PASP 114, 144) drizzle with the square kernel: every input pixel is shrunk to a square of side pixfrac, mapped through its own affine transform, and added to each output pixel with the area of overlap as its weight; the output is the weighted mean. The overlap is computed in the input frame by clipping the mapped output pixel against the shrunken input pixel. The pixfrac 1 case is checked against reproject_exact, and the script stops when they disagree. The lanczos3 case weights every input pixel by the product of the Lanczos3 kernels of the distances, in input pixels, between its mapped centre and the output pixel centre; pixfrac plays no part.",
        "conventions": "pixel centres at integers from 0; transform terms are a, b, tx, c, d, ty and give the frame pixel of a reference pixel; output coordinate = (reference coordinate + 0.5) * scale, output pixel k covers k to k + 1; frames are centre sampled Gaussians, flux / (2 pi sigma^2) * exp(-r^2 / (2 sigma^2)) summed in float64 and stored as float32; expected is row major, null where no input pixel reaches",
        "analytic_moments": "half_turn_pair: at scale 2 and pixfrac 0.5 two frames half a pixel apart put two samples in every output pixel, half an output pixel either side of its centre, so a star keeps its centroid at (x + 0.5) * scale - 0.5 and its variance per axis is (scale * sigma_star)^2 + 1/4 output pixels squared; the script stops when its own drizzle misses either by more than 0.1 percent",
        "noise_prediction": "predicted_sigma_for_unit_noise is sqrt(mean(sum(w^2) / sum(w)^2)) over the output pixels at least margin_output_px from the border: the standard deviation of the drizzle of independent unit-variance pixels; it is exactly 1/2 for four frames on a half pixel lattice",
        "fit": f"circular Gaussian, least squares on log(value) weighted by value squared, over the pixels above {FIT_FLOOR} of the peak within {FIT_RADIUS} output pixels of the star",
        "cases": cases(),
        "noise": noise_cases(),
    }
    output.parent.mkdir(parents=True, exist_ok=True)
    text = json.dumps(document, indent=1)
    text = re.sub(r"\[[^\[\]{}]*\]", lambda found: re.sub(r"\s+", " ", found.group(0)).replace("[ ", "[").replace(" ]", "]"), text)
    output.write_text(text + "\n", encoding="utf-8")
    print(f"wrote {output}")


if __name__ == "__main__":
    main()
