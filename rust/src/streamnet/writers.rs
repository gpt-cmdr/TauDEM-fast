// SPDX-License-Identifier: GPL-3.0-only

use super::{StreamLink, msvcr120};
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
    /// Match Windows TauDEM 5.3.7: `tree.dat`/`coord.dat` round exact decimal
    /// ties away from zero (StreamNet.exe's runtime) and the DBF follows
    /// MSVCR120 (GDAL 2.1's runtime). Ties-to-even on other hosts.
    HostLegacy,
    /// Match production TauDEM 5.5.0 on Linux and modern C runtimes.
    Even,
}

/// The C runtime whose `printf("%*.*f")` a writer reproduces.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Printf {
    /// Exact binary value, ties to even (glibc, modern C runtimes, Rust).
    Exact,
    /// Exact binary value, exact decimal ties away from zero. TauDEM 5.3.7's
    /// `StreamNet.exe` writes `tree.dat` and `coord.dat` this way.
    TiesAway,
    /// The pre-UCRT MSVCR120 `%f`: round to 17 significant digits, then round
    /// that digit string half up. TauDEM 5.3.7's DBF text comes from GDAL 2.1
    /// (`gdal201.dll`), which links MSVCR120.
    Msvcr120,
}

impl Printf {
    fn text(ties: DecimalTies) -> Self {
        if cfg!(windows) && matches!(ties, DecimalTies::HostLegacy) {
            Self::TiesAway
        } else {
            Self::Exact
        }
    }

    fn dbf(ties: DecimalTies) -> Self {
        if cfg!(windows) && matches!(ties, DecimalTies::HostLegacy) {
            Self::Msvcr120
        } else {
            Self::Exact
        }
    }
}

struct Fixed(f64, Printf);

impl fmt::Display for Fixed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let value = self.0;
        let precision = f.precision().unwrap_or(6);
        let width = f.width().unwrap_or(0);
        let digits = match self.1 {
            Printf::Exact => None,
            Printf::TiesAway => round_decimal_tie(value, precision).map(|rounded| {
                let scale = 10u128.pow(precision as u32);
                let whole = rounded / scale;
                let fraction = rounded % scale;
                if precision == 0 {
                    whole.to_string()
                } else {
                    format!("{whole}.{fraction:0precision$}")
                }
            }),
            Printf::Msvcr120 if value.is_finite() => Some(msvcr120::fixed(value.abs(), precision)),
            Printf::Msvcr120 => None,
        };
        match digits {
            Some(digits) => f.pad_integral(value.is_sign_positive(), "", &digits),
            None => write!(f, "{value:>width$.precision$}"),
        }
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
    let printf = Printf::text(ties);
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
                Fixed(p.x, printf),
                Fixed(p.y, printf),
                Fixed(p.distance_to_outlet.into(), printf),
                Fixed(p.elevation.into(), printf),
                Fixed(p.contributing_area.into(), printf)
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
    let printf = Printf::dbf(ties);
    let mut row = String::with_capacity(row_size as usize);
    use std::fmt::Write as _;
    for link in links {
        row.clear();
        row.push(' ');
        for ((_, width, precision), value) in fields.into_iter().zip(field_values(link)) {
            let (width, precision) = (width as usize, precision as usize);
            let start = row.len();
            write!(row, "{:>width$.precision$}", Fixed(value, printf)).unwrap();
            // Shapelib keeps the leading bytes when a fixed-width real field
            // overflows. Integer fields have already been expanded above.
            row.truncate(start + width);
        }
        dbf.write_all(row.as_bytes())?;
    }
    dbf.write_all(&[0x1a])?;
    dbf.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dbf(value: f64, width: usize, precision: usize) -> String {
        format!("{:>width$.precision$}", Fixed(value, Printf::Msvcr120))
    }

    #[test]
    fn msvcr120_rounds_through_seventeen_digits_like_gdal_2_1() {
        // Logan StreamNet `Slope` values (issue #6): drop (an f32) / length.
        // Each double lies just below the 12-decimal tie; MSVCR120 rounds it
        // to ...75000 at 17 digits and then up, while exact printf rounds down.
        for (drop, length, cpp, exact) in [
            (3.388916015625_f64, 30.0, "0.112963867188", "0.112963867187"),
            (3.249755859375, 30.0, "0.108325195313", "0.108325195312"),
            (70.24072265625, 300.0, "0.234135742188", "0.234135742187"),
        ] {
            let slope = drop / length;
            assert_eq!(round_decimal_tie(slope, 12), None, "{slope:e} is not a tie");
            assert_eq!(dbf(slope, 16, 12), format!("{cpp:>16}"));
            assert_eq!(format!("{:.12}", Fixed(slope, Printf::Exact)), exact);
            assert_eq!(format!("{:.12}", Fixed(slope, Printf::TiesAway)), exact);
        }
        // The shortest decimal forms of those doubles look like 13-decimal
        // ties but parse to the same, non-tie doubles.
        assert_eq!(3.388916015625_f64 / 30.0, 0.1129638671875);
        assert_eq!(3.249755859375_f64 / 30.0, 0.1083251953125);
        assert_eq!(70.24072265625_f64 / 300.0, 0.2341357421875);
        // Binary-exact 12-decimal ties (odd / 2^13) round away from zero in
        // both legacy modes and to even in exact mode.
        for (tie, up, even) in [
            (925.0 / 8192.0, "0.112915039063", "0.112915039062"),
            (887.0 / 8192.0, "0.108276367188", "0.108276367188"),
            (1917.0 / 8192.0, "0.234008789063", "0.234008789062"),
        ] {
            assert!(round_decimal_tie(tie, 12).is_some());
            assert_eq!(dbf(tie, 0, 12), up);
            assert_eq!(dbf(-tie, 0, 12), format!("-{up}"));
            assert_eq!(format!("{:.12}", Fixed(tie, Printf::TiesAway)), up);
            assert_eq!(format!("{:.12}", Fixed(tie, Printf::Exact)), even);
        }
    }

    #[test]
    fn msvcr120_fixed_matches_the_crt_edge_cases() {
        // Expected strings were produced by C:\Windows\System32\msvcr120.dll
        // `_snprintf` (the CRT gdal201.dll links).
        for (value, width, precision, expected) in [
            (0.5, 0, 0, "1"),
            (2.5, 0, 0, "3"),
            (0.125, 16, 1, "             0.1"),
            (0.125, 16, 2, "            0.13"),
            (-0.0, 16, 1, "            -0.0"),
            (-0.04, 16, 1, "            -0.0"),
            (0.0, 16, 12, "  0.000000000000"),
            (5e-5, 16, 12, "  0.000050000000"),
            (4.9999999999e-5, 16, 2, "            0.00"),
            (1e20, 0, 1, "100000000000000000000.0"),
            (123456789012345678.0, 0, 0, "123456789012345680"),
            (9.9999999999999995, 0, 2, "10.00"),
            (0.999999999999999, 0, 12, "1.000000000000"),
        ] {
            assert_eq!(dbf(value, width, precision), expected, "{value:e}");
        }
        assert!(dbf(1e300, 0, 1).starts_with("10000000000000001000"));
    }

    /// Compares against a fixture of `bits<TAB>width<TAB>precision<TAB>text`
    /// lines produced by MSVCR120 `_snprintf`; see bench/msvcr120_fixture.py.
    #[test]
    #[ignore = "needs TAUDEM_MSVCR120_FIXTURE"]
    fn msvcr120_fixed_matches_a_crt_fixture() {
        let path = std::env::var("TAUDEM_MSVCR120_FIXTURE").expect("TAUDEM_MSVCR120_FIXTURE");
        let text = std::fs::read_to_string(path).unwrap();
        let (mut checked, mut wrong) = (0, Vec::new());
        for line in text.lines() {
            let mut parts = line.split('\t');
            let bits = u64::from_str_radix(parts.next().unwrap(), 16).unwrap();
            let width: usize = parts.next().unwrap().parse().unwrap();
            let precision: usize = parts.next().unwrap().parse().unwrap();
            let expected = parts.next().unwrap();
            let actual = dbf(f64::from_bits(bits), width, precision);
            if actual != expected {
                wrong.push(format!(
                    "{bits:016x} %{width}.{precision}f {actual} != {expected}"
                ));
            }
            checked += 1;
        }
        assert!(checked > 0);
        let shown = wrong.iter().take(50).cloned().collect::<Vec<_>>();
        assert!(
            wrong.is_empty(),
            "{} of {checked} differ:\n{}",
            wrong.len(),
            shown.join("\n")
        );
        eprintln!("{checked} values match MSVCR120");
    }
}
