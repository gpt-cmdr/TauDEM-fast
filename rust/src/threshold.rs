// SPDX-License-Identifier: GPL-3.0-only

pub const STREAM_NODATA: i16 = i16::MIN;

/// Converts specific catchment area to TauDEM's Int16 stream raster.
/// The mask's raw samples are compared with zero, including its nodata value.
pub fn threshold(areas: &[f32], nodata: f32, cutoff: f32, mask: Option<&[f32]>, out: &mut [i16]) {
    assert_eq!(areas.len(), out.len());
    let classify = |area: f32, included: bool| {
        if (area - nodata).abs() < 1.0e-5 {
            STREAM_NODATA
        } else {
            i16::from(area >= cutoff && included)
        }
    };
    if let Some(mask) = mask {
        assert_eq!(areas.len(), mask.len());
        for ((cell, &area), &mask) in out.iter_mut().zip(areas).zip(mask) {
            *cell = classify(area, mask >= 0.0);
        }
    } else {
        for (cell, &area) in out.iter_mut().zip(areas) {
            *cell = classify(area, true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cutoff_and_nodata_match_taudem_float_comparisons() {
        let cutoff: f32 = "1.0000000000000002".parse().unwrap();
        let areas = [
            1.0,
            0.99,
            2.0,
            2.0,
            2.0,
            -1.0,
            -0.999999,
            f32::NAN,
            f32::INFINITY,
        ];
        let mask = [0.0, 1.0, -1.0, f32::NAN, 9999.0, -1.0, 0.0, 1.0, 1.0];
        let mut out = [0; 9];
        threshold(&areas, -1.0, cutoff, Some(&mask), &mut out);
        assert_eq!(out, [1, 0, 0, 0, 1, STREAM_NODATA, STREAM_NODATA, 0, 1]);
        threshold(&areas, -1.0, cutoff, None, &mut out);
        assert_eq!(out, [1, 0, 1, 1, 1, STREAM_NODATA, STREAM_NODATA, 0, 1]);
    }
}
