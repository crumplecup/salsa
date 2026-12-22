#[path = "mini.rs"]
mod mini;
use mini::*;
fn run(job: Box<dyn FnOnce() + Send + 'static>) { job() }
fn main() { scope(|db| { let c = db.new_cell(1); let db: &Db<'_> = db; run(Box::new(move || { db.get(c); })); }); }
