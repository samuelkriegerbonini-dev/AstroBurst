import itertools
import json
import math
import platform
import re
import sys
from pathlib import Path

import numpy

DEFAULT_OUTPUT = Path(__file__).resolve().parents[2] / "src-tauri/tests/fixtures/stacking/stack_companion_planes_golden.json"
DEFAULT_WHT_OUTPUT = DEFAULT_OUTPUT.with_name("stack_wht_planes_golden.json")
FWHM_PER_SIGMA = 2.0 * math.sqrt(2.0 * math.log(2.0))
SEED = 20261129
SKY = 100.0
GAIN = 4.0
DO_NOT_USE = 1
SATURATED = 2
JUMP_DET = 4
OVERLAP_CUT = 1e-4
COVERED_WEIGHT = 1e-6
BORDER = 3
BACKGROUND_LEVEL = 0.1
FLAGGED_MARGIN = 2
REGISTRATION_SLACK = 0.02
SCI_DIGITS = 7
ERR_DIGITS = 6
OUT_DIGITS = 7
Z_TOLERANCE = 0.15
FLUX_TOLERANCE = 0.005
MONTE_CARLO_RUNS = 400
MONTE_CARLO_TOLERANCE = 0.05

STACK_STARS = [(6.3, 7.6, 30000.0), (17.2, 5.4, 22000.0), (12.4, 17.1, 26000.0), (18.6, 18.3, 18000.0)]
IVAR_STACK_STARS = [(5.2, 6.3, 15000.0), (10.7, 10.1, 12000.0)]
FIELD_POSITIONS = [(5, 5), (20, 4), (34, 6), (6, 19), (21, 20), (35, 18), (4, 34), (19, 35), (34, 33)]
FIELD_FLUXES = [52000.0, 47000.0, 60000.0, 44000.0, 56000.0, 40000.0, 50000.0, 45000.0, 58000.0]
DRIZZLE_SIZE = 40
DITHERED_STACK_SIZE = 44
DITHERED_STACK_STARS = [(x + 2, y + 2, flux * 0.5) for (x, y), flux in zip(FIELD_POSITIONS, FIELD_FLUXES)]
DRIZZLE_STARS = [(x, y, flux) for (x, y), flux in zip(FIELD_POSITIONS, FIELD_FLUXES)]
DITHERED_STACK_SHIFTS = [(0.0, 0.0), (2.0, 1.0), (-1.0, -2.0)]
DRIZZLE_DITHERS = [(0.0, 0.0), (0.5, 0.0), (0.0, 0.5), (0.5, 0.5)]
DRIZZLE_SCALE = 1.5
DRIZZLE_PIXFRAC = 0.8
ALIGNMENT = "affine"
FRACTIONAL_STACK_SHIFTS = [(0.0, 0.0), (0.5, 0.5), (-0.5, 0.5)]
FRACTIONAL_SEED_OFFSET = 2
REJECTION_SEED_OFFSET = 3
REJECTION_STACK_STARS = [(5.2, 6.3, 15000.0), (10.7, 10.1, 12000.0)]
REJECTION_COSMIC_RAY = (3, 5, 9, 5000.0)
MINMAX_LOW = 1
MINMAX_HIGH = 1
FWHM_BOX_HALF_WIDTH = 5
STACK_FWHM_BOX_HALF_WIDTH = 4
FWHM_TOLERANCE = 0.02
WHT_SEED_OFFSET = 4
WHT_STACK_SIZE = 16
WHT_STACK_STARS = [(5.2, 6.3, 15000.0), (10.7, 10.1, 12000.0)]
WHT_STACK_READ_NOISES = [3.0, 5.0, 4.0, 6.0]
WHT_EXPOSURES = [400.0, 250.0, 600.0, 320.0]
WHT_GRADIENT = 0.5
WHT_JUNK = 5.0e4
WHT_STACK_NO_DATA = [[0, 0, 3, 0.0], [0, 1, 3, 0.0], [1, 9, 4, -25.0], [2, 12, 11, None], [3, 6, 6, 0.0]]
WHT_DRIZZLE_NO_DATA = [[1, 20, 14, 0.0], [2, 9, 30, -40.0], [3, 27, 21, None]]


def decimals(values, digits):
    return [None if not math.isfinite(v) else float(f"{v:.{digits}g}") for v in numpy.asarray(values, dtype=float).ravel()]


def as_float32(stored, shape):
    return numpy.array([numpy.nan if v is None else v for v in stored], dtype=numpy.float64).astype(numpy.float32).reshape(shape)


def stored_plane(values, digits):
    listed = decimals(values, digits)
    return listed, as_float32(listed, numpy.shape(values)).astype(numpy.float64)


def render(size, stars, shift, fwhm):
    sigma = fwhm / FWHM_PER_SIGMA
    ys, xs = numpy.mgrid[0:size, 0:size].astype(float)
    frame = numpy.full((size, size), SKY)
    for x, y, flux in stars:
        r2 = (xs - (x + shift[0])) ** 2 + (ys - (y + shift[1])) ** 2
        frame += flux / (2.0 * math.pi * sigma * sigma) * numpy.exp(-r2 / (2.0 * sigma * sigma))
    return frame


def frame_set(rng, size, stars, fwhm, shifts, read_noises):
    frames = []
    for shift, read_noise in zip(shifts, read_noises):
        truth = render(size, stars, shift, fwhm)
        err_listed, sigma = stored_plane(numpy.sqrt(read_noise * read_noise + truth / GAIN), ERR_DIGITS)
        sci_listed, sci = stored_plane(truth + sigma * rng.standard_normal(truth.shape), SCI_DIGITS)
        frames.append({"truth": truth, "sigma": sigma, "sci": sci, "sci_listed": sci_listed, "err_listed": err_listed})
    return frames


def with_flags(frames, flags):
    values = [frame["sci"].copy() for frame in frames]
    keep = [numpy.ones(frame["sci"].shape, dtype=bool) for frame in frames]
    for frame, y, x, bits, value in flags:
        if value is not None:
            values[frame][y, x] = numpy.float64(numpy.float32(value))
        if bits & DO_NOT_USE:
            keep[frame][y, x] = False
    return values, keep


def mean_of(values, sigmas, keep):
    use = [k & numpy.isfinite(v) for v, k in zip(values, keep)]
    count = sum(u.astype(float) for u in use)
    total = sum(numpy.where(u, v, 0.0) for v, u in zip(values, use))
    variance = sum(numpy.where(u, s * s, 0.0) for s, u in zip(sigmas, use))
    covered = count > 0
    image = numpy.where(covered, total / numpy.where(covered, count, 1.0), numpy.nan)
    err = numpy.where(covered, numpy.sqrt(variance) / numpy.where(covered, count, 1.0), numpy.nan)
    return image, err, count


def inverse_variance_mean(values, ivars):
    weights = [numpy.where((w > 0) & numpy.isfinite(w) & numpy.isfinite(v), w, 0.0) for v, w in zip(values, ivars)]
    total = sum(weights)
    covered = total > 0
    safe = numpy.where(covered, total, 1.0)
    image = numpy.where(covered, sum(numpy.where(w > 0, w * v, 0.0) for v, w in zip(values, weights)) / safe, numpy.nan)
    variance = sum(numpy.where(w > 0, w * w / numpy.where(w > 0, w, 1.0), 0.0) for w in weights)
    err = numpy.where(covered, numpy.sqrt(variance) / safe, numpy.nan)
    closed_form = numpy.where(covered, 1.0 / numpy.sqrt(safe), numpy.nan)
    if numpy.nanmax(numpy.abs(err - closed_form) / closed_form) > 1e-12:
        raise SystemExit("sqrt(sum w^2 sigma^2) / sum w differs from 1 / sqrt(sum w) for inverse variance weights")
    return image, err, total


def aligned_on_reference(plane, shift):
    dx, dy = int(shift[0]), int(shift[1])
    rows, cols = plane.shape
    out = numpy.full(plane.shape, numpy.nan)
    for y in range(rows):
        for x in range(cols):
            sy, sx = y + dy, x + dx
            if 0 <= sy < rows and 0 <= sx < cols:
                out[y, x] = plane[sy, sx]
    return out


def catmull_rom(t):
    t = abs(t)
    if t <= 1.0:
        return t * t * (1.5 * t - 2.5) + 1.0
    if t <= 2.0:
        return t * (t * (2.5 - 0.5 * t) - 4.0) + 2.0
    return 0.0


def cubic_taps(position):
    first = math.floor(position)
    fraction = position - first
    return [(first + k, catmull_rom(fraction - k)) for k in (-1, 0, 1, 2)]


def cubic_on_reference(plane, shift, power):
    rows, cols = plane.shape
    out = numpy.full(plane.shape, numpy.nan)
    for y in range(rows):
        y_taps = cubic_taps(y + shift[1])
        for x in range(cols):
            x_taps = cubic_taps(x + shift[0])
            if y_taps[0][0] < 0 or y_taps[-1][0] >= rows or x_taps[0][0] < 0 or x_taps[-1][0] >= cols:
                continue
            total = 0.0
            for sy, wy in y_taps:
                for sx, wx in x_taps:
                    total += (wy * wx * plane[sy, sx]) ** power
            out[y, x] = total
    return out


def moment_fwhm(image, centre, half):
    cx, cy = int(round(centre[0])), int(round(centre[1]))
    ys, xs = numpy.mgrid[cy - half:cy + half + 1, cx - half:cx + half + 1].astype(float)
    flux = image[cy - half:cy + half + 1, cx - half:cx + half + 1] - SKY
    total = float(numpy.sum(flux))
    mx = float(numpy.sum(flux * xs)) / total
    my = float(numpy.sum(flux * ys)) / total
    second = float(numpy.sum(flux * ((xs - mx) ** 2 + (ys - my) ** 2))) / total
    return FWHM_PER_SIGMA * math.sqrt(second / 2.0)


def drizzled_fwhm(fwhm, scale, pixfrac):
    sigma = fwhm / FWHM_PER_SIGMA
    return scale * FWHM_PER_SIGMA * math.sqrt(sigma * sigma + pixfrac * pixfrac / 12.0 + 1.0 / (12.0 * scale * scale))


def stacked_star_fwhm(name, image, stars, fwhm):
    centres = [(float(x), float(y)) for x, y, _ in stars]
    measured = [moment_fwhm(image, centre, STACK_FWHM_BOX_HALF_WIDTH) for centre in centres]
    for centre, found in zip(centres, measured):
        if not abs(found / fwhm - 1.0) <= FWHM_TOLERANCE:
            raise SystemExit(f"{name}: the star at {centre} measures FWHM {found}, the frames have {fwhm}")
    return {
        "predicted": fwhm,
        "box_half_width": STACK_FWHM_BOX_HALF_WIDTH,
        "centres": [list(centre) for centre in centres],
        "measured": measured,
    }


def reference_flux(size, stars, fwhm):
    return float(numpy.sum(render(size, stars, (0.0, 0.0), fwhm) - SKY))


def product_flux(image, left_out, scale):
    counted = numpy.isfinite(image) & ~left_out
    return float(numpy.sum(image[counted] - SKY)) / (scale * scale)


def background_mask(truth_image, flagged, border):
    rows, cols = truth_image.shape
    inside = numpy.zeros(truth_image.shape, dtype=bool)
    inside[border:rows - border, border:cols - border] = True
    return inside & numpy.isfinite(truth_image) & (numpy.abs(truth_image - SKY) < BACKGROUND_LEVEL) & ~flagged


def dilated(mask, margin):
    out = mask.copy()
    rows, cols = mask.shape
    for y, x in zip(*numpy.nonzero(mask)):
        out[max(0, y - margin):min(rows, y + margin + 1), max(0, x - margin):min(cols, x + margin + 1)] = True
    return out


def z_std(image, err, mask):
    z = (image[mask] - SKY) / err[mask]
    return float(numpy.sqrt(numpy.mean(z * z)))


def flat_indices(mask):
    return [int(i) for i in numpy.flatnonzero(mask.ravel())]


def drop_table(size, shift, scale, pixfrac):
    out = math.ceil(size * scale)
    half = pixfrac * scale * 0.5
    outputs, inputs, areas = [], [], []
    for iy in range(size):
        cy = (iy + 0.5 - shift[1]) * scale
        for ix in range(size):
            cx = (ix + 0.5 - shift[0]) * scale
            for oy in range(max(0, math.floor(cy - half)), min(out - 1, math.ceil(cy + half)) + 1):
                height = min(cy + half, oy + 1.0) - max(cy - half, float(oy))
                if height <= 0.0:
                    continue
                for ox in range(max(0, math.floor(cx - half)), min(out - 1, math.ceil(cx + half)) + 1):
                    width = min(cx + half, ox + 1.0) - max(cx - half, float(ox))
                    if width <= 0.0:
                        continue
                    area = width * height
                    if area > OVERLAP_CUT:
                        outputs.append(oy * out + ox)
                        inputs.append(iy * size + ix)
                        areas.append(area)
    return numpy.array(outputs), numpy.array(inputs), numpy.array(areas)


def drizzle(values, sigmas, input_weights, tables, out):
    weight_sum = numpy.zeros(out * out)
    value_sum = numpy.zeros(out * out)
    variance_sum = numpy.zeros(out * out)
    for value, sigma, input_weight, (outputs, inputs, areas) in zip(values, sigmas, input_weights, tables):
        sample = value.ravel()[inputs]
        weight = areas * input_weight.ravel()[inputs]
        ok = numpy.isfinite(sample) & (weight > 0.0)
        numpy.add.at(weight_sum, outputs[ok], weight[ok])
        numpy.add.at(value_sum, outputs[ok], weight[ok] * sample[ok])
        numpy.add.at(variance_sum, outputs[ok], weight[ok] ** 2 * sigma.ravel()[inputs][ok] ** 2)
    covered = weight_sum > COVERED_WEIGHT
    safe = numpy.where(covered, weight_sum, 1.0)
    image = numpy.where(covered, value_sum / safe, numpy.nan).reshape(out, out)
    err = numpy.where(covered, numpy.sqrt(variance_sum) / safe, numpy.nan).reshape(out, out)
    wht = numpy.where(covered, weight_sum, 0.0).reshape(out, out)
    return image, err, wht


def drop_mask(size, pixels, shifts, scale, pixfrac):
    out = math.ceil(size * scale)
    mask = numpy.zeros(out * out, dtype=bool)
    for frame, y, x in pixels:
        outputs, inputs, _ = drop_table(size, shifts[frame], scale, pixfrac)
        mask[outputs[inputs == y * size + x]] = True
    return mask.reshape(out, out)


def registration_envelope(values, sigmas, input_weights, shifts, size, scale, pixfrac, expected, interior, compared):
    out = math.ceil(size * scale)
    image, err, wht = expected
    err_relative = wht_relative = image_over_err = 0.0
    for signs in itertools.product((-1.0, 1.0), repeat=2 * (len(shifts) - 1)):
        moved = [shifts[0]] + [
            (shift[0] + REGISTRATION_SLACK * signs[2 * k], shift[1] + REGISTRATION_SLACK * signs[2 * k + 1])
            for k, shift in enumerate(shifts[1:])
        ]
        tables = [drop_table(size, shift, scale, pixfrac) for shift in moved]
        moved_image, moved_err, moved_wht = drizzle(values, sigmas, input_weights, tables, out)
        both = interior & (wht > 0) & (moved_wht > 0)
        err_relative = max(err_relative, float(numpy.nanmax(numpy.abs(moved_err[both] / err[both] - 1.0))))
        wht_relative = max(wht_relative, float(numpy.nanmax(numpy.abs(moved_wht[both] / wht[both] - 1.0))))
        image_over_err = max(image_over_err, float(numpy.nanmax(numpy.abs(moved_image[compared] - image[compared]) / err[compared])))
    return {"err_relative": err_relative, "wht_relative": wht_relative, "image_over_err": image_over_err}


def monte_carlo_check(name, frames, input_weights, tables, out, interior):
    rng = numpy.random.default_rng(SEED + 1)
    runs = []
    for _ in range(MONTE_CARLO_RUNS):
        values = [frame["truth"] + frame["sigma"] * rng.standard_normal(frame["truth"].shape) for frame in frames]
        image, _, _ = drizzle(values, [frame["sigma"] for frame in frames], input_weights, tables, out)
        runs.append(image[interior])
    _, err, _ = drizzle([frame["truth"] for frame in frames], [frame["sigma"] for frame in frames], input_weights, tables, out)
    ratio = float(numpy.mean(numpy.var(numpy.array(runs), axis=0) / err[interior] ** 2))
    if abs(ratio - 1.0) > MONTE_CARLO_TOLERANCE:
        raise SystemExit(f"{name}: the variance of {MONTE_CARLO_RUNS} drizzled noise realizations is {ratio} times ERR^2")
    return ratio


def check_flux(name, image, left_out, reference, scale):
    found = product_flux(image, left_out, scale)
    if abs(found / reference - 1.0) > FLUX_TOLERANCE:
        raise SystemExit(f"{name}: the product holds {found} above the sky, the reference frame holds {reference}")
    return found


def check_z(name, value):
    if abs(value - 1.0) > Z_TOLERANCE:
        raise SystemExit(f"{name}: the background scatter is {value} times ERR")


def outputs(image, err, wht):
    return {"image": decimals(image, OUT_DIGITS), "err": decimals(err, OUT_DIGITS), "wht": decimals(wht, OUT_DIGITS)}


def frames_document(frames):
    return {"sci": [frame["sci_listed"] for frame in frames], "err": [frame["err_listed"] for frame in frames]}


def stack_err_and_dq(rng):
    size, fwhm = 24, 2.4
    read_noises = [3.0, 4.0, 5.0, 6.0]
    shifts = [(0.0, 0.0)] * 4
    frames = frame_set(rng, size, STACK_STARS, fwhm, shifts, read_noises)
    flags = [
        [1, 22, 3, DO_NOT_USE, 1.0e6],
        [2, 13, 21, DO_NOT_USE | SATURATED, float(frames[2]["sci"][13, 21] + 3000.0)],
        [3, 1, 4, JUMP_DET, None],
    ]
    values, keep = with_flags(frames, flags)
    sigmas = [frame["sigma"] for frame in frames]
    image, err, wht = mean_of(values, sigmas, keep)
    plain, _, _ = mean_of([frame["sci"] for frame in frames], sigmas, [numpy.ones((size, size), dtype=bool)] * 4)
    truth, _, _ = mean_of([frame["truth"] for frame in frames], sigmas, keep)
    flagged = numpy.zeros((size, size), dtype=bool)
    for _, y, x, _, _ in flags:
        flagged[y, x] = True
    background = background_mask(truth, flagged, 0)
    z = z_std(image, err, background)
    check_z("stack err_and_dq", z)
    flux = reference_flux(size, STACK_STARS, fwhm)
    found = check_flux("stack err_and_dq", image, flagged, flux, 1.0)
    document = {
        "size": size,
        "fwhm": fwhm,
        "stars": [list(star) for star in STACK_STARS],
        "read_noise": read_noises,
        "shifts": [list(shift) for shift in shifts],
        "telescope": "JWST",
        "instrument": "NIRCAM",
        "flags": flags,
        "expected": outputs(image, err, wht),
        "expected_without_companions": decimals(plain, OUT_DIGITS),
        "background": flat_indices(background),
        "background_z_rms": z,
        "flux_left_out": flat_indices(flagged),
        "reference_flux": flux,
        "oracle_flux": found,
    }
    document.update(frames_document(frames))
    return document


def stack_dithered(rng):
    size, fwhm = DITHERED_STACK_SIZE, 2.4
    read_noises = [3.0, 4.5, 6.0]
    shifts = DITHERED_STACK_SHIFTS
    frames = frame_set(rng, size, DITHERED_STACK_STARS, fwhm, shifts, read_noises)
    values = [aligned_on_reference(frame["sci"], shift) for frame, shift in zip(frames, shifts)]
    sigmas = [aligned_on_reference(frame["sigma"], shift) for frame, shift in zip(frames, shifts)]
    keep = [numpy.isfinite(v) for v in values]
    image, err, wht = mean_of(values, sigmas, keep)
    document = {
        "size": size,
        "fwhm": fwhm,
        "alignment": ALIGNMENT,
        "stars": [list(star) for star in DITHERED_STACK_STARS],
        "read_noise": read_noises,
        "shifts": [list(shift) for shift in shifts],
        "telescope": "JWST",
        "instrument": "NIRCAM",
        "flags": [],
        "expected": outputs(image, err, wht),
        "star_fwhm": stacked_star_fwhm("stack dithered", image, DITHERED_STACK_STARS, fwhm),
    }
    document.update(frames_document(frames))
    return document


def stack_fractional():
    rng = numpy.random.default_rng(SEED + FRACTIONAL_SEED_OFFSET)
    size, fwhm = DITHERED_STACK_SIZE, 2.4
    read_noises = [3.0, 4.5, 6.0]
    shifts = FRACTIONAL_STACK_SHIFTS
    frames = frame_set(rng, size, DITHERED_STACK_STARS, fwhm, shifts, read_noises)
    moved = list(zip(frames[1:], shifts[1:]))
    values = [frames[0]["sci"]] + [cubic_on_reference(frame["sci"], shift, 1) for frame, shift in moved]
    variances = [frames[0]["sigma"] ** 2] + [cubic_on_reference(frame["sigma"], shift, 2) for frame, shift in moved]
    truths = [frames[0]["truth"]] + [cubic_on_reference(frame["truth"], shift, 1) for frame, shift in moved]
    count = float(len(frames))
    covered = numpy.all(numpy.isfinite(numpy.array(values)), axis=0)
    image = numpy.where(covered, sum(numpy.where(covered, v, 0.0) for v in values) / count, numpy.nan)
    err = numpy.where(covered, numpy.sqrt(sum(numpy.where(covered, v, 0.0) for v in variances)) / count, numpy.nan)
    wht = numpy.where(covered, count, numpy.nan)
    truth = numpy.where(covered, sum(numpy.where(covered, t, 0.0) for t in truths) / count, numpy.nan)
    background = background_mask(truth, ~covered, BORDER)
    z = z_std(image, err, background)
    check_z("stack fractional", z)
    document = {
        "size": size,
        "fwhm": fwhm,
        "alignment": ALIGNMENT,
        "stars": [list(star) for star in DITHERED_STACK_STARS],
        "read_noise": read_noises,
        "shifts": [list(shift) for shift in shifts],
        "telescope": "JWST",
        "instrument": "NIRCAM",
        "flags": [],
        "kernel": "Catmull-Rom cubic convolution (Keys 1981, a = -0.5), separable, four taps per axis",
        "expected": outputs(image, err, wht),
        "background": flat_indices(background),
        "background_z_rms": z,
        "star_fwhm": stacked_star_fwhm("stack fractional", image, DITHERED_STACK_STARS, fwhm),
    }
    document.update(frames_document(frames))
    return document


def stack_rejection():
    rng = numpy.random.default_rng(SEED + REJECTION_SEED_OFFSET)
    size, fwhm = 16, 2.4
    read_noises = [3.0, 4.0, 5.0, 6.0, 3.5, 4.5]
    shifts = [(0.0, 0.0)] * len(read_noises)
    frames = frame_set(rng, size, REJECTION_STACK_STARS, fwhm, shifts, read_noises)
    hit_frame, hit_y, hit_x, added = REJECTION_COSMIC_RAY
    listed = decimals([frames[hit_frame]["sci"][hit_y, hit_x] + added], SCI_DIGITS)[0]
    frames[hit_frame]["sci_listed"][hit_y * size + hit_x] = listed
    frames[hit_frame]["sci"][hit_y, hit_x] = float(numpy.float32(listed))
    cube = numpy.array([frame["sci"] for frame in frames])
    sigma = numpy.array([frame["sigma"] for frame in frames])
    order = numpy.argsort(cube, axis=0, kind="stable")
    kept = order[MINMAX_LOW:len(frames) - MINMAX_HIGH]
    kept_count = float(kept.shape[0])
    image = numpy.take_along_axis(cube, kept, axis=0).mean(axis=0)
    err = numpy.sqrt((numpy.take_along_axis(sigma, kept, axis=0) ** 2).sum(axis=0)) / kept_count
    wht = numpy.full((size, size), kept_count)
    if hit_frame in kept[:, hit_y, hit_x]:
        raise SystemExit("stack rejection: the cosmic ray is not the highest sample of its pixel")
    others = [i for i in range(len(frames)) if i != hit_frame]
    document = {
        "size": size,
        "fwhm": fwhm,
        "stars": [list(star) for star in REJECTION_STACK_STARS],
        "read_noise": read_noises,
        "shifts": [list(shift) for shift in shifts],
        "telescope": "JWST",
        "instrument": "NIRCAM",
        "flags": [],
        "minmax": [MINMAX_LOW, MINMAX_HIGH],
        "expected": outputs(image, err, wht),
        "cosmic_ray": {
            "frame": hit_frame,
            "y": hit_y,
            "x": hit_x,
            "added": added,
            "image_without_it": float(cube[others, hit_y, hit_x].mean()),
            "err_without_it": float(numpy.sqrt((sigma[others, hit_y, hit_x] ** 2).sum()) / len(others)),
            "wht_without_it": float(len(others)),
        },
    }
    document.update(frames_document(frames))
    return document


def stack_inverse_variance(rng):
    size, fwhm = 16, 2.4
    read_noises = [3.0, 5.0, 4.0]
    shifts = [(0.0, 0.0)] * 3
    frames = frame_set(rng, size, IVAR_STACK_STARS, fwhm, shifts, read_noises)
    ivar_listed, ivars = [], []
    for frame in frames:
        listed, ivar = stored_plane(1.0 / (frame["sigma"] * frame["sigma"]), ERR_DIGITS)
        ivar_listed.append(listed)
        ivars.append(ivar)
    flags = [[2, 8, 2, 0, 5.0e4]]
    values = [frame["sci"].copy() for frame in frames]
    for frame, y, x, _, value in flags:
        values[frame][y, x] = value
        ivars[frame][y, x] = 0.0
        ivar_listed[frame][y * size + x] = 0.0
    image, err, wht = inverse_variance_mean(values, ivars)
    document = {
        "size": size,
        "fwhm": fwhm,
        "stars": [list(star) for star in IVAR_STACK_STARS],
        "read_noise": read_noises,
        "shifts": [list(shift) for shift in shifts],
        "telescope": "SYNTH",
        "instrument": "SYNTH",
        "zero_weight": flags,
        "sci": [frame["sci_listed"] for frame in frames],
        "ivar": ivar_listed,
        "expected": outputs(image, err, wht),
    }
    return document


def drizzle_err_and_dq(frames, fwhm, read_noises):
    size, scale, pixfrac = DRIZZLE_SIZE, DRIZZLE_SCALE, DRIZZLE_PIXFRAC
    out = math.ceil(size * scale)
    flags = [
        [3, 27, 27, DO_NOT_USE, 2.0e4],
        [1, 12, 12, DO_NOT_USE | JUMP_DET, None],
        [2, 12, 27, JUMP_DET, None],
    ]
    values, keep = with_flags(frames, flags)
    sigmas = [frame["sigma"] for frame in frames]
    input_weights = [k.astype(float) for k in keep]
    tables = [drop_table(size, shift, scale, pixfrac) for shift in DRIZZLE_DITHERS]
    image, err, wht = drizzle(values, sigmas, input_weights, tables, out)
    truth, _, _ = drizzle([frame["truth"] for frame in frames], sigmas, input_weights, tables, out)
    touched = drop_mask(size, [(f, y, x) for f, y, x, bits, _ in flags if bits & DO_NOT_USE], DRIZZLE_DITHERS, scale, pixfrac)
    flagged_drops = dilated(touched, 1) & (wht > 0)
    background = background_mask(truth, dilated(touched, FLAGGED_MARGIN), BORDER) & (wht > 0)
    interior = numpy.zeros((out, out), dtype=bool)
    interior[BORDER:out - BORDER, BORDER:out - BORDER] = True
    envelope = registration_envelope(
        values, sigmas, input_weights, DRIZZLE_DITHERS, size, scale, pixfrac, (image, err, wht), interior, background | flagged_drops
    )
    z = z_std(image, err, background)
    check_z("drizzle err_and_dq", z)
    flux = reference_flux(size, DRIZZLE_STARS, fwhm)
    found = check_flux("drizzle err_and_dq", image, flagged_drops, flux, scale)
    ratio = monte_carlo_check("drizzle err_and_dq", frames, input_weights, tables, out, interior & (wht > 0))
    hit_frame, hit_y, hit_x, _, hit_value = flags[0]
    hit_values = [frame["sci"].copy() for frame in frames]
    hit_values[hit_frame][hit_y, hit_x] = numpy.float64(numpy.float32(hit_value))
    hit_weights = [numpy.ones((size, size)) for _ in frames]
    hit_weights[hit_frame][hit_y, hit_x] = 0.0
    hit_expected = drizzle(hit_values, sigmas, hit_weights, tables, out)
    under_hit = drop_mask(size, [(hit_frame, hit_y, hit_x)], DRIZZLE_DITHERS, scale, pixfrac) & (hit_expected[2] > 0)
    hit_envelope = registration_envelope(hit_values, sigmas, hit_weights, DRIZZLE_DITHERS, size, scale, pixfrac, hit_expected, interior, under_hit)
    frame_weights = [numpy.ones((size, size)) for _ in frames]
    frame_weights[hit_frame][:] = 0.0
    frame_expected = drizzle(hit_values, sigmas, frame_weights, tables, out)
    predicted_fwhm = drizzled_fwhm(fwhm, scale, pixfrac)
    centres = [((x + 0.5) * scale - 0.5, (y + 0.5) * scale - 0.5) for x, y, _ in DRIZZLE_STARS]
    measured_fwhm = [moment_fwhm(image, centre, FWHM_BOX_HALF_WIDTH) for centre in centres]
    for centre, found_fwhm in zip(centres, measured_fwhm):
        if not abs(found_fwhm / predicted_fwhm - 1.0) <= FWHM_TOLERANCE:
            raise SystemExit(f"drizzle err_and_dq: the star at {centre} measures FWHM {found_fwhm}, the drop model predicts {predicted_fwhm}")
    document = {
        "size": size,
        "fwhm": fwhm,
        "scale": scale,
        "pixfrac": pixfrac,
        "kernel": "square",
        "alignment": ALIGNMENT,
        "stars": [list(star) for star in DRIZZLE_STARS],
        "read_noise": read_noises,
        "shifts": [list(shift) for shift in DRIZZLE_DITHERS],
        "telescope": "JWST",
        "instrument": "NIRCAM",
        "flags": flags,
        "expected": outputs(image, err, wht),
        "background": flat_indices(background),
        "flagged_drops": flat_indices(flagged_drops),
        "background_z_rms": z,
        "monte_carlo_variance_over_err_squared": ratio,
        "registration_envelope": envelope,
        "flux_left_out": flat_indices(flagged_drops),
        "reference_flux": flux,
        "oracle_flux": found,
        "star_fwhm": {
            "predicted": predicted_fwhm,
            "box_half_width": FWHM_BOX_HALF_WIDTH,
            "centres": [list(centre) for centre in centres],
            "measured": measured_fwhm,
        },
        "rejected_sample": {
            "frame": hit_frame,
            "y": hit_y,
            "x": hit_x,
            "value": hit_value,
            "pixels": flat_indices(under_hit),
            "image": decimals(hit_expected[0][under_hit], OUT_DIGITS),
            "err": decimals(hit_expected[1][under_hit], OUT_DIGITS),
            "wht": decimals(hit_expected[2][under_hit], OUT_DIGITS),
            "err_without_frame": decimals(frame_expected[1][under_hit], OUT_DIGITS),
            "wht_without_frame": decimals(frame_expected[2][under_hit], OUT_DIGITS),
            "registration_envelope": hit_envelope,
        },
    }
    document.update(frames_document(frames))
    return document


def drizzle_inverse_variance(frames, fwhm, read_noises):
    size, scale, pixfrac = DRIZZLE_SIZE, DRIZZLE_SCALE, DRIZZLE_PIXFRAC
    out = math.ceil(size * scale)
    ivars = [(1.0 / (frame["sigma"] * frame["sigma"])).astype(numpy.float32).astype(numpy.float64) for frame in frames]
    flags = [[2, 27, 12, 0, 3.0e4]]
    values = [frame["sci"].copy() for frame in frames]
    for frame, y, x, _, value in flags:
        values[frame][y, x] = value
        ivars[frame][y, x] = 0.0
    sigmas = [numpy.where(ivar > 0, 1.0 / numpy.sqrt(numpy.where(ivar > 0, ivar, 1.0)), numpy.nan) for ivar in ivars]
    tables = [drop_table(size, shift, scale, pixfrac) for shift in DRIZZLE_DITHERS]
    image, err, wht = drizzle(values, sigmas, ivars, tables, out)
    touched = drop_mask(size, [(f, y, x) for f, y, x, _, _ in flags], DRIZZLE_DITHERS, scale, pixfrac)
    flagged_drops = dilated(touched, 1) & (wht > 0)
    interior = numpy.zeros((out, out), dtype=bool)
    interior[BORDER:out - BORDER, BORDER:out - BORDER] = True
    truth, _, _ = drizzle([frame["truth"] for frame in frames], sigmas, ivars, tables, out)
    background = background_mask(truth, dilated(touched, FLAGGED_MARGIN), BORDER) & (wht > 0)
    envelope = registration_envelope(
        values, sigmas, ivars, DRIZZLE_DITHERS, size, scale, pixfrac, (image, err, wht), interior, background | flagged_drops
    )
    document = {
        "size": size,
        "fwhm": fwhm,
        "scale": scale,
        "pixfrac": pixfrac,
        "kernel": "square",
        "alignment": ALIGNMENT,
        "stars": [list(star) for star in DRIZZLE_STARS],
        "read_noise": read_noises,
        "shifts": [list(shift) for shift in DRIZZLE_DITHERS],
        "telescope": "SYNTH",
        "instrument": "SYNTH",
        "frames_from": "err_and_dq",
        "ivar_from_err": "IVAR = float32(1 / (ERR * ERR)) computed in float64 from the float32 ERR of the frames of err_and_dq, whose clean SCI planes (no flags) are used",
        "zero_weight": flags,
        "expected": outputs(image, err, wht),
        "background": flat_indices(background),
        "flagged_drops": flat_indices(flagged_drops),
        "registration_envelope": envelope,
    }
    return document


def relative_weights(size, exposure):
    xs = numpy.mgrid[0:size, 0:size][1].astype(float)
    return exposure * (1.0 + WHT_GRADIENT * xs / (size - 1))


def with_no_data(frames, weights, no_data):
    values = [frame["sci"].copy() for frame in frames]
    weights = [weight.copy() for weight in weights]
    for frame, y, x, weight in no_data:
        values[frame][y, x] = WHT_JUNK
        weights[frame][y, x] = numpy.nan if weight is None else weight
    return values, weights


def usable_weights(values, weights):
    with numpy.errstate(invalid="ignore"):
        return [numpy.where((w > 0) & numpy.isfinite(w) & numpy.isfinite(v), w, 0.0) for v, w in zip(values, weights)]


def weighted_mean(values, sigmas, weights):
    used = usable_weights(values, weights)
    total = sum(used)
    covered = total > 0
    safe = numpy.where(covered, total, 1.0)
    image = numpy.where(covered, sum(numpy.where(w > 0, w * v, 0.0) for v, w in zip(values, used)) / safe, numpy.nan)
    variance = sum(numpy.where(w > 0, w * w * s * s, 0.0) for s, w in zip(sigmas, used))
    err = numpy.where(covered, numpy.sqrt(variance) / safe, numpy.nan)
    return image, err, numpy.where(covered, total, 0.0)


def stack_wht_relative(rng):
    size, fwhm = WHT_STACK_SIZE, 2.4
    shifts = [(0.0, 0.0)] * len(WHT_STACK_READ_NOISES)
    frames = frame_set(rng, size, WHT_STACK_STARS, fwhm, shifts, WHT_STACK_READ_NOISES)
    stored = [stored_plane(relative_weights(size, exposure), ERR_DIGITS) for exposure in WHT_EXPOSURES]
    values, weights = with_no_data(frames, [weight for _, weight in stored], WHT_STACK_NO_DATA)
    image, err, wht = weighted_mean(values, [frame["sigma"] for frame in frames], weights)
    document = {
        "size": size,
        "fwhm": fwhm,
        "stars": [list(star) for star in WHT_STACK_STARS],
        "read_noise": WHT_STACK_READ_NOISES,
        "exposures": WHT_EXPOSURES,
        "shifts": [list(shift) for shift in shifts],
        "telescope": "SYNTH",
        "instrument": "SYNTH",
        "wht": [listed for listed, _ in stored],
        "no_data": WHT_STACK_NO_DATA,
        "expected": outputs(image, err, wht),
    }
    document.update(frames_document(frames))
    return document


def stack_wht_ivar(rng):
    size, fwhm = WHT_STACK_SIZE, 2.4
    shifts = [(0.0, 0.0)] * len(WHT_STACK_READ_NOISES)
    frames = frame_set(rng, size, WHT_STACK_STARS, fwhm, shifts, WHT_STACK_READ_NOISES)
    stored = [stored_plane(1.0 / (frame["sigma"] * frame["sigma"]), ERR_DIGITS) for frame in frames]
    values, weights = with_no_data(frames, [weight for _, weight in stored], WHT_STACK_NO_DATA)
    image, err, wht = inverse_variance_mean(values, usable_weights(values, weights))
    with_err = weighted_mean(values, [frame["sigma"] for frame in frames], weights)
    if numpy.nanmax(numpy.abs(with_err[0] - image) / numpy.abs(image)) > 1e-12:
        raise SystemExit("stack wht_ivar: the mean weighted by WHT differs between the frames with and without ERR")
    document = {
        "size": size,
        "fwhm": fwhm,
        "stars": [list(star) for star in WHT_STACK_STARS],
        "read_noise": WHT_STACK_READ_NOISES,
        "shifts": [list(shift) for shift in shifts],
        "telescope": "SYNTH",
        "instrument": "SYNTH",
        "wht": [listed for listed, _ in stored],
        "no_data": WHT_STACK_NO_DATA,
        "expected": outputs(image, err, wht),
        "expected_with_err": outputs(*with_err),
    }
    document.update(frames_document(frames))
    return document


def drizzle_wht_relative(frames, fwhm, read_noises):
    size, scale, pixfrac = DRIZZLE_SIZE, DRIZZLE_SCALE, DRIZZLE_PIXFRAC
    out = math.ceil(size * scale)
    stored = [stored_plane(relative_weights(size, exposure), ERR_DIGITS) for exposure in WHT_EXPOSURES[:len(frames)]]
    values, weights = with_no_data(frames, [weight for _, weight in stored], WHT_DRIZZLE_NO_DATA)
    input_weights = usable_weights(values, weights)
    sigmas = [frame["sigma"] for frame in frames]
    tables = [drop_table(size, shift, scale, pixfrac) for shift in DRIZZLE_DITHERS]
    image, err, wht = drizzle(values, sigmas, input_weights, tables, out)
    truth, _, _ = drizzle([frame["truth"] for frame in frames], sigmas, input_weights, tables, out)
    touched = drop_mask(size, [(f, y, x) for f, y, x, _ in WHT_DRIZZLE_NO_DATA], DRIZZLE_DITHERS, scale, pixfrac)
    flagged_drops = dilated(touched, 1) & (wht > 0)
    interior = numpy.zeros((out, out), dtype=bool)
    interior[BORDER:out - BORDER, BORDER:out - BORDER] = True
    background = background_mask(truth, dilated(touched, FLAGGED_MARGIN), BORDER) & (wht > 0)
    envelope = registration_envelope(
        values, sigmas, input_weights, DRIZZLE_DITHERS, size, scale, pixfrac, (image, err, wht), interior, background | flagged_drops
    )
    z = z_std(image, err, background)
    check_z("drizzle wht_relative", z)
    return {
        "size": size,
        "fwhm": fwhm,
        "scale": scale,
        "pixfrac": pixfrac,
        "kernel": "square",
        "alignment": ALIGNMENT,
        "stars": [list(star) for star in DRIZZLE_STARS],
        "read_noise": read_noises,
        "exposures": WHT_EXPOSURES[:len(frames)],
        "shifts": [list(shift) for shift in DRIZZLE_DITHERS],
        "telescope": "SYNTH",
        "instrument": "SYNTH",
        "frames_from": "err_and_dq",
        "wht": [listed for listed, _ in stored],
        "no_data": WHT_DRIZZLE_NO_DATA,
        "expected": outputs(image, err, wht),
        "background": flat_indices(background),
        "background_z_rms": z,
        "flagged_drops": flat_indices(flagged_drops),
        "registration_envelope": envelope,
    }


def wht_document(drizzle_frames, drizzle_fwhm, drizzle_read_noises):
    rng = numpy.random.default_rng(SEED + WHT_SEED_OFFSET)
    return {
        "generator": "scripts/oracle/stack_companion_planes_oracle.py",
        "tool": f"numpy {numpy.__version__}, python {platform.python_version()}",
        "method": "Frames that carry a WHT plane. A pixel whose WHT is zero, negative or not finite holds no data: it enters no mean and no drop. Relative weight (stack.wht_relative, drizzle.wht_relative): the frames carry ERR and a WHT plane that states no inverse variance (an exposure map); Stack: image = sum W v / sum W, ERR = sqrt(sum W^2 sigma^2) / sum W, WHT = sum W over the frames whose WHT is a positive finite number at that pixel; Drizzle: the square kernel of the err_and_dq drizzle case with input weight W, w = (area of overlap in output pixels) times W, image = sum w v / sum w, ERR = sqrt(sum w^2 sigma^2) / sum w, WHT = sum w. Inverse variance (stack.wht_ivar): WHT = float32(1 / sigma^2) of the frames; without an ERR plane the stack is the inverse variance weighted mean with ERR = 1 / sqrt(sum WHT) and WHT = sum WHT (expected); with the ERR plane kept as the error, ERR = sqrt(sum WHT^2 sigma^2) / sum WHT (expected_with_err), the same numbers up to the float32 rounding of WHT and ERR.",
        "conventions": "as in stack_companion_planes_golden.json; wht holds the clean WHT planes (float32 of the stored decimals) and every no_data entry [frame, y, x, WHT] sets that WHT (null for NaN) and replaces the SCI value of that pixel by junk, which must not reach the product; relative WHT = exposure * (1 + 0.5 x / (size - 1)); the drizzle case takes its SCI and ERR planes from drizzle.err_and_dq of stack_companion_planes_golden.json, with no DQ flag",
        "sky": SKY,
        "junk": WHT_JUNK,
        "stack": {
            "wht_relative": stack_wht_relative(rng),
            "wht_ivar": stack_wht_ivar(rng),
        },
        "drizzle": {
            "wht_relative": drizzle_wht_relative(drizzle_frames, drizzle_fwhm, drizzle_read_noises),
        },
    }


def write_document(output, document):
    output.parent.mkdir(parents=True, exist_ok=True)
    text = json.dumps(document, indent=1)
    text = re.sub(r"\[[^\[\]{}]*\]", lambda found: re.sub(r"\s+", " ", found.group(0)).replace("[ ", "[").replace(" ]", "]"), text)
    output.write_text(text + "\n", encoding="utf-8")
    print(f"wrote {output}")


def main():
    output = Path(sys.argv[1]) if len(sys.argv) > 1 else DEFAULT_OUTPUT
    wht_output = Path(sys.argv[2]) if len(sys.argv) > 2 else output.with_name(DEFAULT_WHT_OUTPUT.name)
    rng = numpy.random.default_rng(SEED)
    stack = {
        "err_and_dq": stack_err_and_dq(rng),
        "dithered": stack_dithered(rng),
        "inverse_variance": stack_inverse_variance(rng),
        "fractional": stack_fractional(),
        "rejection": stack_rejection(),
    }
    drizzle_fwhm, drizzle_read_noises = 2.2, [3.0, 4.0, 5.0, 6.0]
    drizzle_frames = frame_set(rng, DRIZZLE_SIZE, DRIZZLE_STARS, drizzle_fwhm, DRIZZLE_DITHERS, drizzle_read_noises)
    document = {
        "generator": "scripts/oracle/stack_companion_planes_oracle.py",
        "tool": f"numpy {numpy.__version__}, python {platform.python_version()}",
        "method": "Stack: mean of the frames on the reference grid, leaving out every pixel whose DQ has the DO_NOT_USE bit (1), with ERR = sqrt(sum sigma_i^2) / n and WHT = n, the number of frames that entered the pixel; with an inverse variance plane the mean is weighted by it, ERR = sqrt(sum w_i^2 sigma_i^2) / sum w_i = 1 / sqrt(sum ivar_i) and WHT = sum ivar_i, and a pixel of zero inverse variance enters with no weight. Drizzle: Fruchter and Hook (2002, PASP 114, 144) square kernel for frames placed by translations: each input pixel is a square of side pixfrac input pixels centred on its reference position, added to each output pixel with weight w = (area of overlap in output pixels) times its input weight (1, 0 for a DO_NOT_USE pixel, or the inverse variance), image = sum w v / sum w, ERR = sqrt(sum w^2 sigma^2) / sum w, WHT = sum w; overlaps of 1e-4 output pixel or less are ignored, as the engine documents. Stack of frames at fractional shifts (stack.fractional): every frame but the first is resampled on the reference grid by Catmull-Rom cubic convolution (Keys 1981, a = -0.5; taps k_j at the four nearest pixels of each axis), value = sum k_y k_x v, and its error is sqrt(sum (k_y k_x sigma)^2), which for a half pixel shift in both axes of a flat error plane is (164 / 256) sigma; pixels whose taps leave a frame are null and not compared. Rejection (stack.rejection): min/max rejection drops the lowest and the highest sample of each pixel and ERR and WHT follow the samples that are kept, ERR = sqrt(sum kept sigma_i^2) / kept, WHT = kept; cosmic_ray names one sample raised by 5000 and the mean, ERR and WHT of its pixel when that sample alone is rejected. Rejection in the drizzle (drizzle.err_and_dq.rejected_sample): the frames with no DQ flag at all, the first flagged pixel holding its replacement value and entering with weight 0, as when the rejection alone removes it; image, ERR and WHT are listed for the output pixels under its drop, with err_without_frame and wht_without_frame, the ERR and WHT of the same pixels when its whole frame is left out: the engine compares the frames on the reference grid, where a sample this far out reaches its neighbours through the resampling kernel, so it may reject more samples of that frame around it, and the ERR and WHT it writes lie between the two. FWHM (drizzle.err_and_dq.star_fwhm): measured is FWHM = 2 sqrt(2 ln 2) sqrt(m2 / 2), with m2 the flux weighted second moment of (image - sky) about its centroid in a box of box_half_width output pixels around each star; predicted is scale * 2 sqrt(2 ln 2) * sqrt(sigma^2 + pixfrac^2 / 12 + 1 / (12 scale^2)), the centre sampled Gaussian convolved with the drop (a box of pixfrac input pixels) and with the output pixel (a box of 1 / scale input pixels). FWHM of the stack (stack.dithered.star_fwhm, stack.fractional.star_fwhm): the same moment in a box of box_half_width pixels around each star of the product; predicted is the FWHM of the frames, because a mean of frames moved by whole pixels keeps their profile and the Catmull-Rom kernel adds no second moment (at half a pixel its taps -1/16, 9/16, 9/16, -1/16 give 2 (9/16) (1/2)^2 - 2 (1/16) (3/2)^2 = 0), so a star resampled through it is not widened.",
        "conventions": "pixel centres at integers from 0; row major planes, null for NaN; shifts are (dx, dy) in input pixels and give the frame pixel of a reference pixel (frame = reference + shift); drizzle output coordinate = (reference coordinate + 0.5) * scale; frames are centre sampled Gaussians, flux / (2 pi sigma^2) * exp(-r^2 / (2 sigma^2)), on a sky of 100; ERR = sqrt(read_noise^2 + truth / gain) with gain 4, stored to 6 digits; SCI = truth + ERR * N(0, 1) from numpy default_rng(20261129), stored to 7 digits; inputs are float32 of the stored decimals and every expected number is computed from those float32 values; flags are [frame, y, x, DQ bits, replacement SCI value or null] and the JWST table excludes DO_NOT_USE only; zero_weight entries set the inverse variance of that pixel to 0 and its SCI to the given value",
        "registration": f"registration_envelope is the largest change of the drizzle (ERR and WHT relative, on interior output pixels; image over ERR, on the background and flagged_drops pixels) when every frame but the first is moved by {REGISTRATION_SLACK} input pixel in x and y, over all 2^(2 (n - 1)) sign combinations; a test that stacks or drizzles through the engine's own registration first checks that it found every shift within {REGISTRATION_SLACK} input pixel. The dithered cases name alignment {ALIGNMENT}: the engine registers them by star centroids, and the shifts are whole pixels (dithered stack) or whole and half pixels with the stars on whole pixels of the reference (drizzle), so every star is sampled symmetrically in every frame and its centroid has no sampling bias; phase correlation on frames this small is biased toward zero shift (measured on 2026-11-29: a (2, 1) shift of a 24 pixel frame read as (1.76, 0.80))",
        "checks": f"the script stops when the scatter of (image - sky) / ERR over the background is not within {Z_TOLERANCE} of 1, when the flux above the sky of the whole product, leaving out the flux_left_out pixels (the flagged pixels and the drops they touch, all on the sky), divided by scale^2, is not within {FLUX_TOLERANCE * 100} percent of the flux above the sky of the noiseless reference frame (reference_flux), when the variance of {MONTE_CARLO_RUNS} drizzled noise realizations is not within {MONTE_CARLO_TOLERANCE * 100} percent of ERR^2, and when the measured FWHM of a drizzled or stacked star is not within {FWHM_TOLERANCE * 100} percent of the predicted one",
        "sky": SKY,
        "gain": GAIN,
        "border_output_px": BORDER,
        "registration_slack_px": REGISTRATION_SLACK,
        "stack": stack,
        "drizzle": {
            "err_and_dq": drizzle_err_and_dq(drizzle_frames, drizzle_fwhm, drizzle_read_noises),
            "inverse_variance": drizzle_inverse_variance(drizzle_frames, drizzle_fwhm, drizzle_read_noises),
        },
    }
    write_document(output, document)
    write_document(wht_output, wht_document(drizzle_frames, drizzle_fwhm, drizzle_read_noises))


if __name__ == "__main__":
    main()
