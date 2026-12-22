#[path = "mini.rs"]
mod mini;
use mini::*;
fn main() { scope(|db| { let c = db.new_cell(1); let db: &Db<'_> = db; std::thread::spawn(move || db.get(c)); }); }
