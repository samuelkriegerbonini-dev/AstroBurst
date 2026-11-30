import json
import platform
import sys
import warnings
from pathlib import Path

import astropy
import astropy.units as u
import numpy as np
from astropy.coordinates import FK5, SkyCoord
from astropy.io import fits
from astropy.wcs import WCS

ROOT = Path(__file__).resolve().parents[2]
OUT = ROOT / "src-tauri/tests/fixtures/wcs"
NAXIS1 = 60
NAXIS2 = 40
PIXELS = [(0, 0), (59, 0), (0, 39), (59, 39), (17, 31), (42, 5)]
OLD_STYLE_KEYS = ("PC001001", "PC001002", "PC002001", "PC002002", "CD001001", "CD001002", "CD002001", "CD002002")
OPS = {
    "rot90": lambda image: np.rot90(image, k=-1),
    "rot180": lambda image: np.rot90(image, k=2),
    "rot270": lambda image: np.rot90(image, k=1),
    "flip_h": np.fliplr,
    "flip_v": np.flipud,
}
SIZE = [("NAXIS", 2), ("NAXIS1", NAXIS1), ("NAXIS2", NAXIS2)]
TAN = [("CTYPE1", "RA---TAN"), ("CTYPE2", "DEC--TAN")]
PS1 = SIZE + TAN + [
    ("CRVAL1", 54.6835441588982), ("CRVAL2", -29.999999999999), ("CRPIX1", -19507.5), ("CRPIX2", -27002.5),
    ("CDELT1", 6.94444461259988e-05), ("CDELT2", 6.94444461259988e-05),
    ("PC001001", -1.0), ("PC001002", 0.0), ("PC002001", 0.0), ("PC002002", 1.0), ("RADESYS", "FK5"),
]
CENTRED = SIZE + TAN + [("CRVAL1", 150.0), ("CRVAL2", 2.0), ("CRPIX1", 30.5), ("CRPIX2", 20.5)]
ROTATED_PC = CENTRED + [
    ("CDELT1", -2.0e-05), ("CDELT2", 2.0e-05),
    ("PC001001", 0.8660254037844386), ("PC001002", -0.5), ("PC002001", 0.5), ("PC002002", 0.8660254037844386),
]
OLD_CD = CENTRED + [("CD001001", -2.0e-05), ("CD001002", 1.0e-06), ("CD002001", 2.0e-06), ("CD002002", 2.0e-05)]
STALE_PC = CENTRED + [
    ("CD1_1", -2.0e-05), ("CD1_2", 1.0e-06), ("CD2_1", 2.0e-06), ("CD2_2", 2.0e-05),
    ("PC001001", -1.0), ("PC001002", 0.0), ("PC002001", 0.0), ("PC002002", 1.0),
]
CASES = [
    ("ps1_old_style_pc", PS1, PS1, "Pan-STARRS stack cutout: CDELT with PC001001 style cards, RADESYS FK5"),
    ("rotated_old_style_pc", ROTATED_PC, ROTATED_PC, "CDELT with a rotated PC001001 style matrix"),
    ("old_style_cd", OLD_CD, OLD_CD, "CD001001 style matrix"),
    (
        "cd_next_to_stale_old_style_pc",
        STALE_PC,
        [(key, value) for key, value in STALE_PC if key not in OLD_STYLE_KEYS],
        "CDi_j next to PC001001 style cards, as AstroBurst 0.9.1 exported a rotated cutout: the reference is the CD matrix alone",
    ),
]


def header(cards):
    out = fits.Header()
    for key, value in cards:
        out[key] = value
    return out


def card_text(value):
    return value if isinstance(value, str) else repr(value).replace("e", "E")


def moved_pixels(op):
    index = np.arange(NAXIS1 * NAXIS2).reshape(NAXIS2, NAXIS1)
    moved = OPS[op](index)
    rows, cols = moved.shape
    pixels = []
    for x, y in PIXELS:
        (row,), (col,) = np.nonzero(moved == index[y, x])
        pixels.append([int(col), int(row)])
    return {"naxis1": int(cols), "naxis2": int(rows), "pixels": pixels}


def case(name, cards, reference, note):
    with warnings.catch_warnings():
        warnings.simplefilter("ignore")
        wcs = WCS(header(reference))
        world = [wcs.all_pix2world([[x, y]], 0)[0].tolist() for x, y in PIXELS]
    fk5 = dict(cards).get("RADESYS") == "FK5"
    icrs = []
    for lon, lat in world:
        if fk5:
            sky = SkyCoord(lon * u.deg, lat * u.deg, frame=FK5(equinox="J2000")).icrs
            icrs.append([float(sky.ra.deg), float(sky.dec.deg)])
        else:
            icrs.append([lon, lat])
    return {
        "name": name,
        "note": note,
        "cards": [[key, card_text(value)] for key, value in cards],
        "pixels": [list(pixel) for pixel in PIXELS],
        "header_frame": world,
        "icrs": icrs,
    }


def main():
    OUT.mkdir(parents=True, exist_ok=True)
    golden = {
        "generator": "scripts/oracle/wcs_rotate_export_goldens.py",
        "astropy": astropy.__version__,
        "numpy": np.__version__,
        "python": platform.python_version(),
        "pixel_convention": "zero based, x then y",
        "ops": {op: moved_pixels(op) for op in OPS},
        "cases": [case(*entry) for entry in CASES],
    }
    target = OUT / "astropy_rotate_export_goldens.json"
    target.write_text(json.dumps(golden, indent=1) + "\n", encoding="ascii")
    print(f"wrote {target}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
