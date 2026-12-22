#[path = "mini.rs"]
mod mini;
use mini::*;
fn main() { scope(|db| { let c = db.new_cell(1); let f = db.tracked(c); db.set(c, 2); db.double(f); }); }
