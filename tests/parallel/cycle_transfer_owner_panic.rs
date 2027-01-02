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
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<Value, salsa::Stopped> {
    Ok(Value {
        epoch: Input::epoch_in(query.slotted(input), query),
        value: *participant::in_query(query, input)?,
    })
}

fn initial_owner(
    query: &mut salsa::Query<'_, '_, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    _: salsa::Id,
    _last_provisional_value: Option<salsa::Provisional<'_, Value>>,
    input: Input,
) -> Value {
    let epoch = { Input::epoch_in(query.slotted(query.adopt(input).unwrap()), query) };
    Value { epoch, value: 0 }
}

#[salsa::tracked(returns(copy), cycle_initial = |_, _, _, _| 0)]
fn participant<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<u32, salsa::Stopped> {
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

#[salsa::tracked(returns(copy), cycle_initial = |_, _, _, _| 0)]
fn inner<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<u32, salsa::Stopped> {
    Ok(*participant::in_query(query, input)?)
}

// A thread that waits for a member of a cycle is told when the head of the cycle panics. The member's claim is kept for the head,
// so it is the head that gives it up as it unwinds.
//
// The test first caches the results, changes an input, and has one thread compute the cycle from `owner` while another asks for
// `participant`, which it has to wait for. The cycle converges, and `owner` panics when comparing its new result with the cached
// one. The waiting thread must report a panic too, rather than successfully returning a value.
#[test]
fn a_waiter_for_a_member_is_told_that_the_head_panicked() {
    check_waiter_is_told(false);
}

#[test]
fn a_waiter_for_a_member_is_told_through_a_nested_head() {
    // In addition to owner -> participant -> owner, form participant -> inner -> participant.
    check_waiter_is_told(true);
}

fn check_waiter_is_told(nested: bool) {
    let (mut db, mut db_outside) = Knobs::open();
    let input = make!(db_outside, &db, Input, 0, nested);
    assert_eq!(ask!(db_outside, &db, owner, input).value, 3);

    Input::set_epoch(&mut db_outside, input, &mut db)
        .unwrap()
        .to(1);
    let db_waiter = db.clone();
    let mut db_waiter_outside = db_outside.another();
    let db_owner = db.clone();
    let mut db_owner_outside = db_outside.another();
    db_waiter.signal_on_will_block(2);

    // The owner computes the participant, which signals once it has its claim and goes on only when the waiter waits for it.
    let owner = thread::spawn(move || ask!(db_owner_outside, &db_owner, owner, input));
    db.wait_for(1);
    let waiter = thread::spawn(move || ask!(db_waiter_outside, &db_waiter, participant, input));

    let owner_result = owner.join();
    let waiter_result = waiter.join();
    let owner_panic = owner_result.expect_err("the owner should panic while backdating");
    assert_eq!(
        owner_panic.downcast_ref::<&str>(),
        Some(&"panic during backdating after convergence")
    );
    let waiter_panic = waiter_result.expect_err("the wait should propagate the panic");
    assert!(matches!(
        waiter_panic.downcast_ref::<salsa::Cancelled>(),
        Some(salsa::Cancelled::PropagatedPanic)
    ));
}
