import json
import re
import sys
import warnings
from pathlib import Path

import astropy
from astropy.io import fits
from astropy.wcs import WCS

ROOT = Path(__file__).resolve().parents[2]
GOLDEN = ROOT / "src-tauri/tests/fixtures/wcs/astropy_rotate_export_goldens.json"
OLD_STYLE = re.compile(r"^(PC|CD)00[1-9]00[1-9]$")
TOLERANCE_DEG = 1e-9


def main(folder):
    golden = json.loads(GOLDEN.read_text(encoding="ascii"))
    failures = []
    checked = 0
    for case in golden["cases"]:
        for op, moved in golden["ops"].items():
            name = f"{case['name']}_{op}.fits"
            with fits.open(Path(folder) / name) as hdus:
                hdus.verify("exception")
                header = hdus[0].header
            old = [key for key in header if OLD_STYLE.match(key)]
            with warnings.catch_warnings():
                warnings.simplefilter("ignore")
                wcs = WCS(header)
            worst = 0.0
            for (x, y), (lon, lat) in zip(moved["pixels"], case["header_frame"]):
                read_lon, read_lat = wcs.all_pix2world([[x, y]], 0)[0].tolist()
                worst = max(worst, abs(read_lon - lon), abs(read_lat - lat))
            shape_ok = (header["NAXIS1"], header["NAXIS2"]) == (moved["naxis1"], moved["naxis2"])
            ok = not old and worst < TOLERANCE_DEG and shape_ok
            checked += 1
            if not ok:
                failures.append(name)
            print(
                f"{name}: old style cards {old if old else 'none'}, has_pc {wcs.wcs.has_pc()}, has_cd {wcs.wcs.has_cd()}, "
                f"worst sky difference {worst:.3e} deg, {'ok' if ok else 'FAILED'}"
            )
    print(
        f"astropy {astropy.__version__}: {checked - len(failures)} of {checked} written files agree with "
        f"{GOLDEN.name} within {TOLERANCE_DEG} deg and carry no old style matrix card"
    )
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1]))
