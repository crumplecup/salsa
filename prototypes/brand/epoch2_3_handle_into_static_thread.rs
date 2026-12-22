#[path = "epoch2.rs"]
mod epoch2;
use epoch2::*;
fn main() { let host = Host::new(); host.epoch(|e| { let h = e.leaf(1); std::thread::spawn(move || { std::hint::black_box(h.kind().sum()); }); }); }
