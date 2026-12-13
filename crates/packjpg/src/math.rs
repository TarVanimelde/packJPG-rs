use crate::tables::{DCT_RSC_FACTOR, FREQMAX};

#[inline(always)]
pub const fn rbits_u8(c: u8, n: i32) -> u32 {
    if n <= 0 {
        0
    } else if n >= 8 {
        c as u32
    } else {
        (c as u32) & (0xFFu32 >> (8 - n))
    }
}

#[inline(always)]
pub const fn lbits_u8(c: u8, n: i32) -> u32 {
    if n <= 0 {
        0
    } else if n >= 8 {
        c as u32
    } else {
        (c as u32) >> (8 - n)
    }
}

#[inline(always)]
pub const fn mbits_u8(c: u8, l: i32, r: i32) -> u32 {
    if r <= 0 {
        rbits_u8(c, l)
    } else if r >= 8 {
        0
    } else {
        rbits_u8(c, l) >> r
    }
}

#[inline(always)]
pub const fn bit_n_u8(c: u8, n: u32) -> u8 {
    if n < 8 {
        (c >> n) & 1
    } else {
        0
    }
}

#[inline(always)]
pub const fn bit_n_i16(c: i16, n: u32) -> u8 {
    if n < 32 {
        (((c as i32 as u32) >> n) & 1) as u8
    } else {
        0
    }
}

#[inline(always)]
pub const fn bit_n_i32(c: i32, n: u32) -> u8 {
    if n < 32 {
        (((c as u32) >> n) & 1) as u8
    } else {
        0
    }
}

#[inline(always)]
pub const fn bit_length_u32(v: u32) -> i32 {
    (32 - v.leading_zeros()) as i32
}

#[inline(always)]
pub const fn fdiv2(v: i32, p: u32) -> i32 {
    if p >= 32 {
        return 0;
    }
    if v < 0 {
        let shifted = -(v as i64) >> p;
        (-shifted) as i32
    } else {
        v >> p
    }
}

#[inline(always)]
pub const fn dct_rescale(v: i32) -> i32 {
    let w = v as i64;
    let half = (DCT_RSC_FACTOR / 2) as i64;
    let adjusted = if w > 0 { w + half } else { w - half };
    (adjusted / (DCT_RSC_FACTOR as i64)) as i32
}

#[inline(always)]
pub const fn envli(s: u32, v: i32) -> i32 {
    if v > 0 {
        v
    } else {
        let bias = if s >= 31 { 0 } else { 1i64 << s };
        ((v as i64) - 1 + bias) as i32
    }
}

#[inline(always)]
pub(crate) const fn envli_fast(s: u32, v: i32) -> i32 {
    debug_assert!(s <= 16);
    if v > 0 {
        v
    } else {
        (v - 1) + (1i32 << s)
    }
}

#[inline(always)]
pub const fn devli(s: u32, n: u32) -> i16 {
    if s == 0 || s >= 32 {
        0
    } else if n >= (1u32 << (s - 1)) {
        n as i16
    } else {
        ((n as i64) + 1 - (1i64 << s)) as i16
    }
}

#[inline(always)]
pub(crate) const fn devli_fast(s: u32, n: u32) -> i16 {
    debug_assert!(s <= 16);
    if s == 0 {
        0
    } else if n >= (1u32 << (s - 1)) {
        n as i16
    } else {
        ((n as i32) + 1 - (1i32 << s)) as i16
    }
}

#[inline(always)]
pub const fn devli_nz(s: u32, n: u32) -> i16 {
    if s == 0 || s >= 32 {
        0
    } else if n >= (1u32 << (s - 1)) {
        n as i16
    } else {
        ((n as i64) + 1 - (1i64 << s)) as i16
    }
}

#[inline(always)]
pub(crate) const fn devli_nz_fast(s: u32, n: u32) -> i16 {
    debug_assert!(s >= 1 && s <= 15);
    if n >= (1u32 << (s - 1)) {
        n as i16
    } else {
        ((n as i32) + 1 - (1i32 << s)) as i16
    }
}

#[inline(always)]
pub const fn e_envli(s: u32, v: i32) -> i32 {
    let bias = if s >= 31 { 0 } else { 1i64 << s };
    ((v as i64) - bias) as i32
}

#[inline(always)]
pub(crate) const fn e_envli_fast(s: u32, v: i32) -> i32 {
    debug_assert!(s <= 16);
    v - (1i32 << s)
}

#[inline(always)]
pub const fn e_devli(s: u32, n: u32) -> i32 {
    let bias = if s >= 31 { 0 } else { 1i64 << s };
    ((n as i64) + bias) as i32
}

#[inline(always)]
pub(crate) const fn e_devli_fast(s: u32, n: u32) -> i32 {
    debug_assert!(s <= 16);
    (n as i32) + (1i32 << s)
}

#[inline(always)]
pub const fn abs_val_i16(v: i16) -> i32 {
    (v as i32).abs()
}

#[inline(always)]
pub const fn abs_val_i32(v: i32) -> i32 {
    v.saturating_abs()
}

#[inline(always)]
pub const fn b_short(v1: u8, v2: u8) -> u16 {
    u16::from_be_bytes([v1, v2])
}

#[inline(always)]
pub const fn clamped_i32(l: i32, h: i32, v: i32) -> i32 {
    if v < l {
        l
    } else if v > h {
        h
    } else {
        v
    }
}

#[inline(always)]
pub const fn bitlen_1024p(v: i32) -> i32 {
    let c = if v <= 0 {
        0u32
    } else if v > 1024 {
        1024u32
    } else {
        v as u32
    };
    (32 - c.leading_zeros()) as i32
}

#[inline(always)]
pub const fn bitlen_1024_u32(v: u32) -> i32 {
    let c = if v > 1024 { 1024 } else { v };
    (32 - c.leading_zeros()) as i32
}

#[inline(always)]
pub const fn bitlen_2048n(v: i32) -> i32 {
    // Asymmetric clamp matches pbitlen_n2048_2047: < -2048 -> 12, > 2047 -> 11.
    let c = clamped_i32(-2048, 2047, v);
    (32 - c.unsigned_abs().leading_zeros()) as i32
}

#[inline(always)]
pub const fn jpg_vli_bitlen(v: i32) -> i32 {
    (32 - v.unsigned_abs().leading_zeros()) as i32
}

#[inline(always)]
pub const fn max_v(q: u16, bp: usize) -> i32 {
    if q == 0 {
        0
    } else {
        (FREQMAX[bp] as u32).div_ceil(q as u32) as i32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vli_fdiv2_and_bitlen_parity() {
        for v in -1023..=1023 {
            let s = bitlen_2048n(v) as u32;
            let encoded = envli(s, v) as u32;
            assert_eq!(i32::from(devli(s, encoded)), v);
        }

        assert_eq!(fdiv2(-7, 1), -3);
        assert_eq!(fdiv2(7, 1), 3);
        assert_eq!(fdiv2(i32::MIN, 1), -1073741824);
        assert_eq!(fdiv2(i32::MIN, 0), i32::MIN);

        assert_eq!(bitlen_1024p(-5), 0);
        assert_eq!(bitlen_1024p(0), 0);
        assert_eq!(bitlen_1024p(1), 1);
        assert_eq!(bitlen_1024p(1023), 10);
        assert_eq!(bitlen_1024p(1024), 11);
        assert_eq!(bitlen_1024p(2047), 11);
        assert_eq!(bitlen_1024p(i32::MAX), 11);
        assert_eq!(bitlen_1024p(i32::MIN), 0);

        assert_eq!(bitlen_2048n(-5000), 12);
        assert_eq!(bitlen_2048n(-2048), 12);
        assert_eq!(bitlen_2048n(-2047), 11);
        assert_eq!(bitlen_2048n(-1), 1);
        assert_eq!(bitlen_2048n(0), 0);
        assert_eq!(bitlen_2048n(1), 1);
        assert_eq!(bitlen_2048n(2047), 11);
        assert_eq!(bitlen_2048n(2048), 11);
        assert_eq!(bitlen_2048n(5000), 11);
        assert_eq!(bitlen_2048n(i32::MIN), 12);
        assert_eq!(bitlen_2048n(i32::MAX), 11);

        assert_eq!(jpg_vli_bitlen(-2048), 12);
        assert_eq!(jpg_vli_bitlen(2047), 11);
        assert_eq!(jpg_vli_bitlen(2048), 12);
        assert_eq!(jpg_vli_bitlen(4095), 12);
        assert_eq!(jpg_vli_bitlen(i32::MIN), 32);

        assert_eq!(bit_length_u32(0), 0);
        assert_eq!(bit_length_u32(0x8000_0000), 32);
        assert_eq!(bit_length_u32(u32::MAX), 32);

        assert_eq!(abs_val_i16(i16::MIN), 32768);
        assert_eq!(abs_val_i32(i32::MIN), i32::MAX);

        assert_eq!(max_v(65535, 0), 1);
        assert_eq!(max_v(1, 0), 1024);
        assert_eq!(max_v(0, 0), 0);

        assert_eq!(dct_rescale(0), 0);
        assert_eq!(dct_rescale(4095), 0);
        assert_eq!(dct_rescale(4096), 1);
        assert_eq!(dct_rescale(-4095), 0);
        assert_eq!(dct_rescale(-4096), -1);
        assert_eq!(dct_rescale(i32::MAX), 262144);
        assert_eq!(dct_rescale(i32::MIN), -262144);
    }

    #[test]
    fn vli_extreme_domain_no_panic() {
        let _ = envli(0, i32::MIN);
        let _ = envli(31, i32::MIN);
        let _ = envli(32, 0);
        assert_eq!(devli(0, 0), 0);
        let _ = devli(31, 0);
        assert_eq!(devli(32, 0), 0);
        assert_eq!(devli_nz(0, 0), 0);
        let _ = devli_nz(31, u32::MAX);
        assert_eq!(devli_nz(32, 0), 0);
        let _ = e_envli(0, i32::MIN);
        let _ = e_envli(32, i32::MIN);
        let _ = e_devli(31, u32::MAX);
        let _ = e_devli(32, u32::MAX);
    }
}
