#[path = "mini.rs"]
mod mini;
use mini::*;
fn main() { let c = scope(|db| db.new_cell(1)); let _ = c; }
