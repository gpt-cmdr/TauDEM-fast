// SPDX-License-Identifier: GPL-3.0-only
//! Whether planar areas in a projected CRS are areas on the ground.
//!
//! `|dx * dy|` times the CRS unit squared is a cell's area only where the
//! projection preserves area. An equal-area CRS does so everywhere, and State
//! Plane and UTM zones do to within 0.7% in their areas of use, but Web
//! Mercator gives 2.2 times the area at 47.6 degrees north. The projection's
//! name does not settle the question: a Mercator whose latitude of true scale is
//! at the site is accurate there, and a State Plane zone far outside its state
//! is not. So the ratio is measured. ras-commander applies the same rule.

use std::fmt;

use terrio::crs::{SpatialRef, Transformer};

use crate::cog::linear_unit_metres;

/// The largest accepted difference of planar from ground area, relative.
pub const TOLERANCE: f64 = 0.02;

/// Half-width of the central differences, in metres. The ratio is the same to
/// 1e-8 for 1 m to 1 km.
const STEP_METRES: f64 = 100.0;

/// Why planar areas on a grid cannot be taken as ground areas.
#[derive(Clone, Debug, PartialEq)]
pub enum NotAreaTrue {
    /// The CRS or the grid does not allow the check: the reason.
    Unverified(String),
    /// Planar area in the CRS, `unit` metres per unit, is `low` to `high` times
    /// ground area on the grid.
    Distorted {
        crs: String,
        unit: f64,
        low: f64,
        high: f64,
    },
}

impl NotAreaTrue {
    /// The reason without the error code.
    pub fn reason(&self) -> String {
        match self {
            Self::Unverified(reason) => reason.clone(),
            Self::Distorted { crs, low, high, .. } => format!(
                "'{crs}' does not preserve area here: planar area is {low:.4} to {high:.4} \
                 times ground area (limit: within {}% of 1); use a State Plane, UTM or \
                 equal-area CRS",
                100.0 * TOLERANCE
            ),
        }
    }
}

impl fmt::Display for NotAreaTrue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "CRS_OR_UNITS_UNVERIFIED: {}", self.reason())
    }
}

impl std::error::Error for NotAreaTrue {}

/// The metres per unit of a grid's CRS, if planar area is ground area within
/// [`TOLERANCE`] at the grid's corners, edge midpoints and centre.
///
/// `transform` is GDAL's geotransform and `size` the width and height in cells.
/// Ground area is that on the CRS's own ellipsoid. A CRS that is missing, not
/// projected or without a linear unit is refused, and so is one whose
/// projection has no ground position for a point of the grid.
pub fn require_area_true(
    transform: [f64; 6],
    size: (usize, usize),
    crs: &SpatialRef,
) -> Result<f64, NotAreaTrue> {
    let wkt = crs.to_wkt().or_else(|| crs.wkt.clone()).unwrap_or_default();
    let unit = linear_unit_metres(&wkt)
        .filter(|unit| unit.is_finite() && *unit > 0.0)
        .ok_or_else(|| {
            NotAreaTrue::Unverified("projected CRS with a linear unit required".into())
        })?;
    let name = crs.name().unwrap_or_else(|| crs.label());
    let scales = areal_scales(transform, size, crs, unit).map_err(|error| {
        NotAreaTrue::Unverified(format!("areas in '{name}' cannot be checked: {error}"))
    })?;
    if !scales.iter().all(|scale| scale.is_finite()) {
        return Err(NotAreaTrue::Unverified(format!(
            "'{name}' is not defined over this extent, so its areas cannot be checked; \
             check that the CRS belongs to these coordinates"
        )));
    }
    let low = scales.iter().copied().fold(f64::INFINITY, f64::min);
    let high = scales.iter().copied().fold(0.0, f64::max);
    if 1.0 - low > TOLERANCE || high - 1.0 > TOLERANCE {
        return Err(NotAreaTrue::Distorted {
            crs: name,
            unit,
            low,
            high,
        });
    }
    Ok(unit)
}

/// Planar over ground area at the nine points. The ground area of a small
/// square of the plane is the cross product of the derivatives of its
/// earth-centred position, so poles, the antimeridian and prime meridians need
/// no special case. Where the projection is not defined the ratio is not finite.
fn areal_scales(
    transform: [f64; 6],
    (width, height): (usize, usize),
    crs: &SpatialRef,
    unit: f64,
) -> Result<Vec<f64>, String> {
    let ellipsoid = crs
        .projection_params()
        .ok_or("its projection cannot be read")?;
    let (a, b) = (ellipsoid.a, ellipsoid.b);
    let eccentricity2 = 1.0 - (b / a).powi(2);
    // A geographic CRS on the same ellipsoid: in degrees, and no datum shift.
    let inverse = SpatialRef::from_proj4(&format!("+proj=longlat +a={a} +b={b} +no_defs"))
        .and_then(|geographic| Transformer::new(crs, &geographic))
        .map_err(|error| error.to_string())?;
    let position = |x: f64, y: f64| -> [f64; 3] {
        let (lon, lat) = inverse.transform(x, y).unwrap_or((f64::NAN, f64::NAN));
        let ((sin_lon, cos_lon), (sin_lat, cos_lat)) =
            (lon.to_radians().sin_cos(), lat.to_radians().sin_cos());
        let normal = a / (1.0 - eccentricity2 * sin_lat * sin_lat).sqrt();
        [
            normal * cos_lat * cos_lon,
            normal * cos_lat * sin_lon,
            normal * (1.0 - eccentricity2) * sin_lat,
        ]
    };
    let step = STEP_METRES / unit;
    let slope = |ahead: [f64; 3], behind: [f64; 3]| -> [f64; 3] {
        std::array::from_fn(|i| (ahead[i] - behind[i]) / (2.0 * step))
    };
    let [x0, dx, skew_x, y0, skew_y, dy] = transform;
    let ends_and_middle = |cells: usize| [0.0, cells as f64 / 2.0, cells as f64];
    let points = ends_and_middle(height)
        .into_iter()
        .flat_map(|row| ends_and_middle(width).map(|col| (col, row)));
    Ok(points
        .map(|(col, row)| {
            let x = x0 + dx * col + skew_x * row;
            let y = y0 + skew_y * col + dy * row;
            let [ex, ey, ez] = slope(position(x + step, y), position(x - step, y));
            let [nx, ny, nz] = slope(position(x, y + step), position(x, y - step));
            let ground = (ey * nz - ez * ny)
                .hypot(ez * nx - ex * nz)
                .hypot(ex * ny - ey * nx);
            unit * unit / ground
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALBERS_FEET: &str = "+proj=aea +lat_0=23 +lon_0=-96 +lat_1=29.5 +lat_2=45.5 \
                               +datum=NAD83 +units=us-ft +no_defs";
    const TRUE_SCALE_MERCATOR: &str = "+proj=merc +lat_ts=47.6 +datum=WGS84 +units=m +no_defs";
    const US_FOOT: f64 = crate::cog::US_SURVEY_FOOT_METRES;

    /// 100 x 100 cells on 10,000 CRS units, with the lower left corner given.
    fn grid(west: f64, south: f64) -> ([f64; 6], (usize, usize)) {
        let transform = [west, 100.0, 0.0, south + 10_000.0, 0.0, -100.0];
        (transform, (100, 100))
    }

    fn check(crs: &str, west: f64, south: f64) -> Result<f64, NotAreaTrue> {
        let (transform, size) = grid(west, south);
        require_area_true(transform, size, &SpatialRef::parse(crs).unwrap())
    }

    /// The smallest and largest ratio on the grid.
    fn range(crs: &str, unit: f64, west: f64, south: f64) -> (f64, f64) {
        let (transform, size) = grid(west, south);
        let crs = SpatialRef::parse(crs).unwrap();
        let scales = areal_scales(transform, size, &crs, unit).unwrap();
        assert_eq!(scales.len(), 9);
        let smallest = scales.iter().copied().fold(f64::INFINITY, f64::min);
        (smallest, scales.into_iter().fold(0.0, f64::max))
    }

    /// The rows of ras-commander's `tests/test_areal_scale.py`: a CRS, its
    /// metres per unit, a corner near a real site and the range of the ratio
    /// there from PROJ 9.8.1.
    #[rustfmt::skip]
    const ROWS: [(&str, f64, f64, f64, f64, f64); 20] = [
        ("EPSG:26910", 1.0, 553_000.0, 5_272_000.0, 0.999269169, 0.999297670),
        ("EPSG:32615", 1.0, 500_000.0, 4_539_000.0, 0.999200160, 0.999202621),
        ("EPSG:2285", US_FOOT, 1_279_000.0, 222_000.0, 0.999957435, 0.999965954),
        ("EPSG:2278", US_FOOT, 3_110_000.0, 13_856_000.0, 0.999791932, 0.999800169),
        ("EPSG:2223", 0.3048, 675_000.0, 873_000.0, 0.999800525, 0.999801441),
        ("EPSG:2285+5703", US_FOOT, 1_279_000.0, 222_000.0, 0.999957435, 0.999965954),
        ("EPSG:5070", 1.0, -2_800_000.0, 5_300_000.0, 1.0, 1.0),
        (ALBERS_FEET, US_FOOT, -6_450_000.0, 9_868_000.0, 1.0, 1.0),
        ("EPSG:3035", 1.0, 3_761_000.0, 2_889_000.0, 1.0, 1.0),
        ("EPSG:2154", 1.0, 652_000.0, 6_861_000.0, 0.999771641, 0.999905282),
        // Its geographic CRS counts grads from Paris.
        ("EPSG:27572", 1.0, 601_000.0, 2_428_000.0, 1.001049021, 1.001166029),
        // A Mercator is right where its scale is true.
        (TRUE_SCALE_MERCATOR, 1.0, -9_197_000.0, 4_059_000.0, 0.999898286, 1.003333903),
        // Refused from here on: Seattle, Fairbanks and Panama in Web Mercator.
        ("EPSG:3857", 1.0, -13_614_000.0, 6_041_000.0, 2.198237123, 2.203304746),
        ("EPSG:3857", 1.0, -16_442_000.0, 9_556_000.0, 5.492731007, 5.508301950),
        ("EPSG:3857", 1.0, -8_850_000.0, 1_006_000.0, 1.031655039, 1.032157044),
        ("EPSG:3857+5703", 1.0, -13_614_000.0, 6_041_000.0, 2.198237123, 2.203304746),
        ("EPSG:3395", 1.0, -13_614_000.0, 6_009_000.0, 2.191304080, 2.196386569),
        ("EPSG:4087", 1.0, -13_614_000.0, 5_274_000.0, 1.480316708, 1.482860017),
        ("EPSG:3413", 1.0, 0.0, -4_806_000.0, 1.242967268, 1.244321038),
        // UTM two zones away.
        ("EPSG:32615", 1.0, -662_000.0, 3_380_000.0, 1.032289091, 1.032873107),
    ];
    const ACCEPTED: usize = 12;

    #[test]
    fn ratios_match_proj() {
        for (crs, unit, west, south, low, high) in ROWS {
            let (least, most) = range(crs, unit, west, south);
            assert!((least / low - 1.0).abs() < 1e-6, "{crs}: {least} {low}");
            assert!((most / high - 1.0).abs() < 1e-6, "{crs}: {most} {high}");
        }
    }

    #[test]
    fn accepts_a_crs_that_preserves_area_at_the_site() {
        for (crs, unit, west, south, ..) in &ROWS[..ACCEPTED] {
            assert_eq!(check(crs, *west, *south), Ok(*unit), "{crs}");
        }
    }

    #[test]
    fn refuses_a_crs_that_distorts_area_at_the_site() {
        for (crs, _, west, south, ..) in &ROWS[ACCEPTED..] {
            let result = check(crs, *west, *south);
            assert!(
                matches!(result, Err(NotAreaTrue::Distorted { .. })),
                "{crs}: {result:?}"
            );
        }
    }

    /// Web Mercator is right at the equator and 11% wrong 18 degrees from it.
    #[test]
    fn checks_the_edges_and_not_only_the_centre() {
        let web_mercator = SpatialRef::from_epsg(3857).unwrap();
        let check = |transform| require_area_true(transform, (100, 100), &web_mercator);
        let square = |half: f64| [-half, half / 50.0, 0.0, half, 0.0, -half / 50.0];
        assert_eq!(check(square(1_000.0)), Ok(1.0));
        let Err(NotAreaTrue::Distorted { low, high, .. }) = check(square(2_037_548.0)) else {
            panic!("accepted");
        };
        assert!((1.0066..1.0069).contains(&low), "{low}");
        assert!((1.105..1.115).contains(&high), "{high}");
        // The rotation terms of the geotransform move the corners too.
        assert!(check([0.0, 10.0, 0.0, 0.0, 2.0e4, -10.0]).is_err());
    }

    /// Grids 10 m inside and outside 2%, on both sides of 1. Areas are too large
    /// in Web Mercator, here 6.6 degrees from the equator, and too small in a
    /// polar stereographic CRS nearer the pole than its latitude of true scale.
    /// The positions and ratios are from PROJ 9.8.1.
    #[test]
    fn the_limit_is_two_percent_above_and_below() {
        let small = |epsg, y: f64| {
            let crs = SpatialRef::from_epsg(epsg).unwrap();
            require_area_true([-1.0, 1.0, 0.0, y + 1.0, 0.0, -1.0], (2, 2), &crs)
        };
        assert_eq!(small(3857, 735_317.0), Ok(1.0));
        assert_eq!(small(3413, -1_786_420.1), Ok(1.0));
        for (result, least, most) in [
            (small(3857, 735_337.0), 1.020_000_36, 1.020_000_36),
            (small(3413, -1_786_400.1), 0.979_999_55, 0.979_999_55),
            // A square of 10 km at 80 N.
            (
                check("EPSG:3413", 0.0, -1_090_000.0),
                0.954_920_35,
                0.955_188_58,
            ),
        ] {
            let Err(NotAreaTrue::Distorted { low, high, .. }) = result else {
                panic!("accepted {least} to {most}");
            };
            assert!((low - least).abs() < 1e-6, "{low} {least}");
            assert!((high - most).abs() < 1e-6, "{high} {most}");
        }
    }

    #[test]
    fn refuses_a_crs_without_a_plane() {
        let site = r#"ENGCRS["site",EDATUM["site"],CS[Cartesian,2],AXIS["x",east],AXIS["y",north],LENGTHUNIT["metre",1]]"#;
        let (transform, size) = grid(0.0, 0.0);
        for crs in [
            SpatialRef::default(),
            SpatialRef::from_wkt("not a CRS"),
            SpatialRef::from_wkt(r#"LOCAL_CS["plant grid",UNIT["metre",1]]"#),
            SpatialRef::from_wkt(site),
            SpatialRef::from_epsg(4326).unwrap(),
            SpatialRef::parse("EPSG:4269+5703").unwrap(),
            SpatialRef::from_epsg(4978).unwrap(),
            SpatialRef::from_epsg(5703).unwrap(),
        ] {
            let error = require_area_true(transform, size, &crs).unwrap_err();
            assert_eq!(
                error.to_string(),
                "CRS_OR_UNITS_UNVERIFIED: projected CRS with a linear unit required",
                "{crs}"
            );
        }
    }

    #[test]
    fn refuses_coordinates_outside_the_projection() {
        for west in [4.0e7, f64::NAN] {
            let error = check("EPSG:32615", west, 4.0e7).unwrap_err().to_string();
            assert!(error.contains("not defined over this extent"), "{error}");
        }
    }

    #[test]
    fn the_error_names_the_crs_and_the_remedy() {
        let error = check("EPSG:3857", -13_614_000.0, 6_041_000.0).unwrap_err();
        assert_eq!(
            error.to_string(),
            "CRS_OR_UNITS_UNVERIFIED: 'WGS 84 / Pseudo-Mercator' does not preserve area here: \
             planar area is 2.1982 to 2.2033 times ground area (limit: within 2% of 1); use a \
             State Plane, UTM or equal-area CRS"
        );
    }
}
