// SPDX-License-Identifier: GPL-3.0-only

use super::StreamLink;
use std::io::{self, BufWriter, Write};
use std::path::Path;
use std::{fmt, fs::File};

#[cfg(windows)]
const NEWLINE: &str = "\r\n";
#[cfg(not(windows))]
const NEWLINE: &str = "\n";

/// Decimal formatting for StreamNet's C printf and GDAL output.
#[derive(Clone, Copy)]
pub enum DecimalTies {
    /// Match the Windows TauDEM 5.3.7 CRT, or ties-to-even on other hosts.
    HostLegacy,
    /// Match production TauDEM 5.5.0 on Linux and modern C runtimes.
    Even,
}

struct Fixed(f64, DecimalTies);

impl fmt::Display for Fixed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let value = self.0;
        let precision = f.precision().unwrap_or(6);
        let width = f.width().unwrap_or(0);
        if cfg!(windows)
            && matches!(self.1, DecimalTies::HostLegacy)
            && let Some(rounded) = round_decimal_tie(value, precision)
        {
            let scale = 10u128.pow(precision as u32);
            let whole = rounded / scale;
            let fraction = rounded % scale;
            let digits = if precision == 0 {
                whole.to_string()
            } else {
                format!("{whole}.{fraction:0precision$}")
            };
            return f.pad_integral(value.is_sign_positive(), "", &digits);
        }
        write!(f, "{value:>width$.precision$}")
    }
}

fn round_decimal_tie(value: f64, precision: usize) -> Option<u128> {
    let bits = value.to_bits();
    let exponent = ((bits >> 52) & 0x7ff) as i32;
    if exponent == 0 || exponent == 0x7ff {
        return None;
    }
    let significand = (bits & ((1 << 52) - 1)) | (1 << 52);
    let zeros = significand.trailing_zeros();
    // After cancelling all factors of two, value * 10^precision must
    // have an odd numerator and denominator 2 to be an exact tie.
    if exponent - 1023 - 52 + zeros as i32 + precision as i32 != -1 {
        return None;
    }
    let numerator = u128::from(significand >> zeros) * 5u128.pow(precision as u32);
    Some(numerator.div_ceil(2))
}

/// Writes TauDEM's tab-delimited, zero-based inclusive geometry offsets and
/// six-decimal coordinates using the platform's C text-mode line endings.
pub fn write_tree_and_coords(
    tree: impl Write,
    coords: impl Write,
    links: &[StreamLink],
) -> io::Result<()> {
    write_tree_and_coords_with_ties(tree, coords, links, DecimalTies::HostLegacy)
}

pub fn write_tree_and_coords_with_ties(
    mut tree: impl Write,
    mut coords: impl Write,
    links: &[StreamLink],
    ties: DecimalTies,
) -> io::Result<()> {
    let mut start = 0;
    for link in links {
        let end = start + link.coords.len() - 1;
        let [first, second] = link.upstream;
        write!(
            tree,
            "\t{}\t{start}\t{end}\t{}\t{first}\t{second}\t{}\t{}\t{}{NEWLINE}",
            link.id, link.downstream, link.order, link.outlet_id, link.magnitude
        )?;
        for p in &link.coords {
            write!(
                coords,
                "\t{:.6}\t{:.6}\t{:.6}\t{:.6}\t{:.6}{NEWLINE}",
                Fixed(p.x, ties),
                Fixed(p.y, ties),
                Fixed(p.distance_to_outlet.into(), ties),
                Fixed(p.elevation.into(), ties),
                Fixed(p.contributing_area.into(), ties)
            )?;
        }
        start = end + 1;
    }
    tree.flush()?;
    coords.flush()
}

#[derive(Clone, Copy)]
struct Bounds([f64; 4]);

impl Bounds {
    fn of(points: impl Iterator<Item = (f64, f64)>) -> Self {
        points.fold(
            Self([
                f64::INFINITY,
                f64::INFINITY,
                f64::NEG_INFINITY,
                f64::NEG_INFINITY,
            ]),
            |b, (x, y)| b.union(Self([x, y, x, y])),
        )
    }

    fn union(self, other: Self) -> Self {
        let [a, b, c, d] = self.0;
        let [x, y, u, v] = other.0;
        Self([a.min(x), b.min(y), c.max(u), d.max(v)])
    }

    fn write(self, out: &mut impl Write) -> io::Result<()> {
        for value in self.0 {
            out.write_all(&value.to_le_bytes())?;
        }
        Ok(())
    }
}

const HEADER_WORDS: i32 = 50;
const POLYLINE: i32 = 3;

fn shp_header(out: &mut impl Write, words: i32, bounds: Bounds) -> io::Result<()> {
    out.write_all(&9994i32.to_be_bytes())?;
    out.write_all(&[0; 20])?;
    out.write_all(&words.to_be_bytes())?;
    out.write_all(&1000i32.to_le_bytes())?;
    out.write_all(&POLYLINE.to_le_bytes())?;
    bounds.write(out)?;
    out.write_all(&[0; 32])
}

fn shp_size_error() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "StreamNet exceeds the shapefile size limit",
    )
}

/// Writes a 2D PolyLine shapefile and its index, attribute, and projection
/// sidecars. Pass the source CRS as WKT1 when available.
pub fn write_shapefile(path: &Path, links: &[StreamLink], wkt1: Option<&str>) -> io::Result<()> {
    write_shapefile_with_ties(path, links, wkt1, DecimalTies::HostLegacy)
}

pub fn write_shapefile_with_ties(
    path: &Path,
    links: &[StreamLink],
    wkt1: Option<&str>,
    ties: DecimalTies,
) -> io::Result<()> {
    if !path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("shp"))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "-net requires a .shp path",
        ));
    }
    let mut records = Vec::with_capacity(links.len());
    let mut bounds = Bounds([0.0; 4]);
    let mut words = HEADER_WORDS;
    for link in links {
        let count = i32::try_from(link.coords.len().max(2)).map_err(|_| shp_size_error())?;
        let size = count
            .checked_mul(8)
            .and_then(|n| n.checked_add(24))
            .ok_or_else(shp_size_error)?;
        let record_bounds = Bounds::of(link.polyline());
        bounds = if records.is_empty() {
            record_bounds
        } else {
            bounds.union(record_bounds)
        };
        records.push((words, size, count, record_bounds));
        words = words.checked_add(4 + size).ok_or_else(shp_size_error)?;
    }
    let mut shp = BufWriter::new(File::create(path)?);
    let mut shx = BufWriter::new(File::create(path.with_extension("shx"))?);
    shp_header(&mut shp, words, bounds)?;
    shp_header(&mut shx, HEADER_WORDS + 4 * links.len() as i32, bounds)?;
    for (i, ((offset, size, count, bounds), link)) in records.into_iter().zip(links).enumerate() {
        shx.write_all(&offset.to_be_bytes())?;
        shx.write_all(&size.to_be_bytes())?;
        shp.write_all(&(i as i32 + 1).to_be_bytes())?;
        shp.write_all(&size.to_be_bytes())?;
        shp.write_all(&POLYLINE.to_le_bytes())?;
        bounds.write(&mut shp)?;
        shp.write_all(&1i32.to_le_bytes())?; // one part
        shp.write_all(&count.to_le_bytes())?;
        shp.write_all(&0i32.to_le_bytes())?; // part starts at vertex 0
        for (x, y) in link.polyline() {
            shp.write_all(&x.to_le_bytes())?;
            shp.write_all(&y.to_le_bytes())?;
        }
    }
    shp.flush()?;
    shx.flush()?;

    write_dbf(
        BufWriter::new(File::create(path.with_extension("dbf"))?),
        links,
        ties,
    )?;
    if let Some(wkt) = wkt1 {
        std::fs::write(path.with_extension("prj"), wkt)?;
    }
    Ok(())
}

const FIELDS: [(&str, u8, u8); 17] = [
    ("LINKNO", 6, 0),
    ("DSLINKNO", 6, 0),
    ("USLINKNO1", 6, 0),
    ("USLINKNO2", 6, 0),
    ("DSNODEID", 12, 0),
    ("strmOrder", 6, 0),
    ("Length", 16, 1),
    ("Magnitude", 6, 0),
    ("DSContArea", 16, 1),
    ("strmDrop", 16, 2),
    ("Slope", 16, 12),
    ("StraightL", 16, 1),
    ("USContArea", 16, 1),
    ("WSNO", 6, 0),
    ("DOUTEND", 16, 1),
    ("DOUTSTART", 16, 1),
    ("DOUTMID", 16, 1),
];

fn field_values(link: &StreamLink) -> [f64; FIELDS.len()] {
    let m = link.metrics;
    [
        f64::from(link.id),
        f64::from(link.downstream),
        f64::from(link.upstream[0]),
        f64::from(link.upstream[1]),
        f64::from(link.outlet_id),
        f64::from(link.order),
        m.length,
        f64::from(link.magnitude),
        f64::from(m.downstream_area),
        f64::from(m.drop),
        m.slope,
        m.straight_length,
        f64::from(m.upstream_area),
        f64::from(link.id),
        f64::from(m.downstream_distance),
        f64::from(m.upstream_distance),
        f64::from(m.middle_distance),
    ]
}

fn write_dbf(mut dbf: impl Write, links: &[StreamLink], ties: DecimalTies) -> io::Result<()> {
    let mut fields = FIELDS;
    // OGR grows integer columns if an ID or magnitude exceeds the initial width.
    for link in links {
        for ((_, width, precision), value) in fields.iter_mut().zip(field_values(link)) {
            if *precision == 0 {
                *width = (*width).max((value as i64).to_string().len() as u8);
            }
        }
    }
    let mut header = [0u8; 32];
    header[..4].copy_from_slice(&[3, 95, 7, 26]); // dBASE III, fixed valid update date
    header[4..8].copy_from_slice(&(links.len() as u32).to_le_bytes());
    header[8..10].copy_from_slice(&(33 + 32 * fields.len() as u16).to_le_bytes());
    let row_size = 1 + fields
        .iter()
        .map(|&(_, width, _)| u16::from(width))
        .sum::<u16>();
    header[10..12].copy_from_slice(&row_size.to_le_bytes());
    header[29] = 0x57; // OGR's default LDID
    dbf.write_all(&header)?;

    for (name, width, precision) in fields {
        let mut field = [0u8; 32];
        field[..name.len()].copy_from_slice(name.as_bytes());
        field[11] = b'N';
        field[16] = width;
        field[17] = precision;
        dbf.write_all(&field)?;
    }
    dbf.write_all(&[0x0d])?;
    let mut row = String::with_capacity(row_size as usize);
    use std::fmt::Write as _;
    for link in links {
        row.clear();
        row.push(' ');
        for ((_, width, precision), value) in fields.into_iter().zip(field_values(link)) {
            let (width, precision) = (width as usize, precision as usize);
            let start = row.len();
            write!(row, "{:>width$.precision$}", Fixed(value, ties)).unwrap();
            // Shapelib keeps the leading bytes when a fixed-width real field
            // overflows. Integer fields have already been expanded above.
            row.truncate(start + width);
        }
        dbf.write_all(row.as_bytes())?;
    }
    dbf.write_all(&[0x1a])?;
    dbf.flush()
}
