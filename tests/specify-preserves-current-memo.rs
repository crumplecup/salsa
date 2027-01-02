mod common;

use common::LogDatabase;
use expect_test::expect;
use salsa::{Database, Setter};

trait Needs:
    salsa::Database
    + salsa::Identity<Is = DiscardLoggerDatabase>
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
fn overridable<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    owner: salsa::Branded<'db, 'b, Owner<'db>>,
) -> Result<salsa::Detached<Child<'static>, DiscardLoggerDatabase>, salsa::Stopped> {
    let value = Owner::value_in(query.slotted(owner), query);
    Ok({
        let made = Child::new_in(query, value + 10).slotted().key();
        query.detach(made)
    })
}

/// The child that was derived and the one that was specified.
type Children = (
    salsa::Detached<Child<'static>, DiscardLoggerDatabase>,
    salsa::Detached<Child<'static>, DiscardLoggerDatabase>,
);

#[salsa::tracked(returns(copy))]
fn specify_over_derived_memo<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<Children, salsa::Stopped> {
    let owner = Owner::new_in(query, 1);
    let derived = *overridable::in_query(query, owner.slotted().key())?;
    Ok(if Input::specify_in(query.slotted(input), query) {
        let replacement = Child::new_in(query, 99);
        let owner =
            overridable::specify_in(query, owner, query.detach(replacement.slotted().key()));
        (
            query.detach(replacement.slotted().key()),
            *overridable::in_query(query, owner.key())?,
        )
    } else {
        (derived, derived)
    })
}

/// The owner, and the child assigned to it.
type OwnerAndChild = (
    salsa::Detached<Owner<'static>, DiscardLoggerDatabase>,
    salsa::Detached<Child<'static>, DiscardLoggerDatabase>,
);

#[salsa::tracked(returns(copy))]
fn assign_before_later_input<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, AssignInput>,
) -> Result<OwnerAndChild, salsa::Stopped> {
    let owner = Owner::new_in(query, 2);
    let made = Child::new_in(query, 77).slotted().key();
    let child = query.detach(made);
    let owner = overridable::specify_in(query, owner, child);
    AssignInput::later_in(query.slotted(input), query);
    Ok((query.detach(owner.key()), child))
}

/// The value of a child that a query kept.
fn value_of(
    session: &mut salsa::Session<'_, '_, '_, DiscardLoggerDatabase, salsa::Outer>,
    child: salsa::Detached<Child<'static>, DiscardLoggerDatabase>,
) -> u32 {
    Child::value_in(
        session.slotted(session.attach::<Child<'static>>(child).unwrap()),
        session,
    )
}

#[test]
fn specify_preserves_current_derived_memo() {
    let (mut db, mut outside) = DiscardLoggerDatabase::open();
    let input = outside
        .session(&db, |session| {
            let made = Input::new_in(session, false).key();
            session.detach(made)
        })
        .unwrap();
    // The values of what the query returned and what it stored.
    let run = |outside: &mut salsa::Outside<_>, db: &DiscardLoggerDatabase| {
        outside
            .session(db, |session| {
                let (returned, stored) =
                    specify_over_derived_memo::in_session(session, session.attach(input).unwrap())
                        .unwrap();
                (value_of(session, returned), value_of(session, stored))
            })
            .unwrap()
    };

    assert_eq!(run(&mut outside, &db), (11, 11));
    db.assert_logs(expect!["[]"]);

    Input::set_specify(&mut outside, input, &mut db)
        .unwrap()
        .to(true);

    assert_eq!(run(&mut outside, &db), (99, 11));
    db.assert_logs(expect!["[]"]);

    db.synthetic_write(&mut outside, salsa::Changeable::LOW);

    assert_eq!(run(&mut outside, &db), (99, 11));
    db.assert_logs(expect!["[]"]);
}

#[test]
fn unconditional_specify_retains_output_ownership() {
    let (mut db, mut outside) = DiscardLoggerDatabase::open();
    let input = outside
        .session(&db, |session| {
            let made = AssignInput::new_in(session, 0).key();
            session.detach(made)
        })
        .unwrap();
    // Whether what `overridable` reads for the owner is the child that was specified.
    let specified = |outside: &mut salsa::Outside<_>, db: &DiscardLoggerDatabase| {
        outside
            .session(db, |session| {
                let (owner, child) =
                    assign_before_later_input::in_session(session, session.attach(input).unwrap())
                        .unwrap();
                let owner = session.attach::<Owner<'static>>(owner).unwrap();
                overridable::in_session(session, owner).unwrap() == child
            })
            .unwrap()
    };

    assert!(specified(&mut outside, &db));

    // Validation marks `overridable` current before discovering that `later` changed.
    // Re-execution must be able to call `specify` unconditionally without replacing the memo,
    // while still recording that `assign_before_later_input` owns the specified output.
    AssignInput::set_later(&mut outside, input, &mut db)
        .unwrap()
        .to(1);
    assert!(specified(&mut outside, &db));

    // If the no-op `specify` above failed to re-record its output, validating the outer query
    // would not validate `overridable`, which would then execute its one-shot implementation.
    db.synthetic_write(&mut outside, salsa::Changeable::LOW);
    assert!(specified(&mut outside, &db));
}
