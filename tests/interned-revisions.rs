//! Test that a `tracked` fn on a `salsa::input`
//! compiles and executes successfully.

mod common;
#[path = "common/process.rs"]
mod process;
use common::LogDatabase;
use expect_test::expect;
use salsa::{Database, Durability, HashEqLike, Lookup, Setter};
use test_log::test;

trait Needs:
    salsa::Database
    + salsa::Has<Input>
    + salsa::Has<Interned<'static>>
    + salsa::Has<PanickingInterned<'static>>
    + salsa::Has<Immortal<'static>>
    + salsa::Has<SpilledInterned<'static>>
    + salsa::Has<intern_panicking>
{
}

common::logger_database!(
    jars(
        Input,
        Interned<'static>,
        PanickingInterned<'static>,
        Immortal<'static>,
        SpilledInterned<'static>,
        intern_panicking,
    )
);

impl Needs for LoggerDatabase {}

/// A new input, as the database holds it.
macro_rules! make {
    ($outside:ident, $db:expr, $input:ident $(, $arg:expr)*) => {{
        let db = &*$db;
        $outside.session(db, |session| {
            { let made = $input::new_in(session $(, $arg)*).key(); session.detach(made) }
        })
        .unwrap()
    }};
}

/// A new input of a durability.
macro_rules! make_durable {
    ($outside:ident, $db:expr, $value:expr, $durability:expr) => {{
        let db = &*$db;
        $outside
            .session(db, |session| {
                let made = Input::builder($value)
                    .durability($durability)
                    .new_in(session)
                    .key();
                session.detach(made)
            })
            .unwrap()
    }};
}

/// What a query that is keyed on an input gives, with the arguments that follow the input.
macro_rules! ask {
    ($outside:ident, $db:expr, $query:ident, $input:expr $(, $arg:expr)*) => {{
        let db = &*$db;
        let input = $input;
        $outside.session(db, |session| {
            { let arg = session.attach(input).unwrap(); $query::in_session(session, arg $(, $arg)*) }.unwrap()
        })
        .unwrap()
    }};
}

/// What a query that is keyed on an input and more gives, with the arguments that follow the input.
macro_rules! ask_keyed {
    ($outside:ident, $db:expr, $query:ident, $input:expr $(, $arg:expr)*) => {{
        let db = &*$db;
        let input = $input;
        $outside.session(db, |session| {
            { let arg = session.attach(input).unwrap(); $query::in_session(session, arg $(, $arg)*) }.unwrap()
        })
        .unwrap()
    }};
}

/// What a query that is keyed on an interned value that was kept gives.
macro_rules! ask_kept {
    ($outside:ident, $db:expr, $query:ident, $struct:ident, $kept:expr) => {{
        let db = &*$db;
        let kept = $kept;
        $outside
            .session(db, |session| {
                {
                    let arg = session.attach::<$struct<'static>>(kept).unwrap();
                    $query::in_session(session, arg)
                }
                .unwrap()
            })
            .unwrap()
    }};
}

/// What the first field of an interned value that was kept holds.
macro_rules! first_field {
    ($outside:ident, $db:expr, $struct:ident, $kept:expr) => {{
        let db = &*$db;
        let kept = $kept;
        $outside
            .session(db, |session| {
                $struct::field1_in(
                    {
                        let made = session.attach::<$struct<'static>>(kept).unwrap();
                        session.slotted(made)
                    },
                    session,
                )
                .0
            })
            .unwrap()
    }};
}

#[salsa::input]
struct Input {
    #[returns(copy)]
    field1: usize,
}

#[salsa::interned(revisions = 3)]
#[derive(Debug)]
struct Interned<'db> {
    field1: BadHash,
}
// Use a consistent hash value to ensure that interned value sharding
// does not interefere with garbage collection.
#[derive(PartialEq, Eq, PartialOrd, Ord, Debug, Clone)]
struct BadHash(usize);

impl std::hash::Hash for BadHash {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        state.write_i16(0);
    }
}

#[derive(Debug)]
struct PanickingLookup(usize);

impl std::hash::Hash for PanickingLookup {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        state.write_i16(0);
    }
}

impl Lookup<BadHash> for PanickingLookup {
    fn into_owned(self) -> BadHash {
        assert_ne!(self.0, 2, "lookup panic");
        BadHash(self.0)
    }
}

impl HashEqLike<PanickingLookup> for BadHash {
    fn eq(&self, data: &PanickingLookup) -> bool {
        self.0 == data.0
    }
}

#[salsa::interned(revisions = 1)]
struct PanickingInterned<'db> {
    value: BadHash,
}

#[salsa::tracked(returns(copy))]
fn intern_panicking<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<salsa::Id, salsa::Stopped> {
    let field1 = Input::field1_in(query.slotted(input), query);
    Ok(PanickingInterned::new_in(query, PanickingLookup(field1))
        .key()
        .id())
}

#[test]
fn panic_during_reuse_does_not_orphan_slot() {
    use std::panic::{AssertUnwindSafe, catch_unwind};

    let (mut db, mut outside) = LoggerDatabase::open();
    let input = make!(outside, &db, Input, 0);

    let first_id = ask!(outside, &db, intern_panicking, input);
    Input::set_field1(&mut outside, input, &mut db)
        .unwrap()
        .to(1);
    let second_id = ask!(outside, &db, intern_panicking, input);
    assert_eq!(second_id, first_id.next_generation().unwrap());

    Input::set_field1(&mut outside, input, &mut db)
        .unwrap()
        .to(2);
    let result = catch_unwind(AssertUnwindSafe(|| {
        ask!(outside, &db, intern_panicking, input)
    }));
    assert!(result.is_err());

    Input::set_field1(&mut outside, input, &mut db)
        .unwrap()
        .to(3);
    let recovered_id = ask!(outside, &db, intern_panicking, input);
    assert_eq!(recovered_id, second_id.next_generation().unwrap());
}

#[test]
fn test_intern_new() {
    trait LocalNeeds: Needs + salsa::Identity<Is = EventLoggerDatabase> + salsa::Has<function> {}

    common::event_logger_database!(
        jars(
            Input,
            Interned<'static>,
            PanickingInterned<'static>,
            Immortal<'static>,
            SpilledInterned<'static>,
            intern_panicking,
            function,
        )
    );
    impl Needs for EventLoggerDatabase {}
    impl LocalNeeds for EventLoggerDatabase {}

    #[salsa::tracked(returns(copy))]
    fn function<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl LocalNeeds>,
        input: salsa::Branded<'db, 'b, Input>,
    ) -> Result<salsa::Detached<Interned<'static>, EventLoggerDatabase>, salsa::Stopped> {
        Ok({
            let made = {
                {
                    let arg = BadHash(Input::field1_in(query.slotted(input), query));
                    Interned::new_in(query, arg)
                }
                .key()
            };
            query.detach(made)
        })
    }

    let (mut db, mut outside) = EventLoggerDatabase::open();
    let input = make!(outside, &db, Input, 0);

    let result_in_rev_1 = ask!(outside, &db, function, input);
    assert_eq!(first_field!(outside, &db, Interned, result_in_rev_1), 0);

    // Modify the input to force a new value to be created.
    Input::set_field1(&mut outside, input, &mut db)
        .unwrap()
        .to(1);

    let result_in_rev_2 = ask!(outside, &db, function, input);
    assert_eq!(first_field!(outside, &db, Interned, result_in_rev_2), 1);

    db.assert_logs(expect![[r#"
        [
            "WillCheckCancellation",
            "WillExecute { database_key: function(Id(0)) }",
            "DidInternValue { key: Interned(Id(80)), revision: R1 }",
            "DidSetCancellationFlag",
            "WillCheckCancellation",
            "WillExecute { database_key: function(Id(0)) }",
            "DidInternValue { key: Interned(Id(81)), revision: R2 }",
        ]"#]]);
}

#[test]
fn test_reintern() {
    trait LocalNeeds: Needs + salsa::Identity<Is = EventLoggerDatabase> + salsa::Has<function> {}

    common::event_logger_database!(
        jars(
            Input,
            Interned<'static>,
            PanickingInterned<'static>,
            Immortal<'static>,
            SpilledInterned<'static>,
            intern_panicking,
            function,
        )
    );
    impl Needs for EventLoggerDatabase {}
    impl LocalNeeds for EventLoggerDatabase {}

    #[salsa::tracked(returns(copy))]
    fn function<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl LocalNeeds>,
        input: salsa::Branded<'db, 'b, Input>,
    ) -> Result<salsa::Detached<Interned<'static>, EventLoggerDatabase>, salsa::Stopped> {
        Ok({
            let made = {
                let _ = Input::field1_in(query.slotted(input), query);
                Interned::new_in(query, BadHash(0)).key()
            };
            query.detach(made)
        })
    }

    let (mut db, mut outside) = EventLoggerDatabase::open();

    let input = make!(outside, &db, Input, 0);
    let result_in_rev_1 = ask!(outside, &db, function, input);
    db.assert_logs(expect![[r#"
        [
            "WillCheckCancellation",
            "WillExecute { database_key: function(Id(0)) }",
            "DidInternValue { key: Interned(Id(80)), revision: R1 }",
        ]"#]]);

    assert_eq!(first_field!(outside, &db, Interned, result_in_rev_1), 0);

    // Modify the input to force the value to be re-interned.
    Input::set_field1(&mut outside, input, &mut db)
        .unwrap()
        .to(1);

    let result_in_rev_2 = ask!(outside, &db, function, input);
    db.assert_logs(expect![[r#"
        [
            "DidSetCancellationFlag",
            "WillCheckCancellation",
            "WillExecute { database_key: function(Id(0)) }",
            "DidValidateInternedValue { key: Interned(Id(80)), revision: R2 }",
        ]"#]]);

    assert_eq!(first_field!(outside, &db, Interned, result_in_rev_2), 0);
}

#[test]
fn test_durability() {
    trait LocalNeeds: Needs + salsa::Identity<Is = EventLoggerDatabase> + salsa::Has<function> {}

    common::event_logger_database!(
        jars(
            Input,
            Interned<'static>,
            PanickingInterned<'static>,
            Immortal<'static>,
            SpilledInterned<'static>,
            intern_panicking,
            function,
        )
    );
    impl Needs for EventLoggerDatabase {}
    impl LocalNeeds for EventLoggerDatabase {}

    #[salsa::tracked(returns(copy))]
    fn function<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl LocalNeeds>,
        _input: salsa::Branded<'db, 'b, Input>,
    ) -> Result<salsa::Detached<Interned<'static>, EventLoggerDatabase>, salsa::Stopped> {
        Ok({
            let made = { Interned::new_in(query, BadHash(0)).key() };
            query.detach(made)
        })
    }

    let (mut db, mut outside) = EventLoggerDatabase::open();
    let input = make!(outside, &db, Input, 0);

    let result_in_rev_1 = ask!(outside, &db, function, input);
    assert_eq!(first_field!(outside, &db, Interned, result_in_rev_1), 0);

    // Modify the input to bump the revision without re-interning the value, as there
    // is no read dependency.
    Input::set_field1(&mut outside, input, &mut db)
        .unwrap()
        .to(1);

    let result_in_rev_2 = ask!(outside, &db, function, input);
    assert_eq!(first_field!(outside, &db, Interned, result_in_rev_2), 0);

    db.assert_logs(expect![[r#"
        [
            "WillCheckCancellation",
            "WillExecute { database_key: function(Id(0)) }",
            "DidInternValue { key: Interned(Id(80)), revision: R1 }",
            "DidSetCancellationFlag",
            "WillCheckCancellation",
            "DidValidateMemoizedValue { database_key: function(Id(0)) }",
        ]"#]]);
}

#[test]
fn test_non_reusable_new_value_does_not_record_dependency() {
    trait LocalNeeds: Needs + salsa::Identity<Is = EventLoggerDatabase> + salsa::Has<function> {}

    common::event_logger_database!(
        jars(
            Input,
            Interned<'static>,
            PanickingInterned<'static>,
            Immortal<'static>,
            SpilledInterned<'static>,
            intern_panicking,
            function,
        )
    );
    impl Needs for EventLoggerDatabase {}
    impl LocalNeeds for EventLoggerDatabase {}

    #[salsa::tracked(returns(copy))]
    fn function<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl LocalNeeds>,
        input: salsa::Branded<'db, 'b, Input>,
    ) -> Result<salsa::Detached<Interned<'static>, EventLoggerDatabase>, salsa::Stopped> {
        Ok({
            let made = {
                let _ = Input::field1_in(query.slotted(input), query);
                Interned::new_in(query, BadHash(0)).key()
            };
            query.detach(made)
        })
    }

    process::each(
        "test_non_reusable_new_value_does_not_record_dependency",
        &[Durability::MEDIUM, Durability::HIGH],
        |&durability| {
            let (mut db, mut outside) = EventLoggerDatabase::open();
            let input = make_durable!(outside, &db, 0, durability);

            let _ = ask!(outside, &db, function, input);
            db.clear_logs();

            db.synthetic_write(&mut outside, durability.changeable().unwrap());

            let _ = ask!(outside, &db, function, input);
            db.assert_logs(expect![[r#"
            [
                "DidSetCancellationFlag",
                "WillCheckCancellation",
                "DidValidateMemoizedValue { database_key: function(Id(0)) }",
            ]"#]]);
        },
    );
}

#[test]
fn test_non_reusable_existing_value_does_not_record_dependency() {
    trait LocalNeeds: Needs + salsa::Identity<Is = EventLoggerDatabase> + salsa::Has<function> {}

    common::event_logger_database!(
        jars(
            Input,
            Interned<'static>,
            PanickingInterned<'static>,
            Immortal<'static>,
            SpilledInterned<'static>,
            intern_panicking,
            function,
        )
    );
    impl Needs for EventLoggerDatabase {}
    impl LocalNeeds for EventLoggerDatabase {}

    #[salsa::tracked(returns(copy))]
    fn function<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl LocalNeeds>,
        input: salsa::Branded<'db, 'b, Input>,
    ) -> Result<salsa::Detached<Interned<'static>, EventLoggerDatabase>, salsa::Stopped> {
        Ok({
            let made = {
                let _ = Input::field1_in(query.slotted(input), query);
                Interned::new_in(query, BadHash(0)).key()
            };
            query.detach(made)
        })
    }

    process::each(
        "test_non_reusable_existing_value_does_not_record_dependency",
        &[Durability::MEDIUM, Durability::HIGH],
        |&durability| {
            let (mut db, mut outside) = EventLoggerDatabase::open();
            let input0 = make_durable!(outside, &db, 0, durability);
            let input1 = make_durable!(outside, &db, 0, durability);

            let _ = ask!(outside, &db, function, input0);
            let _ = ask!(outside, &db, function, input1);
            db.clear_logs();

            db.synthetic_write(&mut outside, durability.changeable().unwrap());

            let _ = ask!(outside, &db, function, input1);
            db.assert_logs(expect![[r#"
            [
                "DidSetCancellationFlag",
                "WillCheckCancellation",
                "DidValidateMemoizedValue { database_key: function(Id(1)) }",
            ]"#]]);
        },
    );
}

#[test]
fn test_non_reusable_value_still_updates_query_stamp() {
    trait LocalNeeds:
        Needs
        + salsa::Identity<Is = EventLoggerDatabase>
        + salsa::Has<outer>
        + salsa::Has<intern_from_input>
    {
    }

    common::event_logger_database!(
        jars(
            Input,
            Interned<'static>,
            PanickingInterned<'static>,
            Immortal<'static>,
            SpilledInterned<'static>,
            intern_panicking,
            outer,
            intern_from_input,
        )
    );
    impl Needs for EventLoggerDatabase {}
    impl LocalNeeds for EventLoggerDatabase {}

    #[salsa::tracked(returns(copy))]
    fn outer<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl LocalNeeds>,
        input: salsa::Branded<'db, 'b, Input>,
    ) -> Result<bool, salsa::Stopped> {
        let _ = Input::field1_in(query.slotted(input), query);
        let _ = Interned::new_in(query, BadHash(0));
        Ok(true)
    }

    #[salsa::tracked(returns(copy))]
    fn intern_from_input<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl LocalNeeds>,
        input: salsa::Branded<'db, 'b, Input>,
    ) -> Result<salsa::Detached<Interned<'static>, EventLoggerDatabase>, salsa::Stopped> {
        Ok({
            let made = {
                {
                    let arg = BadHash(Input::field1_in(query.slotted(input), query));
                    Interned::new_in(query, arg)
                }
                .key()
            };
            query.detach(made)
        })
    }

    let (mut db, mut outside) = EventLoggerDatabase::open();
    let input = make!(outside, &db, Input, 0);

    // Create an interned value with low durability in a revision after the outer query's other
    // inputs last changed. This makes the outer query's `changed_at` depend on the interned value.
    db.synthetic_write(&mut outside, salsa::Changeable::LOW);
    assert!(ask!(outside, &db, outer, input));

    // Collect the original interned value, then recreate it outside an active query. This gives the
    // new generation high durability, making it non-reusable.
    for key in 1..10 {
        db.synthetic_write(&mut outside, salsa::Changeable::LOW);
        let _ = ask!(
            outside,
            &db,
            intern_from_input,
            make!(outside, &db, Input, key)
        );
    }
    outside
        .session(&db, |session| {
            Interned::new_in(session, BadHash(0));
        })
        .unwrap();

    // Revalidating `outer` observes that the old interned value was collected and executes it
    // again. Even though the replacement is non-reusable and needs no dependency edge, its revision
    // must still contribute to the new query stamp.
    assert!(ask!(outside, &db, outer, input));
}

#[salsa::interned(revisions = usize::MAX)]
#[derive(Debug)]
struct Immortal<'db> {
    field1: BadHash,
}

#[salsa::interned(revisions = 4)]
#[derive(Debug)]
struct SpilledInterned<'db> {
    field1: BadHash,
}

#[test]
fn test_revisions_above_inline_capacity() {
    trait LocalNeeds: Needs + salsa::Identity<Is = EventLoggerDatabase> + salsa::Has<function> {}

    common::event_logger_database!(
        jars(
            Input,
            Interned<'static>,
            PanickingInterned<'static>,
            Immortal<'static>,
            SpilledInterned<'static>,
            intern_panicking,
            function,
        )
    );
    impl Needs for EventLoggerDatabase {}
    impl LocalNeeds for EventLoggerDatabase {}

    #[salsa::tracked(returns(copy))]
    fn function<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl LocalNeeds>,
        input: salsa::Branded<'db, 'b, Input>,
    ) -> Result<salsa::Detached<SpilledInterned<'static>, EventLoggerDatabase>, salsa::Stopped>
    {
        Ok({
            let made = {
                {
                    let arg = BadHash(Input::field1_in(query.slotted(input), query));
                    SpilledInterned::new_in(query, arg)
                }
                .key()
            };
            query.detach(made)
        })
    }

    let (mut db, mut outside) = EventLoggerDatabase::open();
    let input = make!(outside, &db, Input, 0);

    let result = ask!(outside, &db, function, input);
    assert_eq!(first_field!(outside, &db, SpilledInterned, result), 0);
    assert_eq!(result.id().generation(), 0);

    for i in 1..4 {
        Input::set_field1(&mut outside, input, &mut db)
            .unwrap()
            .to(i);

        let result = ask!(outside, &db, function, input);
        assert_eq!(first_field!(outside, &db, SpilledInterned, result), i);
        assert_eq!(result.id().generation(), 0);
    }

    Input::set_field1(&mut outside, input, &mut db)
        .unwrap()
        .to(4);
    let result = ask!(outside, &db, function, input);
    assert_eq!(first_field!(outside, &db, SpilledInterned, result), 4);
    assert_eq!(result.id().generation(), 1);
}

#[test]
fn test_immortal() {
    trait LocalNeeds: Needs + salsa::Identity<Is = EventLoggerDatabase> + salsa::Has<function> {}

    common::event_logger_database!(
        jars(
            Input,
            Interned<'static>,
            PanickingInterned<'static>,
            Immortal<'static>,
            SpilledInterned<'static>,
            intern_panicking,
            function,
        )
    );
    impl Needs for EventLoggerDatabase {}
    impl LocalNeeds for EventLoggerDatabase {}

    #[salsa::tracked(returns(copy))]
    fn function<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl LocalNeeds>,
        input: salsa::Branded<'db, 'b, Input>,
    ) -> Result<salsa::Detached<Immortal<'static>, EventLoggerDatabase>, salsa::Stopped> {
        Ok({
            let made = {
                {
                    let arg = BadHash(Input::field1_in(query.slotted(input), query));
                    Immortal::new_in(query, arg)
                }
                .key()
            };
            query.detach(made)
        })
    }

    let (mut db, mut outside) = EventLoggerDatabase::open();
    let input = make!(outside, &db, Input, 0);

    let result = ask!(outside, &db, function, input);
    assert_eq!(first_field!(outside, &db, Immortal, result), 0);

    // Modify the input to bump the revision and intern a new value.
    //
    // No values should ever be reused with `revisions = usize::MAX`.
    for i in 1..if cfg!(miri) { 50 } else { 1000 } {
        Input::set_field1(&mut outside, input, &mut db)
            .unwrap()
            .to(i);
        let result = ask!(outside, &db, function, input);
        assert_eq!(first_field!(outside, &db, Immortal, result), i);
        assert_eq!(result.id().generation(), 0);
    }
}

#[test]
fn test_reuse() {
    trait LocalNeeds: Needs + salsa::Identity<Is = EventLoggerDatabase> + salsa::Has<function> {}

    common::event_logger_database!(
        jars(
            Input,
            Interned<'static>,
            PanickingInterned<'static>,
            Immortal<'static>,
            SpilledInterned<'static>,
            intern_panicking,
            function,
        )
    );
    impl Needs for EventLoggerDatabase {}
    impl LocalNeeds for EventLoggerDatabase {}

    #[salsa::tracked(returns(copy))]
    fn function<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl LocalNeeds>,
        input: salsa::Branded<'db, 'b, Input>,
    ) -> Result<salsa::Detached<Interned<'static>, EventLoggerDatabase>, salsa::Stopped> {
        Ok({
            let made = {
                {
                    let arg = BadHash(Input::field1_in(query.slotted(input), query));
                    Interned::new_in(query, arg)
                }
                .key()
            };
            query.detach(made)
        })
    }

    let (mut db, mut outside) = EventLoggerDatabase::open();
    let input = make!(outside, &db, Input, 0);

    let result = ask!(outside, &db, function, input);
    assert_eq!(first_field!(outside, &db, Interned, result), 0);

    // Modify the input to bump the revision and intern a new value.
    //
    // The slot will not be reused for the first few revisions, but after
    // that we should not allocate any more slots.
    for i in 1..10 {
        Input::set_field1(&mut outside, input, &mut db)
            .unwrap()
            .to(i);

        let result = ask!(outside, &db, function, input);
        assert_eq!(first_field!(outside, &db, Interned, result), i);
    }

    // Values that have been reused should be re-interned.
    for i in 1..10 {
        let result = ask!(outside, &db, function, make!(outside, &db, Input, i));
        assert_eq!(first_field!(outside, &db, Interned, result), i);
    }

    db.assert_logs(expect![[r#"
        [
            "WillCheckCancellation",
            "WillExecute { database_key: function(Id(0)) }",
            "DidInternValue { key: Interned(Id(80)), revision: R1 }",
            "DidSetCancellationFlag",
            "WillCheckCancellation",
            "WillExecute { database_key: function(Id(0)) }",
            "DidInternValue { key: Interned(Id(81)), revision: R2 }",
            "DidSetCancellationFlag",
            "WillCheckCancellation",
            "WillExecute { database_key: function(Id(0)) }",
            "DidInternValue { key: Interned(Id(82)), revision: R3 }",
            "DidSetCancellationFlag",
            "WillCheckCancellation",
            "WillExecute { database_key: function(Id(0)) }",
            "DidReuseInternedValue { key: Interned(Id(80g1)), revision: R4 }",
            "DidSetCancellationFlag",
            "WillCheckCancellation",
            "WillExecute { database_key: function(Id(0)) }",
            "DidReuseInternedValue { key: Interned(Id(81g1)), revision: R5 }",
            "DidSetCancellationFlag",
            "WillCheckCancellation",
            "WillExecute { database_key: function(Id(0)) }",
            "DidReuseInternedValue { key: Interned(Id(82g1)), revision: R6 }",
            "DidSetCancellationFlag",
            "WillCheckCancellation",
            "WillExecute { database_key: function(Id(0)) }",
            "DidReuseInternedValue { key: Interned(Id(80g2)), revision: R7 }",
            "DidSetCancellationFlag",
            "WillCheckCancellation",
            "WillExecute { database_key: function(Id(0)) }",
            "DidReuseInternedValue { key: Interned(Id(81g2)), revision: R8 }",
            "DidSetCancellationFlag",
            "WillCheckCancellation",
            "WillExecute { database_key: function(Id(0)) }",
            "DidReuseInternedValue { key: Interned(Id(82g2)), revision: R9 }",
            "DidSetCancellationFlag",
            "WillCheckCancellation",
            "WillExecute { database_key: function(Id(0)) }",
            "DidReuseInternedValue { key: Interned(Id(80g3)), revision: R10 }",
            "WillCheckCancellation",
            "WillExecute { database_key: function(Id(1)) }",
            "DidInternValue { key: Interned(Id(83)), revision: R10 }",
            "WillCheckCancellation",
            "WillExecute { database_key: function(Id(2)) }",
            "DidInternValue { key: Interned(Id(84)), revision: R10 }",
            "WillCheckCancellation",
            "WillExecute { database_key: function(Id(3)) }",
            "DidInternValue { key: Interned(Id(85)), revision: R10 }",
            "WillCheckCancellation",
            "WillExecute { database_key: function(Id(4)) }",
            "DidInternValue { key: Interned(Id(86)), revision: R10 }",
            "WillCheckCancellation",
            "WillExecute { database_key: function(Id(5)) }",
            "DidInternValue { key: Interned(Id(87)), revision: R10 }",
            "WillCheckCancellation",
            "WillExecute { database_key: function(Id(6)) }",
            "DidInternValue { key: Interned(Id(88)), revision: R10 }",
            "WillCheckCancellation",
            "WillExecute { database_key: function(Id(7)) }",
            "DidValidateInternedValue { key: Interned(Id(81g2)), revision: R10 }",
            "WillCheckCancellation",
            "WillExecute { database_key: function(Id(8)) }",
            "DidValidateInternedValue { key: Interned(Id(82g2)), revision: R10 }",
            "WillCheckCancellation",
            "WillExecute { database_key: function(Id(9)) }",
        ]"#]]);
}

#[test]
fn reuse_discards_memos_for_old_generation() {
    trait LocalNeeds:
        Needs + salsa::Identity<Is = DiscardLoggerDatabase> + salsa::Has<intern> + salsa::Has<read>
    {
    }

    common::discard_logger_database!(
        jars(
            Input,
            Interned<'static>,
            PanickingInterned<'static>,
            Immortal<'static>,
            SpilledInterned<'static>,
            intern_panicking,
            intern,
            read,
        )
    );
    impl Needs for DiscardLoggerDatabase {}
    impl LocalNeeds for DiscardLoggerDatabase {}

    #[salsa::tracked(returns(copy))]
    fn intern<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl LocalNeeds>,
        input: salsa::Branded<'db, 'b, Input>,
    ) -> Result<salsa::Detached<Interned<'static>, DiscardLoggerDatabase>, salsa::Stopped> {
        Ok({
            let made = {
                {
                    let arg = BadHash(Input::field1_in(query.slotted(input), query));
                    Interned::new_in(query, arg)
                }
                .key()
            };
            query.detach(made)
        })
    }

    #[salsa::tracked(returns(copy))]
    fn read<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl LocalNeeds>,
        interned: salsa::Branded<'db, 'b, Interned<'db>>,
    ) -> Result<usize, salsa::Stopped> {
        Ok(Interned::field1_in(query.slotted(interned), query).0)
    }

    let (mut db, mut outside) = DiscardLoggerDatabase::open();
    let input = make!(outside, &db, Input, 0);
    let first = ask!(outside, &db, intern, input);
    let first_id = first.id();
    assert_eq!(ask_kept!(outside, &db, read, Interned, first), 0);
    db.clear_logs();

    let mut reused = false;
    for value in 1..10 {
        Input::set_field1(&mut outside, input, &mut db)
            .unwrap()
            .to(value);
        if ask!(outside, &db, intern, input).id().index() == first_id.index() {
            reused = true;
            break;
        }
    }
    assert!(reused);

    db.assert_logs(expect![[r#"
        [
            "salsa_event(DidDiscard { key: read(Id(80)) })",
        ]"#]]);
}

#[test]
fn enumerated_entries_remain_live_during_interning() {
    trait LocalNeeds: Needs + salsa::Identity<Is = LoggerDatabase> + salsa::Has<intern> {}

    common::logger_database!(
        jars(
            Input,
            Interned<'static>,
            PanickingInterned<'static>,
            Immortal<'static>,
            SpilledInterned<'static>,
            intern_panicking,
            intern,
        )
    );
    impl Needs for LoggerDatabase {}
    impl LocalNeeds for LoggerDatabase {}

    use salsa::plumbing::ZalsaDatabase;

    #[salsa::tracked(returns(copy))]
    fn intern<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl LocalNeeds>,
        input: salsa::Branded<'db, 'b, Input>,
    ) -> Result<salsa::Detached<Interned<'static>, LoggerDatabase>, salsa::Stopped> {
        Ok({
            let made = {
                {
                    let arg = BadHash(Input::field1_in(query.slotted(input), query));
                    Interned::new_in(query, arg)
                }
                .key()
            };
            query.detach(made)
        })
    }

    let (mut db, mut outside) = LoggerDatabase::open();
    let first_id = ask!(outside, &db, intern, make!(outside, &db, Input, 0)).id();

    // Age the first value without collecting it. Re-interning the same other value
    // records active revisions without needing to reuse a slot.
    for _ in 0..3 {
        db.synthetic_write(&mut outside, salsa::Changeable::LOW);
        outside
            .session(&db, |session| {
                Interned::new_in(session, BadHash(999));
            })
            .unwrap();
    }

    let entry =
        salsa::plumbing::interned::IngredientImpl::entries(Interned::ingredient_bound(db.zalsa()))
            .find(|entry| entry.key().key_index() == first_id)
            .unwrap();

    let replacement = ask!(outside, &db, intern, make!(outside, &db, Input, 1));
    assert_ne!(entry.key().key_index().index(), replacement.id().index());
}

#[test]
fn test_reuse_indirect() {
    trait LocalNeeds:
        Needs
        + salsa::Identity<Is = EventLoggerDatabase>
        + salsa::Has<intern>
        + salsa::Has<intern_inner>
    {
    }

    common::event_logger_database!(
        jars(
            Input,
            Interned<'static>,
            PanickingInterned<'static>,
            Immortal<'static>,
            SpilledInterned<'static>,
            intern_panicking,
            intern,
            intern_inner,
        )
    );
    impl Needs for EventLoggerDatabase {}
    impl LocalNeeds for EventLoggerDatabase {}

    #[salsa::tracked(returns(copy))]
    fn intern<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl LocalNeeds>,
        input: salsa::Branded<'db, 'b, Input>,
        value: usize,
    ) -> Result<salsa::Detached<Interned<'static>, EventLoggerDatabase>, salsa::Stopped> {
        Ok(*intern_inner::in_query(query, input, value)?)
    }

    #[salsa::tracked(returns(copy))]
    fn intern_inner<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl LocalNeeds>,
        input: salsa::Branded<'db, 'b, Input>,
        value: usize,
    ) -> Result<salsa::Detached<Interned<'static>, EventLoggerDatabase>, salsa::Stopped> {
        Ok({
            let made = {
                let _i = Input::field1_in(query.slotted(input), query); // Only low durability interned values are garbage collected.
                Interned::new_in(query, BadHash(value)).key()
            };
            query.detach(made)
        })
    }

    let (mut db, mut outside) = EventLoggerDatabase::open();
    let input = make_durable!(outside, &db, 0, Durability::LOW);

    // Intern `i0`.
    let i0 = ask_keyed!(outside, &db, intern, input, 0);
    let i0_id = i0.id();
    assert_eq!(first_field!(outside, &db, Interned, i0), 0);

    // Get the garbage collector to consider `i0` stale.
    for x in 1.. {
        db.synthetic_write(&mut outside, salsa::Changeable::LOW);

        let ix = ask_keyed!(outside, &db, intern, input, x);
        let ix_id = ix.id();

        // We reused the slot of `i0`.
        if ix_id.index() == i0_id.index() {
            assert_eq!(first_field!(outside, &db, Interned, ix), x);

            // Re-intern and read `i0` from a new slot.
            //
            // Note that the only writes have been synthetic, so none of the query dependencies
            // have changed directly. The interned value dependency should be enough to force
            // the inner query to update.
            let i0 = ask_keyed!(outside, &db, intern, input, 0);
            assert_eq!(first_field!(outside, &db, Interned, i0), 0);

            break;
        }
    }
}

#[test]
fn test_reuse_interned_input() {
    trait LocalNeeds:
        Needs
        + salsa::Identity<Is = EventLoggerDatabase>
        + salsa::Has<create_interned>
        + salsa::Has<use_interned>
    {
    }

    common::event_logger_database!(
        jars(
            Input,
            Interned<'static>,
            PanickingInterned<'static>,
            Immortal<'static>,
            SpilledInterned<'static>,
            intern_panicking,
            create_interned,
            use_interned,
        )
    );
    impl Needs for EventLoggerDatabase {}
    impl LocalNeeds for EventLoggerDatabase {}

    // A query that creates an interned value.
    #[salsa::tracked(returns(copy))]
    fn create_interned<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl LocalNeeds>,
        input: salsa::Branded<'db, 'b, Input>,
    ) -> Result<salsa::Detached<Interned<'static>, EventLoggerDatabase>, salsa::Stopped> {
        Ok({
            let made = {
                {
                    let arg = BadHash(Input::field1_in(query.slotted(input), query));
                    Interned::new_in(query, arg)
                }
                .key()
            };
            query.detach(made)
        })
    }

    #[salsa::tracked(returns(copy))]
    fn use_interned<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl LocalNeeds>,
        interned: salsa::Branded<'db, 'b, Interned<'db>>,
    ) -> Result<usize, salsa::Stopped> {
        Ok(Interned::field1_in(query.slotted(interned), query).0)
    }

    let (mut db, mut outside) = EventLoggerDatabase::open();
    let input = make!(outside, &db, Input, 0);

    // Create and use I0 in R0.
    let interned = ask!(outside, &db, create_interned, input);
    let result = ask_kept!(outside, &db, use_interned, Interned, interned);
    assert_eq!(result, 0);

    // Create and use I1 in a number of revisions, marking I0 as stale.
    Input::set_field1(&mut outside, input, &mut db)
        .unwrap()
        .to(1);
    for _ in 0..10 {
        let interned = ask!(outside, &db, create_interned, input);
        let result = ask_kept!(outside, &db, use_interned, Interned, interned);
        assert_eq!(result, 1);

        // Trigger a new revision.
        Input::set_field1(&mut outside, input, &mut db)
            .unwrap()
            .to(1);
    }

    // Create I2, reusing the stale slot of I0.
    Input::set_field1(&mut outside, input, &mut db)
        .unwrap()
        .to(2);
    let interned = ask!(outside, &db, create_interned, input);

    // Use I2. The function should not be memoized with the value of I0, despite I2 and I0
    // sharing the same slot.
    let result = ask_kept!(outside, &db, use_interned, Interned, interned);
    assert_eq!(result, 2);
}

#[test]
fn test_reuse_multiple_interned_input() {
    #[salsa::interned]
    #[derive(Debug)]
    struct NestedInterned<'db> {
        #[returns(copy)]
        interned: salsa::Detached<Interned<'static>, EventLoggerDatabase>,
    }

    trait LocalNeeds:
        Needs
        + salsa::Identity<Is = EventLoggerDatabase>
        + salsa::Has<NestedInterned<'static>>
        + salsa::Has<create_interned>
        + salsa::Has<create_nested_interned>
        + salsa::Has<use_interned>
        + salsa::Has<use_nested_interned>
    {
    }

    common::event_logger_database!(
        jars(
            Input,
            Interned<'static>,
            PanickingInterned<'static>,
            NestedInterned<'static>,
            Immortal<'static>,
            SpilledInterned<'static>,
            intern_panicking,
            create_interned,
            create_nested_interned,
            use_interned,
            use_nested_interned,
        )
    );
    impl Needs for EventLoggerDatabase {}
    impl LocalNeeds for EventLoggerDatabase {}

    // A query that creates an interned value.
    #[salsa::tracked(returns(copy))]
    fn create_interned<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl LocalNeeds>,
        input: salsa::Branded<'db, 'b, Input>,
    ) -> Result<salsa::Detached<Interned<'static>, EventLoggerDatabase>, salsa::Stopped> {
        Ok({
            let made = {
                {
                    let arg = BadHash(Input::field1_in(query.slotted(input), query));
                    Interned::new_in(query, arg)
                }
                .key()
            };
            query.detach(made)
        })
    }

    // A query that creates an interned value.
    #[salsa::tracked(returns(copy))]
    fn create_nested_interned<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl LocalNeeds>,
        interned: salsa::Branded<'db, 'b, Interned<'db>>,
    ) -> Result<salsa::Detached<NestedInterned<'static>, EventLoggerDatabase>, salsa::Stopped> {
        Ok({
            let made = {
                {
                    let arg = query.detach(interned);
                    NestedInterned::new_in(query, arg)
                }
                .key()
            };
            query.detach(made)
        })
    }

    #[salsa::tracked(returns(copy))]
    fn use_interned<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl LocalNeeds>,
        interned: salsa::Branded<'db, 'b, Interned<'db>>,
    ) -> Result<usize, salsa::Stopped> {
        Ok(Interned::field1_in(query.slotted(interned), query).0)
    }

    // A query that reads an interned value.
    #[salsa::tracked(returns(copy))]
    fn use_nested_interned<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl LocalNeeds>,
        nested_interned: salsa::Branded<'db, 'b, NestedInterned<'db>>,
    ) -> Result<usize, salsa::Stopped> {
        let kept = NestedInterned::interned_in(query.slotted(nested_interned), query);
        Ok(Interned::field1_in(
            {
                let made = query.attach::<Interned<'static>>(kept).unwrap();
                query.slotted(made)
            },
            query,
        )
        .0)
    }

    let (mut db, mut outside) = EventLoggerDatabase::open();
    let input = make!(outside, &db, Input, 0);

    // Create and use NI0, which wraps I0, in R0.
    let interned = ask!(outside, &db, create_interned, input);
    let i0_id = interned.id();
    let nested_interned = ask_kept!(outside, &db, create_nested_interned, Interned, interned);
    let result = ask_kept!(
        outside,
        &db,
        use_nested_interned,
        NestedInterned,
        nested_interned
    );
    assert_eq!(result, 0);

    // Create and use I1 in a number of revisions, marking I0 as stale.
    Input::set_field1(&mut outside, input, &mut db)
        .unwrap()
        .to(1);
    for _ in 0..10 {
        let interned = ask!(outside, &db, create_interned, input);
        let result = ask_kept!(outside, &db, use_interned, Interned, interned);
        assert_eq!(result, 1);

        // Trigger a new revision.
        Input::set_field1(&mut outside, input, &mut db)
            .unwrap()
            .to(1);
    }

    // Create I2, reusing the stale slot of I0.
    Input::set_field1(&mut outside, input, &mut db)
        .unwrap()
        .to(2);
    let interned = ask!(outside, &db, create_interned, input);

    let i2_id = interned.id();
    assert_ne!(i0_id, i2_id);

    // Create NI1 wrapping I2 instead of I0.
    let nested_interned = ask_kept!(outside, &db, create_nested_interned, Interned, interned);

    // Use NI1. The function should not be memoized with the value of NI0,
    // despite I2 and I0 sharing the same ID.
    let result = ask_kept!(
        outside,
        &db,
        use_nested_interned,
        NestedInterned,
        nested_interned
    );
    assert_eq!(result, 2);
}

#[test]
fn test_durability_increase() {
    trait LocalNeeds: Needs + salsa::Identity<Is = EventLoggerDatabase> + salsa::Has<intern> {}

    common::event_logger_database!(
        jars(
            Input,
            Interned<'static>,
            PanickingInterned<'static>,
            Immortal<'static>,
            SpilledInterned<'static>,
            intern_panicking,
            intern,
        )
    );
    impl Needs for EventLoggerDatabase {}
    impl LocalNeeds for EventLoggerDatabase {}

    #[salsa::tracked(returns(copy))]
    fn intern<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl LocalNeeds>,
        input: salsa::Branded<'db, 'b, Input>,
        value: usize,
    ) -> Result<salsa::Detached<Interned<'static>, EventLoggerDatabase>, salsa::Stopped> {
        Ok({
            let made = {
                let _f = Input::field1_in(query.slotted(input), query);
                Interned::new_in(query, BadHash(value)).key()
            };
            query.detach(made)
        })
    }

    let (mut db, mut outside) = EventLoggerDatabase::open();

    let high_durability = make_durable!(outside, &db, 0, Durability::HIGH);
    let low_durability = make_durable!(outside, &db, 1, Durability::LOW);

    // Intern `i0`.
    let _i0 = ask_keyed!(outside, &db, intern, low_durability, 0);
    // Re-intern `i0`, this time using a high-durability.
    let _i0 = ask_keyed!(outside, &db, intern, high_durability, 0);

    // Get the garbage collector to consider `i0` stale.
    for _ in 0..100 {
        let _dummy = first_field!(
            outside,
            &db,
            Interned,
            ask_keyed!(outside, &db, intern, low_durability, 1000)
        );
        db.synthetic_write(&mut outside, salsa::Changeable::LOW);
    }

    // Intern `i1`.
    //
    // The slot of `i0` should not be reused as it is high-durability, and there
    // were no high-durability writes.
    let _i1 = ask_keyed!(outside, &db, intern, low_durability, 1);

    // Re-intern and read `i0`.
    //
    // If the slot was reused, the memo would be shallow-verified and we would
    // read `i1` incorrectly.
    let value = ask_keyed!(outside, &db, intern, high_durability, 0);
    assert_eq!(first_field!(outside, &db, Interned, value), 0);

    db.synthetic_write(&mut outside, salsa::Changeable::LOW);

    // We should have the same issue even after a low-durability write.
    let value = ask_keyed!(outside, &db, intern, high_durability, 0);
    assert_eq!(first_field!(outside, &db, Interned, value), 0);
}
