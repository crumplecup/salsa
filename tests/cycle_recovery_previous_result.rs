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

#[salsa::tracked(returns(copy), cycle_initial = |_, _, _, _| 0)]
fn u(db: &impl Needs, input: Input) -> u32 {
    let w = w(db, input);
    if w == 1 {
        c(db, input);
    }
    input.phase(db)
}

#[salsa::tracked(returns(copy), cycle_initial = |_, _, _, _| 0)]
fn w(db: &impl Needs, input: Input) -> u32 {
    u(db, input).max(1)
}

#[salsa::tracked(cycle_initial = |_, _, _, _| ())]
fn c(db: &impl Needs, input: Input) {
    if input.phase(db) == 3 {
        // b finishes before c discovers its dependency on the outer a.
        b(db, input);
        a(db, input);
    }
}

#[salsa::tracked(cycle_initial = |_, _, _, _| ())]
fn b(db: &impl Needs, input: Input) {
    c(db, input);
}

#[salsa::tracked(returns(copy), cycle_initial = |_, _, _, _| None, cycle_fn = recover)]
fn a(db: &impl Needs, input: Input) -> Option<salsa::Detached<Literal<'static>, _>> {
    salsa::with_query(db, |query| {
        {
            if choose(db, input) == 0 {
                a(db, input);
                Some(Literal::new(db, input.payload(db)))
            } else {
                // w's old dependencies validate c, but its fresh execution omits c.
                // b then adds a as a cycle head without carrying a's previous inputs.
                w(db, input);
                b(db, input);
                None
            }
        }
        .map(|made| query.detach(query.adopt(made).unwrap()))
    })
    .unwrap()
}

#[salsa::tracked(returns(copy), cycle_initial = |_, _, _, _| 99)]
fn choose(db: &impl Needs, input: Input) -> u32 {
    if choose(db, input) == 99 {
        a(db, input);
        0
    } else {
        1
    }
}

fn recover(
    db: &impl Needs,
    _cycle: &salsa::Cycle,
    previous: &Option<salsa::Detached<Literal<'static>, TestDb>>,
    current: Option<salsa::Detached<Literal<'static>, TestDb>>,
    input: Input,
) -> Option<salsa::Detached<Literal<'static>, TestDb>> {
    if input.read_previous_in_recovery(db)
        && let Some(previous) = previous
    {
        read_previous_literal(db, input, *previous);
    }
    current.or(*previous)
}

#[salsa::tracked(returns(copy))]
fn read_previous_literal(
    db: &impl Needs,
    input: Input,
    literal: salsa::Detached<Literal<'static>, TestDb>,
) -> u32 {
    let literal = literal.to_db(db);

    // Changing the payload forces this query to execute during validation. The
    // previous result's dependencies must be validated before it reads the literal.
    input.payload(db);
    literal.value(db)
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
    let input = Input::new(&db, 1, 666, read_previous_in_recovery);

    // Warm from u, then enter the old cycle from w through a.
    u(&db, input);
    input.set_phase(&mut db).to(3);
    assert!(a(&db, input).is_some());

    // Recovery retained the old literal; its dependency must be revalidated.
    input.set_payload(&mut db).to(444);
    let result = a(&db, input).map(|literal| literal.to_db(&db).value(&db));
    assert_eq!(result, None);
}
