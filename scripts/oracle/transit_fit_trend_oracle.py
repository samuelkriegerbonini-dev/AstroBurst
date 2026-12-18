import json
import math
import os
import sys

import numpy as np
import scipy
from scipy import optimize

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from transit_fit_oracle import NAMES, PERIOD, derived, shape, time_averaging

TRUTH = {"t0": 2460310.5, "rp": 0.1, "a_rs": 9.0, "b": 0.3, "u1": 0.4, "u2": 0.25}
SEED = 2031
POINTS = 240
DRAWS = 15
LEVEL = 1000.0
SLOPE = 0.02
SIGMA = 0.3
INJECTED = {"airmass": -8.0, "x": 1.2, "fwhm": -2.5}
TERMS = ["airmass", "x", "fwhm", "sky"]
LATITUDE_DEG = -30.0
DECLINATION_DEG = -10.0
MERIDIAN = 2460310.47
AIRMASS_SEED = 2032
AIRMASS_MERIDIAN = 2460310.5
AIRMASS_COEFFICIENT = -6.0
START = {"t0": 2460310.502, "rp": 0.09, "a_rs": 8.0, "b": 0.4, "u1": 0.4, "u2": 0.25}
FREE = ["t0", "rp", "a_rs", "b"]


def uniforms(seed, count):
    u, x = [], seed
    for _ in range(count):
        x = (1103515245 * x + 12345) % 2147483648
        u.append(x / 2147483648.0)
    return u


def airmass_at(t, meridian):
    hour_angle = 2.0 * math.pi * (t - meridian)
    lat, dec = math.radians(LATITUDE_DEG), math.radians(DECLINATION_DEG)
    return 1.0 / (math.sin(lat) * math.sin(dec) + math.cos(lat) * math.cos(dec) * math.cos(hour_angle))


def series_t(seed):
    u = uniforms(seed, DRAWS * POINTS)
    time = [2460310.38 + 0.001 * i for i in range(POINTS)]
    jitter = lambda i, k: 2.0 * u[DRAWS * i + 12 + k] - 1.0
    regressors = {
        "airmass": [airmass_at(t, MERIDIAN) for t in time],
        "x": [512.3 + 0.8 * math.sin(2.0 * math.pi * (t - time[0]) / 0.17) + 0.15 * jitter(i, 0) for i, t in enumerate(time)],
        "fwhm": [3.2 + 0.5 * math.sin(2.0 * math.pi * (t - time[0]) / 0.09 + 1.0) + 0.1 * jitter(i, 1) for i, t in enumerate(time)],
        "sky": [150.0 + 20.0 * jitter(i, 2) for i in range(POINTS)],
    }
    means = {name: float(np.mean(values)) for name, values in regressors.items()}
    flux, err = [], []
    for i, t in enumerate(time):
        noise = SIGMA * (sum(u[DRAWS * i:DRAWS * i + 12]) - 6.0)
        baseline = LEVEL * (1.0 + SLOPE * (t - TRUTH["t0"]))
        baseline += sum(coefficient * (regressors[name][i] - means[name]) for name, coefficient in INJECTED.items())
        flux.append(baseline * shape(t, TRUTH) + noise)
        err.append(SIGMA)
    return time, flux, err, regressors


def series_u(seed):
    u = uniforms(seed, 12 * POINTS)
    time = [2460310.38 + 0.001 * i for i in range(POINTS)]
    airmass = [airmass_at(t, AIRMASS_MERIDIAN) for t in time]
    mean = float(np.mean(airmass))
    flux, err = [], []
    for i, t in enumerate(time):
        noise = SIGMA * (sum(u[12 * i:12 * i + 12]) - 6.0)
        baseline = LEVEL * (1.0 + SLOPE * (t - TRUTH["t0"])) + AIRMASS_COEFFICIENT * (airmass[i] - mean)
        flux.append(baseline * shape(t, TRUTH) + noise)
        err.append(SIGMA)
    return time, flux, err, {"airmass": airmass}


def airmass_series():
    time, flux, err, regressors = series_u(AIRMASS_SEED)
    return {
        "source": "scripts/oracle/transit_fit_trend_oracle.py: series U (series A geometry, the target crosses the meridian at mid-transit and an airmass trend alone is injected)",
        "seed": AIRMASS_SEED,
        "injected": {"airmass": AIRMASS_COEFFICIENT, "level": LEVEL, "slope": SLOPE, "sigma": SIGMA},
        "time": time,
        "flux": flux,
        "err": err,
        "regressors": regressors,
        "fits": {
            "term_on": fit(time, flux, err, regressors, ["airmass"], 1, False),
            "term_off": fit(time, flux, err, regressors, [], 1, False),
        },
    }


def bic_of(chi2, n, k, errors_as_given):
    if errors_as_given:
        return chi2 + k * math.log(n)
    return n * math.log(chi2 / n) + k * math.log(n)


def fit(time, flux, err, regressors, terms, order, scale_errors):
    n = len(time)
    t_ref = 0.5 * (min(time) + max(time))
    scale = float(np.median(flux))
    xs = np.array(time) - t_ref
    y = np.array(flux) / scale
    weighted = err is not None
    sigma = np.array(err) / scale if weighted else np.ones(n)
    names = [name for name in NAMES if name in FREE]
    k = len(names)
    means = [float(np.mean(regressors[name])) for name in terms]
    spreads = [float(np.std(regressors[name])) for name in terms]
    z = np.array([(np.array(regressors[name]) - mean) / spread for name, mean, spread in zip(terms, means, spreads)]).reshape(len(terms), n)

    def unpack(p):
        s = dict(START)
        for name, value in zip(names, p[:k]):
            s[name] = value + (t_ref if name == "t0" else 0.0)
        return s, p[k:k + order + 1], p[k + order + 1:]

    def baseline(c, g):
        return sum(ck * xs ** j for j, ck in enumerate(c)) + (g @ z if len(terms) > 0 else 0.0)

    def model(p):
        s, c, g = unpack(p)
        return baseline(c, g) * np.array([shape(t, s) for t in time])

    def residual(p):
        return (y - model(p)) / sigma

    x0 = [START[name] - (t_ref if name == "t0" else 0.0) for name in names] + [1.0] + [0.0] * order + [0.0] * len(terms)
    sol = optimize.least_squares(residual, x0, method="trf", jac="3-point", x_scale="jac", xtol=1e-15, ftol=1e-15, gtol=1e-15, max_nfev=4000)
    best, coeff, gains = unpack(sol.x)
    chi2 = float(np.sum(sol.fun ** 2))
    dof = n - len(sol.x)
    factor = math.sqrt(chi2 / dof) if (not weighted or scale_errors) else 1.0
    cov = np.linalg.inv(sol.jac.T @ sol.jac) * factor * factor
    sd = np.sqrt(np.diag(cov))
    base = baseline(coeff, gains) * scale
    full = model(sol.x) * scale
    resid = np.array(flux) - full
    grad_steps = {"rp": 1.0e-6, "a_rs": 1.0e-5, "b": 1.0e-6}
    derived_out = {}
    for key, value in derived(best).items():
        g = np.zeros(len(sol.x))
        for i, name in enumerate(names):
            up, dn = dict(best), dict(best)
            up[name] += grad_steps.get(name, 0.0)
            dn[name] -= grad_steps.get(name, 0.0)
            if name in grad_steps:
                g[i] = (derived(up)[key] - derived(dn)[key]) / (2.0 * grad_steps[name])
        derived_out[key] = [value, math.sqrt(float(g @ cov @ g))]
    averaging = time_averaging(time, resid / base)
    enlarge = max(1.0, averaging["beta"])
    first_trend = k + order + 1
    depth_err = 2.0 * best["rp"] * float(sd[names.index("rp")])
    return {
        "free": names,
        "start": START,
        "terms": terms,
        "baseline_order": order,
        "weighted": weighted,
        "scale_errors": scale_errors,
        "values": best,
        "errors": {name: float(sd[i]) for i, name in enumerate(names)},
        "reference_time": t_ref,
        "baseline": [float(c) * scale for c in coeff],
        "baseline_errors": [float(sd[k + j]) * scale for j in range(order + 1)],
        "trends": {
            name: {
                "coefficient": float(gains[j]) * scale / spreads[j],
                "err": float(sd[first_trend + j]) * scale / spreads[j],
                "mean": means[j],
            }
            for j, name in enumerate(terms)
        },
        "chi2": chi2,
        "dof": dof,
        "error_scale": factor,
        "bic": bic_of(chi2, n, len(sol.x), weighted and not scale_errors),
        "beta_error_factor": enlarge,
        "depth": best["rp"] ** 2,
        "depth_err": depth_err,
        "depth_err_beta": depth_err * enlarge,
        "rms": math.sqrt(float(np.mean(resid ** 2))),
        "rms_ppm": 1.0e6 * math.sqrt(float(np.mean((resid / base) ** 2))),
        "n_in_transit": int(sum(1 for t in time if shape(t, best) < 1.0)),
        "free_names": names + ["c%d" % j for j in range(order + 1)] + ["trend_%s" % name for name in terms],
        "correlation": (cov / np.outer(sd, sd)).tolist(),
        "derived": derived_out,
        "time_averaging": averaging,
        "baseline_flux": [float(value) for value in base],
        "model_flux": [float(value) for value in full],
    }


def main(out):
    time, flux, err, regressors = series_t(SEED)
    injected = ["airmass", "x", "fwhm"]
    doc = {
        "source": "scripts/oracle/transit_fit_trend_oracle.py: series T (series A geometry with airmass, x and FWHM trends injected in the baseline; sky is not injected) built with the numerical integration of transit_fit_oracle.py; fits by scipy.optimize.least_squares on the same integration, flux = (polynomial + sum of coefficient x centred regressor) x transit",
        "produced_by": "python -I scripts/oracle/transit_fit_trend_oracle.py <output file> (scipy %s, numpy %s)" % (scipy.__version__, np.__version__),
        "period": PERIOD,
        "truth": TRUTH,
        "seed": SEED,
        "injected": dict(INJECTED, level=LEVEL, slope=SLOPE, sigma=SIGMA),
        "time": time,
        "flux": flux,
        "err": err,
        "regressors": regressors,
        "start": START,
        "fits": {
            "three_terms": fit(time, flux, err, regressors, injected, 1, False),
            "three_terms_unweighted": fit(time, flux, None, regressors, injected, 1, False),
            "three_terms_scaled": fit(time, flux, err, regressors, injected, 1, True),
            "airmass_only": fit(time, flux, err, regressors, ["airmass"], 1, False),
            "with_sky": fit(time, flux, err, regressors, TERMS, 1, False),
            "no_terms": fit(time, flux, err, regressors, [], 1, False),
        },
        "airmass_series": airmass_series(),
    }
    with open(out, "w", encoding="utf-8", newline="\n") as fh:
        json.dump(doc, fh, separators=(",", ":"))
    print("points", len(time), "bytes", os.path.getsize(out))
    for name, found in list(doc["fits"].items()) + list(doc["airmass_series"]["fits"].items()):
        pull = (found["depth"] - TRUTH["rp"] ** 2) / found["depth_err"]
        print(
            name,
            "chi2 %.3f dof %d bic %.3f beta %.4f depth %.6f +- %.6f (%+.2f sigma from the injected depth)"
            % (found["chi2"], found["dof"], found["bic"], found["time_averaging"]["beta"], found["depth"], found["depth_err"], pull),
        )
        for term, row in found["trends"].items():
            print("   ", term, "%.5f +- %.5f, mean %.5f" % (row["coefficient"], row["err"], row["mean"]))


if __name__ == "__main__":
    main(sys.argv[1])
