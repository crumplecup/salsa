#[path = "session.rs"]
mod session;
use session::*;
fn main() { let h = Host::new(); let r = h.new_cell(1); let a = h.snapshot(); a.session(|s| { let raw = s.raw(s.adopt(r).unwrap()); std::thread::spawn(move || { std::hint::black_box(raw); }); }); }
