#[path = "session.rs"]
mod session;
use session::*;
fn main() { let h = Host::new(); let a = h.snapshot(); a.session(|s| { std::thread::spawn(move || { std::hint::black_box(s.nonce()); }); }); }
