#[path = "mini.rs"]
mod mini;
use mini::*;
fn main() { scope(|a| { scope(|b| { let c = a.new_cell(1); let f = a.tracked(c); b.double(f); }); }); }
