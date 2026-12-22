#[path = "session.rs"]
mod session;
use session::*;
fn main() { let h = Host::new(); let r = h.new_cell(1); let a = h.snapshot(); let b = h.snapshot(); a.session(|sa| { let c = sa.adopt(r).unwrap(); b.session(|sb| { sb.get(c); }); }); }
