// Shuttle doesn't support panics inside its runtime.
#![cfg(not(shuttle))]

use salsa::Setter;

use crate::KnobsDatabase;
use crate::sync::thread;

trait Needs:
    salsa::Database
    + KnobsDatabase
    + salsa::Has<Input>
    + salsa::Has<owner>
    + salsa::Has<participant>
    + salsa::Has<inner>
{
}

crate::setup::knobs!(jars(Input, owner, participant, inner));

impl Needs for Knobs {}

#[salsa::input]
struct Input {
    #[returns(copy)]
    epoch: u32,
    #[returns(copy)]
    nested: bool,
}

#[derive(Clone, Debug, Eq)]
struct Value {
    epoch: u32,
    value: u32,
}

impl PartialEq for Value {
    fn eq(&self, other: &Self) -> bool {
        // Fixpoint comparisons stay within one epoch. Comparing against the old
        // memo during backdating panics after the participant has finalized.
        if self.epoch != other.epoch {
            panic!("panic during backdating after convergence");
        }
        self.value == other.value
    }
}

#[salsa::tracked(returns(clone), cycle_initial = initial_owner)]
fn owner<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<Value, salsa::Failed> {
    Ok(Value {
        epoch: Input::epoch_in(query.slotted(input), query),
        value: *participant::in_query(query, input)?,
    })
}

fn initial_owner(
    db: &impl Needs,
    _: salsa::Id,
    _last_provisional_value: Option<&Result<Value, salsa::Failed>>,
    input: Input,
) -> Result<Value, salsa::Failed> {
    let epoch = salsa::with_query(db, |query| {
        Input::epoch_in(query.slotted(query.adopt(input).unwrap()), query)
    })
    .unwrap();
    Ok(Value { epoch, value: 0 })
}

#[salsa::tracked(returns(copy), cycle_initial = |_, _, _, _| Ok(0))]
fn participant<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<u32, salsa::Failed> {
    let slot = query.slotted(input);
    if Input::epoch_in(slot, query) == 1 {
        query.db().signal(1);
        query.db().wait_for(2);
    }
    let mut value = owner::in_query(query, input)?.value;
    if Input::nested_in(slot, query) {
        value = value.max(*inner::in_query(query, input)?);
    }
    Ok((value + 1).min(3))
}

#[salsa::tracked(returns(copy), cycle_initial = |_, _, _, _| Ok(0))]
fn inner<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<u32, salsa::Failed> {
    Ok(*participant::in_query(query, input)?)
}

// Regression test for panic propagation when two threads evaluate mutually
// recursive queries. The test first caches their results, changes an input, then
// starts one thread evaluating `participant` and another evaluating `owner`.
// The cycle converges, but `owner` panics when comparing its new result with the
// cached result from the previous revision. The waiting participant thread must
// also report a panic, rather than successfully returning a value.
//
// Internally, `participant` transfers its claim to `owner` and waits for it.
// Previously, this wait discarded `WaitResult::Panicked` and retried the fetch,
// which returned the already-finalized participant memo. It must instead
// propagate `Cancelled::PropagatedPanic`.
#[test]
fn transfer_wait_propagates_panic_after_convergence() {
    check_transfer_wait_propagates_panic(false);
}

#[test]
fn nested_transfer_wait_propagates_panic_after_convergence() {
    // In addition to owner -> participant -> owner, form participant -> inner ->
    // participant so that a cycle head transfers through try_complete_cycle_head.
    check_transfer_wait_propagates_panic(true);
}

fn check_transfer_wait_propagates_panic(nested: bool) {
    let mut db = Knobs::default();
    let input = make!(&db, Input, 0, nested);
    assert_eq!(ask!(&db, owner, input).value, 3);

    input.set_epoch(&mut db).to(1);
    let db_waiter = db.clone();
    let db_owner = db.clone();
    db_owner.signal_on_will_block(2);

    // Start the participant first, then make the owner block on it. The
    // participant closes the cycle and transfers its claim to the owner.
    let waiter = thread::spawn(move || ask!(&db_waiter, participant, input));
    db.wait_for(1);
    let owner = thread::spawn(move || ask!(&db_owner, owner, input));

    let owner_result = owner.join();
    let waiter_result = waiter.join();
    let owner_panic = owner_result.expect_err("the owner should panic while backdating");
    assert_eq!(
        owner_panic.downcast_ref::<&str>(),
        Some(&"panic during backdating after convergence")
    );
    let waiter_panic = waiter_result.expect_err("the transfer wait should propagate the panic");
    assert!(matches!(
        waiter_panic.downcast_ref::<salsa::Cancelled>(),
        Some(salsa::Cancelled::PropagatedPanic)
    ));
}
