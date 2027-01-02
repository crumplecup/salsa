//! What says what a key holds is given a session of the role `Reading`, which cannot ask for a query: asking for one while a result is being
//! compared can ask for the very query that is being computed.

#[salsa::tracked(returns(copy))]
fn asked<'db, 'b>(
    _query: &mut salsa::Query<'db, 'b, '_, impl salsa::Database>,
) -> Result<u32, salsa::Stopped> {
    Ok(0)
}

fn describer<Db: salsa::Database + salsa::plumbing::StoresJar<asked>>(
    session: &mut salsa::Session<'_, '_, '_, Db, salsa::Reading>,
) {
    let _ = asked::in_session(session);
}

fn main() {}
