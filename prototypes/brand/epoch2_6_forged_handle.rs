#[path = "epoch2.rs"]
mod epoch2;
use epoch2::*;
fn main() { let host = Host::new(); host.epoch(|_e| { let _ = Handle(todo!()); }); }
