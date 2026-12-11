//! Simulations that check the claims of the two-server design sketch.
//!
//! The simulator runs the placement process in the clear. That is exactly what
//! the placement server, or the two servers jointly in 2PC, would compute, so
//! recording every address the walk reveals lets us test what those addresses
//! leak.
//!
//! Subcommands (all take key=value arguments, see `usage()`):
//!   uniformity  revealed addresses are uniform for every operation type, and an
//!               update's addresses are not linked to the old version's candidates
//!   stash       stash and load under churn: kill marks vs tombstones,
//!               productive padding on or off
//!   marks       kill-mark collisions: marks per field at each visit, overflow
//!               probability for sketch size t, and a check that no killed item
//!               survives a visit
//!   relay       the single-server relay padding experiment (paper Table 3)

mod args;
mod relay;
mod stats;
mod table;

use args::Args;
use table::{Cfg, Sim};

fn usage() -> ! {
    eprintln!(
        "usage: sim <uniformity|stash|marks|relay> [key=value ...]\n\
         common keys: mu=65536 s=4 alpha=10 load=0.5 ops=<4*mu> epoch=<mu> seed=1\n\
         \x20            productive=0|1 killmarks=0|1 sweep=0 mix=insert,update,delete,dummy\n\
         \x20            ring=0 (B: rewrite the visible stash every B ops) ring_r=2\n\
         \x20            merge_walks=0 (productive walks at each rewrite, budget merge_walks*alpha)\n\
         \x20            cold=0 (fraction of items never deleted or updated) trace=0 (progress every N ops)\n\
         \x20            stop_stash=0 (stop once the stash exceeds this)\n\
         uniformity:  bins=256\n\
         relay keys:  mu=20000 s=4,8,16 alpha=10 load=0.5 horizon=3.0 seed=2"
    );
    std::process::exit(2)
}

fn cfg_from(a: &Args) -> Cfg {
    let mu = a.usize("mu", 1 << 16);
    let mix = a.floats("mix", &[0.25, 0.25, 0.25, 0.25]);
    assert_eq!(mix.len(), 4, "mix needs four weights: insert,update,delete,dummy");
    let s = a.usize("s", 4);
    assert!((1..=32).contains(&s), "s must be between 1 and 32");
    Cfg {
        mu,
        s,
        alpha: a.usize("alpha", 10),
        load: a.f64("load", 0.5),
        ops: a.usize("ops", 4 * mu),
        epoch: a.usize("epoch", mu),
        productive: a.bool("productive", true),
        killmarks: a.bool("killmarks", true),
        sweep: a.usize("sweep", 0),
        seed: a.u64("seed", 1),
        mix: [mix[0], mix[1], mix[2], mix[3]],
        ring: a.usize("ring", 0),
        ring_r: a.usize("ring_r", 2),
        merge_walks: a.usize("merge_walks", 0),
        cold: a.f64("cold", 0.0),
        trace: a.usize("trace", 0),
        stop_stash: a.usize("stop_stash", 0),
    }
}

fn main() {
    let argv: Vec<String> = std::env::args().collect();
    if argv.len() < 2 {
        usage()
    }
    let a = Args::parse(&argv[2..]);
    match argv[1].as_str() {
        "uniformity" => {
            let cfg = cfg_from(&a);
            println!("# uniformity {}", cfg.describe());
            let mut sim = Sim::new(cfg.clone());
            sim.fill();
            sim.reset_stats();
            sim.collect_addresses(a.usize("bins", 256));
            sim.run_ops(cfg.ops);
            print!("{}", sim.report_uniformity());
        }
        "stash" => {
            let cfg = cfg_from(&a);
            println!("# stash {}", cfg.describe());
            let mut sim = Sim::new(cfg.clone());
            sim.fill();
            sim.reset_stats();
            sim.run_ops(cfg.ops);
            print!("{}", sim.report_stash());
        }
        "marks" => {
            let mut cfg = cfg_from(&a);
            cfg.killmarks = true;
            println!("# marks {}", cfg.describe());
            let mut sim = Sim::new(cfg.clone());
            sim.fill();
            sim.reset_stats();
            sim.run_ops(cfg.ops);
            print!("{}", sim.report_marks());
        }
        "relay" => relay::run(&a),
        _ => usage(),
    }
}
