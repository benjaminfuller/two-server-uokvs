//! Experimental R2 KEM. Both refresh passes use only a ciphertext, an
//! encryption of zero under the same key and local coins. No key lookup.
use bicycl_rs::{ClHsmqk, ClHsmqkCiphertext, ClassGroup, Context, Qfi};
use curve25519_dalek::scalar::Scalar;
use rand::{Rng, rngs::StdRng};
use rayon::prelude::*;

// The C++ objects (including the GMP temporaries) never leave the worker
// that created them. Only serialized forms and coins cross thread boundaries.
thread_local! {
    pub(super) static LOCAL: Kem = Kem::new();
}

pub(super) struct RefreshCoins {
    r: Vec<u8>,
    t: Vec<u8>,
}

// Plaintext order is exactly the Ristretto scalar order. Fixed auxiliary
// prime for reproducibility, with -p*q = 1 mod 4 and (q/p) = -1.
const Q: &str = "7237005577332262213973186563042994240857116359379907606001950938285454250989";
const P: &str = "2614874530702242660517606555445364373025536283288188784553421217318355669428788470212157406172636914012808105037183991889967830172304082182211125996211771389042167523805436708717683086238939963772073487764337587847711760502434552387895919737064278972806278947689869245269065876351240049548436720865537195401896059126407050399554298648477821341822544599595291325325779464760541758177164944686552539171181163337721826328810012393500898529466932019482572112435725953840548203319";
// Reduced forms, |D|=p*q^3 < 2^2336. Allow 146+146+292 bytes for
// coefficients plus the BICYCL sign/length fields and a u16 frame.
const FRAME: usize = 608;
pub const SIZE: usize = 4 * FRAME;
pub struct Kem {
    cl: ClHsmqk,
    g: ClassGroup,
    exp: usize,
    ctx: Context,
}
fn big(x: Scalar) -> [u8; 32] {
    let mut b = x.to_bytes();
    b.reverse();
    b
}
impl Kem {
    pub fn new() -> Self {
        let ctx = Context::new().unwrap();
        let cl = ctx.cl_hsmqk(Q, 1, P).unwrap();
        let g = cl.Cl_Delta(&ctx).unwrap();
        let exp = cl.secretkey_bound_bytes(&ctx).unwrap().len() + 16;
        Self { cl, g, ctx, exp }
    }
    fn key(&self, dk: &[u8; 32]) -> (bicycl_rs::ClHsmqkSecretKey, bicycl_rs::ClHsmqkPublicKey) {
        let seed = u128::from_le_bytes(dk[..16].try_into().unwrap());
        let mut r = self
            .ctx
            .randgen_from_seed_decimal(&seed.to_string())
            .unwrap();
        self.cl.keygen(&self.ctx, &mut r).unwrap()
    }
    fn write(&self, forms: [Qfi; 4], out: &mut [u8]) {
        assert_eq!(out.len(), SIZE);
        for (f, slot) in forms.iter().zip(out.chunks_exact_mut(FRAME)) {
            self.write_form(f, slot);
        }
    }
    fn write_form(&self, f: &Qfi, slot: &mut [u8]) {
        let b = f.to_bytes(&self.ctx).unwrap();
        slot.fill(0);
        slot[..2].copy_from_slice(&(b.len() as u16).to_le_bytes());
        slot[2..2 + b.len()].copy_from_slice(&b);
    }
    fn read_form(&self, d: &[u8]) -> Qfi {
        let n = u16::from_le_bytes(d[..2].try_into().unwrap()) as usize;
        Qfi::from_bytes(&self.ctx, &d[2..2 + n]).unwrap()
    }
    fn read(&self, data: &[u8]) -> [Qfi; 4] {
        std::array::from_fn(|i| {
            let d = &data[i * FRAME..][..FRAME];
            self.read_form(d)
        })
    }
    pub fn seal(&self, dk: &[u8; 32], m: Scalar, out: &mut [u8], seed: u128) {
        let ctx = &self.ctx;
        let (_, pk) = self.key(dk);
        let mut r = ctx.randgen_from_seed_decimal(&seed.to_string()).unwrap();
        let a = self.cl.encrypt_bytes(ctx, &pk, &mut r, &big(m)).unwrap();
        let z = self.cl.encrypt_bytes(ctx, &pk, &mut r, &[0]).unwrap();
        self.write(
            [
                a.c1(ctx).unwrap(),
                a.c2(ctx).unwrap(),
                z.c1(ctx).unwrap(),
                z.c2(ctx).unwrap(),
            ],
            out,
        );
    }
    pub(super) fn coins(&self, rng: &mut StdRng) -> RefreshCoins {
        let mut r = vec![0; self.exp];
        let mut t = vec![0; self.exp];
        rng.fill(&mut r[..]);
        rng.fill(&mut t[..]);
        RefreshCoins { r, t }
    }

    // For a wide pass, one worker performs all four powers of a row.
    fn refresh_row(&self, data: &mut [u8], delta: Scalar, coins: &RefreshCoins) {
        let [a, b, u, v] = self.read(data);
        let ctx = &self.ctx;
        let mul = |x: &Qfi, y: &Qfi| self.g.nucomp(ctx, x, y).unwrap();
        let pow = |x: &Qfi, r: &[u8]| self.g.nupow_bytes(ctx, x, r).unwrap();
        let d = self.cl.power_of_f_bytes(ctx, &big(delta)).unwrap();
        self.write(
            [
                mul(&a, &pow(&u, &coins.r)),
                mul(&mul(&b, &pow(&v, &coins.r)), &d),
                pow(&u, &coins.t),
                pow(&v, &coins.t),
            ],
            data,
        );
    }

    // A small walk pass may have only 12 rows on a 96-core machine. Split
    // the four independent outputs across workers, always reading the
    // original u and v. Both members of each pair use the same exponent.
    pub(super) fn refresh(data: &mut [u8], delta: Scalar, coins: &RefreshCoins, split: bool) {
        if !split {
            return LOCAL.with(|k| k.refresh_row(data, delta, coins));
        }
        let src: [u8; SIZE] = (&*data).try_into().unwrap();
        data.par_chunks_exact_mut(FRAME)
            .enumerate()
            .for_each(|(i, dst)| {
                LOCAL.with(|k| {
                    let read = |j: usize| k.read_form(&src[j * FRAME..(j + 1) * FRAME]);
                    let base = read(2 + (i & 1));
                    let exp = if i < 2 { &coins.r } else { &coins.t };
                    let mut form = k.g.nupow_bytes(&k.ctx, &base, exp).unwrap();
                    if i == 1 {
                        let d = k.cl.power_of_f_bytes(&k.ctx, &big(delta)).unwrap();
                        form = k.g.nucomp(&k.ctx, &form, &d).unwrap();
                    }
                    if i < 2 {
                        form = k.g.nucomp(&k.ctx, &read(i), &form).unwrap();
                    }
                    k.write_form(&form, dst);
                });
            });
    }

    pub fn reader(&self, dk: &[u8; 32]) -> Vec<u8> {
        self.key(dk).0.to_bytes(&self.ctx).unwrap()
    }
    pub fn open(&self, data: &[u8], sk: &[u8]) -> Option<Scalar> {
        let [a, b, u, v] = self.read(data);
        let ctx = &self.ctx;
        let zero = self.g.nupow_bytes(ctx, &u, sk).unwrap();
        if !zero.equal(ctx, &v).unwrap() {
            return None;
        }
        let ct = ClHsmqkCiphertext::from_c1c2(ctx, &a, &b).unwrap();
        let key = bicycl_rs::ClHsmqkSecretKey::from_bytes(ctx, &self.cl, sk).unwrap();
        let mut bytes = self.cl.decrypt_bytes(ctx, &key, &ct).unwrap();
        assert!(bytes.len() <= 32);
        bytes.reverse();
        bytes.resize(32, 0);
        Option::from(Scalar::from_canonical_bytes(bytes.try_into().unwrap()))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use rand::SeedableRng;
    #[test]
    fn r2_refresh() {
        let k = Kem::new();
        let mut rng = StdRng::seed_from_u64(91);
        let mut data = vec![0; SIZE];
        let dk = rng.r#gen();
        let mut x = -Scalar::ONE;
        k.seal(&dk, x, &mut data, rng.r#gen());
        assert_eq!(k.open(&data, &k.reader(&dk)), Some(x));
        for delta in [Scalar::ONE, Scalar::random(&mut rng)] {
            let before = data.clone();
            let coins = k.coins(&mut rng);
            let mut serial = before.clone();
            k.refresh_row(&mut serial, delta, &coins);
            Kem::refresh(&mut data, delta, &coins, true);
            assert_eq!(serial, data);
            assert_ne!(before, data);
            x += delta;
            assert_eq!(k.open(&data, &k.reader(&dk)), Some(x));
            assert_eq!(k.open(&data, &k.reader(&[7; 32])), None);
        }
    }
}
