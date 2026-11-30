import json
import platform
import sys
from pathlib import Path

import numpy

DEFAULT_OUTPUT = Path(__file__).resolve().parents[2] / "src-tauri/tests/fixtures/zero_rule/zero_rule_goldens.json"
SEED = 20261129
ROWS = 24
COLS = 24
POISSON_RATE = 0.5
MOSAIC_SKY = 10.0
MOSAIC_NOISE = 1.0
MOSAIC_BORDER_COLUMNS = 6


def circle_mask(x, y, r):
    py, px = numpy.mgrid[0:ROWS, 0:COLS]
    return (px - x) ** 2 + (py - y) ** 2 <= r * r


def summary(values):
    kept = numpy.asarray(values, dtype=numpy.float64)
    return {
        "count": int(kept.size),
        "mean": float(kept.mean()),
        "median": float(numpy.median(kept)),
        "sum": float(kept.sum()),
    }


def selection(image, mask, zero_is_padding):
    picked = image[mask].astype(numpy.float64)
    zeros = int(numpy.count_nonzero(picked == 0.0))
    kept = picked[picked != 0.0] if zero_is_padding else picked
    return {**summary(kept), "zeros_left_out": zeros if zero_is_padding else 0, "pixels": int(picked.size)}


def case(name, image, circle, auto_is_padding):
    whole = numpy.ones(image.shape, dtype=bool)
    region = circle_mask(*circle)
    return {
        "name": name,
        "rows": ROWS,
        "cols": COLS,
        "values": [float(v) for v in image.ravel()],
        "auto_applied": "padding" if auto_is_padding else "data",
        "circle": {"x": circle[0], "y": circle[1], "r": circle[2]},
        "whole": {
            "auto": selection(image, whole, auto_is_padding),
            "data": selection(image, whole, False),
            "padding": selection(image, whole, True),
        },
        "region": {
            "auto": selection(image, region, auto_is_padding),
            "data": selection(image, region, False),
            "padding": selection(image, region, True),
        },
    }


def main():
    output = Path(sys.argv[1]) if len(sys.argv) > 1 else DEFAULT_OUTPUT
    rng = numpy.random.default_rng(SEED)
    counts = rng.poisson(POISSON_RATE, size=(ROWS, COLS)).astype(numpy.float32)
    mosaic = (MOSAIC_SKY + MOSAIC_NOISE * rng.standard_normal((ROWS, COLS))).astype(numpy.float32)
    mosaic[:, :MOSAIC_BORDER_COLUMNS] = 0.0
    assert numpy.all(numpy.mod(counts, 1.0) == 0.0)
    assert numpy.count_nonzero(numpy.mod(mosaic, 1.0) != 0.0) > 0
    document = {
        "generator": "scripts/oracle/zero_rule_goldens.py",
        "tool": f"numpy {numpy.__version__}, python {platform.python_version()}",
        "definition": (
            "count, mean (numpy.mean in float64), median (numpy.median in float64) and sum of the float32 pixels of a "
            "selection; rule data keeps every finite pixel, rule padding leaves out the exact zeros, rule auto is data "
            "when every finite pixel of the whole plane is an integer and padding otherwise; a pixel is inside the "
            "circle when (x - cx)^2 + (y - cy)^2 <= r^2 at its centre"
        ),
        "seed": SEED,
        "cases": [
            case("poisson_counts", counts, (11.0, 12.0, 6.5), False),
            case("zero_border_mosaic", mosaic, (8.0, 12.0, 6.5), True),
        ],
    }
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(json.dumps(document, indent=2) + "\n", encoding="utf-8")
    print(f"wrote {output}")


if __name__ == "__main__":
    main()
