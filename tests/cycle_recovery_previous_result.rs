//! Regression test for <https://github.com/salsa-rs/salsa/issues/1337>.
//!
//! Cycle recovery can retain a previous iteration's result even when the current
//! body no longer reads its inputs. Passing that result to recovery must record
//! its dependencies, just as an ordinary query read would.
//!
//! Here, an iteration of `a` creates a literal from `Input::payload`. A later
//! iteration returns `None`, but recovery retains the previous literal. Retroactive
//! cycle-head discovery through `b` makes `a` a cycle head without carrying over
//! the earlier payload dependency through ordinary dependency flattening.
//!
//! Changing `payload` must invalidate the retained result. On recomputation,
//! `choose` still returns `1`, and the new revision's cycle starts from `None`, so
//! `a` returns `None`. Without the fix, Salsa loses the payload dependency, and
//! reading the old literal panics because it was not revalidated for the new revision.

use salsa::Setter;

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<Input>
    + salsa::Has<Literal<'static>>
    + salsa::Has<u>
    + salsa::Has<w>
    + salsa::Has<c>
    + salsa::Has<b>
    + salsa::Has<a>
    + salsa::Has<choose>
    + salsa::Has<read_previous_literal>
{
}

#[salsa::db(jars(Input, Literal<'static>, u, w, c, b, a, choose, read_previous_literal))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

#[salsa::input]
struct Input {
    #[returns(copy)]
    phase: u32,
    #[returns(copy)]
    payload: u32,
    #[returns(copy)]
    read_previous_in_recovery: bool,
}

#[salsa::interned]
struct Literal<'db> {
    #[returns(copy)]
    value: u32,
}

#[salsa::tracked(returns(copy), cycle_initial = |_, _, _, _| Ok(0))]
fn u<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<u32, salsa::Failed> {
    let w = *w::in_query(query, input)?;
    if w == 1 {
        c::in_query(query, input)?;
    }
    Ok(Input::phase_in(query.slotted(input), query))
}

#[salsa::tracked(returns(copy), cycle_initial = |_, _, _, _| Ok(0))]
fn w<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<u32, salsa::Failed> {
    Ok((*u::in_query(query, input)?).max(1))
}

#[salsa::tracked(cycle_initial = |_, _, _, _| Ok(()))]
fn c<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<(), salsa::Failed> {
    if Input::phase_in(query.slotted(input), query) == 3 {
        // b finishes before c discovers its dependency on the outer a.
        b::in_query(query, input)?;
        a::in_query(query, input)?;
    };
    Ok(())
}

#[salsa::tracked(cycle_initial = |_, _, _, _| Ok(()))]
fn b<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<(), salsa::Failed> {
    c::in_query(query, input)?;
    Ok(())
}

#[salsa::tracked(returns(copy), cycle_initial = |_, _, _, _| Ok(None), cycle_fn = recover)]
fn a<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<Option<salsa::Detached<Literal<'static>, TestDb>>, salsa::Failed> {
    Ok(if *choose::in_query(query, input)? == 0 {
        a::in_query(query, input)?;
        let payload = Input::payload_in(query.slotted(input), query);
        Some(query.detach(Literal::new_in(query, payload).key()))
    } else {
        // w's old dependencies validate c, but its fresh execution omits c.
        // b then adds a as a cycle head without carrying a's previous inputs.
        w::in_query(query, input)?;
        b::in_query(query, input)?;
        None
    })
}

#[salsa::tracked(returns(copy), cycle_initial = |_, _, _, _| Ok(99))]
fn choose<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<u32, salsa::Failed> {
    Ok(if *choose::in_query(query, input)? == 99 {
        a::in_query(query, input)?;
        0
    } else {
        1
    })
}

fn recover(
    db: &impl Needs,
    _cycle: &salsa::Cycle,
    previous: &Result<Option<salsa::Detached<Literal<'static>, TestDb>>, salsa::Failed>,
    current: Result<Option<salsa::Detached<Literal<'static>, TestDb>>, salsa::Failed>,
    input: Input,
) -> Result<Option<salsa::Detached<Literal<'static>, TestDb>>, salsa::Failed> {
    let previous = previous.clone()?;
    let current = current?;
    salsa::with_query(db, |query| {
        let input = query.adopt(input).unwrap();
        if Input::read_previous_in_recovery_in(query.slotted(input), query)
            && let Some(previous) = &previous
        {
            read_previous_literal::in_query(
                query,
                input,
                query.attach::<Literal<'static>>(*previous).unwrap(),
            )
            .unwrap();
        }
    })
    .unwrap();
    Ok(current.or(previous))
}

#[salsa::tracked(returns(copy))]
fn read_previous_literal<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
    literal: salsa::Branded<'db, 'b, Literal<'db>>,
) -> Result<u32, salsa::Failed> {
    // Changing the payload forces this query to execute during validation. The
    // previous result's dependencies must be validated before it reads the literal.
    Input::payload_in(query.slotted(input), query);
    Ok(Literal::value_in(query.slotted(literal), query))
}

#[test]
fn recovery_retains_inputs_with_retroactive_cycle_heads() {
    check_recovery_retains_inputs(false);
}

#[test]
fn recovery_validates_previous_inputs_before_tracked_reads() {
    check_recovery_retains_inputs(true);
}

fn check_recovery_retains_inputs(read_previous_in_recovery: bool) {
    let mut db = TestDb::default();
    let input = salsa::with_session(&db, |session| {
        session
            .detach(Input::new_in(session, 1, 666, read_previous_in_recovery).key())
            .to_db(&db)
    })
    .unwrap();

    // Warm from u, then enter the old cycle from w through a.
    salsa::with_session(&db, |session| {
        u::in_session(session, session.adopt(input).unwrap()).unwrap();
    })
    .unwrap();
    input.set_phase(&mut db).to(3);
    let a = |db: &TestDb| {
        salsa::with_session(db, |session| {
            a::in_session(session, session.adopt(input).unwrap())
                .unwrap()
                .map(|literal| {
                    Literal::value_in(
                        session.slotted(session.attach::<Literal<'static>>(literal).unwrap()),
                        session,
                    )
                })
        })
        .unwrap()
    };
    assert!(a(&db).is_some());

    // Recovery retained the old literal; its dependency must be revalidated.
    input.set_payload(&mut db).to(444);
    assert_eq!(a(&db), None);
}
