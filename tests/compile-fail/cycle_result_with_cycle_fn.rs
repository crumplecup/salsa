//! `cycle_result` with `cycle_fn` but no `cycle_initial` is an error that points at the attribute, not a panic of the
//! macro.

#[salsa::tracked(cycle_fn = recover, cycle_result = 0)]
fn query(_db: &impl salsa::Database) -> Result<u32, salsa::Failed> {
    Ok(0)
}

fn recover(
    _db: &impl salsa::Database,
    _cycle: &salsa::Cycle,
    _last: &Result<u32, salsa::Failed>,
    value: Result<u32, salsa::Failed>,
) -> Result<u32, salsa::Failed> {
    value
}

fn main() {}
