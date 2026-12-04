// SPDX-License-Identifier: GPL-3.0-only

//! `printf("%.*f")` as the pre-UCRT Microsoft C runtime (MSVCR120) prints it.
//!
//! TauDEM 5.3.7 on Windows writes StreamNet's DBF through GDAL 2.1
//! (`gdal201.dll`), which links MSVCR120. That runtime does not round the
//! exact binary value. `_fltout2` first asks `$I10_OUTPUT` for 17 significant
//! digits, computed in the CRT's 12-byte extended format: it scales the value
//! into [0.1, 1) with a table of powers of ten and a truncated 96-bit multiply,
//! reads 18 digits from the scaled fraction and rounds on the 18th. `_fptostr`
//! then rounds that digit string half up at the requested decimal place.
//!
//! So a double just below a decimal tie, such as 3.388916015625 / 30 =
//! 0.11296386718749999722..., prints as 0.112963867188 where a correctly
//! rounded `printf` prints 0.112963867187. Values exactly halfway between two
//! 17-digit decimals round either way, depending on the scaling error, so
//! this module reproduces the CRT's arithmetic step by step instead of
//! approximating it. `bench/msvcr120_fixture.py` checks it against the DLL.

/// Significant digits `_fltout2` requests for a double.
const DIGITS: usize = 17;

/// MSVCR120's `_pow10pos`: 10^1..7, 10^8..56, 10^64..448, 10^512..3584 and
/// 10^4096 as 12-byte `_LDBL12` values (five little-endian mantissa words,
/// then the exponent word), copied from the CRT's tables.
const POW10_POS: [[u16; 6]; 29] = [
    [0x0000, 0x0000, 0x0000, 0x0000, 0xa000, 0x4002],
    [0x0000, 0x0000, 0x0000, 0x0000, 0xc800, 0x4005],
    [0x0000, 0x0000, 0x0000, 0x0000, 0xfa00, 0x4008],
    [0x0000, 0x0000, 0x0000, 0x0000, 0x9c40, 0x400c],
    [0x0000, 0x0000, 0x0000, 0x0000, 0xc350, 0x400f],
    [0x0000, 0x0000, 0x0000, 0x0000, 0xf424, 0x4012],
    [0x0000, 0x0000, 0x0000, 0x8000, 0x9896, 0x4016],
    [0x0000, 0x0000, 0x0000, 0x2000, 0xbebc, 0x4019],
    [0x0000, 0x0000, 0x0400, 0xc9bf, 0x8e1b, 0x4034],
    [0x0000, 0xa100, 0xcced, 0x1bce, 0xd3c2, 0x404e],
    [0xf020, 0xb59e, 0x2b70, 0xada8, 0x9dc5, 0x4069],
    [0x5dd0, 0x25fd, 0x1ae5, 0x4f8e, 0xeb19, 0x4083],
    [0x9671, 0x95d7, 0x0e43, 0x8d05, 0xaf29, 0x409e],
    [0xbff9, 0x44a0, 0x81ed, 0x8f12, 0x8281, 0x40b9],
    [0x3cbf, 0xa6d5, 0xffcf, 0x1f49, 0xc278, 0x40d3],
    [0xc66f, 0x8ce0, 0x80e9, 0x47c9, 0x93ba, 0x41a8],
    [0x85bc, 0x556b, 0x3927, 0xf78d, 0xe070, 0x427c],
    [0xddbc, 0xde8e, 0x9df9, 0xebfb, 0xaa7e, 0x4351],
    [0xe6a1, 0xe376, 0xf2cc, 0x2f29, 0x8184, 0x4426],
    [0x1028, 0xaa17, 0xaef8, 0xe310, 0xc4c5, 0x44fa],
    [0xa7eb, 0xf3d4, 0xebf7, 0x4ae1, 0x957a, 0x45cf],
    [0xcc65, 0x91c7, 0xa60e, 0xa0ae, 0xe319, 0x46a3],
    [0x650d, 0x0c17, 0x8175, 0x7586, 0xc976, 0x4d48],
    [0x4258, 0xa7e4, 0x3993, 0x353b, 0xb2b8, 0x53ed],
    [0xa74d, 0x5de5, 0xc53d, 0x3b5d, 0x9e8b, 0x5a92],
    [0x5dff, 0xf0a6, 0x20a1, 0x54c0, 0x8ca5, 0x6137],
    [0xfdd1, 0x5a8b, 0xd88b, 0x5d25, 0xf989, 0x67db],
    [0x95aa, 0xf3f8, 0xbf27, 0xc8a2, 0xdd5d, 0x6e80],
    [0xc94c, 0x979b, 0x8a20, 0x5202, 0xc460, 0x7525],
];
/// MSVCR120's `_pow10neg`: the reciprocals of [`POW10_POS`].
const POW10_NEG: [[u16; 6]; 29] = [
    [0xcccd, 0xcccd, 0xcccc, 0xcccc, 0xcccc, 0x3ffb],
    [0x3d71, 0xd70a, 0x70a3, 0x0a3d, 0xa3d7, 0x3ff8],
    [0x645a, 0xdf3b, 0x8d4f, 0x6e97, 0x8312, 0x3ff5],
    [0xd3c3, 0x652c, 0xe219, 0x1758, 0xd1b7, 0x3ff1],
    [0x0fd0, 0x8423, 0x1b47, 0xac47, 0xa7c5, 0x3fee],
    [0xa640, 0x69b6, 0xaf6c, 0xbd05, 0x8637, 0x3feb],
    [0x3d33, 0x42bc, 0xe57a, 0x94d5, 0xd6bf, 0x3fe7],
    [0xfdc2, 0xcefd, 0x8461, 0x7711, 0xabcc, 0x3fe4],
    [0x4c2f, 0xe15b, 0xc44d, 0x94be, 0xe695, 0x3fc9],
    [0xc492, 0x3b53, 0x4475, 0x14cd, 0x9abe, 0x3faf],
    [0x67de, 0x94ba, 0x4539, 0x1ead, 0xcfb1, 0x3f94],
    [0x2324, 0xe2c6, 0xbabc, 0x313b, 0x8b61, 0x3f7a],
    [0x5561, 0xc159, 0xb17e, 0x7c53, 0xbb12, 0x3f5f],
    [0xeed7, 0x8d2f, 0xbe06, 0x8592, 0xfb15, 0x3f44],
    [0x3f24, 0xe9a5, 0xa539, 0xea27, 0xa87f, 0x3f2a],
    [0xac7d, 0xe4a1, 0x64bc, 0x467c, 0xddd0, 0x3e55],
    [0x7b63, 0xcc06, 0x5423, 0x8377, 0x91ff, 0x3d81],
    [0xfa91, 0x193a, 0x637a, 0x4325, 0xc031, 0x3cac],
    [0x8921, 0x38d1, 0x4782, 0xb897, 0xfd00, 0x3bd7],
    [0x88dc, 0x0858, 0xb11b, 0xe3e8, 0xa686, 0x3b03],
    [0x84c6, 0x4245, 0xb607, 0x7599, 0xdb37, 0x3a2e],
    [0x7133, 0xd21c, 0xdb23, 0xee32, 0x9049, 0x395a],
    [0x87a6, 0xc0be, 0xda57, 0x82a5, 0xa2a6, 0x32b5],
    [0x68e2, 0x11b2, 0x52a7, 0x449f, 0xb759, 0x2c10],
    [0x4925, 0x2de4, 0x3436, 0x534f, 0xceae, 0x256b],
    [0x598f, 0xa404, 0xdec0, 0x7dc2, 0xe8fb, 0x1ec6],
    [0xe79e, 0x5a88, 0x9157, 0xbf3c, 0x8350, 0x1822],
    [0x4b4e, 0x6265, 0x83fd, 0xaf8f, 0x9406, 0x117d],
    [0x2de4, 0x9fde, 0xd2ce, 0x04c8, 0xa6dd, 0x0ad8],
];

/// 0.1 truncated to the 12-byte format, as `$I10_OUTPUT` uses it.
const ONE_TENTH: [u16; 6] = [0xcccc, 0xcccc, 0xcccc, 0xcccc, 0xcccc, 0x3ffb];

/// An `_LDBL12`: an 80-bit mantissa in five little-endian words with an
/// explicit leading bit, then the sign and biased exponent word.
type Ld12 = [u16; 6];

fn mantissa(x: &Ld12) -> u128 {
    x[..5]
        .iter()
        .rev()
        .fold(0, |m, &word| (m << 16) | u128::from(word))
}

/// `__ld12mul` for the normal, finite operands `$I10_OUTPUT` produces.
fn ld12mul(x: Ld12, y: &Ld12) -> Ld12 {
    let (exp_x, exp_y) = (x[5] & 0x7fff, y[5] & 0x7fff);
    let sign = (x[5] ^ y[5]) & 0x8000;
    debug_assert!(exp_x != 0 && exp_y != 0 && exp_x < 0x7fff && exp_y < 0x7fff);
    // Only the partial products of weight 2^64 and above are summed, each
    // into a 32-bit slot whose carry bumps one 16-bit word and stops there.
    let mut t = [0u16; 6];
    for i in 0..5 {
        for k in 0..5 - i {
            let product = u32::from(x[i + k]) * u32::from(y[4 - k]);
            let slot = u32::from(t[i]) | (u32::from(t[i + 1]) << 16);
            let (sum, carry) = slot.overflowing_add(product);
            t[i] = sum as u16;
            t[i + 1] = (sum >> 16) as u16;
            if carry {
                t[i + 2] = t[i + 2].wrapping_add(1);
            }
        }
    }
    let mut exponent = i32::from(exp_x) + i32::from(exp_y) - 0x3ffe;
    let mut wide = t
        .iter()
        .rev()
        .fold(0u128, |m, &word| (m << 16) | u128::from(word));
    while exponent > 0 && wide >> 95 == 0 {
        wide <<= 1;
        exponent -= 1;
    }
    debug_assert!(exponent > 0 && exponent < 0x7fff);
    // Round the low 16 bits half to even into the 80-bit result.
    let low = wide & 0x1ffff;
    if wide & 0xffff > 0x8000 || low == 0x18000 {
        wide += 1 << 16;
        if wide >> 96 != 0 {
            wide = 1 << 95;
            exponent += 1;
        }
    }
    let m = wide >> 16;
    [
        m as u16,
        (m >> 16) as u16,
        (m >> 32) as u16,
        (m >> 48) as u16,
        (m >> 64) as u16,
        exponent as u16 | sign,
    ]
}

/// `__multtenpow12(x, power, 1)`.
fn multtenpow(mut x: Ld12, power: i32) -> Ld12 {
    let table = if power < 0 { &POW10_NEG } else { &POW10_POS };
    let mut power = power.unsigned_abs();
    let mut group = 0;
    while power != 0 {
        let last3 = (power & 7) as usize;
        power >>= 3;
        if last3 != 0 {
            let mut y = table[7 * group + last3 - 1];
            if y[0] >= 0x8000 {
                // "Unround" an entry whose extra word was rounded up: the
                // CRT decrements the 32-bit word pair above it, no borrow.
                let low = ((u32::from(y[2]) << 16) | u32::from(y[1])).wrapping_sub(1);
                y[1] = low as u16;
                y[2] = (low >> 16) as u16;
            }
            x = ld12mul(x, &y);
        }
        group += 1;
    }
    x
}

/// `$I10_OUTPUT(value, 17, 0)` for a finite, positive `value`: the rounded
/// significant digits (trailing zeros removed) and `decpt`, with
/// `value ~= 0.digits * 10^decpt`.
fn significant_digits(value: f64) -> (Vec<u8>, i64) {
    debug_assert!(value.is_finite() && value > 0.0);
    // `_CDTOLD`: widen to an 80-bit long double.
    let bits = value.to_bits();
    let biased = (bits >> 52) as i32;
    let fraction = bits & ((1 << 52) - 1);
    let (m, exponent) = if biased == 0 {
        let shift = fraction.leading_zeros();
        (fraction << shift, 0x3fff - 1074 + 63 - shift as i32)
    } else {
        (((1 << 52) | fraction) << 11, biased - 1023 + 0x3fff)
    };
    // A low estimate of log10(value) from the exponent and the top 8 bits.
    let top = (m >> 56) as i32;
    let estimate = ((exponent >> 8) + 2 * top)
        .wrapping_mul(0x4d)
        .wrapping_add(exponent.wrapping_mul(0x4d10))
        .wrapping_add(0xecbced0c_u32 as i32);
    let mut decimal_exponent = i32::from((estimate >> 16) as i16);
    let x: Ld12 = [
        0,
        m as u16,
        (m >> 16) as u16,
        (m >> 32) as u16,
        (m >> 48) as u16,
        exponent as u16,
    ];
    let mut x = multtenpow(x, -decimal_exponent);
    if x[5] >= 0x3fff {
        decimal_exponent += 1;
        x = ld12mul(x, &ONE_TENTH);
    }
    // Read digits from the 88-bit binary fraction, truncating any bits the
    // alignment shift drops, then round half up on the 18th digit.
    let mut fixed = mantissa(&x) << 8;
    let shift = 0x3ffe - i32::from(x[5]);
    if shift > 0 {
        fixed >>= shift & 0xff;
    }
    let mut digits: Vec<u8> = (0..=DIGITS)
        .map(|_| {
            fixed *= 10;
            let digit = (fixed >> 88) as u8;
            fixed &= (1 << 88) - 1;
            digit
        })
        .collect();
    let round = digits.pop().unwrap();
    if round >= 5 {
        match digits.iter().rposition(|&d| d != 9) {
            Some(i) => {
                digits[i] += 1;
                digits[i + 1..].fill(0);
            }
            None => {
                digits.fill(0);
                digits[0] = 1;
                decimal_exponent += 1;
            }
        }
    }
    while digits.last() == Some(&0) {
        digits.pop();
    }
    (digits, i64::from(decimal_exponent))
}

/// MSVCR120's `%.{precision}f` of a finite, non-negative `value`, without a
/// sign or padding.
pub(super) fn fixed(value: f64, precision: usize) -> String {
    let (digits, point) = if value == 0.0 {
        (Vec::new(), 0)
    } else {
        significant_digits(value)
    };
    // `_fptostr`: keep `precision + decpt` digits, zero-padded past the
    // significant ones, and round half up on the first dropped digit. When
    // fewer than zero digits are kept the result is zero.
    let kept = precision as i64 + point;
    let mut scaled = Vec::new();
    if kept >= 0 {
        let kept = kept as usize;
        scaled.push(0); // room for a carry
        scaled.extend((0..kept).map(|i| digits.get(i).copied().unwrap_or(0)));
        if digits.get(kept).is_some_and(|&d| d >= 5) {
            let i = scaled.iter().rposition(|&d| d != 9).unwrap();
            scaled[i] += 1;
            scaled[i + 1..].fill(0);
        }
    }
    let first = scaled.iter().position(|&d| d != 0).unwrap_or(scaled.len());
    let scaled = &scaled[first..];
    let digit = |&d: &u8| char::from(b'0' + d);
    let mut text = String::with_capacity(scaled.len().max(precision + 1) + 1);
    if scaled.len() > precision {
        let (whole, fraction) = scaled.split_at(scaled.len() - precision);
        text.extend(whole.iter().map(digit));
        if precision > 0 {
            text.push('.');
            text.extend(fraction.iter().map(digit));
        }
    } else {
        text.push('0');
        if precision > 0 {
            text.push('.');
            text.extend(std::iter::repeat_n('0', precision - scaled.len()));
            text.extend(scaled.iter().map(digit));
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn significant_digits_match_i10_output() {
        // `$I10_OUTPUT(x, 17, 0)` from C:\Windows\System32\msvcr120.dll.
        for (value, digits, point) in [
            (0.1, "10000000000000001", 0),
            (0.5, "5", 0),
            (1e300, "10000000000000001", 301),
            (3.388916015625 / 30.0, "11296386718750000", 0),
            // Exact 17-digit ties go either way with the scaling error.
            // 703638724854202.375 exactly.
            (f64::from_bits(0x4303ffa541f60dd3), "70363872485420237", 15),
        ] {
            let (d, p) = significant_digits(value);
            let text: String = d.iter().map(|&d| char::from(b'0' + d)).collect();
            assert_eq!(
                (text.as_str(), p),
                (digits.trim_end_matches('0'), point),
                "{value:e}"
            );
        }
    }

    #[test]
    fn ld12mul_rounds_like_the_crt() {
        // 10 * 0.1 with the truncated tenth is just below one.
        let ten = POW10_POS[0];
        let product = ld12mul(ten, &ONE_TENTH);
        assert_eq!(product[5], 0x3ffe);
        assert_eq!(product[4], 0xffff);
    }
}
