import json
import os
import sys

import numpy as np
import scipy

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import transit_eclipse_oracle as eclipse_oracle
from transit_fit_oracle import PERIOD, fit, shape

TRUTH = {"t0": 2460310.5, "rp": 0.1, "a_rs": 9.0, "b": 0.0, "u1": 0.4, "u2": 0.25}
SEED = 2026
FREE_WITHOUT_B = ["t0", "rp", "a_rs"]
PROFILE_B = [0.05, 0.1, 0.2, 0.3]
ECLIPSE_TRUTH = {"t0": 2460312.5, "rp": 0.1, "a_rs": 9.0, "b": 0.0, "flux_ratio": 0.002}
ECLIPSE_SEED = 2028
ECLIPSE_FREE_WITHOUT_B = ["t0", "flux_ratio"]
ECLIPSE_PROFILE_B = [0.005, 0.01, 0.02, 0.05, 0.1, 0.2, 0.3]


def series_c(seed):
    u, x = [], seed
    for _ in range(12 * 240):
        x = (1103515245 * x + 12345) % 2147483648
        u.append(x / 2147483648.0)
    time, flux, err = [], [], []
    for i in range(240):
        t = 2460310.38 + 0.001 * i
        noise = 0.3 * (sum(u[12 * i:12 * i + 12]) - 6.0)
        time.append(t)
        flux.append(1000.0 * (1.0 + 0.02 * (t - 2460310.5)) * shape(t, TRUTH) + noise)
        err.append(0.3)
    return time, flux, err


def with_b_fixed(time, flux, err, start, b):
    return fit(time, flux, err, dict(start, b=b), FREE_WITHOUT_B, 1, False)


def series_f(seed):
    u, x = [], seed
    for _ in range(12 * 240):
        x = (1103515245 * x + 12345) % 2147483648
        u.append(x / 2147483648.0)
    time, flux, err = [], [], []
    for i in range(240):
        t = 2460312.38 + 0.001 * i
        noise = 0.05 * (sum(u[12 * i:12 * i + 12]) - 6.0)
        time.append(t)
        flux.append(1000.0 * (1.0 - 0.01 * (t - 2460312.5)) * eclipse_oracle.shape(t, ECLIPSE_TRUTH) + noise)
        err.append(0.05)
    return time, flux, err


def eclipse_with_b_fixed(time, flux, err, start, b):
    return eclipse_oracle.fit(time, flux, err, dict(start, b=b), ECLIPSE_FREE_WITHOUT_B, 1)


def central_eclipse():
    time, flux, err = series_f(ECLIPSE_SEED)
    start = {"t0": 2460312.503, "rp": 0.1, "a_rs": 9.0, "b": 0.3, "flux_ratio": 0.001}
    on_the_bound = eclipse_with_b_fixed(time, flux, err, start, 0.0)
    profile = [eclipse_with_b_fixed(time, flux, err, start, b)["chi2"] for b in ECLIPSE_PROFILE_B]
    if not all(chi2 > on_the_bound["chi2"] for chi2 in profile):
        raise SystemExit("eclipse seed %d: b = 0 is not the lowest chi2 of the profile %s against %s" % (ECLIPSE_SEED, profile, on_the_bound["chi2"]))
    return {
        "source": "scripts/oracle/transit_fit_bound_oracle.py: series F (central eclipse, b = 0) built with the numerical integration of transit_eclipse_oracle.py; fits by scipy.optimize.least_squares on the same integration with b fixed",
        "period": eclipse_oracle.PERIOD,
        "truth": ECLIPSE_TRUTH,
        "seed": ECLIPSE_SEED,
        "time": time,
        "flux": flux,
        "err": err,
        "start": start,
        "fits": {"b_fixed_at_zero": on_the_bound},
        "profile": {"b": ECLIPSE_PROFILE_B, "chi2": profile},
    }


def main(out):
    time, flux, err = series_c(SEED)
    start = {"t0": 2460310.502, "rp": 0.09, "a_rs": 8.0, "b": 0.3, "u1": 0.4, "u2": 0.25}
    on_the_bound = with_b_fixed(time, flux, err, start, 0.0)
    profile = [with_b_fixed(time, flux, err, start, b)["chi2"] for b in PROFILE_B]
    if not all(chi2 > on_the_bound["chi2"] for chi2 in profile):
        raise SystemExit("seed %d: b = 0 is not the lowest chi2 of the profile %s against %s" % (SEED, profile, on_the_bound["chi2"]))
    doc = {
        "source": "scripts/oracle/transit_fit_bound_oracle.py: series C (central transit, b = 0) built with the numerical integration of transit_fit_oracle.py; fits by scipy.optimize.least_squares on the same integration with b fixed",
        "produced_by": "python -I scripts/oracle/transit_fit_bound_oracle.py <output file> (scipy %s, numpy %s)" % (scipy.__version__, np.__version__),
        "period": PERIOD,
        "truth": TRUTH,
        "seed": SEED,
        "time": time,
        "flux": flux,
        "err": err,
        "start": start,
        "fits": {"b_fixed_at_zero": on_the_bound},
        "profile": {"b": PROFILE_B, "chi2": profile},
        "eclipse": central_eclipse(),
    }
    with open(out, "w", encoding="utf-8", newline="\n") as fh:
        json.dump(doc, fh, separators=(",", ":"))
    print("points", len(time), "bytes", os.path.getsize(out), "chi2 at b = 0", on_the_bound["chi2"], "profile", profile)
    print("eclipse chi2 at b = 0", doc["eclipse"]["fits"]["b_fixed_at_zero"]["chi2"], "profile", doc["eclipse"]["profile"]["chi2"])


if __name__ == "__main__":
    main(sys.argv[1])
