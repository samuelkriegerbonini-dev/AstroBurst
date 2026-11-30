use crate::core::astrometry::frames::convert_to_icrs;
use crate::core::astrometry::wcs::{WcsKind, WcsTransform};

const MERIDIAN_STEP_DEG: f64 = 0.05;
const MERIDIAN_STEP_PIXELS: f64 = 100.0;
const ARCSEC_PER_DEG: f64 = 3600.0;
const TURN_NOISE_DEG: f64 = 1e-6;
const POLE_LATITUDE_DEG: f64 = 90.0;
const HALF_TURN_DEG: f64 = 180.0;
const FULL_TURN_DEG: f64 = 360.0;

fn along_the_meridian(lon_deg: f64, lat_deg: f64, step_deg: f64) -> (f64, f64) {
    let lat = lat_deg + step_deg;
    if lat > POLE_LATITUDE_DEG {
        (lon_deg + HALF_TURN_DEG, HALF_TURN_DEG - lat)
    } else if lat < -POLE_LATITUDE_DEG {
        (lon_deg + HALF_TURN_DEG, -HALF_TURN_DEG - lat)
    } else {
        (lon_deg, lat)
    }
}

fn plane_position(wcs: &WcsTransform, (lon_deg, lat_deg): (f64, f64)) -> Option<(f64, f64)> {
    let (crpix1, crpix2, _, _, cd, _) = wcs.raw_params();
    let (ra, dec) = convert_to_icrs(wcs.frame(), lon_deg, lat_deg);
    let (px, py) = wcs.world_to_pixel(ra, dec);
    let (dx, dy) = (px - (crpix1 - 1.0), py - (crpix2 - 1.0));
    let (sip_a, sip_b) = wcs.sip_forward_terms();
    let u = dx + sip_a.map_or(0.0, |terms| terms.eval(dx, dy));
    let v = dy + sip_b.map_or(0.0, |terms| terms.eval(dx, dy));
    let plane = (cd[0][0] * u + cd[0][1] * v, cd[1][0] * u + cd[1][1] * v);
    (plane.0.is_finite() && plane.1.is_finite()).then_some(plane)
}

fn meridian_slope(wcs: &WcsTransform, (lon_deg, lat_deg): (f64, f64), step_deg: f64) -> Option<(f64, f64)> {
    let ahead = plane_position(wcs, along_the_meridian(lon_deg, lat_deg, step_deg))?;
    let behind = plane_position(wcs, along_the_meridian(lon_deg, lat_deg, -step_deg))?;
    Some(((ahead.0 - behind.0) / (2.0 * step_deg), (ahead.1 - behind.1) / (2.0 * step_deg)))
}

fn measured_north_turn_deg(wcs: &WcsTransform) -> Option<f64> {
    if wcs.kind() == WcsKind::Gwcs {
        return None;
    }
    let (_, _, crval1, crval2, _, _) = wcs.raw_params();
    if crval2.abs() >= POLE_LATITUDE_DEG {
        return None;
    }
    let step_deg = MERIDIAN_STEP_DEG.min(MERIDIAN_STEP_PIXELS * wcs.pixel_scale_arcsec() / ARCSEC_PER_DEG);
    if !(step_deg > 0.0) {
        return None;
    }
    let fine = meridian_slope(wcs, (crval1, crval2), step_deg)?;
    let coarse = meridian_slope(wcs, (crval1, crval2), 2.0 * step_deg)?;
    let (across, along) = ((4.0 * fine.0 - coarse.0) / 3.0, (4.0 * fine.1 - coarse.1) / 3.0);
    (across.hypot(along) > 0.0).then(|| across.atan2(along).to_degrees())
}

pub fn north_turn_deg(wcs: &WcsTransform) -> f64 {
    measured_north_turn_deg(wcs).filter(|turn| turn.abs() > TURN_NOISE_DEG).unwrap_or(0.0)
}

pub fn turned_by(angle_deg: f64, turn_deg: f64) -> f64 {
    if turn_deg == 0.0 {
        return angle_deg;
    }
    HALF_TURN_DEG - (HALF_TURN_DEG - angle_deg - turn_deg).rem_euclid(FULL_TURN_DEG)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::astrometry::wcs::WcsOrientation;
    use crate::types::header::HduHeader;

    const ORACLE: &str = "scripts/oracle/wcs_review_goldens.py, astropy 8.0.2";
    const IMAGE_SIDE: usize = 100;
    const EQUATORIAL: (&str, &str) = ("RA--", "DEC-");
    const GALACTIC: (&str, &str) = ("GLON", "GLAT");
    const TURNED_POLE_TOLERANCE_DEG: f64 = 1e-7;
    const DEFAULT_POLE_TOLERANCE_DEG: f64 = 1e-9;
    const COMPASS_TOLERANCE_DEG: f64 = 0.5;
    const MEASURED_DEFAULT_TURN_BOUND_DEG: f64 = 1e-9;

    type NorthCase = (&'static str, (&'static str, &'static str), [&'static str; 4], &'static [(&'static str, &'static str)], bool, [f64; 5]);

    const NORTH_DEFAULT_POLE_CASES: &[NorthCase] = &[
        ("TAN", ("150.0", "2.2"), ["-0.01", "0.0", "0.0", "0.01"], &[], false, [90.00000000000396, -179.9999999999994, 3.9671927623423e-12, 90.00787427607347, -179.9928234199887]),
        ("TAN", ("150.0", "2.2"), ["-0.0090630778703665", "-0.004226182617406995", "-0.004226182617406995", "0.0090630778703665"], &[("LONPOLE", "180.0")], false, [114.9999999999449, -154.99999999999983, -5.5092334309670866e-11, 115.00397085521472, -154.99650428224334]),
        ("TAN", ("150.0", "2.2"), ["0.007660444431189781", "0.006427876096865392", "-0.006427876096865392", "0.007660444431189781"], &[], true, [129.99999999994637, 39.99999999999625, 5.3643601655941746e-11, 130.00121738986616, 40.00106188899327]),
        ("ZEA", ("30.0", "40.0"), ["-0.0090630778703665", "-0.004226182617406995", "-0.004226182617406995", "0.0090630778703665"], &[("LONPOLE", "180.0")], false, [115.00000000000789, -154.99999999998062, 7.867449060010346e-12, 115.08606041307964, -154.91370275235917]),
        ("SIN", ("30.0", "40.0"), ["0.007660444431189781", "0.006427876096865392", "-0.006427876096865392", "0.007660444431189781"], &[("PV1_1", "0.0"), ("PV1_2", "90.0")], true, [129.9999999999772, 39.99999999995371, 2.2797926770001856e-11, 130.02633206324725, 40.026486967039894]),
        ("ARC", ("30.0", "89.99995"), ["-0.0090630778703665", "-0.004226182617406995", "-0.004226182617406995", "0.0090630778703665"], &[("LONPOLE", "180.0")], false, [115.00000000001481, -155.00000000001498, 1.4791127880901188e-11, 136.42839696065144, -133.57160300925707]),
        ("CAR", ("30.0", "40.0"), ["-0.01", "0.0", "0.0", "0.01"], &[], false, [89.99999999999812, 179.99999999999534, -1.8767500917569583e-12, 90.17152669381149, -179.8284752929706]),
        ("CAR", ("30.0", "40.0"), ["0.007660444431189781", "0.006427876096865392", "-0.006427876096865392", "0.007660444431189781"], &[("LONPOLE", "0.0")], true, [129.99999999998138, 40.000000000013344, 1.8624165313181524e-11, 130.02648728098734, 40.026486643180185]),
        ("CAR", ("187.25", "-20.0"), ["-0.0090630778703665", "-0.004226182617406995", "-0.004226182617406995", "0.0090630778703665"], &[("LONPOLE", "180.0")], false, [115.00000000004707, -154.99999999999298, 4.706122032483787e-11, 114.96230800491087, -155.03769119865908]),
        ("CAR", ("187.25", "-20.0"), ["0.45315389351832497", "-0.21130913087034972", "0.21130913087034972", "0.45315389351832497"], &[], true, [64.99999999995299, -25.000000000026223, 4.700383603282955e-11, 60.00655933436491, -29.96279258534474]),
        ("CAR", ("30.0", "89.99995"), ["-0.0090630778703665", "-0.004226182617406995", "-0.004226182617406995", "0.0090630778703665"], &[], false, [114.99999999998472, -154.9999999999848, -1.5272901271374023e-11, 136.42869262931046, -133.5717190781145]),
        ("CYP", ("30.0", "40.0"), ["-0.0090630778703665", "-0.004226182617406995", "-0.004226182617406995", "0.0090630778703665"], &[], false, [115.00000000006249, -154.99999999998826, 6.247509565765793e-11, 115.08641619890697, -154.91358471407932]),
        ("CEA", ("30.0", "40.0"), ["-0.0090630778703665", "-0.004226182617406995", "-0.004226182617406995", "0.0090630778703665"], &[], false, [115.00000000008916, -155.00000000000358, 8.91618765831808e-11, 115.0864175665596, -154.9135860852435]),
        ("MER", ("30.0", "40.0"), ["-0.0090630778703665", "-0.004226182617406995", "-0.004226182617406995", "0.0090630778703665"], &[], false, [115.00000000006122, -155.00000000003203, 6.122372066977949e-11, 115.08641574301308, -154.91358425699627]),
        ("SFL", ("30.0", "40.0"), ["-0.0090630778703665", "-0.004226182617406995", "-0.004226182617406995", "0.0090630778703665"], &[], false, [114.99999999991545, -155.00000000000122, -8.456841934736914e-11, 115.08594144251917, -154.91358334626904]),
        ("MOL", ("30.0", "40.0"), ["-0.0090630778703665", "-0.004226182617406995", "-0.004226182617406995", "0.0090630778703665"], &[], false, [115.00000000006516, -155.00000000002507, 6.515562442444169e-11, 115.0775944728056, -154.88153989931405]),
        ("AIT", ("30.0", "40.0"), ["-0.0090630778703665", "-0.004226182617406995", "-0.004226182617406995", "0.0090630778703665"], &[], false, [114.99999999988545, -155.00000000002132, -1.1456431058182033e-10, 115.08606045681779, -154.9136137114136]),
        ("HPX", ("30.0", "40.0"), ["-0.0090630778703665", "-0.004226182617406995", "-0.004226182617406995", "0.0090630778703665"], &[], false, [115.00000000004786, -155.00000000002308, 4.784455178759995e-11, 115.07339550639404, -154.89813656669966]),
        ("COD", ("30.0", "40.0"), ["0.007660444431189781", "0.006427876096865392", "-0.006427876096865392", "0.007660444431189781"], &[("PV2_1", "45.0"), ("PV2_2", "25.0")], true, [130.000000000098, 40.00000000003188, -9.799482446058891e-11, 130.02864202066286, 40.02754728867451]),
        ("COE", ("30.0", "40.0"), ["0.007660444431189781", "0.006427876096865392", "-0.006427876096865392", "0.007660444431189781"], &[("PV2_1", "45.0"), ("PV2_2", "25.0")], true, [130.00000000008504, 40.0000000000174, -8.503236601204708e-11, 130.0267636926254, 40.02469548881925]),
        ("COO", ("30.0", "40.0"), ["0.007660444431189781", "0.006427876096865392", "-0.006427876096865392", "0.007660444431189781"], &[("PV2_1", "45.0"), ("PV2_2", "25.0")], true, [129.99999999996967, 40.00000000004057, 3.032132693559073e-11, 130.0305359089045, 40.03053590880651]),
        ("COP", ("30.0", "40.0"), ["0.007660444431189781", "0.006427876096865392", "-0.006427876096865392", "0.007660444431189781"], &[("PV2_1", "45.0"), ("PV2_2", "25.0")], true, [130.0000000001111, 40.00000000003571, -1.1110290040098757e-10, 130.02921239625113, 40.029212232821266]),
    ];

    const NORTH_TURNED_POLE_CASES: &[NorthCase] = &[
        ("CYP", ("30.0", "40.0"), ["-0.01", "0.0", "0.0", "0.01"], &[("LONPOLE", "30.0")], false, [118.97673223118919, -151.0232677688043, 28.976732231189178, 119.04788516814318, -150.95225568274452]),
        ("CYP", ("187.25", "-20.0"), ["0.007660444431189781", "0.006427876096865392", "-0.006427876096865392", "0.007660444431189781"], &[("LONPOLE", "-120.0"), ("LATPOLE", "-90.0")], true, [-89.0807425617561, -179.0807425619387, -140.91925743824393, -89.00780915615721, -179.00747177246674]),
        ("CEA", ("30.0", "40.0"), ["-0.01", "0.0", "0.0", "0.01"], &[("LONPOLE", "30.0")], false, [118.97673223098921, -151.02326776881236, 28.97673223098921, 119.04809621867662, -150.95246718750414]),
        ("CEA", ("187.25", "-20.0"), ["0.007660444431189781", "0.006427876096865392", "-0.006427876096865392", "0.007660444431189781"], &[("LONPOLE", "-120.0"), ("LATPOLE", "-90.0")], true, [-89.08074256174054, -179.08074256193515, -140.91925743825948, -89.00831485590788, -179.00696530863993]),
        ("CAR", ("30.0", "40.0"), ["-0.01", "0.0", "0.0", "0.01"], &[("LONPOLE", "30.0")], false, [118.97673223107313, -151.02326776880096, 28.976732231073132, 119.04795551797315, -150.95232618409298]),
        ("CAR", ("187.25", "-20.0"), ["0.007660444431189781", "0.006427876096865392", "-0.006427876096865392", "0.007660444431189781"], &[("LONPOLE", "-120.0"), ("LATPOLE", "-90.0")], true, [-89.08074256179695, -179.08074256196096, -140.91925743820306, -89.00797772085448, -179.00730295268175]),
        ("MER", ("30.0", "40.0"), ["-0.01", "0.0", "0.0", "0.01"], &[("LONPOLE", "30.0")], false, [118.97673223100453, -151.02326776878337, 28.97673223100454, 119.04781481864445, -150.9521851813632]),
        ("MER", ("187.25", "-20.0"), ["0.007660444431189781", "0.006427876096865392", "-0.006427876096865392", "0.007660444431189781"], &[("LONPOLE", "-120.0"), ("LATPOLE", "-90.0")], true, [-89.08074256193314, -179.0807425619396, -140.9192574380669, -89.00764059201106, -179.00764059214669]),
        ("SFL", ("30.0", "40.0"), ["-0.01", "0.0", "0.0", "0.01"], &[("LONPOLE", "30.0")], false, [118.97673223107313, -151.02326776880096, 28.976732231073132, 119.04728231385117, -150.95234894699254]),
        ("SFL", ("187.25", "-20.0"), ["0.007660444431189781", "0.006427876096865392", "-0.006427876096865392", "0.007660444431189781"], &[("LONPOLE", "-120.0"), ("LATPOLE", "-90.0")], true, [-89.08074256184875, -179.0807425619255, -140.91925743815125, -89.00773414136977, -179.0077018452918]),
        ("MOL", ("30.0", "40.0"), ["-0.01", "0.0", "0.0", "0.01"], &[("LONPOLE", "30.0")], false, [114.1741567389544, -145.6592439923512, 24.174156738954395, 114.25814786571229, -145.55453228535646]),
        ("MOL", ("187.25", "-20.0"), ["0.007660444431189781", "0.006427876096865392", "-0.006427876096865392", "0.007660444431189781"], &[("LONPOLE", "-120.0"), ("LATPOLE", "-90.0")], true, [-83.35609834525093, 174.94525129716914, -146.64390165474907, -83.29278551788758, 175.0146613194686]),
        ("AIT", ("30.0", "40.0"), ["-0.01", "0.0", "0.0", "0.01"], &[("LONPOLE", "30.0")], false, [118.9767322312039, -151.0232677688208, 28.97673223120388, 119.04745610225207, -150.9523923230823]),
        ("AIT", ("187.25", "-20.0"), ["0.007660444431189781", "0.006427876096865392", "-0.006427876096865392", "0.007660444431189781"], &[("LONPOLE", "-120.0"), ("LATPOLE", "-90.0")], true, [-89.08074256192751, -179.08074256183858, -140.9192574380725, -89.00788263384686, -179.00752411837738]),
        ("HPX", ("30.0", "40.0"), ["-0.01", "0.0", "0.0", "0.01"], &[("LONPOLE", "30.0")], false, [115.17641601983705, -146.87938247882667, 25.17641601983705, 115.25199980792236, -146.79001393529842]),
        ("HPX", ("187.25", "-20.0"), ["0.007660444431189781", "0.006427876096865392", "-0.006427876096865392", "0.007660444431189781"], &[("LONPOLE", "-120.0"), ("LATPOLE", "-90.0")], true, [-84.5803944178876, 176.26601082789878, -145.4196055821124, -84.52027087847485, 176.33129543660272]),
        ("COD", ("30.0", "40.0"), ["-0.01", "0.0", "0.0", "0.01"], &[("PV2_1", "45.0"), ("PV2_2", "25.0"), ("LONPOLE", "90.0")], false, [120.43627893080065, -144.42362974106376, 30.43627893080065, 120.5120152869978, -144.37280084991204]),
        ("COD", ("187.25", "-20.0"), ["0.007660444431189781", "0.006427876096865392", "-0.006427876096865392", "0.007660444431189781"], &[("PV2_1", "-30.0"), ("PV2_2", "10.0"), ("LONPOLE", "180.0")], true, [-49.99999999994551, -139.99999999993838, 179.9999999999455, -49.98867279965799, -139.98774311850883]),
        ("COE", ("30.0", "40.0"), ["-0.01", "0.0", "0.0", "0.01"], &[("PV2_1", "45.0"), ("PV2_2", "25.0"), ("LONPOLE", "90.0")], false, [118.28869856883817, -142.01346046506495, 28.288698568838157, 118.37123949707193, -141.98264419320728]),
        ("COE", ("187.25", "-20.0"), ["0.007660444431189781", "0.006427876096865392", "-0.006427876096865392", "0.007660444431189781"], &[("PV2_1", "-30.0"), ("PV2_2", "10.0"), ("LONPOLE", "180.0")], true, [-50.00000000012273, -140.0000000000325, -179.99999999987728, -49.98893689707155, -139.98708049152404]),
        ("COO", ("30.0", "40.0"), ["-0.01", "0.0", "0.0", "0.01"], &[("PV2_1", "45.0"), ("PV2_2", "25.0"), ("LONPOLE", "90.0")], false, [122.95483532676596, -147.0451646732658, 32.954835326765966, 123.02417963583747, -146.97582036422216]),
        ("COO", ("187.25", "-20.0"), ["0.007660444431189781", "0.006427876096865392", "-0.006427876096865392", "0.007660444431189781"], &[("PV2_1", "-30.0"), ("PV2_2", "10.0"), ("LONPOLE", "180.0")], true, [-50.000000000255554, -140.0000000000212, -179.99999999974446, -49.98840230623356, -139.98840230622085]),
        ("COP", ("30.0", "40.0"), ["-0.01", "0.0", "0.0", "0.01"], &[("PV2_1", "45.0"), ("PV2_2", "25.0"), ("LONPOLE", "90.0")], false, [122.95483532657437, -147.0451646733132, 32.95483532657436, 123.0156621339754, -146.98396849886495]),
        ("COP", ("187.25", "-20.0"), ["0.007660444431189781", "0.006427876096865392", "-0.006427876096865392", "0.007660444431189781"], &[("PV2_1", "-30.0"), ("PV2_2", "10.0"), ("LONPOLE", "180.0")], true, [-49.999999999964686, -140.00000000004297, 179.99999999996467, -49.98830701426586, -139.98830626141387]),
        ("ZEA", ("30.0", "40.0"), ["-0.01", "0.0", "0.0", "0.01"], &[("LONPOLE", "150.0")], false, [120.00000000000436, -149.9999999999947, 30.000000000004366, 120.06660896109308, -149.93320218308722]),
        ("SIN", ("30.0", "40.0"), ["0.007660444431189781", "0.006427876096865392", "-0.006427876096865392", "0.007660444431189781"], &[("LONPOLE", "120.0")], true, [70.00000000001371, -20.000000000000174, 59.999999999986294, 70.21673054282076, -19.782753838032253]),
        ("ARC", ("30.0", "89.99995"), ["-0.0090630778703665", "-0.004226182617406995", "-0.004226182617406995", "0.0090630778703665"], &[("LONPOLE", "0.0")], false, [-64.99999999998522, 24.999999999985025, -179.99999999998522, 136.43579662492064, -133.56420340511352]),
        ("STG", ("187.25", "-63.0"), ["-0.0090630778703665", "-0.004226182617406995", "-0.004226182617406995", "0.0090630778703665"], &[("PV1_1", "0.0"), ("PV1_2", "90.0"), ("LONPOLE", "210.0")], false, [85.00000000001042, 174.99999999994307, -29.99999999998959, 84.56286787161847, 174.56286787163228]),
        ("TAN", ("150.0", "2.2"), ["-0.01", "0.0", "0.0", "0.01"], &[("LONPOLE", "170.0")], false, [99.99999999996814, -170.000000000002, 9.999999999968146, 100.00645385340336, -169.99421365244825]),
        ("TAN", ("150.0", "2.2"), ["0.007660444431189781", "0.006427876096865392", "-0.006427876096865392", "0.007660444431189781"], &[("LONPOLE", "190.0")], true, [140.0000000000193, 50.00000000000386, -10.000000000019316, 139.99932372751428, 49.99941048826162]),
        ("CAR", ("30.0", "40.0"), ["-0.0090630778703665", "-0.004226182617406995", "-0.004226182617406995", "0.0090630778703665"], &[("LATPOLE", "-90.0")], false, [-65.00000000001954, 25.000000000001048, 179.99999999998045, -65.08708585999726, 24.912915979981175]),
        ("CAR", ("187.25", "-20.0"), ["0.45315389351832497", "-0.21130913087034972", "0.21130913087034972", "0.45315389351832497"], &[("LONPOLE", "-120.0"), ("LATPOLE", "-90.0")], true, [-154.08074256174092, 115.91925743818062, -140.9192574382591, -148.1181300197123, 122.04390148915223]),
        ("CAR", ("12.5", "75.0"), ["-0.0090630778703665", "-0.004226182617406995", "-0.004226182617406995", "0.0090630778703665"], &[("LONPOLE", "10.0")], false, [156.15217983508163, -113.84782016494314, 41.152179835081625, 155.80271852225596, -114.19788029181908]),
        ("ZEA", ("187.25", "-89.99995"), ["0.007660444431189781", "0.006427876096865392", "-0.006427876096865392", "0.007660444431189781"], &[("LONPOLE", "210.0")], true, [160.00000000004445, 69.99999999995558, -30.000000000044437, -43.57195300245019, -133.57195295304984]),
    ];

    const NORTH_SKEWED_CASES: &[NorthCase] = &[
        ("CAR", ("30.0", "40.0"), ["-0.0098", "0.0021", "0.0013", "0.0117"], &[], false, [77.90524292304895, 173.6598082541093, 5.22315335385128e-11, 78.14180403941937, 173.83115544036554]),
        ("CAR", ("30.0", "40.0"), ["-0.0098", "0.0021", "0.0013", "0.0117"], &[("LONPOLE", "30.0")], false, [112.60087926825038, -162.21134429806682, 28.976732231166086, 112.7136731373527, -162.13131784507428]),
        ("COD", ("30.0", "60.0"), ["-0.0098", "0.0021", "0.0013", "0.0117"], &[("PV2_1", "45.0"), ("PV2_2", "25.0")], false, [77.90524292308338, 173.65980825405205, 8.169743383602759e-11, 78.41153395537353, 174.05840248829352]),
        ("COD", ("30.0", "60.0"), ["-0.0098", "0.0021", "0.0013", "0.0117"], &[("PV2_1", "45.0"), ("PV2_2", "25.0"), ("LONPOLE", "30.0")], false, [98.29148064647518, -169.30786943118076, 17.041186235920556, 98.67169546743352, -169.04697390096726]),
    ];

    const NORTH_GALACTIC_CASES: &[NorthCase] = &[
        ("CAR", ("120.0", "15.0"), ["-0.0090630778703665", "-0.004226182617406995", "-0.004226182617406995", "0.0090630778703665"], &[], false, [115.00000000010134, -154.99999999999724, 1.0134302496299135e-10, 115.02766775769055, -154.9723328270678]),
        ("CAR", ("120.0", "15.0"), ["-0.0090630778703665", "-0.004226182617406995", "-0.004226182617406995", "0.0090630778703665"], &[("LONPOLE", "30.0")], false, [123.89942887970375, -146.10057112021136, 8.899428879703736, 123.91604081963901, -146.08414453851208]),
        ("ZEA", ("120.0", "15.0"), ["0.007660444431189781", "0.006427876096865392", "-0.006427876096865392", "0.007660444431189781"], &[("LONPOLE", "150.0")], true, [99.99999999989885, 10.000000000013246, 30.000000000101146, 100.04447404180513, 10.044807661169658]),
    ];

    const OTHER_DEFAULT_POLE_HEADERS: &[(&str, &[(&str, &str)])] = &[
        (
            "TAN with SIP terms of first, second and third order",
            &[
                ("NAXIS1", "2048"), ("NAXIS2", "2048"), ("CTYPE1", "RA---TAN-SIP"), ("CTYPE2", "DEC--TAN-SIP"), ("CRPIX1", "1024.5"), ("CRPIX2", "1024.5"),
                ("CRVAL1", "53.1625"), ("CRVAL2", "-27.7914"), ("CD1_1", "-8.1e-6"), ("CD1_2", "2.9e-6"), ("CD2_1", "3.1e-6"), ("CD2_2", "8.3e-6"),
                ("A_ORDER", "3"), ("A_1_0", "2.0e-4"), ("A_0_1", "-1.5e-4"), ("A_2_0", "3.0e-6"), ("A_1_1", "-2.0e-6"), ("A_0_2", "1.0e-6"), ("A_3_0", "4.0e-9"), ("A_1_2", "-3.0e-9"),
                ("B_ORDER", "3"), ("B_1_0", "1.0e-4"), ("B_0_1", "-2.5e-4"), ("B_2_0", "-2.0e-6"), ("B_0_2", "2.5e-6"), ("B_0_3", "5.0e-9"), ("B_2_1", "2.0e-9"),
            ],
        ),
        (
            "TAN in FK5 with the default LONPOLE stated and the reference pixel far off the image",
            &[
                ("NAXIS1", "480"), ("NAXIS2", "480"), ("CTYPE1", "RA---TAN"), ("CTYPE2", "DEC--TAN"), ("CRPIX1", "-19507.5"), ("CRPIX2", "-27002.5"),
                ("CRVAL1", "54.6835441588982"), ("CRVAL2", "-29.999999999999"), ("CD1_1", "-6.5e-05"), ("CD1_2", "2.4e-05"), ("CD2_1", "2.5e-05"), ("CD2_2", "6.4e-05"),
                ("RADESYS", "FK5"), ("EQUINOX", "2000.0"), ("LONPOLE", "180.0"),
            ],
        ),
        (
            "ecliptic MOL on the equator of its frame",
            &[
                ("NAXIS1", "100"), ("NAXIS2", "100"), ("CTYPE1", "ELON-MOL"), ("CTYPE2", "ELAT-MOL"), ("CRPIX1", "30.0"), ("CRPIX2", "70.0"),
                ("CRVAL1", "90.0"), ("CRVAL2", "0.0"), ("CD1_1", "-0.009"), ("CD1_2", "0.004"), ("CD2_1", "0.004"), ("CD2_2", "0.009"),
            ],
        ),
        (
            "COE south of its native fiducial latitude with the default LONPOLE stated",
            &[
                ("NAXIS1", "100"), ("NAXIS2", "100"), ("CTYPE1", "RA---COE"), ("CTYPE2", "DEC--COE"), ("CRPIX1", "30.0"), ("CRPIX2", "70.0"),
                ("CRVAL1", "12.5"), ("CRVAL2", "7.25"), ("CD1_1", "-0.009"), ("CD1_2", "0.004"), ("CD2_1", "0.004"), ("CD2_2", "0.009"),
                ("PV2_1", "45.0"), ("PV2_2", "25.0"), ("LONPOLE", "180.0"),
            ],
        ),
    ];

    const CELESTIAL_POLE_HEADERS: &[(&str, &[(&str, &str)])] = &[
        (
            "ZEA at the south celestial pole",
            &[
                ("NAXIS1", "100"), ("NAXIS2", "100"), ("CTYPE1", "RA---ZEA"), ("CTYPE2", "DEC--ZEA"), ("CRPIX1", "30.0"), ("CRPIX2", "70.0"),
                ("CRVAL1", "187.25"), ("CRVAL2", "-90.0"), ("CD1_1", "-0.4"), ("CD1_2", "-0.3"), ("CD2_1", "-0.3"), ("CD2_2", "0.4"),
            ],
        ),
        (
            "CAR at the north celestial pole",
            &[
                ("NAXIS1", "100"), ("NAXIS2", "100"), ("CTYPE1", "RA---CAR"), ("CTYPE2", "DEC--CAR"), ("CRPIX1", "30.0"), ("CRPIX2", "70.0"),
                ("CRVAL1", "30.0"), ("CRVAL2", "90.0"), ("CD1_1", "0.4"), ("CD1_2", "-0.3"), ("CD2_1", "0.3"), ("CD2_2", "0.4"),
            ],
        ),
        (
            "ARC at the north celestial pole with LONPOLE 0",
            &[
                ("NAXIS1", "100"), ("NAXIS2", "100"), ("CTYPE1", "RA---ARC"), ("CTYPE2", "DEC--ARC"), ("CRPIX1", "30.0"), ("CRPIX2", "70.0"),
                ("CRVAL1", "30.0"), ("CRVAL2", "90.0"), ("CD1_1", "-0.4"), ("CD1_2", "-0.3"), ("CD2_1", "-0.3"), ("CD2_2", "0.4"), ("LONPOLE", "0.0"),
            ],
        ),
    ];

    fn header_of(case: &NorthCase, axes: (&str, &str)) -> HduHeader {
        let (projection, crval, matrix, extra, _, _) = case;
        let mut header = HduHeader::empty();
        for (key, value) in [
            ("NAXIS1", IMAGE_SIDE.to_string()),
            ("NAXIS2", IMAGE_SIDE.to_string()),
            ("CTYPE1", format!("{}-{projection}", axes.0)),
            ("CTYPE2", format!("{}-{projection}", axes.1)),
            ("CRPIX1", "30.0".to_string()),
            ("CRPIX2", "70.0".to_string()),
            ("CRVAL1", crval.0.to_string()),
            ("CRVAL2", crval.1.to_string()),
            ("CD1_1", matrix[0].to_string()),
            ("CD1_2", matrix[1].to_string()),
            ("CD2_1", matrix[2].to_string()),
            ("CD2_2", matrix[3].to_string()),
        ] {
            header.set(key, value);
        }
        for (key, value) in extra.iter() {
            header.set(key, value.to_string());
        }
        header
    }

    fn describe(case: &NorthCase, axes: (&str, &str)) -> String {
        let (projection, crval, matrix, extra, _, _) = case;
        format!("{}-{projection} at CRVAL ({}, {}), CD {matrix:?}, {extra:?}", axes.0, crval.0, crval.1)
    }

    fn orientation_of(case: &NorthCase, axes: (&str, &str)) -> WcsOrientation {
        WcsTransform::from_header(&header_of(case, axes))
            .unwrap_or_else(|error| panic!("{}: no WCS: {error:#}", describe(case, axes)))
            .orientation(IMAGE_SIDE, IMAGE_SIDE)
    }

    fn angle_gap_deg(a: f64, b: f64) -> f64 {
        ((a - b + 180.0).rem_euclid(360.0) - 180.0).abs()
    }

    fn rotation_of_the_matrix_deg(matrix: [[f64; 2]; 2]) -> f64 {
        (-matrix[0][1]).atan2(matrix[1][1]).to_degrees()
    }

    fn matrix_of(case: &NorthCase) -> [[f64; 2]; 2] {
        let value = |index: usize| case.2[index].parse::<f64>().unwrap();
        [[value(0), value(1)], [value(2), value(3)]]
    }

    fn rotation_astropy_measures_deg(case: &NorthCase) -> f64 {
        let north_from_x = case.5[0];
        if case.4 {
            90.0 - north_from_x
        } else {
            north_from_x - 90.0
        }
    }

    fn image_angle_deg(vector: Option<(f64, f64)>) -> f64 {
        let (x, y) = vector.expect("a cardinal vector");
        y.atan2(x).to_degrees()
    }

    fn rotation_disagreements(cases: &[NorthCase], axes: (&str, &str), tolerance_deg: f64) -> Vec<String> {
        let mut disagreements = Vec::new();
        for case in cases {
            let orientation = orientation_of(case, axes);
            let expected = rotation_astropy_measures_deg(case);
            let gap = angle_gap_deg(orientation.rotation_deg, expected);
            if !(gap < tolerance_deg) {
                disagreements.push(format!("{}: rotation {} deg, astropy {expected} deg, {gap:e} deg apart", describe(case, axes), orientation.rotation_deg));
            }
            if orientation.flipped != case.4 {
                disagreements.push(format!("{}: flipped {}, astropy {}", describe(case, axes), orientation.flipped, case.4));
            }
        }
        disagreements
    }

    #[test]
    fn the_rotation_of_a_header_with_a_turned_pole_is_the_one_astropy_measures_on_the_sky() {
        let mut disagreements = rotation_disagreements(NORTH_TURNED_POLE_CASES, EQUATORIAL, TURNED_POLE_TOLERANCE_DEG);
        disagreements.extend(rotation_disagreements(&NORTH_GALACTIC_CASES[1..], GALACTIC, TURNED_POLE_TOLERANCE_DEG));
        assert!(
            disagreements.is_empty(),
            "{} disagreements with {ORACLE} over {} headers:\n{}",
            disagreements.len(),
            NORTH_TURNED_POLE_CASES.len() + NORTH_GALACTIC_CASES.len() - 1,
            disagreements.join("\n")
        );
    }

    #[test]
    fn the_rotation_of_a_skewed_header_moves_by_the_turn_astropy_measures_for_its_pole() {
        for pair in NORTH_SKEWED_CASES.chunks(2) {
            let (default_pole, turned_pole) = (&pair[0], &pair[1]);
            let from_the_matrix = rotation_of_the_matrix_deg(matrix_of(default_pole));
            let unturned = orientation_of(default_pole, EQUATORIAL).rotation_deg;
            assert_eq!(unturned.to_bits(), from_the_matrix.to_bits(), "{}: {unturned} vs {from_the_matrix}", describe(default_pole, EQUATORIAL));
            let turned = orientation_of(turned_pole, EQUATORIAL).rotation_deg;
            let expected = from_the_matrix + turned_pole.5[2];
            let gap = angle_gap_deg(turned, expected);
            assert!(gap < TURNED_POLE_TOLERANCE_DEG, "{}: rotation {turned} deg, expected {expected} deg from {ORACLE}, {gap:e} deg apart", describe(turned_pole, EQUATORIAL));
        }
    }

    #[test]
    fn a_header_with_the_default_pole_keeps_the_rotation_of_its_matrix_bit_for_bit() {
        let cases = NORTH_DEFAULT_POLE_CASES.iter().map(|case| (case, EQUATORIAL)).chain([(&NORTH_GALACTIC_CASES[0], GALACTIC)]);
        for (case, axes) in cases {
            let orientation = orientation_of(case, axes);
            let from_the_matrix = rotation_of_the_matrix_deg(matrix_of(case));
            assert_eq!(orientation.rotation_deg.to_bits(), from_the_matrix.to_bits(), "{}: {} vs {from_the_matrix}", describe(case, axes), orientation.rotation_deg);
            let gap = angle_gap_deg(from_the_matrix, rotation_astropy_measures_deg(case));
            assert!(gap < DEFAULT_POLE_TOLERANCE_DEG, "{}: the matrix rotation is {gap:e} deg from {ORACLE}", describe(case, axes));
            assert_eq!(orientation.flipped, case.4, "{}", describe(case, axes));
        }
    }

    fn wcs_of_cards(what: &str, cards: &[(&str, &str)]) -> WcsTransform {
        let mut header = HduHeader::empty();
        for (key, value) in cards.iter() {
            header.set(key, value.to_string());
        }
        WcsTransform::from_header(&header).unwrap_or_else(|error| panic!("{what}: no WCS: {error:#}"))
    }

    #[test]
    fn a_distorted_header_or_one_in_another_frame_with_the_default_pole_keeps_the_rotation_of_its_matrix_bit_for_bit() {
        for (what, cards) in OTHER_DEFAULT_POLE_HEADERS {
            let wcs = wcs_of_cards(what, cards);
            let from_the_matrix = rotation_of_the_matrix_deg(wcs.raw_params().4);
            let rotation = wcs.orientation(100, 100).rotation_deg;
            assert_eq!(rotation.to_bits(), from_the_matrix.to_bits(), "{what}: {rotation} vs {from_the_matrix}");
        }
    }

    #[test]
    fn a_header_whose_reference_point_is_a_celestial_pole_keeps_the_rotation_of_its_matrix_whatever_its_pole_cards() {
        for (what, cards) in CELESTIAL_POLE_HEADERS {
            let wcs = wcs_of_cards(what, cards);
            assert_eq!(measured_north_turn_deg(&wcs), None, "{what}");
            let from_the_matrix = rotation_of_the_matrix_deg(wcs.raw_params().4);
            let rotation = wcs.orientation(100, 100).rotation_deg;
            assert_eq!(rotation.to_bits(), from_the_matrix.to_bits(), "{what}: {rotation} vs {from_the_matrix}");
        }
    }

    #[test]
    fn the_compass_of_a_header_with_a_default_or_a_turned_pole_points_where_astropy_puts_north_and_east_at_the_image_centre() {
        let mut disagreements = Vec::new();
        for case in NORTH_DEFAULT_POLE_CASES.iter().chain(NORTH_TURNED_POLE_CASES).chain(NORTH_SKEWED_CASES) {
            let orientation = orientation_of(case, EQUATORIAL);
            for (name, vector, expected) in [("north", orientation.north_vec, case.5[3]), ("east", orientation.east_vec, case.5[4])] {
                let gap = angle_gap_deg(image_angle_deg(vector), expected);
                if !(gap < COMPASS_TOLERANCE_DEG) {
                    disagreements.push(format!("{}: {name} at {} deg, astropy {expected} deg, {gap:.4} deg apart", describe(case, EQUATORIAL), image_angle_deg(vector)));
                }
            }
        }
        assert!(disagreements.is_empty(), "{} disagreements with {ORACLE}:\n{}", disagreements.len(), disagreements.join("\n"));
    }

    #[test]
    fn the_turn_measured_on_a_header_with_the_default_pole_is_rounding_far_below_the_noise_floor() {
        let table = NORTH_DEFAULT_POLE_CASES.iter().map(|case| (case, EQUATORIAL)).chain([(&NORTH_GALACTIC_CASES[0], GALACTIC), (&NORTH_SKEWED_CASES[0], EQUATORIAL), (&NORTH_SKEWED_CASES[2], EQUATORIAL)]);
        let mut measured: Vec<(String, f64)> = table
            .map(|(case, axes)| (describe(case, axes), measured_north_turn_deg(&WcsTransform::from_header(&header_of(case, axes)).unwrap()).expect("a measured turn")))
            .collect();
        measured.extend(OTHER_DEFAULT_POLE_HEADERS.iter().map(|(what, cards)| (what.to_string(), measured_north_turn_deg(&wcs_of_cards(what, cards)).expect("a measured turn"))));
        let (what, worst) = measured.iter().cloned().max_by(|a, b| a.1.abs().total_cmp(&b.1.abs())).unwrap();
        assert!(worst.abs() < MEASURED_DEFAULT_TURN_BOUND_DEG, "worst measured turn of {} default pole headers: {worst:e} deg on {what}", measured.len());
        assert!(MEASURED_DEFAULT_TURN_BOUND_DEG < TURN_NOISE_DEG / 100.0);
    }

    #[test]
    fn a_pole_turned_by_less_than_the_noise_floor_keeps_the_matrix_rotation_and_a_larger_turn_shows() {
        const MATRIX: [&str; 4] = ["-0.0090630778703665", "-0.004226182617406995", "-0.004226182617406995", "0.0090630778703665"];
        const WITHIN_THE_NOISE: NorthCase = ("TAN", ("150.0", "2.2"), MATRIX, &[("LONPOLE", "180.0000001")], false, [0.0; 5]);
        const TURNED: NorthCase = ("TAN", ("150.0", "2.2"), MATRIX, &[("LONPOLE", "179.999")], false, [0.0; 5]);
        let from_the_matrix = rotation_of_the_matrix_deg(matrix_of(&WITHIN_THE_NOISE));
        let within_the_noise = orientation_of(&WITHIN_THE_NOISE, EQUATORIAL).rotation_deg;
        assert_eq!(within_the_noise.to_bits(), from_the_matrix.to_bits(), "{within_the_noise} vs {from_the_matrix}");
        let turned = orientation_of(&TURNED, EQUATORIAL).rotation_deg;
        assert!(angle_gap_deg(turned, from_the_matrix + 0.001) < TURNED_POLE_TOLERANCE_DEG, "{turned} vs {}", from_the_matrix + 0.001);
    }

    #[test]
    fn an_angle_turned_by_zero_keeps_its_bits_and_a_turned_angle_stays_within_half_a_turn() {
        for angle in [0.0, -0.0, 180.0, -179.99999999999997, 25.0] {
            assert_eq!(turned_by(angle, 0.0).to_bits(), angle.to_bits(), "{angle}");
            assert_eq!(turned_by(angle, -0.0).to_bits(), angle.to_bits(), "{angle}");
        }
        assert_eq!(turned_by(170.0, 20.0), -170.0);
        assert_eq!(turned_by(-170.0, -20.0), 170.0);
        assert_eq!(turned_by(90.0, 90.0), 180.0);
        assert_eq!(turned_by(-90.0, -90.0), 180.0);
        assert_eq!(turned_by(25.0, 720.0), 25.0);
    }

    #[test]
    fn the_meridian_continues_over_a_pole_on_the_opposite_longitude() {
        assert_eq!(along_the_meridian(30.0, 89.5, 1.0), (210.0, 89.5));
        assert_eq!(along_the_meridian(30.0, -89.5, -1.0), (210.0, -89.5));
        assert_eq!(along_the_meridian(30.0, 40.0, 1.0), (30.0, 41.0));
    }
}
