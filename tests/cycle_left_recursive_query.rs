#![cfg(feature = "accumulator")]

use common::LogDatabase;
use expect_test::expect;
use salsa::{Database, Durability, Id};

mod common;

trait Needs:
    salsa::Database
    + salsa::Identity<Is = ExecuteValidateLoggerDatabase>
    + salsa::Has<Interned<'static>>
    + salsa::Has<StableInput>
    + salsa::Has<query_a>
    + salsa::Has<query_b>
    + salsa::Has<query_x>
{
}

common::execute_validate_logger_database!(
    jars(Interned<'static>, StableInput, query_a, query_b, query_x)
);

impl Needs for ExecuteValidateLoggerDatabase {}

/// A new interned value, kept lifetime-free.
fn interned<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, impl salsa::Running>,
    value: u32,
) -> salsa::Detached<Interned<'static>, ExecuteValidateLoggerDatabase> {
    {
        let made = Interned::new_in(query, value).key();
        query.detach(made)
    }
}

#[salsa::tracked(returns(copy), cycle_initial=cycle_initial)]
fn query_a<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
) -> Result<salsa::Detached<Interned<'static>, ExecuteValidateLoggerDatabase>, salsa::Stopped> {
    let kept = *query_b::in_query(query)?;
    let value = Interned::value_in(
        {
            let made = query.attach::<Interned<'static>>(kept).unwrap();
            query.slotted(made)
        },
        query,
    );
    Ok(if value < 10 {
        interned(query, value + 1)
    } else {
        kept
    })
}

#[salsa::tracked(returns(copy))]
fn query_b<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<salsa::Detached<Interned<'static>, ExecuteValidateLoggerDatabase>, salsa::Stopped> {
    let kept = *query_a::in_query(query)?;
    {
        let arg = query.attach::<Interned<'static>>(kept).unwrap();
        query_x::in_query(query, arg)
    }?;
    Ok(kept)
}

#[salsa::tracked(returns(copy))]
fn query_x<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    _i: salsa::Branded<'db, 'b, Interned<'db>>,
) -> Result<(), salsa::Stopped> {
    stable(query);
    Ok(())
}

/// Reads the singleton, which is what keeps cycle-created values reusable.
fn stable<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, impl salsa::Running>,
) {
    StableInput::value_in(StableInput::get_in(query).unwrap(), query);
}

fn cycle_initial<D: Needs>(
    query: &mut salsa::Query<'_, '_, '_, D, salsa::Anyone, salsa::Owns>,
    _id: Id,
    _last_provisional_value: Option<
        salsa::Provisional<'_, salsa::Detached<Interned<'static>, <D as salsa::Identity>::Is>>,
    >,
) -> salsa::Detached<Interned<'static>, <D as salsa::Identity>::Is> {
    // A low-durability input keeps cycle-created values reusable without forcing
    // reexecution, so the test still covers validation ordering in the next revision.
    {
        stable(query);
        {
            let made = Interned::new_in(query, 0).key();
            query.detach(made)
        }
    }
}

#[salsa::interned]
struct Interned {
    #[returns(copy)]
    value: u32,
}

#[salsa::input(singleton)]
struct StableInput {
    #[returns(copy)]
    value: (),
}

fn run(
    outside: &mut salsa::Outside<ExecuteValidateLoggerDatabase>,
    db: &ExecuteValidateLoggerDatabase,
) -> u32 {
    outside
        .session(db, |session| {
            let result = query_a::in_session(session).unwrap();
            Interned::value_in(
                {
                    let made = session.attach::<Interned<'static>>(result).unwrap();
                    session.slotted(made)
                },
                session,
            )
        })
        .unwrap()
}

#[test_log::test]
fn the_test() {
    let (mut db, mut outside) = ExecuteValidateLoggerDatabase::open();
    outside
        .session(&db, |session| {
            StableInput::builder(())
                .durability(Durability::LOW)
                .new_in(session)
                .unwrap();
        })
        .unwrap();

    assert_eq!(run(&mut outside, &db), 10);

    db.clear_logs();
    db.synthetic_write(&mut outside, salsa::Changeable::HIGH);

    assert_eq!(run(&mut outside, &db), 10);

    // What this test captures is that the interned values **must** be validated before validating their corresponding `query_x` call.
    db.assert_logs(expect![[r#"
        [
            "salsa_event(DidValidateInternedValue { key: Interned(Id(180)), revision: R2 })",
            "salsa_event(DidValidateMemoizedValue { database_key: query_x(Id(180)) })",
            "salsa_event(DidValidateInternedValue { key: Interned(Id(181)), revision: R2 })",
            "salsa_event(DidValidateMemoizedValue { database_key: query_x(Id(181)) })",
            "salsa_event(DidValidateInternedValue { key: Interned(Id(182)), revision: R2 })",
            "salsa_event(DidValidateMemoizedValue { database_key: query_x(Id(182)) })",
            "salsa_event(DidValidateInternedValue { key: Interned(Id(183)), revision: R2 })",
            "salsa_event(DidValidateMemoizedValue { database_key: query_x(Id(183)) })",
            "salsa_event(DidValidateInternedValue { key: Interned(Id(184)), revision: R2 })",
            "salsa_event(DidValidateMemoizedValue { database_key: query_x(Id(184)) })",
            "salsa_event(DidValidateInternedValue { key: Interned(Id(185)), revision: R2 })",
            "salsa_event(DidValidateMemoizedValue { database_key: query_x(Id(185)) })",
            "salsa_event(DidValidateInternedValue { key: Interned(Id(186)), revision: R2 })",
            "salsa_event(DidValidateMemoizedValue { database_key: query_x(Id(186)) })",
            "salsa_event(DidValidateInternedValue { key: Interned(Id(187)), revision: R2 })",
            "salsa_event(DidValidateMemoizedValue { database_key: query_x(Id(187)) })",
            "salsa_event(DidValidateInternedValue { key: Interned(Id(188)), revision: R2 })",
            "salsa_event(DidValidateMemoizedValue { database_key: query_x(Id(188)) })",
            "salsa_event(DidValidateInternedValue { key: Interned(Id(189)), revision: R2 })",
            "salsa_event(DidValidateMemoizedValue { database_key: query_x(Id(189)) })",
            "salsa_event(DidValidateInternedValue { key: Interned(Id(18a)), revision: R2 })",
            "salsa_event(DidValidateMemoizedValue { database_key: query_x(Id(18a)) })",
            "salsa_event(DidValidateMemoizedValue { database_key: query_a(Id(80)) })",
        ]"#]]);
}
