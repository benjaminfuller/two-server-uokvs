//! Dealer-assisted deletion tests for at most eight power sums per candidate.
//! For E(p,z) = exp(-sum p_k z^k/k) truncated to degree t, the mark
//! polynomial is [z^t] E(p,z)/(1-xz). Writing p=r+d and x=u+h lets
//! each party use E(p,z)=E(r,z)E(d,z) with public d,h and shares of
//! the dealer's masked coefficients. The equality result stays in the GC.
use super::field::{F, add as gc_add};
use super::gc::{Bit, Circuit, Share, Stats};
use crate::waves::S;
use bench::fp::{self, P, add, mul, neg, sub};
use rand::{Rng, rngs::StdRng};

pub(super) type Additive = [u64; 2];
const MAX_MARKS: usize = 8;
pub(super) type Row = [[Additive; MAX_MARKS]; S];
fn share(a: u64, rng: &mut StdRng, stats: &mut Stats) -> Additive {
    stats.dealer += 16;
    initial(a, rng)
}
pub(super) fn initial(a: u64, rng: &mut StdRng) -> Additive {
    let b = rng.gen_range(0..P);
    [b, sub(a, b)]
}
fn open(x: Additive, r: Additive, stats: &mut Stats) -> u64 {
    stats.online += 16;
    add(sub(x[0], r[0]), sub(x[1], r[1]))
}
fn mask_bitword(x: Share, width: usize, rng: &mut StdRng, stats: &mut Stats) -> (u64, u64) {
    let m = (1u64 << width) - 1;
    let r = rng.r#gen::<u64>() & m;
    let a = rng.r#gen::<u64>() & m;
    let b = a ^ r;
    stats.online += 2 * width.div_ceil(8) as u64;
    stats.dealer += 2 * width.div_ceil(8) as u64;
    (r, ((x[0] ^ a) ^ (x[1] ^ b)) & m)
}
fn axpy(x: &mut Additive, a: u64, y: Additive) {
    for j in 0..2 {
        x[j] = add(x[j], mul(a, y[j]));
    }
}
fn complement(x: Additive) -> Additive {
    [sub(1, x[0]), neg(x[1])]
}
fn difference(x: Additive, y: Additive) -> Additive {
    [sub(x[0], y[0]), sub(x[1], y[1])]
}

// Coefficients of exp(-sum_k ps[k-1] z^k/k), through degree t.
fn coeff(ps: &[u64], t: usize) -> [u64; 9] {
    let mut e = [0; 9];
    e[0] = 1;
    for k in 1..=t {
        let s = (1..=k).fold(0, |s, i| sub(s, mul(ps[i - 1], e[k - i])));
        e[k] = mul(s, fp::inv(k as u64));
    }
    e
}

fn powers(v: u64) -> [u64; 9] {
    let mut out = [1; 9];
    for k in 1..=8 {
        out[k] = mul(out[k - 1], v);
    }
    out
}

// For each r_i and tag mask u the dealer supplies *shares* of
// e_a(r) u^l (optionally with another factor c, a bit mask).
// This part never takes an online value. Can be precomputed before addresses.
fn dealer_terms(
    mask: &[u64],
    u: u64,
    t: usize,
    c: Option<u64>,
    rng: &mut StdRng,
    stats: &mut Stats,
) -> Vec<(Additive, Additive)> {
    let er = coeff(mask, t);
    let up = powers(u);
    let mut out = Vec::with_capacity((t + 1) * (t + 2) / 2);
    for a in 0..=t {
        for l in 0..=t - a {
            let w = mul(er[a], up[l]);
            let val = share(w, rng, stats);
            let cw = c.map_or([0, 0], |v| share(mul(w, v), rng, stats));
            out.push((val, cw));
        }
    }
    out
}

// For public d=p-r and h=x-u, locally expand [z^t] E(p,z)/(1-xz).
fn evaluate(
    terms: &[(Additive, Additive)],
    d: &[u64],
    h: u64,
    t: usize,
    choice: Option<u64>,
) -> Additive {
    let e = coeff(d, t);
    let hp = powers(h);
    let mut out = [0; 2];
    let mut index = 0;
    for a in 0..=t {
        for l in 0..=t - a {
            let (w, cw) = terms[index];
            index += 1;
            let v = match choice {
                None => w,
                Some(0) => cw,
                Some(_) => difference(w, cw),
            };
            let mut bin = 1;
            let mut factor = 0;
            for j in l..=t - a {
                factor = add(factor, mul(mul(bin, hp[j - l]), e[t - a - j]));
                bin = bin * (j + 1) as u64 / (j + 1 - l) as u64;
            }
            axpy(&mut out, factor, v);
        }
    }
    out
}

fn selector(age: Share, rng: &mut StdRng, stats: &mut Stats) -> (u64, u64) {
    mask_bitword(
        age.map(|x| {
            let a = x & ((1 << S) - 1);
            a ^ (a >> 1)
        }),
        S,
        rng,
        stats,
    )
}

// 1 extra layer. All fields are evaluated together. x is a persistent
// additive copy of the tag. No disclosure of the selected field.
pub(super) fn with_field_tag(
    row: &Row,
    x: Additive,
    age: Share,
    t: usize,
    rng: &mut StdRng,
    stats: &mut Stats,
) -> Additive {
    let (c, y) = selector(age, rng, stats);
    let u = rng.gen_range(0..P);
    let h = open(x, share(u, rng, stats), stats);
    let mut v = [0, 0];
    for j in 0..S {
        let r: [u64; 8] = std::array::from_fn(|_| rng.gen_range(0..P));
        let terms = dealer_terms(&r, u, t, Some(c >> j & 1), rng, stats);
        let mut d = [0; 8];
        for k in 0..t {
            d[k] = open(row[j][k], share(r[k], rng, stats), stats);
        }
        axpy(&mut v, 1, evaluate(&terms, &d, h, t, Some(y >> j & 1)));
    }
    v
}

// 2 extra layers. No persistent extra tag. First convert x and select
// all eight sums, then unmask the polynomial on a single field.
pub(super) fn from_xor_tag(
    row: &Row,
    tag: Share,
    age: Share,
    t: usize,
    rng: &mut StdRng,
    stats: &mut Stats,
) -> Additive {
    let (cx, yx) = mask_bitword(tag, F, rng, stats);
    let mut x = [0, 0];
    for i in 0..F {
        let v = share(cx >> i & 1, rng, stats);
        axpy(
            &mut x,
            1 << i,
            if yx >> i & 1 == 1 { complement(v) } else { v },
        );
    }
    let (c, y) = selector(age, rng, stats);
    let mut ps = [[0; 2]; 8];
    for j in 0..S {
        let b = c >> j & 1;
        let bit = share(b, rng, stats);
        for k in 0..t {
            let a = rng.gen_range(0..P);
            let r = share(a, rng, stats);
            let mut w = share(mul(a, b), rng, stats);
            let d = open(row[j][k], r, stats);
            axpy(&mut w, d, bit);
            axpy(
                &mut ps[k],
                1,
                if y >> j & 1 == 1 {
                    difference(row[j][k], w)
                } else {
                    w
                },
            );
        }
    }
    let u = rng.gen_range(0..P);
    let r: [u64; 8] = std::array::from_fn(|_| rng.gen_range(0..P));
    let terms = dealer_terms(&r, u, t, None, rng, stats);
    let h = open(x, share(u, rng, stats), stats);
    let mut d = [0; 8];
    for k in 0..t {
        d[k] = open(ps[k], share(r[k], rng, stats), stats);
    }
    evaluate(&terms, &d, h, t, None)
}

pub(super) fn hit(c: &mut Circuit, z: Additive) -> Bit {
    let a = c.input([z[0], 0], F);
    let b = c.input([0, neg(z[1])], F);
    c.equal(&a, &b)
}

// Fresh uniform dealer pad in the two sharings. Represent zero as P
// so the revealed result is *always* in [1,P], including for dummy tags.
pub(super) fn tag_out(c: &mut Circuit, tag: &[Bit], pad: (Share, Additive)) -> Additive {
    let r = c.input(pad.0, F);
    let masked = gc_add(c, tag, &r);
    let public = c.reveal(&masked) as u64;
    assert!(public > 0);
    difference([fp::red(public), 0], pad.1)
}

pub(super) fn pad(rng: &mut StdRng, stats: &mut Stats) -> (Share, Additive) {
    let r = rng.gen_range(1..=P);
    stats.dealer += 16;
    (super::gc::split(r, rng), share(fp::red(r), rng, stats))
}

#[cfg(test)]
mod tests {
    use super::super::gc::split;
    use super::*;
    use rand::SeedableRng;
    #[test]
    fn masked_arithmetic() {
        let mut rng = StdRng::seed_from_u64(434);
        let mut stats = Stats::default();
        for t in 1..=8 {
            for idx in 0..8 {
                for n in 0..=t {
                    let mut roots: Vec<_> = (0..n).map(|_| rng.gen_range(1..P)).collect();
                    if n > 1 {
                        roots[1] = roots[0];
                    }
                    let mut row = [[[0; 2]; 8]; 8];
                    for j in 0..8 {
                        for k in 0..t {
                            let p = if j == idx {
                                roots
                                    .iter()
                                    .fold(0, |v, &r| add(v, fp::pow(r, (k + 1) as u64)))
                            } else {
                                rng.gen_range(0..P)
                            };
                            row[j][k] = initial(p, &mut rng);
                        }
                    }
                    for x in [
                        P - 1,
                        roots.first().copied().unwrap_or(1),
                        rng.gen_range(1..P),
                    ] {
                        let age = split((1 << (idx + 1)) - 1, &mut rng);
                        let a = with_field_tag(
                            &row,
                            initial(x, &mut rng),
                            age,
                            t,
                            &mut rng,
                            &mut stats,
                        );
                        let b =
                            from_xor_tag(&row, split(x, &mut rng), age, t, &mut rng, &mut stats);
                        let want = roots
                            .iter()
                            .fold(fp::pow(x, (t - n) as u64), |v, &r| mul(v, sub(x, r)));
                        assert_eq!(add(a[0], a[1]), want);
                        assert_eq!(add(b[0], b[1]), want);
                    }
                }
            }
        }
    }
}
