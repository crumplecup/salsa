#[path = "epoch.rs"]
mod epoch;
use epoch::*;
fn main() { let host = Host::new(); host.epoch(|e| { let h = e.leaf(1); std::thread::spawn(move || { std::hint::black_box(h.kind().sum()); }); }); }
