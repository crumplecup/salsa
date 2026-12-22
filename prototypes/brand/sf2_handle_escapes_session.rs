#[path = "session.rs"]
mod session;
use session::*;
fn main() { let h = Host::new(); let r = h.new_cell(1); let a = h.snapshot(); let c = a.session(|s| s.adopt(r).unwrap()); let _ = c; }
