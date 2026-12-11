//! Arithmetic in the prime field F_p, p = 2^61 - 1 (a Mersenne prime), used for
//! secret-shared values in the 2PC and for the kill-mark power sums.

pub const P: u64 = (1u64 << 61) - 1;

/// Reduce any u64 into [0, p).
#[inline]
pub fn red(x: u64) -> u64 {
    let y = (x & P) + (x >> 61);
    if y >= P { y - P } else { y }
}

#[inline]
pub fn add(a: u64, b: u64) -> u64 {
    let s = a + b;
    if s >= P { s - P } else { s }
}

#[inline]
pub fn sub(a: u64, b: u64) -> u64 {
    if a >= b { a - b } else { a + P - b }
}

#[inline]
pub fn neg(a: u64) -> u64 {
    if a == 0 { 0 } else { P - a }
}

#[inline]
pub fn mul(a: u64, b: u64) -> u64 {
    let z = a as u128 * b as u128;
    let lo = (z as u64) & P;
    let hi = (z >> 61) as u64;
    red(lo + hi)
}

pub fn pow(mut a: u64, mut e: u64) -> u64 {
    let mut r = 1u64;
    while e > 0 {
        if e & 1 == 1 {
            r = mul(r, a);
        }
        a = mul(a, a);
        e >>= 1;
    }
    r
}

pub fn inv(a: u64) -> u64 {
    assert!(a != 0, "inverse of zero");
    pow(a, P - 2)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn field() {
        for &(a, b) in &[(0, 0), (1, P - 1), (P - 1, P - 1), (12345, 678910), (1 << 60, 3)] {
            let m = (a as u128 * b as u128 % P as u128) as u64;
            assert_eq!(mul(a, b), m);
            assert_eq!(add(a, b) as u128, (a as u128 + b as u128) % P as u128);
            assert_eq!(add(sub(a, b), b), a);
        }
        assert_eq!(mul(inv(987654321), 987654321), 1);
        assert_eq!(red(u64::MAX), (u64::MAX as u128 % P as u128) as u64);
    }
}
