// SPDX-License-Identifier: GPL-3.0-only
//! True WGS84 cell areas on geographic grids, for `--geodesic-area`.
//!
//! C++ TauDEM has no such mode. Its AreaDinf adds one cell width per cell and
//! its StreamNet gives every cell the area of the grid's middle row. Both are
//! exact for square projected cells only. See `docs/upstream-behavior.md`.

use terrio::crs::SpatialRef;

use crate::cog::{angular_unit_is_degree, linear_unit_metres};
use crate::streamnet::geographic_length;
use crate::{Grid, dinf::PI};

/// Whether cell sizes come from [`row_cells`]: true for a geographic CRS in
/// degrees, false for a projected CRS. Any other CRS is an error.
pub fn in_degrees(crs: &SpatialRef) -> Result<bool, String> {
    let wkt = crs.to_wkt().or_else(|| crs.wkt.clone()).unwrap_or_default();
    let refused = crs.is_unknown() || crs.is_geocentric() || crs.is_rotated_pole();
    if !refused && crs.is_geographic() {
        if angular_unit_is_degree(&wkt) {
            return Ok(true);
        }
        return Err("the geographic CRS is not in degrees".into());
    }
    let projected = linear_unit_metres(&wkt).is_some() || crs.projection_params().is_some();
    if !refused && projected {
        return Ok(false);
    }
    Err("a geographic or projected CRS is required".into())
}

/// Cell width and height in metres of each row, at the latitude of the row's
/// centre. The grid is in degrees, north-up and between the poles.
///
/// The product is the cell's area on the WGS84 ellipsoid. The error of taking
/// it at the centre is below 2e-5 for cells of 1 degree and falls with the
/// square of the cell size. TauDEM's own row sizes are those of one row
/// further south.
pub fn row_cells(transform: [f64; 6], height: usize) -> Result<Vec<(f64, f64)>, String> {
    /// Degrees a grid's edge may pass a pole by rounding of its transform.
    const ROUNDING: f64 = 1.0e-9;
    let [_, dx, skew_x, top, skew_y, dy] = transform;
    if transform.iter().any(|v| !v.is_finite()) {
        return Err("the geotransform is not finite".into());
    }
    if skew_x != 0.0 || skew_y != 0.0 || dx <= 0.0 || dy >= 0.0 {
        return Err("true cell areas need a north-up grid without rotation".into());
    }
    let bottom = top + height as f64 * dy;
    if top > 90.0 + ROUNDING || bottom < -90.0 - ROUNDING {
        return Err(format!(
            "the grid covers latitudes {bottom} to {top}, past a pole"
        ));
    }
    (0..height)
        .map(|row| {
            let latitude = top + (row as f64 + 0.5) * dy;
            if latitude.abs() < 90.0 {
                Ok(geographic_length(dx, -dy, latitude))
            } else {
                Err(format!("row {row} is at latitude {latitude}, past a pole"))
            }
        })
        .collect()
}

/// Contributing area in square metres divided by the cell's width across the
/// flow: its east-west size for flow to the north or south, its north-south
/// size for flow to the east or west, and the ellipse through both between
/// them. On square cells this is the cell width, as in TauDEM. A cell without
/// a flow direction uses its east-west size.
pub(crate) fn specific_area(area: f64, angle: f32, (dx, dy): (f64, f64)) -> f32 {
    let angle = f64::from(angle);
    let width = if (0.0..=2.0 * PI + 1.0e-6).contains(&angle) {
        (dx * angle.sin()).hypot(dy * angle.cos())
    } else {
        dx
    };
    (area / width) as f32
}

/// The cells and the area draining through each cell along D8 directions, the
/// cell included, as AreaD8 without edge checking counts them. `cells` has one
/// width and height per row. Cells without a code 0-8 and cells on a cycle
/// have no meaningful value.
pub fn upstream_d8(grid: Grid, direction: &[u8], cells: &[(f64, f64)]) -> (Vec<u32>, Vec<f64>) {
    assert_eq!(direction.len(), grid.cells());
    assert_eq!(cells.len(), grid.height());
    let width = grid.width();
    let downstream = |i: usize| match direction[i] {
        k @ 1..=8 => grid
            .neighbor(i, i % width, k.into())
            .filter(|&j| direction[j] <= 8),
        _ => None,
    };
    const VISITED: u8 = u8::MAX;
    let mut waiting = vec![0u8; grid.cells()];
    for i in 0..grid.cells() {
        if let Some(j) = downstream(i) {
            waiting[j] += 1;
        }
    }
    let mut count = vec![1u32; grid.cells()];
    let mut area: Vec<f64> = cells
        .iter()
        .flat_map(|&(dx, dy)| std::iter::repeat_n(dx * dy, width))
        .collect();
    for start in 0..grid.cells() {
        let mut i = start;
        // Follow the path until a cell that still waits for another inflow.
        while waiting[i] == 0 {
            waiting[i] = VISITED;
            let Some(j) = downstream(i) else { break };
            count[j] += count[i];
            area[j] += area[i];
            waiting[j] -= 1;
            i = j;
        }
    }
    (count, area)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Area of one cell from the closed form for a zone of the ellipsoid.
    fn zone(dlon: f64, south: f64, north: f64) -> f64 {
        let (a, b) = (6_378_137.0f64, 6_356_752.314_245_179f64);
        let e = (1.0 - (b / a).powi(2)).sqrt();
        let q = |latitude: f64| {
            let s = latitude.to_radians().sin();
            s / (1.0 - (e * s).powi(2)) + (e * s).atanh() / e
        };
        dlon.to_radians() * b * b / 2.0 * (q(north) - q(south))
    }

    #[test]
    fn row_areas_match_the_closed_form() {
        for (size, limit) in [(1.0, 2.0e-5), (0.1, 2.0e-7), (0.01, 1.0e-8)] {
            let height = (170.0 / size) as usize;
            let cells = row_cells([10.0, size, 0.0, 85.0, 0.0, -size], height).unwrap();
            for (row, (dx, dy)) in cells.into_iter().enumerate() {
                let north = 85.0 - row as f64 * size;
                let exact = zone(size, north - size, north);
                let error = dx * dy / exact - 1.0;
                assert!(error.abs() < limit, "{size} {north}: {error}");
            }
        }
    }

    #[test]
    fn cells_at_the_poles_are_accurate() {
        for (top, size) in [(90.0, 0.01), (-89.9, 0.01)] {
            let cells = row_cells([0.0, size, 0.0, top, 0.0, -size], 10).unwrap();
            for (row, (dx, dy)) in cells.into_iter().enumerate() {
                let north = top - row as f64 * size;
                let error = dx * dy / zone(size, north - size, north) - 1.0;
                assert!(error.abs() < 1.0e-6, "{north}: {error}");
            }
        }
    }

    #[test]
    fn only_degrees_and_projections_are_accepted() {
        let epsg = |code| SpatialRef::from_epsg(code).unwrap();
        for code in [4326, 4269, 4979] {
            assert_eq!(in_degrees(&epsg(code)), Ok(true), "{code}");
        }
        for code in [32615, 2277, 3857, 5070] {
            assert_eq!(in_degrees(&epsg(code)), Ok(false), "{code}");
        }
        // NTF (Paris) in grads, and WGS 84 geocentric.
        for code in [4807, 4978] {
            assert!(in_degrees(&epsg(code)).is_err(), "{code}");
        }
        let geographic = |meridian: &str, unit: &str| {
            let sphere = r#"DATUM["WGS_1984",SPHEROID["WGS 84",6378137,298.257223563]]"#;
            let wkt = format!(
                r#"GEOGCS["test",{sphere},PRIMEM["Greenwich",0{meridian}],UNIT["angle",{unit}]]"#
            );
            in_degrees(&SpatialRef::from_wkt(&wkt))
        };
        let degree = r#",UNIT["degree",0.0174532925199433]"#;
        assert_eq!(geographic("", "0.0174532925199433"), Ok(true));
        assert_eq!(geographic("", "1.74532925199433e-02"), Ok(true));
        assert!(geographic(degree, "0.015707963267949").is_err());
        for wkt in [
            r#"VERT_CS["height",VERT_DATUM["mean sea level",2005],UNIT["metre",1]]"#,
            r#"VERTCRS["h",VDATUM["msl"],CS[vertical,1],AXIS["up",up],LENGTHUNIT["metre",1]]"#,
            r#"LOCAL_CS["site",LOCAL_DATUM["site",0],UNIT["metre",1]]"#,
            r#"ENGCRS["site",EDATUM["site"],CS[Cartesian,2],AXIS["x",east],AXIS["y",north],LENGTHUNIT["metre",1]]"#,
            r#"SOMETHING["else"]"#,
            "not WKT",
        ] {
            assert!(in_degrees(&SpatialRef::from_wkt(wkt)).is_err(), "{wkt}");
        }
        let rotated =
            "+proj=ob_tran +o_proj=longlat +o_lat_p=39.25 +lon_0=18 +to_meter=0.0174532925199433";
        let rotated = SpatialRef::from_proj4(rotated).unwrap();
        assert!(rotated.is_rotated_pole());
        assert!(in_degrees(&rotated).is_err());
        assert!(in_degrees(&SpatialRef::default()).is_err());
    }

    #[test]
    fn wkt2_units_come_from_the_axes() {
        // `unit` is on both axes; the prime meridian is always in degrees.
        let geographic = |unit: &str| {
            format!(
                r#"GEOGCRS["test",DATUM["test",ELLIPSOID["WGS 84",6378137,298.257223563,LENGTHUNIT["metre",1]]],PRIMEM["Paris",2.33722917,ANGLEUNIT["degree",0.0174532925199433]],CS[ellipsoidal,2],AXIS["latitude",north,ORDER[1],ANGLEUNIT[{unit}]],AXIS["longitude",east,ORDER[2],ANGLEUNIT[{unit}]]]"#
            )
        };
        let degrees = geographic(r#""degree",0.0174532925199433"#);
        let grads = geographic(r#""grad",0.015707963267949"#);
        let height = r#"VERTCRS["NAVD88 height",VDATUM["North American Vertical Datum 1988"],CS[vertical,1],AXIS["up",up],LENGTHUNIT["metre",1]]"#;
        let utm = r#"PROJCRS["WGS 84 / UTM zone 15N",BASEGEOGCRS["WGS 84",DATUM["World Geodetic System 1984",ELLIPSOID["WGS 84",6378137,298.257223563,LENGTHUNIT["metre",1]]],PRIMEM["Greenwich",0,ANGLEUNIT["degree",0.0174532925199433]]],CONVERSION["UTM zone 15N",METHOD["Transverse Mercator"],PARAMETER["Latitude of natural origin",0,ANGLEUNIT["degree",0.0174532925199433]],PARAMETER["Longitude of natural origin",-93,ANGLEUNIT["degree",0.0174532925199433]],PARAMETER["Scale factor at natural origin",0.9996,SCALEUNIT["unity",1]],PARAMETER["False easting",500000,LENGTHUNIT["metre",1]],PARAMETER["False northing",0,LENGTHUNIT["metre",1]]],CS[Cartesian,2],AXIS["(E)",east,ORDER[1]],AXIS["(N)",north,ORDER[2]],LENGTHUNIT["metre",1]]"#;
        let compound = |crs: &str| format!(r#"COMPOUNDCRS["both",{crs},{height}]"#);
        let check = |wkt: &str| in_degrees(&SpatialRef::from_wkt(wkt));
        assert_eq!(check(&degrees), Ok(true));
        assert_eq!(check(&compound(&degrees)), Ok(true));
        assert_eq!(check(utm), Ok(false));
        assert_eq!(check(&compound(utm)), Ok(false));
        for wkt in [grads.clone(), compound(&grads)] {
            let error = check(&wkt).unwrap_err();
            assert!(error.contains("not in degrees"), "{error}");
        }
    }

    #[test]
    fn unusable_grids_are_refused() {
        for transform in [
            [0.0, 1.0, 0.1, 45.0, 0.0, -1.0],
            [0.0, 1.0, 0.0, 45.0, 0.0, 1.0],
            [0.0, 1.0, 0.0, 91.0, 0.0, -1.0],
            // The first row's centre is at 89.9, its top past the pole.
            [0.0, 1.0, 0.0, 90.4, 0.0, -1.0],
            [0.0, 1.0, 0.0, -87.4, 0.0, -1.0],
            [0.0, 1.0, 0.0, f64::NAN, 0.0, -1.0],
            [0.0, f64::INFINITY, 0.0, 45.0, 0.0, -1.0],
            [0.0, 1.0, 0.0, 45.0, 0.0, f64::NEG_INFINITY],
            [0.0, 1.0, 0.0, f64::NEG_INFINITY, 0.0, -1.0],
            [f64::INFINITY, 1.0, 0.0, 45.0, 0.0, -1.0],
            [0.0, 1.0, f64::NAN, 45.0, 0.0, -1.0],
        ] {
            assert!(row_cells(transform, 3).is_err(), "{transform:?}");
        }
        assert!(row_cells([0.0, 1.0, 0.0, 90.0, 0.0, -1.0], 180).is_ok());
        let third = 1.0 / 3.0;
        assert!(row_cells([0.0, third, 0.0, 90.0 + 1.0e-12, 0.0, -third], 540).is_ok());
    }

    #[test]
    fn width_across_the_flow() {
        let cell = (3.0, 4.0);
        for (quarter, width) in [(0.0, 4.0), (1.0, 3.0), (2.0, 4.0), (3.0, 3.0), (4.0, 4.0)] {
            let angle = (quarter * PI / 2.0) as f32;
            assert_eq!(specific_area(12.0, angle, cell), (12.0 / width) as f32);
        }
        assert_eq!(specific_area(12.0, -1.0, cell), 4.0);
        for step in 0..=628 {
            assert_eq!(specific_area(50.0, step as f32 * 0.01, (5.0, 5.0)), 10.0);
        }
    }
}
