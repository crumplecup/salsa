#[path = "epoch2.rs"]
mod epoch2;
use epoch2::*;
fn main() { let host = Host::new(); let h = host.epoch(|e| e.leaf(1)); let _ = h; }
