// SPDX-License-Identifier: GPL-3.0-only
//! A caller of the library as written for taudem-fast 0.1.0 to 0.1.2. It must
//! compile and get the same numbers from every later 0.1 release.
#![allow(deprecated)]

use taudem_fast::cog::cell_area_sqft;
use taudem_fast::tiling::{Error, Result};
use terrio::crs::SpatialRef;

fn cell_area(geo_transform: [f64; 6], epsg: u32) -> Result<f64> {
    cell_area_sqft(geo_transform, &SpatialRef::from_epsg(epsg).unwrap())
}

#[test]
fn the_two_argument_cell_area_is_the_area_on_the_map() {
    let north_up = |cell: f64| [0.0, cell, 0.0, 4_163_881.144, 0.0, -cell];
    for (epsg, cell, expected) in [
        (32616, 10.0, 1_076.391_041_670_972),
        // The same square on the map. At 35 N it covers 0.67 times as much ground.
        (3857, 10.0, 1_076.391_041_670_972),
        // US survey feet.
        (2285, 100.0, 10_000.040_000_120_003),
    ] {
        assert_eq!(cell_area(north_up(cell), epsg).unwrap(), expected, "{epsg}");
    }
    let square = "square north-up grid required";
    for (geo_transform, epsg, reason) in [
        (
            north_up(0.001),
            4326,
            "projected CRS with a linear unit required",
        ),
        ([0.0, 10.0, 0.0, 0.0, 0.0, -20.0], 32616, square),
        ([0.0, 8.0, 6.0, 0.0, 6.0, -8.0], 32616, square),
    ] {
        let error = cell_area(geo_transform, epsg).unwrap_err();
        assert!(matches!(error, Error::Invalid(_)), "{error:?}");
        assert_eq!(
            error.to_string(),
            format!("CRS_OR_UNITS_UNVERIFIED: {reason}")
        );
    }
}
