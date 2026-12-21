//! Boolean arithmetic modulo 2^61-1. Both zero encodings are legal.
use super::gc::{Bit, Circuit, Word};
use bench::fp;
pub const F: usize = 61;

fn full(c: &mut Circuit, a: Bit, b: Bit, d: Bit) -> (Bit, Bit) {
    (a ^ b ^ d, d ^ c.and(a ^ d, b ^ d))
}

pub fn add(c: &mut Circuit, a: &[Bit], b: &[Bit]) -> Word {
    let mut carry = Bit::default();
    let mut res = vec![carry; F];
    for j in 0..F {
        (res[j], carry) = full(c, a[j], b[j], carry);
    }
    for bit in &mut res {
        (*bit, carry) = (*bit ^ carry, c.and(*bit, carry));
    }
    res
}

fn signed(c: &Circuit, mut a: Word, negative: bool) -> Word {
    if negative {
        for b in &mut a {
            *b = c.not(*b);
        }
    }
    a
}

fn mul(c: &mut Circuit, a: &[Bit], b: &[Bit]) -> Word {
    let mut sum = [Bit::default(); F];
    let mut carry = sum;
    for (i, &y) in b.iter().enumerate() {
        for j in 0..F {
            let z = c.and(a[(j + F - i) % F], y);
            (sum[j], carry[j]) = full(c, sum[j], carry[j], z);
        }
        carry.rotate_right(1);
    }
    add(c, &sum, &carry)
}

fn scale(c: &mut Circuit, mut x: Word, k: u64) -> Word {
    let mut acc: Option<Word> = None;
    for j in 0..F {
        if k >> j & 1 == 1 {
            acc = Some(match acc {
                None => x.clone(),
                Some(ref y) => add(c, &x, y.as_slice()),
            });
        }
        x.rotate_right(1);
    }
    acc.unwrap()
}

// Same Newton identities as walk::mark_poly. Missing roots are zeros,
// so live tags must always be nonzero.
pub fn marked(c: &mut Circuit, ps: &[Word], x: &[Bit]) -> Bit {
    let mut e = vec![Word::new()];
    let mut v = vec![];
    for k in 1..=ps.len() {
        let mut sum = signed(c, ps[k - 1].clone(), k % 2 == 0);
        for i in 1..k {
            let prod = mul(c, &e[k - i], &ps[i - 1]);
            let term = signed(c, prod, i % 2 == 0);
            sum = add(c, &sum, &term);
        }
        e.push(scale(c, sum, fp::inv(k as u64)));
        let term = signed(c, e[k].clone(), k % 2 == 1);
        let acc = if k == 1 { x.to_vec() } else { mul(c, &v, x) };
        v = add(c, &acc, &term);
    }
    let zero = c.equal(&v, &[Bit::default(); F]);
    let ones = c.equal(&v, &[c.not(Bit::default()); F]);
    c.or(zero, ones)
}

#[cfg(test)]
mod tests {
    use super::super::gc::*;
    use super::*;
    use rand::{SeedableRng, rngs::StdRng};
    #[test]
    fn newton_membership() {
        let mut rng = StdRng::seed_from_u64(5);
        let mut stats = Stats::default();
        let mut c = Circuit::new(&mut rng, &mut stats);
        let roots = [fp::P - 1, 413, 413, 7, 42, 1 << 60, 221, 1];
        for n in [0, 3, 8] {
            let ps: Vec<_> = (1..=8)
                .map(|k| {
                    let p = roots[..n].iter().fold(0, |s, &x| fp::add(s, fp::pow(x, k)));
                    c.input([p, 0], F)
                })
                .collect();
            for x in [fp::P - 1, 413, 1, 999, 1 << 60] {
                let w = c.input([0, x], F);
                let hit = marked(&mut c, &ps, &w);
                assert_eq!(c.reveal(&[hit]) == 1, roots[..n].contains(&x));
            }
        }
        c.finish()
    }
}
