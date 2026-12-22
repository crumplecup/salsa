#[path = "epoch.rs"]
mod epoch;
use epoch::*;
// Control: if the epoch were not generative (one fixed lifetime), the cross-pool case would compile.
fn main() { let a = Host::new(); let b = Host::new(); let h = a.epoch(|ea| ea.leaf(1).kind().sum()); b.epoch(|eb| { let x = eb.leaf(h); eb.pair(x, x); }); }
