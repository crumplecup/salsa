//! Test for stale cycle heads when nested cycles are discovered incrementally.
//!
//! Scenario from ty:

trait Needs:
    salsa::Database
    + salsa::Has<Input>
    + salsa::Has<query_e>
    + salsa::Has<query_c>
    + salsa::Has<query_d>
    + salsa::Has<query_b>
    + salsa::Has<query_a>
    + salsa::Has<query_x>
{
}

#[salsa::db(jars(Input, query_e, query_c, query_d, query_b, query_a, query_x))]
#[derive(Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl TestDb {
    fn open() -> (Self, salsa::Outside<Self>) {
        let (storage, outside) = salsa::Storage::open();
        (Self { storage }, outside)
    }
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}
/// ```txt
/// E -> C -> D -> B -> A -> B (cycle)
///                     -- A completes, heads = [B]
/// E -> C -> D -> B -> C (cycle)
///                  -> D (cycle)
///                -- B completes, heads = [B, C, D]
/// E -> C -> D -> E (cycle)
///           -- D completes, heads = [E, B, C, D]
/// E -> C
///      -- C completes, heads = [E, B, C, D]
/// E -> X -> A
///      -- X completes, heads = [B]
/// ```
///
/// Note how `X` only depends on `B`, but not on `E`, unless we collect the cycle heads transitively,
/// which is what this test is asserting.

#[salsa::input]
struct Input {
    #[returns(copy)]
    value: u32,
}

// Outer cycle head - should iterate
#[salsa::tracked(returns(copy), cycle_initial = initial_zero)]
fn query_e<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<u32, salsa::Stopped> {
    // First call C to establish the nested cycles
    let c_val = *query_c::in_query(query, input)?;

    // Then later call X which will read A with stale cycle heads
    // By this point, A has already completed and memoized with cycle_heads=[B]
    // But E is still on the stack
    let x_val = *query_x::in_query(query, input)?;

    Ok(c_val.min(x_val))
}

#[salsa::tracked(returns(copy), cycle_initial = initial_zero)]
fn query_c<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<u32, salsa::Stopped> {
    Ok(*query_d::in_query(query, input)?)
}

#[salsa::tracked(returns(copy), cycle_initial = initial_zero)]
fn query_d<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<u32, salsa::Stopped> {
    let b_val = *query_b::in_query(query, input)?;

    // Create cycle back to E
    let e_val = *query_e::in_query(query, input)?;

    Ok(b_val.min(e_val))
}

#[salsa::tracked(returns(copy), cycle_initial = initial_zero)]
fn query_b<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<u32, salsa::Stopped> {
    // First call A - this will detect A<->B cycle and A will complete
    let a_val = *query_a::in_query(query, input)?;

    let c_val = *query_c::in_query(query, input)?;
    let d_val = *query_d::in_query(query, input)?;

    // Then read C - this reveals B is part of C's cycle
    Ok((a_val + d_val + c_val).min(50))
}

#[salsa::tracked(returns(copy), cycle_initial = initial_zero)]
fn query_a<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<u32, salsa::Stopped> {
    // Read B to create A<->B cycle
    let b_val = *query_b::in_query(query, input)?;

    // Also read input
    let val = Input::value_in(query.slotted(input), query);

    Ok(b_val.max(val))
}

#[salsa::tracked(returns(copy), cycle_initial = initial_zero)]
fn query_x<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<u32, salsa::Stopped> {
    // This reads A's memoized result which has stale cycle_heads
    Ok(*query_a::in_query(query, input)?)
}

fn initial_zero(
    _query: &mut salsa::Query<'_, '_, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    _id: salsa::Id,
    _last_provisional_value: Option<salsa::Provisional<'_, u32>>,
    _input: Input,
) -> u32 {
    0
}

#[test]
fn run() {
    let (db, mut outside) = TestDb::open();
    let result = outside
        .session(&db, |session| {
            let input = Input::new_in(session, 50).key();
            query_e::in_session(session, input).unwrap()
        })
        .unwrap();
    assert_eq!(result, 0);
}
