//! A function that recovers from cycles owns the round that it runs under, and its `Query` says so: a `Query` that says nothing of it
//! is a member's.

#[salsa::tracked(cycle_result = 0)]
fn query<'db, 'b>(
    _query: &mut salsa::Query<'db, 'b, '_, impl salsa::Database>,
) -> Result<u32, salsa::Stopped> {
    Ok(0)
}

fn main() {}
