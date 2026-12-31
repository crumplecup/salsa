//! A function that recovers from cycles runs under a round of its own, which only the `Query` that proves a query is running is the
//! proof of: it is not written with the database alone.

#[salsa::tracked(cycle_result = 0)]
fn query(_db: &impl salsa::Database) -> Result<u32, salsa::Stopped> {
    Ok(0)
}

fn main() {}
