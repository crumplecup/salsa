//! A function that does not recover from cycles is a member of the ones that it is in: its `Query` does not say `Owns`.

#[salsa::tracked]
fn query<'db, 'b>(
    _query: &mut salsa::Query<'db, 'b, '_, impl salsa::Database, salsa::Anyone, salsa::Owns>,
) -> Result<u32, salsa::Stopped> {
    Ok(0)
}

fn main() {}
