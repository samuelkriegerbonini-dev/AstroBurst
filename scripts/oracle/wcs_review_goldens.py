import sys
import warnings

import astropy
import astropy.units as u
import numpy as np
from astropy.coordinates import FK5, SkyCoord
from astropy.io import fits
from astropy.wcs import WCS

warnings.simplefilter("ignore")


def header(cards):
    h = fits.Header()
    for key, value in cards:
        h[key] = value
    return h


def sky(cards, pixels):
    w = WCS(header(cards))
    return [w.all_pix2world([[x, y]], 0)[0].tolist() for x, y in pixels]


def show(label, cards, pixels):
    for (x, y), (lon, lat) in zip(pixels, sky(cards, pixels)):
        print(f"{label} pixel=({x}, {y}) world=({lon!r}, {lat!r})")


BASE = [("NAXIS", 2), ("NAXIS1", 480), ("NAXIS2", 480), ("CTYPE1", "RA---TAN"), ("CTYPE2", "DEC--TAN"),
        ("CRPIX1", 240.5), ("CRPIX2", 240.5)]
UNIT_PIXELS = [(0.0, 0.0), (479.0, 100.0)]
DEG_CDELT = 0.25 / 3600.0
DEG_CRVAL = (196848.0 / 3600.0, -108000.0 / 3600.0)
UNITS = [("deg", 1.0), ("arcmin", 60.0), ("arcsec", 3600.0), ("mas", 3.6e6), ("rad", np.pi / 180.0)]

print("astropy", astropy.__version__)
print("# WCS-05 celestial CUNIT")
for unit, per_degree in UNITS:
    cards = BASE + [("CUNIT1", unit), ("CUNIT2", unit),
                    ("CDELT1", -DEG_CDELT * per_degree), ("CDELT2", DEG_CDELT * per_degree),
                    ("CRVAL1", DEG_CRVAL[0] * per_degree), ("CRVAL2", DEG_CRVAL[1] * per_degree)]
    for key, value in cards[7:]:
        print(f"cunit={unit} card {key} = {value!r}")
    show(f"cunit={unit}", cards, UNIT_PIXELS)
mixed = BASE + [("CUNIT1", "arcsec"), ("CUNIT2", "deg"), ("CD1_1", -0.25), ("CD1_2", 0.05), ("CD2_1", 1.0e-5), ("CD2_2", DEG_CDELT),
                ("CRVAL1", 196848.0), ("CRVAL2", -30.0)]
show("cunit=arcsec,deg with CD", mixed, UNIT_PIXELS)

print("# WCS-09 FK5 J2000 header read as ICRS positions")
fk5_cards = [("NAXIS", 2), ("NAXIS1", 200), ("NAXIS2", 200), ("CTYPE1", "RA---TAN"), ("CTYPE2", "DEC--TAN"),
             ("CRPIX1", 100.5), ("CRPIX2", 100.5), ("CRVAL1", 150.0), ("CRVAL2", 2.2),
             ("CDELT1", -6.94444461259988e-05), ("CDELT2", 6.94444461259988e-05), ("RADESYS", "FK5"), ("EQUINOX", 2000.0)]
w = WCS(header(fk5_cards))
for x, y in [(99.5, 99.5), (10.0, 180.0)]:
    lon, lat = w.all_pix2world([[x, y]], 0)[0].tolist()
    icrs = SkyCoord(lon * u.deg, lat * u.deg, frame=FK5(equinox="J2000")).icrs
    print(f"fk5 pixel=({x}, {y}) fk5=({lon!r}, {lat!r}) icrs=({icrs.ra.deg!r}, {icrs.dec.deg!r})")
    back = SkyCoord(icrs.ra, icrs.dec, frame="icrs").transform_to(FK5(equinox="J2000"))
    px = w.all_world2pix([[back.ra.deg, back.dec.deg]], 0)[0].tolist()
    print(f"fk5 icrs=({icrs.ra.deg!r}, {icrs.dec.deg!r}) pixel=({px[0]!r}, {px[1]!r})")

print("# WCS-15 poles and fiducial points on non TAN projections")
CAR = [("NAXIS", 2), ("NAXIS1", 100), ("NAXIS2", 100), ("CTYPE1", "RA---CAR"), ("CTYPE2", "DEC--CAR"),
       ("CRPIX1", 50.0), ("CRPIX2", 50.0), ("CRVAL1", 30.0), ("CRVAL2", 40.0), ("CDELT1", -0.01), ("CDELT2", 0.01)]
ZEA = [("NAXIS", 2), ("NAXIS1", 100), ("NAXIS2", 100), ("CTYPE1", "RA---ZEA"), ("CTYPE2", "DEC--ZEA"),
       ("CRPIX1", 50.0), ("CRPIX2", 50.0), ("CRVAL1", 30.0), ("CRVAL2", 40.0), ("CDELT1", -0.01), ("CDELT2", 0.01)]
POLE_PIXELS = [(0.0, 0.0), (80.0, 15.0)]
show("car default", CAR, POLE_PIXELS)
show("car LONPOLE=0 (the default stated)", CAR + [("LONPOLE", 0.0)], POLE_PIXELS)
show("car LONPOLE=30", CAR + [("LONPOLE", 30.0)], POLE_PIXELS)
show("car LONPOLE=330", CAR + [("LONPOLE", 330.0)], POLE_PIXELS)
south = [(k, -20.0 if k == "CRVAL2" else v) for k, v in CAR]
show("car south default", south, POLE_PIXELS)
show("car south LONPOLE=180 (the default stated)", south + [("LONPOLE", 180.0)], POLE_PIXELS)
show("zea default", ZEA, POLE_PIXELS)
show("zea PV1_1=0 PV1_2=90 (the default stated)", ZEA + [("PV1_1", 0.0), ("PV1_2", 90.0)], POLE_PIXELS)
show("zea PV1_1=0 PV1_2=45", ZEA + [("PV1_1", 0.0), ("PV1_2", 45.0)], POLE_PIXELS)
show("zea LONPOLE=150", ZEA + [("LONPOLE", 150.0)], POLE_PIXELS)

print("# CUBE-07 missing CRPIX on a spectral axis")
spec = WCS(header([("NAXIS", 1), ("NAXIS1", 10), ("CTYPE1", "WAVE"), ("CUNIT1", "um"), ("CRVAL1", 2.0), ("CDELT1", 0.001)]))
print("crpix", spec.wcs.crpix.tolist())
values = (spec.all_pix2world(np.arange(10.0), 0)[0] * u.m).to(u.um).value
print("wave_um", [repr(float(v)) for v in values])

print("# WCS-15 zenithal projections with a non default LONPOLE")
TAN = [(k, v.replace("ZEA", "TAN") if isinstance(v, str) else v) for k, v in ZEA]
show("zea LONPOLE=210", ZEA + [("LONPOLE", 210.0)], POLE_PIXELS)
show("tan LONPOLE=170", TAN + [("LONPOLE", 170.0)], POLE_PIXELS)
show("tan LONPOLE=190", TAN + [("LONPOLE", 190.0)], POLE_PIXELS)
SIN = [(k, v.replace("ZEA", "SIN") if isinstance(v, str) else v) for k, v in ZEA]
show("sin LONPOLE=120", SIN + [("LONPOLE", 120.0)], POLE_PIXELS)

print("# WCS-01 and WCS-09 Pan-STARRS cutout with old style PC cards and RADESYS FK5")
PS1 = [("NAXIS", 2), ("NAXIS1", 480), ("NAXIS2", 480), ("CTYPE1", "RA---TAN"), ("CTYPE2", "DEC--TAN"),
       ("CRVAL1", 54.6835441588982), ("CRVAL2", -29.999999999999), ("CRPIX1", -19507.5), ("CRPIX2", -27002.5),
       ("CDELT1", 6.94444461259988e-05), ("CDELT2", 6.94444461259988e-05),
       ("PC001001", -1.0), ("PC001002", 0.0), ("PC002001", 0.0), ("PC002002", 1.0), ("RADESYS", "FK5")]
STAR = (53.13872873150106, -28.085398991615556)
ps1 = WCS(header(PS1))
raw = ps1.all_world2pix([[STAR[0], STAR[1]]], 0)[0].tolist()
print(f"ps1 star taken as header frame numbers pixel=({raw[0]!r}, {raw[1]!r})")
star_fk5 = SkyCoord(STAR[0] * u.deg, STAR[1] * u.deg, frame="icrs").transform_to(FK5(equinox="J2000"))
aware = ps1.all_world2pix([[star_fk5.ra.deg, star_fk5.dec.deg]], 0)[0].tolist()
print(f"ps1 star as ICRS pixel=({aware[0]!r}, {aware[1]!r})")
for x, y in [(239.5, 239.5), (0.0, 0.0), (479.0, 0.0)]:
    lon, lat = ps1.all_pix2world([[x, y]], 0)[0].tolist()
    icrs = SkyCoord(lon * u.deg, lat * u.deg, frame=FK5(equinox="J2000")).icrs
    print(f"ps1 pixel=({x}, {y}) fk5=({lon!r}, {lat!r}) icrs=({float(icrs.ra.deg)!r}, {float(icrs.dec.deg)!r})")
rot = [(k, v) for k, v in PS1 if not k.startswith("PC00") and not k.startswith("CDELT")]
rot = [(k, (481.0 - v) if k in ("CRPIX1", "CRPIX2") else v) for k, v in rot]
rot += [("CD1_1", 6.94444461259988e-05), ("CD1_2", 0.0), ("CD2_1", 0.0), ("CD2_2", -6.94444461259988e-05)]
rotated = WCS(header(rot)).all_world2pix([[star_fk5.ra.deg, star_fk5.dec.deg]], 0)[0].tolist()
print(f"ps1 rotated 180 star as ICRS pixel=({rotated[0]!r}, {rotated[1]!r}) expected=({479.0 - aware[0]!r}, {479.0 - aware[1]!r})")

print("# CI-WCS native to sky rotation: zenithal projections that state a pole or a fiducial point, the conics, LATPOLE on cylindrical projections")
ROTATION_PIXELS = [(0.0, 0.0), (80.0, 15.0), (10.0, 95.0)]
FIDUCIAL = [("PV1_1", 0.0), ("PV1_2", 90.0)]


def conic(theta_a, eta):
    return [("PV2_1", theta_a), ("PV2_2", eta)]


def rotation_wcs(projection, crval, cdelt, extra):
    return WCS(header([("NAXIS", 2), ("NAXIS1", 100), ("NAXIS2", 100), ("CTYPE1", f"RA---{projection}"), ("CTYPE2", f"DEC--{projection}"),
                       ("CRPIX1", 50.0), ("CRPIX2", 50.0), ("CRVAL1", crval[0]), ("CRVAL2", crval[1]),
                       ("CDELT1", -cdelt), ("CDELT2", cdelt)] + extra))


def rust_cards(extra):
    return "&[" + ", ".join(f'("{key}", "{value!r}")' for key, value in extra) + "]"


def header_row(projection, crval, cdelt, extra):
    w = rotation_wcs(projection, crval, cdelt, extra)
    world = [w.all_pix2world([[x, y]], 0)[0].tolist() for x, y in ROTATION_PIXELS]
    for (x, y), (lon, lat) in zip(ROTATION_PIXELS, world):
        bx, by = w.all_world2pix([[lon, lat]], 0)[0].tolist()
        assert np.isfinite([lon, lat]).all() and abs(bx - x) < 1e-9 and abs(by - y) < 1e-9, (projection, crval, extra, x, y, lon, lat, bx, by)
    sky = ", ".join(f"({lon!r}, {lat!r})" for lon, lat in world)
    print(f'("{projection}", ("{crval[0]!r}", "{crval[1]!r}"), "{cdelt!r}", {rust_cards(extra)}, [{sky}]),')


print("## rows of HEADER_ROTATION_CASES: projection, CRVAL, CDELT2 (CDELT1 is its negative), extra cards, sky of pixels (0, 0), (80, 15), (10, 95)")
print("### zenithal, default fiducial point stated")
for case in [("ZEA", (30.0, 40.0), 0.01, FIDUCIAL), ("ZEA", (187.25, -63.0), 0.01, FIDUCIAL), ("ZEA", (30.0, 60.0), 0.01, FIDUCIAL),
             ("ZEA", (12.5, 7.25), 0.01, FIDUCIAL), ("ZEA", (30.0, 90.0), 0.5, FIDUCIAL), ("ZEA", (187.25, -90.0), 0.5, FIDUCIAL),
             ("ZEA", (30.0, 89.9), 0.5, FIDUCIAL), ("ARC", (210.0, 33.0), 0.01, FIDUCIAL), ("STG", (53.1625, -27.7914), 0.01, FIDUCIAL),
             ("SIN", (150.0, 2.2), 0.01, FIDUCIAL)]:
    header_row(*case)
print("### zenithal, pole stated")
for case in [("ZEA", (30.0, 40.0), 0.01, [("LONPOLE", 150.0)]), ("ZEA", (30.0, 40.0), 0.01, [("LONPOLE", 180.0), ("LATPOLE", 40.0)]),
             ("ZEA", (30.0, 40.0), 0.01, [("LATPOLE", -90.0)]),
             ("ZEA", (30.0, 40.0), 0.01, FIDUCIAL + [("LONPOLE", 150.0), ("PV1_3", 150.0)]),
             ("ARC", (30.0, 90.0), 0.5, [("LONPOLE", 180.0)]), ("ARC", (30.0, 90.0), 0.5, [("LONPOLE", 0.0)]),
             ("STG", (187.25, -90.0), 0.5, [("LONPOLE", 180.0)]), ("SIN", (30.0, 89.9), 0.5, [("LONPOLE", 120.0)]),
             ("ZEA", (30.0, -89.9), 0.5, [("LONPOLE", 210.0)]), ("ARC", (359.5, 40.0), 0.5, [("LATPOLE", 40.0)])]:
    header_row(*case)
print("### conic")
for projection in ["COD", "COE", "COO", "COP"]:
    header_row(projection, (30.0, 40.0), 0.01, conic(45.0, 25.0))
    header_row(projection, (30.0, 60.0), 0.01, conic(45.0, 25.0))
    header_row(projection, (30.0, -20.0), 0.01, conic(-30.0, 10.0))
for case in [("COD", (30.0, 45.0), 0.01, conic(45.0, 0.0)), ("COE", (30.0, 90.0), 0.5, conic(45.0, 25.0)),
             ("COO", (187.25, -90.0), 0.5, conic(45.0, 25.0)), ("COP", (30.0, 89.9), 0.5, conic(45.0, 25.0)),
             ("COD", (30.0, -89.9), 0.5, conic(45.0, 25.0)), ("COD", (30.0, 60.0), 0.01, conic(45.0, 25.0) + [("LATPOLE", -90.0)]),
             ("COE", (30.0, 60.0), 0.5, conic(45.0, 25.0) + [("LATPOLE", -90.0)]),
             ("COD", (30.0, 40.0), 0.01, conic(45.0, 25.0) + [("PV1_1", 0.0), ("PV1_2", 45.0), ("LONPOLE", 180.0), ("LATPOLE", 90.0)]),
             ("COE", (187.25, -63.0), 0.5, conic(60.0, 15.0)), ("COP", (359.5, 40.0), 0.01, conic(20.0, 5.0)),
             ("COO", (12.5, 7.25), 0.5, conic(20.0, 5.0))]:
    header_row(*case)
print("### cylindrical and pseudocylindrical with LATPOLE")
for case in [("CAR", (30.0, 40.0), 0.01, [("LATPOLE", -90.0)]), ("CAR", (30.0, -20.0), 0.01, [("LATPOLE", -90.0)]),
             ("CAR", (30.0, 40.0), 0.01, [("LATPOLE", 90.0)]), ("SFL", (30.0, 40.0), 0.5, [("LATPOLE", -60.0)]),
             ("CAR", (30.0, 40.0), 0.01, [("LATPOLE", 0.0)]), ("CAR", (30.0, 0.0), 0.5, [("LATPOLE", 0.0)]),
             ("CEA", (187.25, -63.0), 0.5, [("LONPOLE", 180.0), ("LATPOLE", -10.0)]), ("CAR", (30.0, 90.0), 0.5, [("LATPOLE", -90.0)]),
             ("AIT", (187.25, -90.0), 0.5, [("LATPOLE", 90.0)])]:
    header_row(*case)


def optional(value):
    return "None" if value is None else f"Some({value!r})"


def native_row(projection, crval, fiducial, lonpole, latpole, extra):
    cards = extra + ([("LONPOLE", lonpole)] if lonpole is not None else []) + ([("LATPOLE", latpole)] if latpole is not None else [])
    try:
        r = rotation_wcs(projection, crval, 0.5, cards).wcs.p2s(np.array(ROTATION_PIXELS) + 1.0, 1)
    except Exception as error:
        print(f"astropy refuses {projection} crval={crval} {cards}: {type(error).__name__}")
        return
    assert (r["stat"] == 0).all() and np.isfinite(r["world"]).all(), (projection, crval, cards)
    points = ", ".join(f"(({phi!r}, {theta!r}), ({lon!r}, {lat!r}))" for phi, theta, (lon, lat) in zip(r["phi"].tolist(), r["theta"].tolist(), r["world"].tolist()))
    print(f'(({crval[0]!r}, {crval[1]!r}), ({fiducial[0]!r}, {fiducial[1]!r}), {optional(lonpole)}, {optional(latpole)}, [{points}]),')


print("## rows of NATIVE_ROTATION_CASES: CRVAL, native fiducial point, LONPOLE, LATPOLE, then (native, sky) of three points from wcsprm.p2s")
native_row("CAR", (30.0, 40.0), (0.0, 0.0), None, None, [])
native_row("CAR", (30.0, 40.0), (0.0, 0.0), 30.0, None, [])
native_row("CAR", (30.0, 40.0), (0.0, 0.0), 330.0, None, [])
native_row("CAR", (30.0, 40.0), (0.0, 0.0), None, -90.0, [])
native_row("CAR", (30.0, 90.0), (0.0, 0.0), None, None, [])
native_row("CAR", (187.25, -90.0), (0.0, 0.0), None, None, [])
native_row("ZEA", (30.0, 40.0), (0.0, 90.0), None, None, [])
native_row("ZEA", (30.0, 40.0), (0.0, 90.0), 150.0, None, [])
native_row("ARC", (30.0, 90.0), (0.0, 90.0), 150.0, None, [])
native_row("ARC", (187.25, -90.0), (0.0, 90.0), None, None, [])
native_row("ZEA", (30.0, 40.0), (0.0, 45.0), None, None, [("PV1_1", 0.0), ("PV1_2", 45.0)])
native_row("ZEA", (30.0, 40.0), (20.0, 30.0), None, None, [("PV1_1", 20.0), ("PV1_2", 30.0)])
native_row("CAR", (187.25, -63.0), (-40.0, -10.0), None, -90.0, [("PV1_1", -40.0), ("PV1_2", -10.0)])
native_row("COD", (30.0, 60.0), (0.0, 45.0), None, None, conic(45.0, 25.0))
native_row("COD", (30.0, 60.0), (0.0, 45.0), None, -90.0, conic(45.0, 25.0))
native_row("COD", (30.0, 60.0), (0.0, 45.0), 30.0, None, conic(45.0, 25.0))
native_row("COD", (30.0, 40.0), (0.0, 45.0), 0.0, None, conic(45.0, 25.0))
native_row("COE", (30.0, 45.0), (0.0, 45.0), None, None, conic(45.0, 0.0))
native_row("COO", (30.0, -20.0), (0.0, -30.0), None, None, conic(-30.0, 10.0))
print("## headers whose pole astropy refuses")
native_row("CAR", (30.0, 40.0), (0.0, 0.0), 180.0, None, [])
native_row("CAR", (30.0, -20.0), (0.0, 0.0), 0.0, None, [])
native_row("ZEA", (30.0, 40.0), (20.0, 30.0), 190.0, None, [("PV1_1", 20.0), ("PV1_2", 30.0)])

print("# WCS-15 LONPOLE: a non default LONPOLE on cylindrical, pseudocylindrical, HEALPix and conic headers")
LONPOLE_PIXELS = [(49.0, 49.0), (0.0, 0.0), (99.0, 0.0), (0.0, 99.0), (99.0, 99.0), (80.0, 15.0), (10.0, 95.0)]
CYLINDRICAL = ["CYP", "CEA", "CAR", "MER", "SFL", "MOL", "AIT", "HPX"]
CONICS = ["COD", "COE", "COO", "COP"]
NORTH_CONE = conic(45.0, 25.0)
SOUTH_CONE = conic(-30.0, 10.0)


def pole(lonpole, latpole=None):
    return [("LONPOLE", lonpole)] + ([("LATPOLE", latpole)] if latpole is not None else [])


def unit(lon, lat):
    lon, lat = np.deg2rad(lon), np.deg2rad(lat)
    return np.array([np.cos(lat) * np.cos(lon), np.cos(lat) * np.sin(lon), np.sin(lat)])


def separation(a, b):
    return float(np.rad2deg(np.arctan2(np.linalg.norm(np.cross(unit(*a), unit(*b))), unit(*a) @ unit(*b))))


def lonpole_is_the_default(projection, crval, extra):
    cards = dict(extra)
    native_latitude = cards["PV2_1"] if projection in CONICS else 0.0
    default = 0.0 if crval[1] >= native_latitude else 180.0
    return abs((cards["LONPOLE"] - default + 180.0) % 360.0 - 180.0) < 1e-9


def lonpole_world(projection, crval, cdelt, extra):
    assert not lonpole_is_the_default(projection, crval, extra), (projection, crval, extra)
    w = rotation_wcs(projection, crval, cdelt, extra)
    world = [w.all_pix2world([[x, y]], 0)[0].tolist() for x, y in LONPOLE_PIXELS]
    for (x, y), (lon, lat) in zip(LONPOLE_PIXELS, world):
        bx, by = w.all_world2pix([[lon, lat]], 0)[0].tolist()
        assert np.isfinite([lon, lat]).all() and abs(bx - x) < 1e-9 and abs(by - y) < 1e-9, (projection, crval, extra, x, y, lon, lat, bx, by)
    assert separation(world[0], crval) < 1e-11, (projection, crval, extra, world[0])
    return world


def lonpole_row(projection, crval, cdelt, extra):
    sky = ", ".join(f"({lon!r}, {lat!r})" for lon, lat in lonpole_world(projection, crval, cdelt, extra))
    print(f'("{projection}", ("{crval[0]!r}", "{crval[1]!r}"), "{cdelt!r}", {rust_cards(extra)}, [{sky}]),')


def refused_row(projection, crval, extra):
    try:
        rotation_wcs(projection, crval, 0.01, extra).all_pix2world([[0.0, 0.0]], 0)
    except Exception as error:
        assert type(error).__name__ == "InvalidTransformError", (projection, crval, extra, error)
        print(f'("{projection}", ("{crval[0]!r}", "{crval[1]!r}"), "0.01", {rust_cards(extra)}, []),')
        return
    raise AssertionError(("astropy accepts", projection, crval, extra))


LONPOLE_CYLINDRICAL = []
for projection in CYLINDRICAL:
    LONPOLE_CYLINDRICAL += [(projection, (30.0, 40.0), 0.01, pole(30.0)), (projection, (187.25, -20.0), 0.5, pole(-120.0, -90.0)),
                            (projection, (12.5, 75.0), 0.01, pole(10.0)), (projection, (359.5, -80.0), 0.01, pole(185.0, -90.0))]
LONPOLE_CYLINDRICAL += [("CAR", (30.0, 40.0), 0.01, pole(330.0, -90.0)), ("CAR", (30.0, 25.0), 0.5, pole(-60.0)),
                        ("CAR", (187.25, -20.0), 0.01, pole(150.0)), ("CAR", (30.0, 0.0), 0.01, pole(180.0)),
                        ("CAR", (30.0, 0.0), 0.5, pole(150.0, -90.0)), ("CAR", (30.0, 89.9), 0.01, pole(0.05)),
                        ("CAR", (30.0, -89.9), 0.01, pole(179.95, -90.0)), ("CAR", (187.25, -63.0), 0.5, pole(160.0)),
                        ("SFL", (30.0, 0.0), 0.5, pole(180.0)), ("HPX", (30.0, 0.0), 0.01, pole(180.0, -90.0))]
LONPOLE_CONIC = []
for projection in CONICS:
    LONPOLE_CONIC += [(projection, (30.0, 40.0), 0.01, NORTH_CONE + pole(90.0)), (projection, (187.25, -20.0), 0.01, SOUTH_CONE + pole(180.0)),
                      (projection, (30.0, 60.0), 0.5, NORTH_CONE + pole(30.0, -90.0)), (projection, (12.5, -80.0), 0.01, NORTH_CONE + pole(170.0)),
                      (projection, (12.5, 80.0), 0.01, NORTH_CONE + pole(10.0))]
LONPOLE_CONIC += [("COD", (30.0, 40.0), 0.01, NORTH_CONE + pole(0.0)), ("COD", (30.0, 40.0), 0.5, NORTH_CONE + pole(150.0, -90.0)),
                  ("COD", (30.0, 40.0), 0.01, NORTH_CONE + pole(-120.0)), ("COD", (187.25, -20.0), 0.01, SOUTH_CONE + pole(90.0, -90.0)),
                  ("COD", (187.25, -20.0), 0.5, SOUTH_CONE + pole(-60.0)), ("COD", (30.0, 60.0), 0.01, NORTH_CONE + pole(30.0)),
                  ("COD", (187.25, -63.0), 0.01, SOUTH_CONE + pole(200.0, -90.0)), ("COD", (187.25, -63.0), 0.01, SOUTH_CONE + pole(150.0)),
                  ("COD", (30.0, 89.9), 0.01, NORTH_CONE + pole(0.1)), ("COD", (30.0, -89.9), 0.01, NORTH_CONE + pole(179.9, -90.0))]

print("## rows of LONPOLE_CYLINDRICAL_CASES: projection, CRVAL, CDELT2 (CDELT1 is its negative), extra cards, sky of pixels (49, 49), (0, 0), (99, 0), (0, 99), (99, 99), (80, 15), (10, 95)")
for case in LONPOLE_CYLINDRICAL:
    lonpole_row(*case)
print("## rows of LONPOLE_CONIC_CASES: the same columns")
for case in LONPOLE_CONIC:
    lonpole_row(*case)
print("## rows of LONPOLE_WITHOUT_A_POLE_CASES: headers whose LONPOLE astropy refuses with InvalidTransformError")
for case in [("CAR", (30.0, 40.0), pole(180.0)), ("CAR", (30.0, 40.0), pole(90.0)), ("CAR", (30.0, 40.0), pole(150.0)), ("CAR", (30.0, 40.0), pole(-60.0)),
             ("CAR", (187.25, -20.0), pole(0.0)), ("CAR", (187.25, -20.0), pole(90.0)), ("SFL", (30.0, 40.0), pole(180.0, -90.0)),
             ("HPX", (187.25, -20.0), pole(0.0)), ("COD", (30.0, 60.0), NORTH_CONE + pole(180.0)), ("COD", (30.0, 60.0), NORTH_CONE + pole(90.0)),
             ("COD", (30.0, 60.0), NORTH_CONE + pole(-60.0)), ("COD", (12.5, 80.0), NORTH_CONE + pole(20.0)),
             ("COE", (187.25, -63.0), SOUTH_CONE + pole(90.0))]:
    refused_row(*case)
print("## the fiducial point a quarter turn from the meridian of the pole on the native equator: Paper II lets LATPOLE alone fix the pole, astropy returns")
for extra in [pole(90.0), pole(90.0, 30.0), pole(90.0, -30.0), pole(-90.0, 30.0)]:
    quarter = rotation_wcs("CAR", (30.0, 0.0), 0.01, extra)
    quarter.wcs.set()
    print(f"car crval=(30.0, 0.0) {extra} astropy latpole={quarter.wcs.latpole!r}")
for projection in CONICS:
    try:
        rotation_wcs(projection, (30.0, 40.0), 0.01, pole(30.0)).all_pix2world([[0.0, 0.0]], 0)
    except ValueError as error:
        print(f"astropy refuses {projection} without PV2_1 and LONPOLE 30: {type(error).__name__}")
    else:
        raise AssertionError(("astropy accepts a conic without PV2_1", projection))

print("# WCS-NORTH: direction of north and of east in the image, taken from the sky transform")
NORTH_SIZE = 100
NORTH_CRPIX = (30.0, 70.0)
NORTH_REFERENCE = (NORTH_CRPIX[0] - 1.0, NORTH_CRPIX[1] - 1.0)
NORTH_CENTRE = ((NORTH_SIZE - 1) / 2.0, (NORTH_SIZE - 1) / 2.0)
NORTH_STEP_DEG = 0.02
REGION_IMAGE_ANGLE_DEG = 25.0
EQUATORIAL = ("RA--", "DEC-")
GALACTIC = ("GLON", "GLAT")


def north_cd(scale, rotation, flipped):
    sin, cos = np.sin(np.deg2rad(rotation)), np.cos(np.deg2rad(rotation))
    cd = np.array([[-cos, -sin], [-sin, cos]]) * scale
    if flipped:
        cd[:, 0] *= -1.0
    return cd + 0.0


def north_wcs(projection, crval, cd, extra, axes):
    return WCS(header([("NAXIS", 2), ("NAXIS1", NORTH_SIZE), ("NAXIS2", NORTH_SIZE), ("CTYPE1", f"{axes[0]}-{projection}"), ("CTYPE2", f"{axes[1]}-{projection}"),
                       ("CRPIX1", NORTH_CRPIX[0]), ("CRPIX2", NORTH_CRPIX[1]), ("CRVAL1", crval[0]), ("CRVAL2", crval[1]),
                       ("CD1_1", float(cd[0][0])), ("CD1_2", float(cd[0][1])), ("CD2_1", float(cd[1][0])), ("CD2_2", float(cd[1][1]))] + extra))


def tangent_basis(lon, lat):
    lon, lat = np.deg2rad(lon), np.deg2rad(lat)
    east = np.array([-np.sin(lon), np.cos(lon), 0.0])
    north = np.array([-np.sin(lat) * np.cos(lon), -np.sin(lat) * np.sin(lon), np.cos(lat)])
    return east, north


def sky_per_pixel(w, pixel, at, step):
    east, north = tangent_basis(*at)

    def column(dx, dy):
        ahead = unit(*w.all_pix2world([[pixel[0] + dx, pixel[1] + dy]], 0)[0])
        behind = unit(*w.all_pix2world([[pixel[0] - dx, pixel[1] - dy]], 0)[0])
        slope = (ahead - behind) / (2.0 * step)
        return [slope @ east, slope @ north]

    return np.array([column(step, 0.0), column(0.0, step)]).T


def sky_jacobian(w, pixel, at, step):
    return (4.0 * sky_per_pixel(w, pixel, at, step / 2.0) - sky_per_pixel(w, pixel, at, step)) / 3.0


def image_angle(vector):
    return float(np.rad2deg(np.arctan2(vector[1], vector[0])))


def angle_gap(a, b, period=360.0):
    return abs((a - b + period / 2.0) % period - period / 2.0)


def along_the_meridian(lon, lat, step):
    lat = lat + step
    if lat > 90.0:
        return (lon + 180.0) % 360.0, 180.0 - lat
    if lat < -90.0:
        return (lon + 180.0) % 360.0, -180.0 - lat
    return lon, lat


def north_by_sky_steps(w, at, step):
    ahead = w.all_world2pix([along_the_meridian(at[0], at[1], step)], 0)[0]
    behind = w.all_world2pix([along_the_meridian(at[0], at[1], -step)], 0)[0]
    return image_angle(ahead - behind)


def compass(w, pixel, at, step):
    jacobian = sky_jacobian(w, pixel, at, step)
    coarse = sky_jacobian(w, pixel, at, 2.0 * step)
    north, east = np.linalg.solve(jacobian, [0.0, 1.0]), np.linalg.solve(jacobian, [1.0, 0.0])
    assert angle_gap(image_angle(north), image_angle(np.linalg.solve(coarse, [0.0, 1.0]))) < 1e-8, (pixel, at)
    assert angle_gap(image_angle(east), image_angle(np.linalg.solve(coarse, [1.0, 0.0]))) < 1e-8, (pixel, at)
    return jacobian, north, east


def north_truth(projection, crval, cd, extra, axes=EQUATORIAL):
    w = north_wcs(projection, crval, cd, extra, axes)
    step = NORTH_STEP_DEG / np.sqrt(abs(np.linalg.det(cd)))
    assert separation(w.all_pix2world([NORTH_REFERENCE], 0)[0].tolist(), crval) < 1e-11, (projection, crval, extra)
    jacobian, north, east = compass(w, NORTH_REFERENCE, crval, step)
    centre_jacobian, centre_north, centre_east = compass(w, NORTH_CENTRE, w.all_pix2world([NORTH_CENTRE], 0)[0].tolist(), step)
    flipped = bool(np.linalg.det(jacobian) > 0.0)
    assert flipped == bool(np.linalg.det(centre_jacobian) > 0.0) == bool(np.linalg.det(cd) > 0.0), (projection, crval, extra)
    assert angle_gap(north_by_sky_steps(w, crval, 1e-3), image_angle(north)) < 1e-6, (projection, crval, extra)
    plane = cd @ north
    turn = float(np.rad2deg(np.arctan2(plane[0], plane[1])))
    image = np.deg2rad(REGION_IMAGE_ANGLE_DEG)
    on_sky = jacobian @ np.array([np.cos(image), np.sin(image)])
    sky_angle = float(np.rad2deg(np.arctan2(on_sky[1], -on_sky[0])))
    return w, flipped, [image_angle(north), image_angle(east), turn, image_angle(centre_north), image_angle(centre_east)], sky_angle


def north_header(projection, crval, cd, extra):
    matrix = ", ".join(f'"{float(value)!r}"' for value in np.asarray(cd).ravel())
    return f'"{projection}", ("{crval[0]!r}", "{crval[1]!r}"), [{matrix}], {rust_cards(extra)}'


def north_row(projection, crval, cd, extra, axes=EQUATORIAL):
    _, flipped, numbers, _ = north_truth(projection, crval, cd, extra, axes)
    print(f'({north_header(projection, crval, cd, extra)}, {str(flipped).lower()}, [{", ".join(repr(value) for value in numbers)}]),')


def region_row(projection, crval, cd, extra):
    from regions import EllipsePixelRegion, PixCoord
    w, flipped, numbers, sky_angle = north_truth(projection, crval, cd, extra)
    rigid = 90.0 - REGION_IMAGE_ANGLE_DEG + numbers[0] if flipped else REGION_IMAGE_ANGLE_DEG + 90.0 - numbers[0]
    assert angle_gap(sky_angle, rigid) < 1e-6, (projection, crval, extra, sky_angle, rigid)
    print(f'({north_header(projection, crval, cd, extra)}, {str(flipped).lower()}, [{numbers[0]!r}, {sky_angle!r}]),')
    if flipped:
        return 0.0
    ellipse = EllipsePixelRegion(PixCoord(*NORTH_REFERENCE), width=12.0, height=5.0, angle=REGION_IMAGE_ANGLE_DEG * u.deg)
    return angle_gap(ellipse.to_sky(w).angle.to_value(u.deg), sky_angle, 180.0)


NORTH_UP = north_cd(0.01, 0.0, False)
NORTH_TURNED = north_cd(0.01, 25.0, False)
NORTH_MIRRORED = north_cd(0.01, -40.0, True)
NORTH_COARSE = north_cd(0.5, 25.0, True)
NORTH_SKEWED = np.array([[-0.0098, 0.0021], [0.0013, 0.0117]])
NORTH_DEFAULT_POLE = [("TAN", (150.0, 2.2), NORTH_UP, []), ("TAN", (150.0, 2.2), NORTH_TURNED, pole(180.0)), ("TAN", (150.0, 2.2), NORTH_MIRRORED, []),
                      ("ZEA", (30.0, 40.0), NORTH_TURNED, pole(180.0)), ("SIN", (30.0, 40.0), NORTH_MIRRORED, FIDUCIAL), ("ARC", (30.0, 89.99995), NORTH_TURNED, pole(180.0)),
                      ("CAR", (30.0, 40.0), NORTH_UP, []), ("CAR", (30.0, 40.0), NORTH_MIRRORED, pole(0.0)), ("CAR", (187.25, -20.0), NORTH_TURNED, pole(180.0)),
                      ("CAR", (187.25, -20.0), NORTH_COARSE, []), ("CAR", (30.0, 89.99995), NORTH_TURNED, [])]
NORTH_DEFAULT_POLE += [(projection, (30.0, 40.0), NORTH_TURNED, []) for projection in CYLINDRICAL if projection != "CAR"]
NORTH_DEFAULT_POLE += [(projection, (30.0, 40.0), NORTH_MIRRORED, NORTH_CONE) for projection in CONICS]
NORTH_TURNED_POLE = []
for projection in CYLINDRICAL:
    NORTH_TURNED_POLE += [(projection, (30.0, 40.0), NORTH_UP, pole(30.0)), (projection, (187.25, -20.0), NORTH_MIRRORED, pole(-120.0, -90.0))]
for projection in CONICS:
    NORTH_TURNED_POLE += [(projection, (30.0, 40.0), NORTH_UP, NORTH_CONE + pole(90.0)), (projection, (187.25, -20.0), NORTH_MIRRORED, SOUTH_CONE + pole(180.0))]
NORTH_TURNED_POLE += [("ZEA", (30.0, 40.0), NORTH_UP, pole(150.0)), ("SIN", (30.0, 40.0), NORTH_MIRRORED, pole(120.0)), ("ARC", (30.0, 89.99995), NORTH_TURNED, pole(0.0)),
                      ("STG", (187.25, -63.0), NORTH_TURNED, FIDUCIAL + pole(210.0)), ("TAN", (150.0, 2.2), NORTH_UP, pole(170.0)),
                      ("TAN", (150.0, 2.2), NORTH_MIRRORED, pole(190.0)), ("CAR", (30.0, 40.0), NORTH_TURNED, [("LATPOLE", -90.0)]),
                      ("CAR", (187.25, -20.0), NORTH_COARSE, pole(-120.0, -90.0)), ("CAR", (12.5, 75.0), NORTH_TURNED, pole(10.0)),
                      ("ZEA", (187.25, -89.99995), NORTH_MIRRORED, pole(210.0))]
NORTH_SKEWED_POLE = [("CAR", (30.0, 40.0), NORTH_SKEWED, []), ("CAR", (30.0, 40.0), NORTH_SKEWED, pole(30.0)),
                     ("COD", (30.0, 60.0), NORTH_SKEWED, NORTH_CONE), ("COD", (30.0, 60.0), NORTH_SKEWED, NORTH_CONE + pole(30.0))]
REGION_NORTH = [("TAN", (150.0, 2.2), NORTH_TURNED, pole(180.0)), ("CAR", (30.0, 40.0), NORTH_MIRRORED, pole(0.0)),
                ("CAR", (30.0, 40.0), NORTH_UP, pole(30.0)), ("CAR", (187.25, -20.0), NORTH_MIRRORED, pole(-120.0, -90.0)),
                ("MER", (30.0, 40.0), NORTH_UP, pole(30.0)), ("COO", (30.0, 40.0), NORTH_UP, NORTH_CONE + pole(90.0)),
                ("ZEA", (30.0, 40.0), NORTH_UP, pole(150.0)), ("SIN", (30.0, 40.0), NORTH_MIRRORED, pole(120.0)),
                ("TAN", (150.0, 2.2), NORTH_UP, pole(170.0)), ("CAR", (12.5, 75.0), NORTH_TURNED, pole(10.0))]
NORTH_COLUMNS = ("projection, CRVAL, CD1_1 CD1_2 CD2_1 CD2_2, extra cards, east to the right of north, then in degrees: north and east at the reference pixel "
                 "(anticlockwise from +x), turn of north in the plane of intermediate world coordinates (from +y towards +x), north and east at the image centre")
print(f"## rows of NORTH_DEFAULT_POLE_CASES: {NORTH_COLUMNS}")
for case in NORTH_DEFAULT_POLE:
    north_row(*case)
print("## rows of NORTH_TURNED_POLE_CASES: the same columns")
for case in NORTH_TURNED_POLE:
    north_row(*case)
print("## rows of NORTH_SKEWED_CASES: the same columns, in pairs of one skewed matrix with the default pole and with a turned pole")
for case in NORTH_SKEWED_POLE:
    north_row(*case)
print("## rows of NORTH_GALACTIC_CASES: the same columns for GLON and GLAT axes, north and east being those of the galactic frame; the first row has the default pole")
for case in [("CAR", (120.0, 15.0), NORTH_TURNED, []), ("CAR", (120.0, 15.0), NORTH_TURNED, pole(30.0)), ("ZEA", (120.0, 15.0), NORTH_MIRRORED, pole(150.0))]:
    north_row(*case, axes=GALACTIC)
print(f"## rows of REGION_NORTH_CASES: the header columns, then north at the reference pixel and the sky angle (from west towards north) of the image direction at {REGION_IMAGE_ANGLE_DEG} deg there; the first two rows have the default pole")
import regions
worst = max(region_row(*case) for case in REGION_NORTH)
print(f"regions {regions.__version__}: an ellipse at the reference pixel goes to the sky within {worst:.1e} deg of the sky angle above on the rows with east to the left")

EXPORT_OPS = {
    "rot90": lambda image: np.rot90(image, k=-1),
    "rot180": lambda image: np.rot90(image, k=2),
    "rot270": lambda image: np.rot90(image, k=1),
    "flip_h": np.fliplr,
    "flip_v": np.flipud,
}
EXPORT_CROP = (7, 11)


def export_pixels(op):
    if op == "crop":
        return [(x - EXPORT_CROP[0], y - EXPORT_CROP[1]) for x, y in LONPOLE_PIXELS]
    index = np.arange(100 * 100).reshape(100, 100)
    moved = EXPORT_OPS[op](index)
    pixels = []
    for x, y in LONPOLE_PIXELS:
        (row,), (col,) = np.nonzero(moved == index[int(y), int(x)])
        pixels.append((float(col), float(row)))
    return pixels


def check_lonpole_exports(folder):
    first = {}
    for case in LONPOLE_CYLINDRICAL + LONPOLE_CONIC:
        first.setdefault(case[0], case)
    failures = 0
    for projection, case in first.items():
        expected = lonpole_world(*case)
        stated = dict(case[3])
        for op in list(EXPORT_OPS) + ["crop"]:
            name = f"lonpole_{projection}_{op}.fits"
            with fits.open(f"{folder}/{name}") as hdus:
                hdus.verify("exception")
                written = hdus[0].header
            read = WCS(written)
            worst = max(separation(read.all_pix2world([[x, y]], 0)[0].tolist(), sky) for (x, y), sky in zip(export_pixels(op), expected))
            kept = all(written.get(key) == value for key, value in stated.items())
            ok = worst < 1e-10 and kept
            failures += 0 if ok else 1
            print(f"{name}: pole and projection cards kept {kept}, worst sky difference {worst:.3e} deg, {'ok' if ok else 'FAILED'}")
    total = len(first) * (len(EXPORT_OPS) + 1)
    print(f"astropy {astropy.__version__}: {total - failures} of {total} files written by the app read to the sky of the source header within 1e-10 deg")
    return 1 if failures else 0


if len(sys.argv) == 3 and sys.argv[1] == "--check-lonpole-exports":
    sys.exit(check_lonpole_exports(sys.argv[2]))
