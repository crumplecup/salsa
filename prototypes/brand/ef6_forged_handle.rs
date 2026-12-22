#[path = "epoch.rs"]
mod epoch;
use epoch::*;
fn main() { let host = Host::new(); host.epoch(|_e| { let _ = Handle(todo!()); }); }
