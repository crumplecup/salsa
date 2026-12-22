#[path = "mini.rs"]
mod mini;
use mini::*;

struct Snapshot<'b, 'r> {
    db: &'r Db<'b>,
}

fn main() {
    scope(|db| {
        let cell = db.new_cell(3);
        let snap = Snapshot { db: &*db };
        assert_eq!(snap.db.get(cell), 3);
    });
    println!("host-in-scope: holds");
}
