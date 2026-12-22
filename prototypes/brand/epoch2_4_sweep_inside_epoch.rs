#[path = "epoch2.rs"]
mod epoch2;
use epoch2::*;
fn main() { let mut host = Host::new(); host.epoch(|e| { let _h = e.leaf(1); host.sweep(); }); }
