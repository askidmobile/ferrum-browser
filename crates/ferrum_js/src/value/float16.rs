//! Convert directly between IEEE binary16 and binary64. Rounding first
//! to f32 would change numbers near the midpoint between two half-precision values.

pub(crate) fn bits(n: f64) -> u16 {
    let raw = n.to_bits();
    let sign = ((raw >> 48) as u16) & 0x8000;
    let exp = ((raw >> 52) & 0x7ff) as i32 - 1023;
    if exp > 15 {
        return sign | if n.is_nan() { 0x7e00 } else { 0x7c00 };
    }
    if exp < -25 {
        return sign;
    }
    let mant = (raw & ((1 << 52) - 1)) | 1 << 52;
    let shift = 42 + (-14 - exp).max(0);
    let top = mant >> shift;
    let excess = mant & ((1 << shift) - 1);
    let half = 1 << (shift - 1);
    let round = excess > half || excess == half && top & 1 != 0;
    let value = (((exp + 14).max(0) as u16) << 10) + top as u16 + round as u16;
    sign | value
}
pub(crate) fn number(bits: u16) -> f64 {
    let sign = (bits as u64 & 0x8000) << 48;
    let exp = (bits >> 10) & 31;
    let mant = (bits & 1023) as u64;
    let n = match exp {
        0 => mant as f64 * (1.0 / 16777216.0),
        31 => {
            if mant == 0 {
                f64::INFINITY
            } else {
                f64::NAN
            }
        }
        _ => f64::from_bits((((exp as u64) + 1008) << 52) | (mant << 42)),
    };
    f64::from_bits(sign | n.to_bits())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn half_roundtrip_and_ties() {
        for raw in 0..=u16::MAX {
            let n = number(raw);
            if !n.is_nan() {
                assert_eq!(bits(n), raw);
            }
        }
        assert_eq!(bits(-0.), 0x8000);
        assert_eq!(bits(65519.9), 0x7bff);
        assert_eq!(bits(65520.), 0x7c00);
        assert_eq!(bits(1. + 1. / 2048.), 0x3c00);
        assert_eq!(bits(1. + 1. / 2048. + f64::EPSILON), 0x3c01);
        assert_eq!(bits(1. / 33554432.), 0);
    }
}
