// SPDX-License-Identifier: GPL-3.0-only
//! Exact flat-routing levels in the 4-byte cells of an elevation grid.
//!
//! TauDEM's later flat passes use the combined increment levels of the pass
//! before as elevations. Converting a level with `level as f32` merges
//! neighboring levels above 2^24, and merged levels route cells in circles.
//! [`encode`] instead counts representable `f32` values up from the smallest
//! normal one, so `==`, `<` and `>` on encoded values are exactly those on the
//! levels, in the same buffers and at the same speed. Arithmetic on them is
//! meaningless: use [`Heights::value`] where a height is needed.

const BASE: u32 = f32::MIN_POSITIVE.to_bits();

/// The highest level [`encode`] can hold: 2,130,706,431.
pub(crate) const MAX_LEVEL: i64 = (f32::MAX.to_bits() - BASE) as i64;

/// An `f32` that orders as `level` does.
///
/// # Panics
///
/// If `level` is negative or above [`MAX_LEVEL`]. A wrong surface would route
/// cells in circles without any other sign.
#[inline]
pub(crate) fn encode(level: i64) -> f32 {
    assert!(
        (0..=MAX_LEVEL).contains(&level),
        "flat increment level {level} exceeds the supported {MAX_LEVEL}"
    );
    f32::from_bits(BASE + level as u32)
}

/// What the cells of a flat pass's surface hold.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Heights {
    /// The filled elevations, in the first pass.
    Elevations,
    /// [`encode`]d levels, in every later pass.
    Levels,
}

impl Heights {
    /// The height a cell stands for, exactly.
    #[inline]
    pub(crate) fn value(self, z: f32) -> f64 {
        match self {
            Heights::Elevations => f64::from(z),
            Heights::Levels => f64::from(z.to_bits().wrapping_sub(BASE)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_keep_their_order_and_value() {
        let near = |l: i64| [l - 1, l, l + 1];
        let levels: Vec<i64> = [1, 1 << 16, 1 << 24, (1 << 24) + 4, 1 << 30]
            .into_iter()
            .flat_map(near)
            .chain([MAX_LEVEL - 1, MAX_LEVEL])
            .collect();
        for &a in &levels {
            assert_eq!(Heights::Levels.value(encode(a)), a as f64);
            assert!(encode(a).is_normal());
            for &b in &levels {
                assert_eq!(
                    encode(a).partial_cmp(&encode(b)),
                    Some(a.cmp(&b)),
                    "{a} {b}"
                );
            }
        }
    }

    #[test]
    #[should_panic(expected = "exceeds the supported")]
    fn a_level_beyond_the_range_is_refused() {
        encode(MAX_LEVEL + 1);
    }
}
