import json
import math
import os
import sys

import astropy
import numpy as np
from astropy.stats import mad_std
from astropy.timeseries import BoxLeastSquares

OUTPUT = os.path.join("src-tauri", "tests", "fixtures", "period_search", "bls_astropy.json")
E1_SERIES = os.path.join("src-tauri", "tests", "fixtures", "lightcurve", "e1_white_light.json")
PRODUCED_BY = "python -I scripts/oracle/bls_oracle.py (astropy %s, numpy %s)"

DEFAULT_LONGEST_DURATION_DAYS = 0.3
LONGEST_DURATION_SHARE_OF_LONGEST_PERIOD = 0.1
DURATION_RANGE_RATIO = 10.0
DURATION_COUNT = 10
MINIMUM_TRANSITS = 3


def median_spacing(time):
    spacing = np.diff(np.sort(time))
    spacing = spacing[spacing > 0.0]
    return float(np.median(spacing))


def geometric(shortest, longest, count):
    if shortest == longest:
        return [shortest]
    ratio = longest / shortest
    return [shortest * ratio ** (k / (count - 1)) for k in range(count)]


def app_defaults(time):
    baseline = float(np.max(time) - np.min(time))
    cadence = median_spacing(time)
    longest_period = baseline / (MINIMUM_TRANSITS - 1)
    longest_duration = min(DEFAULT_LONGEST_DURATION_DAYS, LONGEST_DURATION_SHARE_OF_LONGEST_PERIOD * longest_period)
    shortest_duration = min(longest_duration, max(longest_duration / DURATION_RANGE_RATIO, cadence))
    return dict(
        baseline=baseline,
        cadence=cadence,
        shortest_period=2.0 * longest_duration,
        longest_period=longest_period,
        durations=geometric(shortest_duration, longest_duration, DURATION_COUNT),
    )


def box_mask(time, period, mid_time, duration):
    half = 0.5 * period
    return np.abs((time - mid_time + half) % period - half) < 0.5 * duration


def floats(values):
    return [float(v) for v in values]


def errors_used(value, err):
    if err is not None:
        return err, None
    scatter = float(mad_std(value))
    return np.full(len(value), scatter), scatter


def search(time, value, err, durations, minimum_period, maximum_period, frequency_factor, objective, method, oversample):
    used, scatter = errors_used(value, err)
    model = BoxLeastSquares(time, value, used)
    period = model.autoperiod(durations, minimum_period=minimum_period, maximum_period=maximum_period, frequency_factor=frequency_factor)
    result = model.power(period, durations, objective=objective, method=method, oversample=oversample)
    best = int(np.argmax(result.power))
    stats = model.compute_stats(result.period[best], result.duration[best], result.transit_time[best])
    return dict(
        assumed_error=scatter,
        period=floats(result.period),
        power=floats(result.power),
        best=dict(
            index=best,
            period=float(result.period[best]),
            power=float(result.power[best]),
            transit_time=float(result.transit_time[best]),
            duration=float(result.duration[best]),
            depth=float(result.depth[best]),
            depth_err=float(result.depth_err[best]),
            depth_snr=float(result.depth_snr[best]),
            log_likelihood=float(result.log_likelihood[best]),
        ),
        stats=dict(
            depth=float(stats["depth"][0]),
            depth_err=float(stats["depth"][1]),
            depth_odd=float(stats["depth_odd"][0]),
            depth_odd_err=float(stats["depth_odd"][1]),
            depth_even=float(stats["depth_even"][0]),
            depth_even_err=float(stats["depth_even"][1]),
            transit_times=floats(stats["transit_times"]),
            per_transit_count=[int(c) for c in stats["per_transit_count"]],
        ),
    )


def synthetic_box_series():
    rng = np.random.default_rng(20261218)
    points = 1000
    time = np.sort(rng.uniform(0.0, 25.0, points))
    in_transit = box_mask(time, 2.3456, 1.1, 0.12)
    white = 1.0 - 0.004 * in_transit + 0.002 * rng.standard_normal(points)
    err = 0.002 * (0.6 + 0.8 * rng.uniform(0.0, 1.0, points))
    weighted = 1.0 - 0.004 * in_transit + err * rng.standard_normal(points)
    return time, white, weighted, err


def gapped_series():
    rng = np.random.default_rng(31415)
    nights = []
    for night in range(45):
        if rng.uniform() < 0.25:
            continue
        start = night + 0.1 * rng.uniform()
        nights.append(start + np.sort(rng.uniform(0.0, 0.3, int(rng.integers(12, 28)))))
    time = np.concatenate(nights)
    err = 0.0015 * (0.8 + 0.4 * rng.uniform(0.0, 1.0, len(time)))
    value = 1.0 - 0.003 * box_mask(time, 3.217, 0.83, 0.09) + err * rng.standard_normal(len(time))
    return time, value, err


def wrap_series():
    rng = np.random.default_rng(2718)
    points = 500
    time = np.sort(rng.uniform(0.0, 20.0, points))
    time = time - time[0]
    value = 1.0 - 0.01 * box_mask(time, 2.5, 0.0, 0.125) + 0.002 * rng.standard_normal(points)
    return time, value


def case(name, description, series, time, value, err, durations, minimum_period, maximum_period, frequency_factor, objective, method, oversample):
    found = search(time, value, err, durations, minimum_period, maximum_period, frequency_factor, objective, method, oversample)
    entry = dict(
        name=name,
        description=description,
        method=method,
        oversample=oversample,
        objective=objective,
        frequency_factor=frequency_factor,
        minimum_period=minimum_period,
        maximum_period=maximum_period,
        durations=floats(durations),
        weighted=err is not None,
    )
    entry.update(series)
    entry.update(found)
    best = found["best"]
    print(
        "%-22s %s oversample %d %-10s: %d periods, best index %d period %.9g power %.9g t0 %.9g duration %.6g depth %.6g +- %.3g snr %.4g odd %.4g even %.4g transits %s"
        % (
            name, method, oversample, objective, len(found["period"]), best["index"], best["period"], best["power"], best["transit_time"],
            best["duration"], best["depth"], best["depth_err"], best["depth_snr"], found["stats"]["depth_odd"], found["stats"]["depth_even"],
            found["stats"]["per_transit_count"][:12],
        )
    )
    return entry


def wrap_case():
    time, value = wrap_series()
    durations = [0.125]
    period = np.array([(128 + k) / 64.0 for k in range(65)])
    used, scatter = errors_used(value, None)
    model = BoxLeastSquares(time, value, used)
    fast = model.power(period, durations, objective="likelihood", method="fast", oversample=8)
    slow = model.power(period, durations, objective="likelihood", method="slow", oversample=8)
    differ = [k for k in range(len(period)) if abs(fast.power[k] - slow.power[k]) > 1e-12 * abs(slow.power[k])]
    best = int(np.argmax(slow.power))
    print("wrap case: fast and slow differ at %d of %d periods %s; slow best period %r power %r, fast power there %r" % (len(differ), len(period), differ, float(period[best]), float(slow.power[best]), float(fast.power[best])))
    return dict(
        name="wrap_binary_exact",
        description="one duration of 1/8 d, oversample 8 (bins of 1/64 d), periods k/64 d, a box transit centred on the first point so that it straddles the phase origin: astropy slow (exact masks) and a correct phase wrap define the same boxes here",
        method="slow and fast",
        oversample=8,
        objective="likelihood",
        durations=durations,
        weighted=False,
        series="wrap",
        value="value",
        err=None,
        assumed_error=scatter,
        period=floats(period),
        power_slow=floats(slow.power),
        power_fast=floats(fast.power),
        fast_differs_at=differ,
        best_slow=dict(
            index=best,
            period=float(period[best]),
            power=float(slow.power[best]),
            transit_time=float(slow.transit_time[best]),
            duration=float(slow.duration[best]),
            depth=float(slow.depth[best]),
            depth_err=float(slow.depth_err[best]),
            depth_snr=float(slow.depth_snr[best]),
            log_likelihood=float(slow.log_likelihood[best]),
        ),
    )


def main():
    print("astropy", astropy.__version__, "numpy", np.__version__)
    cases = []
    time, white, weighted, err = synthetic_box_series()
    gap_time, gap_value, gap_err = gapped_series()
    wrap_time, wrap_value = wrap_series()
    series = dict(
        box=dict(time=floats(time), white=floats(white), weighted=floats(weighted), err=floats(err)),
        gapped=dict(time=floats(gap_time), value=floats(gap_value), err=floats(gap_err)),
        wrap=dict(time=floats(wrap_time), value=floats(wrap_value)),
    )
    box_durations = [0.05, 0.08, 0.12, 0.18]
    cases.append(case("box_white", "1000 random times over 25 d, box transit P 2.3456 d, t0 1.1, duration 0.12 d, depth 0.004, white noise 0.002, no errors", dict(series="box", value="white", err=None), time, white, None, box_durations, 1.0, 8.0, 6.0, "likelihood", "fast", 10))
    cases.append(case("box_white_errors", "the times of box_white, errors 0.002 (0.6 + 0.8 u) and noise drawn from them", dict(series="box", value="weighted", err="err"), time, weighted, err, box_durations, 1.0, 8.0, 6.0, "likelihood", "fast", 10))
    cases.append(case("box_white_errors_snr", "box_white_errors with the snr objective", dict(series="box", value="weighted", err="err"), time, weighted, err, box_durations, 1.0, 8.0, 6.0, "snr", "fast", 10))
    cases.append(case("gapped_nights", "nights of 0.3 d over 45 d, a quarter of them lost, box transit P 3.217 d, t0 0.83, duration 0.09 d, depth 0.003, errors given", dict(series="gapped", value="value", err="err"), gap_time, gap_value, gap_err, [0.04, 0.06, 0.09, 0.13], 1.5, 6.0, 10.0, "likelihood", "fast", 10))
    with open(E1_SERIES, encoding="utf-8") as fh:
        e1 = json.load(fh)
    time, value, err = np.array(e1["bmjd_tdb"]), np.array(e1["flux"]), np.array(e1["flux_err"])
    defaults = app_defaults(time)
    print("app defaults for WD 1856+534 b:", {k: (v if not isinstance(v, list) else floats(v)) for k, v in defaults.items()})
    real = case("wd1856_e1", "WD 1856+534 b white light (JWST NIRSpec, 240 points, one transit) from %s, the automatic inputs of the app" % E1_SERIES.replace(os.sep, "/"), dict(series_from=E1_SERIES.replace(os.sep, "/"), time_column="bmjd_tdb", value="flux", err="flux_err"), time, value, err, defaults["durations"], defaults["shortest_period"], defaults["longest_period"], 1.0, "likelihood", "fast", 10)
    real.update(app_defaults=dict(baseline=defaults["baseline"], cadence=defaults["cadence"], shortest_period=defaults["shortest_period"], longest_period=defaults["longest_period"]))
    cases.append(real)
    cases.append(wrap_case())
    doc = dict(
        produced_by=PRODUCED_BY % (astropy.__version__, np.__version__),
        definition="astropy.timeseries.BoxLeastSquares: autoperiod(durations, minimum_period, maximum_period, frequency_factor) then power(period, durations, objective, method, oversample) and compute_stats at the highest power; method and oversample per case",
        app_default_rule=dict(
            longest_period="baseline / %d" % (MINIMUM_TRANSITS - 1),
            longest_duration="min(%g d, %g x longest period)" % (DEFAULT_LONGEST_DURATION_DAYS, LONGEST_DURATION_SHARE_OF_LONGEST_PERIOD),
            shortest_duration="min(longest duration, max(longest duration / %g, median spacing))" % DURATION_RANGE_RATIO,
            durations="%d geometric steps from the shortest to the longest" % DURATION_COUNT,
            shortest_period="2 x longest duration",
        ),
        no_errors="a case without errors runs astropy with dy = astropy.stats.mad_std(value) at every point, the error the app assumes; assumed_error gives it",
        series=series,
        cases=cases,
    )
    os.makedirs(os.path.dirname(OUTPUT), exist_ok=True)
    with open(OUTPUT, "w", encoding="utf-8", newline="\n") as fh:
        json.dump(doc, fh, separators=(",", ":"))
    print("wrote", OUTPUT, os.path.getsize(OUTPUT), "bytes")


main()
