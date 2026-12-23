mod common;

use common::LogDatabase;
use expect_test::expect;
use salsa::{Database, Setter};

trait Needs:
    salsa::Database
    + salsa::Has<Owner<'static>>
    + salsa::Has<Input>
    + salsa::Has<AssignInput>
    + salsa::Has<Child<'static>>
    + salsa::Has<overridable>
    + salsa::Has<specify_over_derived_memo>
    + salsa::Has<assign_before_later_input>
{
}

common::discard_logger_database!(
    jars(
        Owner<'static>,
        Input,
        AssignInput,
        Child<'static>,
        overridable,
        specify_over_derived_memo,
        assign_before_later_input,
    )
);

impl Needs for DiscardLoggerDatabase {}

#[salsa::tracked]
struct Owner<'db> {
    #[returns(copy)]
    value: u32,
}

#[salsa::input]
struct Input {
    #[returns(copy)]
    specify: bool,
}

#[salsa::input]
struct AssignInput {
    #[returns(copy)]
    later: u32,
}

#[salsa::tracked]
struct Child<'db> {
    #[returns(copy)]
    value: u32,
}

#[salsa::tracked(returns(copy), specify)]
fn overridable<'db>(db: &'db impl Needs, owner: Owner<'db>) -> salsa::Detached<Child<'static>, _> {
    salsa::with_query(db, |query| {
        query.detach(
            query
                .adopt({ Child::new(db, owner.value(db) + 10) })
                .unwrap(),
        )
    })
    .unwrap()
}

#[salsa::tracked(returns(copy))]
fn specify_over_derived_memo(
    db: &impl Needs,
    input: Input,
) -> (
    salsa::Detached<Child<'static>, _>,
    salsa::Detached<Child<'static>, _>,
) {
    let owner = Owner::new(db, 1);
    let derived = overridable(db, owner);
    if input.specify(db) {
        salsa::with_query(db, |query| {
            let replacement = query.detach(query.adopt(Child::new(db, 99)).unwrap());
            overridable::specify(db, owner, replacement);
            (replacement, overridable(db, owner))
        })
        .unwrap()
    } else {
        (derived, derived)
    }
}

#[salsa::tracked(returns(copy))]
fn assign_before_later_input(
    db: &impl Needs,
    input: AssignInput,
) -> (
    salsa::Detached<Owner<'static>, _>,
    salsa::Detached<Child<'static>, _>,
) {
    salsa::with_query(db, |query| {
        let owner = Owner::new(db, 2);
        let child = query.detach(query.adopt(Child::new(db, 77)).unwrap());
        overridable::specify(db, owner, child);
        input.later(db);
        (query.detach(query.adopt(owner).unwrap()), child)
    })
    .unwrap()
}

#[test]
fn specify_preserves_current_derived_memo() {
    let mut db = DiscardLoggerDatabase::default();
    let input = Input::new(&db, false);

    let (returned, stored) = specify_over_derived_memo(&db, input);
    assert_eq!(returned.to_db(&db).value(&db), 11);
    assert_eq!(stored.to_db(&db).value(&db), 11);
    db.assert_logs(expect!["[]"]);

    input.set_specify(&mut db).to(true);

    let (returned, stored) = specify_over_derived_memo(&db, input);
    assert_eq!(returned.to_db(&db).value(&db), 99);
    assert_eq!(stored.to_db(&db).value(&db), 11);
    db.assert_logs(expect!["[]"]);

    db.synthetic_write(salsa::Durability::LOW);

    let (returned, stored) = specify_over_derived_memo(&db, input);
    assert_eq!(returned.to_db(&db).value(&db), 99);
    assert_eq!(stored.to_db(&db).value(&db), 11);
    db.assert_logs(expect!["[]"]);
}

#[test]
fn unconditional_specify_retains_output_ownership() {
    let mut db = DiscardLoggerDatabase::default();
    let input = AssignInput::new(&db, 0);

    let (owner, child) = assign_before_later_input(&db, input);
    assert!(overridable(&db, owner.to_db(&db)) == child);

    // Validation marks `overridable` current before discovering that `later` changed.
    // Re-execution must be able to call `specify` unconditionally without replacing the memo,
    // while still recording that `assign_before_later_input` owns the specified output.
    input.set_later(&mut db).to(1);
    let (owner, child) = assign_before_later_input(&db, input);
    assert!(overridable(&db, owner.to_db(&db)) == child);

    // If the no-op `specify` above failed to re-record its output, validating the outer query
    // would not validate `overridable`, which would then execute its one-shot implementation.
    db.synthetic_write(salsa::Durability::LOW);
    let (owner, child) = assign_before_later_input(&db, input);
    assert!(overridable(&db, owner.to_db(&db)) == child);
}
