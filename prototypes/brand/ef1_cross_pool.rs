#[path = "epoch.rs"]
mod epoch;
use epoch::*;
fn main() { let a = Host::new(); let b = Host::new(); a.epoch(|ea| { let h = ea.leaf(1); b.epoch(|eb| { eb.pair(h, h); }); }); }
