//! Single-server last-writer relay: what happens when the holder of an empty
//! bucket pads by overwriting uniform buckets (displacement padding), compared
//! with the natural walk that stops at an empty bucket. Reproduces Table 3 of
//! the paper: steady churn at a fixed load, each operation deletes one random
//! live item and inserts a new one, no rebuild.

use crate::args::Args;
use rand::{rngs::SmallRng, Rng, SeedableRng};

const NONE: u32 = u32::MAX;

struct Relay {
    rng: SmallRng,
    mu: usize,
    s: usize,
    alpha: usize,
    displace: bool,
    cand: Vec<u32>,
    used: Vec<u32>,
    pos: Vec<u32>,
    table: Vec<u32>,
    live: Vec<u32>,
    stash: u64,
    moves: u64,
    writes: u64,
}

impl Relay {
    fn new_item(&mut self) -> u32 {
        let id = self.used.len() as u32;
        for _ in 0..self.s {
            let p = self.rng.gen_range(0..self.mu as u32);
            self.cand.push(p);
        }
        self.used.push(0);
        self.pos.push(NONE);
        id
    }

    fn fresh(&mut self, x: u32) -> Option<u32> {
        let mask = if self.s == 32 { u32::MAX } else { (1u32 << self.s) - 1 };
        let free = !self.used[x as usize] & mask;
        if free == 0 {
            return None;
        }
        let k = self.rng.gen_range(0..free.count_ones());
        let mut f = free;
        for _ in 0..k {
            f &= f - 1;
        }
        let j = f.trailing_zeros();
        self.used[x as usize] |= 1 << j;
        Some(self.cand[x as usize * self.s + j as usize])
    }

    /// Insert x. Returns true if x became live (it may later be stashed by
    /// someone else's walk; stashed items leave the live set).
    fn insert(&mut self, x: u32, count: bool) {
        let mut tok = Some(x);
        let mut k = 0;
        loop {
            match tok {
                None if !self.displace || k >= self.alpha => break,
                _ if k >= 4 * self.alpha => break,
                _ => {}
            }
            let p = match tok {
                None => self.rng.gen_range(0..self.mu as u32), // dummy step
                Some(t) => match self.fresh(t) {
                    Some(p) => {
                        if count && t != x {
                            self.moves += 1;
                        }
                        p
                    }
                    None => break,
                },
            };
            let old = self.table[p as usize];
            self.table[p as usize] = tok.unwrap_or(NONE);
            if let Some(t) = tok {
                self.pos[t as usize] = p;
                if t == x {
                    self.live.push(x);
                }
            }
            if old != NONE {
                self.pos[old as usize] = NONE;
            }
            tok = if old == NONE { None } else { Some(old) };
            k += 1;
        }
        if count {
            self.writes += k.max(self.alpha) as u64;
        }
        if let Some(t) = tok {
            // Leftover live token goes to the stash and leaves the table.
            if count {
                self.stash += 1;
            }
            if let Some(i) = self.live.iter().position(|&z| z == t) {
                self.live.swap_remove(i);
            }
        }
    }
}

pub fn run(a: &Args) {
    let mu = a.usize("mu", 20000);
    let alpha = a.usize("alpha", 10);
    let load = a.f64("load", 0.5);
    let horizon = a.f64("horizon", 3.0);
    let seed = a.u64("seed", 2);
    println!("# relay mu={mu} alpha={alpha} load={load} horizon={horizon} seed={seed}");
    println!("{:<10} {:>3} {:>12} {:>10} {:>10}", "padding", "s", "stash/op", "moves/op", "writes/op");
    for s in a.usizes("s", &[4, 8, 16]) {
        for displace in [false, true] {
            let mut r = Relay {
                rng: SmallRng::seed_from_u64(seed),
                mu,
                s,
                alpha,
                displace,
                cand: Vec::new(),
                used: Vec::new(),
                pos: Vec::new(),
                table: vec![NONE; mu],
                live: Vec::new(),
                stash: 0,
                moves: 0,
                writes: 0,
            };
            while (r.live.len() as f64) < load * mu as f64 {
                let x = r.new_item();
                r.insert(x, false);
            }
            let ops = (horizon * mu as f64) as usize;
            for _ in 0..ops {
                if !r.live.is_empty() {
                    let i = r.rng.gen_range(0..r.live.len());
                    let v = r.live.swap_remove(i);
                    let p = r.pos[v as usize];
                    if p != NONE {
                        r.table[p as usize] = NONE;
                        r.pos[v as usize] = NONE;
                    }
                }
                let x = r.new_item();
                r.insert(x, true);
            }
            let n = ops as f64;
            println!(
                "{:<10} {:>3} {:>12.4} {:>10.2} {:>10.2}",
                if displace { "displace" } else { "natural" },
                s,
                r.stash as f64 / n,
                r.moves as f64 / n,
                r.writes as f64 / n
            );
        }
    }
}
