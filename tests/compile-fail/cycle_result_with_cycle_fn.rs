//! `cycle_result` with `cycle_fn` but no `cycle_initial` is an error that points at the attribute, not a panic of the
//! macro.

#[salsa::tracked(cycle_fn = recover, cycle_result = 0)]
fn query(_db: &impl salsa::Database) -> Result<u32, salsa::Stopped> {
    Ok(0)
}

fn recover(
    _db: &impl salsa::Database,
    _cycle: &salsa::Cycle,
    _last: salsa::Provisional<'_, u32>,
    value: u32,
) -> u32 {
    value
}

fn main() {}
