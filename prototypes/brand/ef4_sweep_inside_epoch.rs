#[path = "epoch.rs"]
mod epoch;
use epoch::*;
fn main() { let mut host = Host::new(); host.epoch(|e| { let _h = e.leaf(1); host.sweep(); }); }
