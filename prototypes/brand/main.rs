#[path = "mini.rs"]
mod mini;
use mini::*;

fn main() {
    scope(|db| {
        // An input survives a setter; it is of this database for as long as the database is.
        let cell = db.new_cell(20);
        assert_eq!(db.get(cell), 20);
        {
            let foo = db.tracked(cell);
            assert_eq!(db.double(foo), 40);
            // A trait object, as a user's `&dyn Db` is.
            assert_eq!(user_query(&*db, foo), 40);
        }
        db.set(cell, 21);
        let foo = db.tracked(cell);
        assert_eq!(db.double(foo), 42);

        // Threads share the database, and the handles are of it.
        std::thread::scope(|threads| {
            let db: &Db<'_> = db;
            for _ in 0..2 {
                threads.spawn(move || assert_eq!(db.double(db.tracked(cell)), 42));
            }
        });

        // Two databases at once, each with its own handles.
        scope(|other| {
            let theirs = other.new_cell(5);
            assert_eq!(other.get(theirs), 5);
            assert_eq!(db.get(cell), 21);
        });
    });
    println!("brand prototype: the positive cases hold");
}
