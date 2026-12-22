#[path = "epoch2.rs"]
mod epoch2;
use epoch2::*;
fn main() { let host = Host::new(); let mut keep = Vec::new(); host.epoch(|e| keep.push(e.leaf(1))); host.epoch(|e| { e.pair(keep[0], keep[0]); }); }
