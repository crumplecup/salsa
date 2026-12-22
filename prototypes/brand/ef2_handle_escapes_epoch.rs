#[path = "epoch.rs"]
mod epoch;
use epoch::*;
fn main() { let host = Host::new(); let h = host.epoch(|e| e.leaf(1)); let _ = h; }
