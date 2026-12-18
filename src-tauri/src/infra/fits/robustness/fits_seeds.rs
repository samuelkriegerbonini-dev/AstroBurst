use std::io::Write;
use std::path::Path;

use ndarray::Array2;

use super::mutate::{make_card, FitsModel, ModelHdu};
use crate::infra::fits::asdf_hdu::test_fixtures::asdf_bintable_hdu;
use crate::infra::fits::mef_writer::{write_compressed_mef, CompressMode, CompressOptions};
use crate::core::analysis::tso::DATAMODEL_ROWS;
use crate::infra::fits::writer::{write_fits_mono_rice, write_mef_images, HduData, ImageHdu};
use crate::infra::fits::x1dints::test_fixtures::{ramp_row, rows_hdu, series_primary, write_series_file, SynthTable};

pub(crate) const COLS: usize = 8;
pub(crate) const ROWS: usize = 6;

pub(crate) struct Seed {
    pub name: &'static str,
    pub bytes: Vec<u8>,
}

fn hdu(cards: &[(&str, String)], data: Vec<u8>) -> ModelHdu {
    ModelHdu { cards: cards.iter().map(|(k, v)| make_card(k, v)).collect(), data }
}

fn primary_image(bitpix: i64, extra: &[(&str, String)], data: Vec<u8>, axes: &[usize]) -> ModelHdu {
    let mut cards = vec![("SIMPLE", "T".to_string()), ("BITPIX", bitpix.to_string()), ("NAXIS", axes.len().to_string())];
    let names = ["NAXIS1", "NAXIS2", "NAXIS3"];
    for (name, len) in names.iter().zip(axes) {
        cards.push((name, len.to_string()));
    }
    cards.extend(extra.iter().cloned());
    hdu(&cards, data)
}

fn empty_primary() -> ModelHdu {
    hdu(
        &[("SIMPLE", "T".into()), ("BITPIX", "8".into()), ("NAXIS", "0".into()), ("EXTEND", "T".into())],
        Vec::new(),
    )
}

fn ramp_bytes(bitpix: i64, count: usize) -> Vec<u8> {
    (0..count)
        .flat_map(|i| match bitpix {
            8 => vec![(i * 7 % 256) as u8],
            16 => ((i as i16) * 37 - 100).to_be_bytes().to_vec(),
            32 => ((i as i32) * 1009 - 5000).to_be_bytes().to_vec(),
            64 => ((i as i64) * 100_003 - 7).to_be_bytes().to_vec(),
            -32 => (i as f32 * 0.25 - 3.0).to_be_bytes().to_vec(),
            _ => (i as f64 * 0.125 - 1.0).to_be_bytes().to_vec(),
        })
        .collect()
}

fn model(hdus: Vec<ModelHdu>) -> Vec<u8> {
    FitsModel { hdus }.to_bytes()
}

fn primary_of_each_bitpix() -> Vec<Seed> {
    let scaled = |bitpix: i64| -> Vec<(&'static str, String)> {
        match bitpix {
            16 => vec![("BSCALE", "2.0".into()), ("BZERO", "32768".into()), ("BLANK", "-32768".into())],
            32 => vec![("BLANK", "-2147483648".into())],
            8 => vec![("BZERO", "-128".into())],
            _ => vec![],
        }
    };
    [(8, "primary BITPIX 8"), (16, "primary BITPIX 16"), (32, "primary BITPIX 32"), (64, "primary BITPIX 64"), (-32, "primary BITPIX -32"), (-64, "primary BITPIX -64")]
        .into_iter()
        .map(|(bitpix, name)| Seed {
            name,
            bytes: model(vec![primary_image(bitpix, &scaled(bitpix), ramp_bytes(bitpix, COLS * ROWS), &[COLS, ROWS])]),
        })
        .collect()
}

fn image_extension(extname: &str, bitpix: i64, axes: &[usize], extra: &[(&str, String)]) -> ModelHdu {
    let mut cards = vec![
        ("XTENSION", "'IMAGE   '".to_string()),
        ("BITPIX", bitpix.to_string()),
        ("NAXIS", axes.len().to_string()),
    ];
    let names = ["NAXIS1", "NAXIS2", "NAXIS3"];
    for (name, len) in names.iter().zip(axes) {
        cards.push((name, len.to_string()));
    }
    cards.extend([("PCOUNT", "0".to_string()), ("GCOUNT", "1".to_string()), ("EXTNAME", format!("'{extname:<8}'"))]);
    cards.extend(extra.iter().cloned());
    hdu(&cards, ramp_bytes(bitpix, axes.iter().product()))
}

fn table_rows() -> (Vec<u8>, Vec<u8>) {
    let mut rows = Vec::new();
    let mut heap = Vec::new();
    for row in 0..3usize {
        rows.extend_from_slice(&(row as f32 + 0.5).to_be_bytes());
        rows.extend_from_slice(&(row as i32 * 10 - 4).to_be_bytes());
        let mut name = format!("star{row}").into_bytes();
        name.resize(8, b' ');
        rows.extend_from_slice(&name);
        let count = row + 1;
        rows.extend_from_slice(&(count as i32).to_be_bytes());
        rows.extend_from_slice(&(heap.len() as i32).to_be_bytes());
        for k in 0..count {
            heap.extend_from_slice(&((row * 10 + k) as f32).to_be_bytes());
        }
        rows.extend_from_slice(&(row as f64).to_be_bytes());
        rows.extend_from_slice(&(row as f64 * 2.0).to_be_bytes());
        rows.extend_from_slice(&(1000 + row as i16).to_be_bytes());
    }
    (rows, heap)
}

fn binary_table(extname: &str) -> ModelHdu {
    let (rows, heap) = table_rows();
    let row_width = rows.len() / 3;
    let cards = vec![
        ("XTENSION", "'BINTABLE'".to_string()),
        ("BITPIX", "8".into()),
        ("NAXIS", "2".into()),
        ("NAXIS1", row_width.to_string()),
        ("NAXIS2", "3".into()),
        ("PCOUNT", heap.len().to_string()),
        ("GCOUNT", "1".into()),
        ("TFIELDS", "6".into()),
        ("TTYPE1", "'FLUX    '".into()),
        ("TFORM1", "'1E      '".into()),
        ("TUNIT1", "'Jy      '".into()),
        ("TTYPE2", "'COUNTS  '".into()),
        ("TFORM2", "'1J      '".into()),
        ("TSCAL2", "2.0".into()),
        ("TZERO2", "1.0".into()),
        ("TNULL2", "-4".into()),
        ("TTYPE3", "'NAME    '".into()),
        ("TFORM3", "'8A      '".into()),
        ("TTYPE4", "'TRACE   '".into()),
        ("TFORM4", "'1PE(3)  '".into()),
        ("TTYPE5", "'WAVELENGTH'".into()),
        ("TFORM5", "'2D      '".into()),
        ("TDIM5", "'(2,1)   '".into()),
        ("TTYPE6", "'DQ      '".into()),
        ("TFORM6", "'1I      '".into()),
        ("EXTNAME", format!("'{extname:<8}'")),
    ];
    let mut data = rows;
    data.extend_from_slice(&heap);
    hdu(&cards, data)
}

fn multi_extension() -> Seed {
    Seed {
        name: "image and binary table MEF",
        bytes: model(vec![
            empty_primary(),
            image_extension("SCI", -32, &[COLS, ROWS], &[("BUNIT", "'MJy/sr'".into())]),
            image_extension("DQ", 32, &[COLS, ROWS], &[("BZERO", "2147483648".into())]),
            binary_table("EXTRACT1D"),
        ]),
    }
}

fn cube() -> Seed {
    Seed {
        name: "cube MEF",
        bytes: model(vec![
            empty_primary(),
            image_extension(
                "SCI",
                -32,
                &[COLS, ROWS, 3],
                &[("CTYPE3", "'WAVE    '".into()), ("CRVAL3", "1.5".into()), ("CDELT3", "0.01".into()), ("CRPIX3", "1".into())],
            ),
        ]),
    }
}

fn rgb_cube() -> Seed {
    Seed {
        name: "RGB primary cube",
        bytes: model(vec![primary_image(16, &[("CTYPE3", "'RGB     '".into())], ramp_bytes(16, COLS * ROWS * 3), &[COLS, ROWS, 3])]),
    }
}

fn spectrum() -> Seed {
    Seed {
        name: "1D spectrum",
        bytes: model(vec![primary_image(
            -32,
            &[
                ("CTYPE1", "'WAVE    '".into()),
                ("CUNIT1", "'Angstrom'".into()),
                ("CRVAL1", "4000.0".into()),
                ("CDELT1", "2.5".into()),
                ("CRPIX1", "1".into()),
            ],
            ramp_bytes(-32, 32),
            &[32],
        )]),
    }
}

fn gzip_tile(values: &[i16]) -> Vec<u8> {
    let raw: Vec<u8> = values.iter().flat_map(|v| v.to_be_bytes()).collect();
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(&raw).unwrap();
    encoder.finish().unwrap()
}

pub(crate) fn gzip1_compressed() -> Seed {
    let mut rows = Vec::new();
    let mut heap = Vec::new();
    for row in 0..ROWS {
        let values: Vec<i16> = (0..COLS).map(|c| (row * COLS + c) as i16 * 3 - 20).collect();
        let tile = gzip_tile(&values);
        rows.extend_from_slice(&(tile.len() as i32).to_be_bytes());
        rows.extend_from_slice(&(heap.len() as i32).to_be_bytes());
        heap.extend_from_slice(&tile);
    }
    let cards = vec![
        ("XTENSION", "'BINTABLE'".to_string()),
        ("BITPIX", "8".into()),
        ("NAXIS", "2".into()),
        ("NAXIS1", "8".into()),
        ("NAXIS2", ROWS.to_string()),
        ("PCOUNT", heap.len().to_string()),
        ("GCOUNT", "1".into()),
        ("TFIELDS", "1".into()),
        ("TTYPE1", "'COMPRESSED_DATA'".into()),
        ("TFORM1", format!("'1PB({})'", heap.len())),
        ("ZIMAGE", "T".into()),
        ("ZCMPTYPE", "'GZIP_1  '".into()),
        ("ZBITPIX", "16".into()),
        ("ZNAXIS", "2".into()),
        ("ZNAXIS1", COLS.to_string()),
        ("ZNAXIS2", ROWS.to_string()),
        ("ZTILE1", COLS.to_string()),
        ("ZTILE2", "1".into()),
        ("BSCALE", "1.0".into()),
        ("BZERO", "0.0".into()),
        ("EXTNAME", "'SCI     '".into()),
    ];
    let mut data = rows;
    data.extend_from_slice(&heap);
    Seed { name: "GZIP_1 tile compressed image", bytes: model(vec![empty_primary(), hdu(&cards, data)]) }
}

fn image_f32() -> Array2<f32> {
    Array2::from_shape_fn((ROWS, COLS), |(r, c)| (r * COLS + c) as f32 * 1.5 - 7.0)
}

fn read_written(dir: &Path, name: &str, write: impl FnOnce(&str)) -> Vec<u8> {
    let path = dir.join(name);
    write(path.to_str().unwrap());
    std::fs::read(&path).unwrap()
}

fn writer_seeds(dir: &Path) -> Vec<Seed> {
    let image = image_f32();
    let ints = Array2::from_shape_fn((ROWS, COLS), |(r, c)| (r * COLS + c) as i32 * 11 - 30);
    let rice16 = read_written(dir, "rice16.fits", |p| write_fits_mono_rice(p, &image, None, 16, 0.0).unwrap());
    let rice32 = read_written(dir, "rice32.fits", |p| write_fits_mono_rice(p, &image, None, -32, 4.0).unwrap());
    let source = dir.join("source.fits");
    write_mef_images(
        source.to_str().unwrap(),
        None,
        &[
            ImageHdu { data: HduData::F32(&image), header: None, extname: "SCI", extver: 1 },
            ImageHdu { data: HduData::I32(&ints), header: None, extname: "DQ", extver: 1 },
        ],
    )
    .unwrap();
    let compress = |name: &str, mode: CompressMode| {
        read_written(dir, name, |p| {
            write_compressed_mef(
                source.to_str().unwrap(),
                p,
                &CompressOptions { mode, drop_extnames: vec![], raw_extnames: vec![] },
            )
            .unwrap();
        })
    };
    vec![
        Seed { name: "RICE_1 16-bit image", bytes: rice16 },
        Seed { name: "RICE_1 quantized float image", bytes: rice32 },
        Seed { name: "lossless compressed MEF", bytes: compress("lossless.fits", CompressMode::Lossless) },
        Seed { name: "lossy compressed MEF", bytes: compress("lossy.fits", CompressMode::Lossy { quantize_level: 8.0 }) },
    ]
}

fn asdf_in_fits() -> Seed {
    let cell = b"#ASDF 1.0.0\n#ASDF_STANDARD 1.5.0\n%YAML 1.1\n--- !core/asdf-1.1.0\nwcs: {name: w}\n...\n".to_vec();
    let (cards, data) = asdf_bintable_hdu(&cell);
    let owned: Vec<(&str, String)> = cards.into_iter().collect();
    Seed {
        name: "FITS with an ASDF extension",
        bytes: model(vec![empty_primary(), image_extension("SCI", -32, &[4, 4], &[]), hdu(&owned, data)]),
    }
}

fn spectra_time_series(dir: &Path) -> Seed {
    let table = SynthTable {
        extver: 1,
        detector: Some("NRS1"),
        sporder: Some(-1),
        flux_unit: Some("Jy"),
        rows: vec![ramp_row(1, 60000.0, 4), ramp_row(2, 60000.5, 4)],
    };
    let path = write_series_file(dir, "x1dints.fits", series_primary(DATAMODEL_ROWS, &[]), vec![rows_hdu(&table)]);
    Seed { name: "X1DINTS spectra time series", bytes: std::fs::read(path).unwrap() }
}

pub(crate) fn all_seeds(dir: &Path) -> Vec<Seed> {
    let mut seeds = primary_of_each_bitpix();
    seeds.extend([multi_extension(), cube(), rgb_cube(), spectrum(), gzip1_compressed(), asdf_in_fits()]);
    seeds.extend(writer_seeds(dir));
    seeds.push(spectra_time_series(dir));
    seeds
}
