//! The value of an iteration that has not converged is not a plain reference, and only a round makes one: a callback that is given it
//! cannot pass it for a settled value, and nothing else can make one.

fn takes_a_settled_value(_value: &u32) {}

fn recover(
    _query: &mut salsa::Query<'_, '_, '_, impl salsa::Database>,
    _cycle: &salsa::Cycle,
    last: salsa::Provisional<'_, u32>,
    value: u32,
) -> u32 {
    takes_a_settled_value(last);
    value
}

fn made_by_hand(value: &u32) -> salsa::Provisional<'_, u32> {
    salsa::Provisional(value)
}

fn main() {}
