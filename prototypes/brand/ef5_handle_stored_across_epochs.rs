#[path = "epoch.rs"]
mod epoch;
use epoch::*;
fn main() { let host = Host::new(); let mut keep = Vec::new(); host.epoch(|e| keep.push(e.leaf(1))); host.epoch(|e| { e.pair(keep[0], keep[0]); }); }
