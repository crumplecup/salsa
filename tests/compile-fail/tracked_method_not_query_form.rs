//! A tracked method is written for the query that runs it: its first argument is the `Query`,
//! and it has no receiver. The database form, with a receiver or without, is not one.

#[salsa::tracked]
struct Tracked<'db> {
    field: u32,
}

#[salsa::tracked]
impl<'db> Tracked<'db> {
    #[salsa::tracked]
    fn with_receiver(self, db: &impl salsa::Database) -> Result<(), salsa::Stopped> {
Ok(())}

    #[salsa::tracked]
    fn with_database(db: &impl salsa::Database) -> Result<(), salsa::Stopped> {
Ok(())}

    #[salsa::tracked]
    fn no_args() -> Result<(), salsa::Stopped> {
Ok(())}
}

fn main() {}
