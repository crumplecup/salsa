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

#[salsa::tracked(returns(copy), cycle_initial = |_, _, _, _| 0)]
fn u<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<u32, salsa::Stopped> {
    let w = *w::in_query(query, input)?;
    if w == 1 {
        c::in_query(query, input)?;
    }
    Ok(Input::phase_in(query.slotted(input), query))
}

#[salsa::tracked(returns(copy), cycle_initial = |_, _, _, _| 0)]
fn w<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<u32, salsa::Stopped> {
    Ok((*u::in_query(query, input)?).max(1))
}

#[salsa::tracked(cycle_initial = |_, _, _, _| ())]
fn c<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<(), salsa::Stopped> {
    if Input::phase_in(query.slotted(input), query) == 3 {
        // b finishes before c discovers its dependency on the outer a.
        b::in_query(query, input)?;
        a::in_query(query, input)?;
    };
    Ok(())
}

#[salsa::tracked(cycle_initial = |_, _, _, _| ())]
fn b<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<(), salsa::Stopped> {
    c::in_query(query, input)?;
    Ok(())
}

#[salsa::tracked(returns(copy), cycle_initial = |_, _, _, _| None, cycle_fn = recover)]
fn a<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<Option<salsa::Detached<Literal<'static>, TestDb>>, salsa::Stopped> {
    Ok(if *choose::in_query(query, input)? == 0 {
        a::in_query(query, input)?;
        let payload = Input::payload_in(query.slotted(input), query);
        Some({
            let made = Literal::new_in(query, payload).key();
            query.detach(made)
        })
    } else {
        // w's old dependencies validate c, but its fresh execution omits c.
        // b then adds a as a cycle head without carrying a's previous inputs.
        w::in_query(query, input)?;
        b::in_query(query, input)?;
        None
    })
}

#[salsa::tracked(returns(copy), cycle_initial = |_, _, _, _| 99)]
fn choose<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<u32, salsa::Stopped> {
    Ok(if *choose::in_query(query, input)? == 99 {
        a::in_query(query, input)?;
        0
    } else {
        1
    })
}

fn recover(
    query: &mut salsa::Query<'_, '_, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    _cycle: &salsa::Cycle,
    previous: salsa::Provisional<'_, Option<salsa::Detached<Literal<'static>, TestDb>>>,
    current: Option<salsa::Detached<Literal<'static>, TestDb>>,
    input: Input,
) -> Option<salsa::Detached<Literal<'static>, TestDb>> {
    let previous = *previous.value();
    {
        let input = query.adopt(input).unwrap();
        if Input::read_previous_in_recovery_in(query.slotted(input), query)
            && let Some(previous) = &previous
        {
            {
                let arg = query.attach::<Literal<'static>>(*previous).unwrap();
                read_previous_literal::in_query(query, input, arg)
            }
            .unwrap();
        }
    };
    current.or(previous)
}

#[salsa::tracked(returns(copy))]
fn read_previous_literal<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
    literal: salsa::Branded<'db, 'b, Literal<'db>>,
) -> Result<u32, salsa::Stopped> {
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
    let (mut db, mut outside) = TestDb::open();
    let input = outside
        .session(&db, |session| {
            let made = Input::new_in(session, 1, 666, read_previous_in_recovery).key();
            session.detach(made)
        })
        .unwrap();

    // Warm from u, then enter the old cycle from w through a.
    outside
        .session(&db, |session| {
            {
                let arg = session.attach(input).unwrap();
                u::in_session(session, arg)
            }
            .unwrap();
        })
        .unwrap();
    Input::set_phase(&mut outside, input, &mut db)
        .unwrap()
        .to(3);
    let a = |outside: &mut salsa::Outside<TestDb>, db: &TestDb| {
        outside
            .session(db, |session| {
                {
                    let arg = session.attach(input).unwrap();
                    a::in_session(session, arg)
                }
                .unwrap()
                .map(|literal| {
                    Literal::value_in(
                        {
                            let made = session.attach::<Literal<'static>>(literal).unwrap();
                            session.slotted(made)
                        },
                        session,
                    )
                })
            })
            .unwrap()
    };
    assert!(a(&mut outside, &db).is_some());

    // Recovery retained the old literal; its dependency must be revalidated.
    Input::set_payload(&mut outside, input, &mut db)
        .unwrap()
        .to(444);
    assert_eq!(a(&mut outside, &db), None);
}
