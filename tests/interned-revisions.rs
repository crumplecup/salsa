//! Test that a `tracked` fn on a `salsa::input`
//! compiles and executes successfully.

mod common;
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
#[derive(PartialEq, Eq, PartialOrd, Ord, Debug, Clone, salsa::SalsaValue)]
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
fn intern_panicking(
    db: &impl Needs,
    input: Input,
) -> salsa::Detached<PanickingInterned<'static>, _> {
    salsa::with_query(db, |query| {
        query.detach(
            query
                .adopt({ PanickingInterned::new(db, PanickingLookup(input.field1(db))) })
                .unwrap(),
        )
    })
    .unwrap()
}

#[test]
fn panic_during_reuse_does_not_orphan_slot() {
    use std::panic::{AssertUnwindSafe, catch_unwind};

    let mut db = LoggerDatabase::default();
    let input = Input::new(&db, 0);

    let first_id = intern_panicking(&db, input).id();
    input.set_field1(&mut db).to(1);
    let second_id = intern_panicking(&db, input).id();
    assert_eq!(second_id, first_id.next_generation().unwrap());

    input.set_field1(&mut db).to(2);
    let result = catch_unwind(AssertUnwindSafe(|| intern_panicking(&db, input)));
    assert!(result.is_err());

    input.set_field1(&mut db).to(3);
    let recovered_id = intern_panicking(&db, input).id();
    assert_eq!(recovered_id, second_id.next_generation().unwrap());
}

#[test]
fn test_intern_new() {
    trait LocalNeeds: Needs + salsa::Has<function> {}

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
    fn function(db: &impl LocalNeeds, input: Input) -> salsa::Detached<Interned<'static>, _> {
        salsa::with_query(db, |query| {
            query.detach(
                query
                    .adopt({ Interned::new(db, BadHash(input.field1(db))) })
                    .unwrap(),
            )
        })
        .unwrap()
    }

    let mut db = EventLoggerDatabase::default();
    let input = Input::new(&db, 0);

    let result_in_rev_1 = function(&db, input);
    assert_eq!(result_in_rev_1.to_db(&db).field1(&db).0, 0);

    // Modify the input to force a new value to be created.
    input.set_field1(&mut db).to(1);

    let result_in_rev_2 = function(&db, input);
    assert_eq!(result_in_rev_2.to_db(&db).field1(&db).0, 1);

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
    trait LocalNeeds: Needs + salsa::Has<function> {}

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
    fn function(db: &impl LocalNeeds, input: Input) -> salsa::Detached<Interned<'static>, _> {
        salsa::with_query(db, |query| {
            query.detach(
                query
                    .adopt({
                        let _ = input.field1(db);
                        Interned::new(db, BadHash(0))
                    })
                    .unwrap(),
            )
        })
        .unwrap()
    }

    let mut db = EventLoggerDatabase::default();

    let input = Input::new(&db, 0);
    let result_in_rev_1 = function(&db, input);
    db.assert_logs(expect![[r#"
        [
            "WillCheckCancellation",
            "WillExecute { database_key: function(Id(0)) }",
            "DidInternValue { key: Interned(Id(80)), revision: R1 }",
        ]"#]]);

    assert_eq!(result_in_rev_1.to_db(&db).field1(&db).0, 0);

    // Modify the input to force the value to be re-interned.
    input.set_field1(&mut db).to(1);

    let result_in_rev_2 = function(&db, input);
    db.assert_logs(expect![[r#"
        [
            "DidSetCancellationFlag",
            "WillCheckCancellation",
            "WillExecute { database_key: function(Id(0)) }",
            "DidValidateInternedValue { key: Interned(Id(80)), revision: R2 }",
        ]"#]]);

    assert_eq!(result_in_rev_2.to_db(&db).field1(&db).0, 0);
}

#[test]
fn test_durability() {
    trait LocalNeeds: Needs + salsa::Has<function> {}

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
    fn function(db: &impl LocalNeeds, _input: Input) -> salsa::Detached<Interned<'static>, _> {
        salsa::with_query(db, |query| {
            query.detach(query.adopt({ Interned::new(db, BadHash(0)) }).unwrap())
        })
        .unwrap()
    }

    let mut db = EventLoggerDatabase::default();
    let input = Input::new(&db, 0);

    let result_in_rev_1 = function(&db, input);
    assert_eq!(result_in_rev_1.to_db(&db).field1(&db).0, 0);

    // Modify the input to bump the revision without re-interning the value, as there
    // is no read dependency.
    input.set_field1(&mut db).to(1);

    let result_in_rev_2 = function(&db, input);
    assert_eq!(result_in_rev_2.to_db(&db).field1(&db).0, 0);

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
    trait LocalNeeds: Needs + salsa::Has<function> {}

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
    fn function(db: &impl LocalNeeds, input: Input) -> salsa::Detached<Interned<'static>, _> {
        salsa::with_query(db, |query| {
            query.detach(
                query
                    .adopt({
                        let _ = input.field1(db);
                        Interned::new(db, BadHash(0))
                    })
                    .unwrap(),
            )
        })
        .unwrap()
    }

    for durability in [Durability::MEDIUM, Durability::HIGH] {
        let mut db = EventLoggerDatabase::default();
        let input = Input::builder(0).durability(durability).new(&db);

        let _ = function(&db, input);
        db.clear_logs();

        db.synthetic_write(durability);

        let _ = function(&db, input);
        db.assert_logs(expect![[r#"
            [
                "DidSetCancellationFlag",
                "WillCheckCancellation",
                "DidValidateMemoizedValue { database_key: function(Id(0)) }",
            ]"#]]);
    }
}

#[test]
fn test_non_reusable_existing_value_does_not_record_dependency() {
    trait LocalNeeds: Needs + salsa::Has<function> {}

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
    fn function(db: &impl LocalNeeds, input: Input) -> salsa::Detached<Interned<'static>, _> {
        salsa::with_query(db, |query| {
            query.detach(
                query
                    .adopt({
                        let _ = input.field1(db);
                        Interned::new(db, BadHash(0))
                    })
                    .unwrap(),
            )
        })
        .unwrap()
    }

    for durability in [Durability::MEDIUM, Durability::HIGH] {
        let mut db = EventLoggerDatabase::default();
        let input0 = Input::builder(0).durability(durability).new(&db);
        let input1 = Input::builder(0).durability(durability).new(&db);

        let _ = function(&db, input0);
        let _ = function(&db, input1);
        db.clear_logs();

        db.synthetic_write(durability);

        let _ = function(&db, input1);
        db.assert_logs(expect![[r#"
            [
                "DidSetCancellationFlag",
                "WillCheckCancellation",
                "DidValidateMemoizedValue { database_key: function(Id(1)) }",
            ]"#]]);
    }
}

#[test]
fn test_non_reusable_value_still_updates_query_stamp() {
    trait LocalNeeds: Needs + salsa::Has<outer> + salsa::Has<intern_from_input> {}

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
    fn outer(db: &impl LocalNeeds, input: Input) -> bool {
        let _ = input.field1(db);
        let _ = Interned::new(db, BadHash(0));
        true
    }

    #[salsa::tracked(returns(copy))]
    fn intern_from_input(
        db: &impl LocalNeeds,
        input: Input,
    ) -> salsa::Detached<Interned<'static>, _> {
        salsa::with_query(db, |query| {
            query.detach(
                query
                    .adopt({ Interned::new(db, BadHash(input.field1(db))) })
                    .unwrap(),
            )
        })
        .unwrap()
    }

    let mut db = EventLoggerDatabase::default();
    let input = Input::new(&db, 0);

    // Create an interned value with low durability in a revision after the outer query's other
    // inputs last changed. This makes the outer query's `changed_at` depend on the interned value.
    db.synthetic_write(Durability::LOW);
    assert!(outer(&db, input));

    // Collect the original interned value, then recreate it outside an active query. This gives the
    // new generation high durability, making it non-reusable.
    for key in 1..10 {
        db.synthetic_write(Durability::LOW);
        let _ = intern_from_input(&db, Input::new(&db, key));
    }
    let _ = Interned::new(&db, BadHash(0));

    // Revalidating `outer` observes that the old interned value was collected and executes it
    // again. Even though the replacement is non-reusable and needs no dependency edge, its revision
    // must still contribute to the new query stamp.
    assert!(outer(&db, input));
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
    trait LocalNeeds: Needs + salsa::Has<function> {}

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
    fn function(
        db: &impl LocalNeeds,
        input: Input,
    ) -> salsa::Detached<SpilledInterned<'static>, _> {
        salsa::with_query(db, |query| {
            query.detach(
                query
                    .adopt({ SpilledInterned::new(db, BadHash(input.field1(db))) })
                    .unwrap(),
            )
        })
        .unwrap()
    }

    let mut db = EventLoggerDatabase::default();
    let input = Input::new(&db, 0);

    let result = function(&db, input);
    assert_eq!(result.to_db(&db).field1(&db).0, 0);
    assert_eq!(result.id().generation(), 0);

    for i in 1..4 {
        input.set_field1(&mut db).to(i);

        let result = function(&db, input);
        assert_eq!(result.to_db(&db).field1(&db).0, i);
        assert_eq!(result.id().generation(), 0);
    }

    input.set_field1(&mut db).to(4);
    let result = function(&db, input);
    assert_eq!(result.to_db(&db).field1(&db).0, 4);
    assert_eq!(result.id().generation(), 1);
}

#[test]
fn test_immortal() {
    trait LocalNeeds: Needs + salsa::Has<function> {}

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
    fn function(db: &impl LocalNeeds, input: Input) -> salsa::Detached<Immortal<'static>, _> {
        salsa::with_query(db, |query| {
            query.detach(
                query
                    .adopt({ Immortal::new(db, BadHash(input.field1(db))) })
                    .unwrap(),
            )
        })
        .unwrap()
    }

    let mut db = EventLoggerDatabase::default();
    let input = Input::new(&db, 0);

    let result = function(&db, input);
    assert_eq!(result.to_db(&db).field1(&db).0, 0);

    // Modify the input to bump the revision and intern a new value.
    //
    // No values should ever be reused with `revisions = usize::MAX`.
    for i in 1..if cfg!(miri) { 50 } else { 1000 } {
        input.set_field1(&mut db).to(i);
        let result = function(&db, input);
        assert_eq!(result.to_db(&db).field1(&db).0, i);
        assert_eq!(result.id().generation(), 0);
    }
}

#[test]
fn test_reuse() {
    trait LocalNeeds: Needs + salsa::Has<function> {}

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
    fn function(db: &impl LocalNeeds, input: Input) -> salsa::Detached<Interned<'static>, _> {
        salsa::with_query(db, |query| {
            query.detach(
                query
                    .adopt({ Interned::new(db, BadHash(input.field1(db))) })
                    .unwrap(),
            )
        })
        .unwrap()
    }

    let mut db = EventLoggerDatabase::default();
    let input = Input::new(&db, 0);

    let result = function(&db, input);
    assert_eq!(result.to_db(&db).field1(&db).0, 0);

    // Modify the input to bump the revision and intern a new value.
    //
    // The slot will not be reused for the first few revisions, but after
    // that we should not allocate any more slots.
    for i in 1..10 {
        input.set_field1(&mut db).to(i);

        let result = function(&db, input);
        assert_eq!(result.to_db(&db).field1(&db).0, i);
    }

    // Values that have been reused should be re-interned.
    for i in 1..10 {
        let result = function(&db, Input::new(&db, i));
        assert_eq!(result.to_db(&db).field1(&db).0, i);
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
    trait LocalNeeds: Needs + salsa::Has<intern> + salsa::Has<read> {}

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
    fn intern(db: &impl LocalNeeds, input: Input) -> salsa::Detached<Interned<'static>, _> {
        salsa::with_query(db, |query| {
            query.detach(
                query
                    .adopt({ Interned::new(db, BadHash(input.field1(db))) })
                    .unwrap(),
            )
        })
        .unwrap()
    }

    #[salsa::tracked(returns(copy))]
    fn read(db: &impl LocalNeeds, interned: Interned<'_>) -> usize {
        interned.field1(db).0
    }

    let mut db = DiscardLoggerDatabase::default();
    let input = Input::new(&db, 0);
    let first = intern(&db, input);
    let first_id = first.id();
    assert_eq!(read(&db, first.to_db(&db)), 0);
    db.clear_logs();

    let mut reused = false;
    for value in 1..10 {
        input.set_field1(&mut db).to(value);
        if intern(&db, input).id().index() == first_id.index() {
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
    trait LocalNeeds: Needs + salsa::Has<intern> {}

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
    fn intern(db: &impl LocalNeeds, input: Input) -> salsa::Detached<Interned<'static>, _> {
        salsa::with_query(db, |query| {
            query.detach(
                query
                    .adopt({ Interned::new(db, BadHash(input.field1(db))) })
                    .unwrap(),
            )
        })
        .unwrap()
    }

    let mut db = LoggerDatabase::default();
    let first_id = intern(&db, Input::new(&db, 0)).id();

    // Age the first value without collecting it. Re-interning the same other value
    // records active revisions without needing to reuse a slot.
    for _ in 0..3 {
        db.synthetic_write(Durability::LOW);
        Interned::new(&db, BadHash(999));
    }

    let entry =
        salsa::plumbing::interned::IngredientImpl::entries(Interned::ingredient_bound(db.zalsa()))
            .find(|entry| entry.key().key_index() == first_id)
            .unwrap();

    let replacement = intern(&db, Input::new(&db, 1));
    assert_ne!(entry.key().key_index().index(), replacement.id().index());
}

#[test]
fn test_reuse_indirect() {
    trait LocalNeeds: Needs + salsa::Has<intern> + salsa::Has<intern_inner> {}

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
    fn intern(
        db: &impl LocalNeeds,
        input: Input,
        value: usize,
    ) -> salsa::Detached<Interned<'static>, _> {
        salsa::with_query(db, |_query| intern_inner(db, input, value)).unwrap()
    }

    #[salsa::tracked(returns(copy))]
    fn intern_inner(
        db: &impl LocalNeeds,
        input: Input,
        value: usize,
    ) -> salsa::Detached<Interned<'static>, _> {
        salsa::with_query(db, |query| {
            query.detach(
                query
                    .adopt({
                        let _i = input.field1(db); // Only low durability interned values are garbage collected.
                        Interned::new(db, BadHash(value))
                    })
                    .unwrap(),
            )
        })
        .unwrap()
    }

    let mut db = EventLoggerDatabase::default();
    let input = Input::builder(0).durability(Durability::LOW).new(&db);

    // Intern `i0`.
    let i0 = intern(&db, input, 0);
    let i0_id = i0.id();
    assert_eq!(i0.to_db(&db).field1(&db).0, 0);

    // Get the garbage collector to consider `i0` stale.
    for x in 1.. {
        db.synthetic_write(Durability::LOW);

        let ix = intern(&db, input, x);
        let ix_id = ix.id();

        // We reused the slot of `i0`.
        if ix_id.index() == i0_id.index() {
            assert_eq!(ix.to_db(&db).field1(&db).0, x);

            // Re-intern and read `i0` from a new slot.
            //
            // Note that the only writes have been synthetic, so none of the query dependencies
            // have changed directly. The interned value dependency should be enough to force
            // the inner query to update.
            let i0 = intern(&db, input, 0);
            assert_eq!(i0.to_db(&db).field1(&db).0, 0);

            break;
        }
    }
}

#[test]
fn test_reuse_interned_input() {
    trait LocalNeeds: Needs + salsa::Has<create_interned> + salsa::Has<use_interned> {}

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
    fn create_interned(
        db: &impl LocalNeeds,
        input: Input,
    ) -> salsa::Detached<Interned<'static>, _> {
        salsa::with_query(db, |query| {
            query.detach(
                query
                    .adopt({ Interned::new(db, BadHash(input.field1(db))) })
                    .unwrap(),
            )
        })
        .unwrap()
    }

    #[salsa::tracked(returns(copy))]
    fn use_interned<'db>(db: &'db impl LocalNeeds, interned: Interned<'db>) -> usize {
        interned.field1(db).0
    }

    let mut db = EventLoggerDatabase::default();
    let input = Input::new(&db, 0);

    // Create and use I0 in R0.
    let interned = create_interned(&db, input);
    let result = use_interned(&db, interned.to_db(&db));
    assert_eq!(result, 0);

    // Create and use I1 in a number of revisions, marking I0 as stale.
    input.set_field1(&mut db).to(1);
    for _ in 0..10 {
        let interned = create_interned(&db, input);
        let result = use_interned(&db, interned.to_db(&db));
        assert_eq!(result, 1);

        // Trigger a new revision.
        input.set_field1(&mut db).to(1);
    }

    // Create I2, reusing the stale slot of I0.
    input.set_field1(&mut db).to(2);
    let interned = create_interned(&db, input);

    // Use I2. The function should not be memoized with the value of I0, despite I2 and I0
    // sharing the same slot.
    let result = use_interned(&db, interned.to_db(&db));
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
    fn create_interned(
        db: &impl LocalNeeds,
        input: Input,
    ) -> salsa::Detached<Interned<'static>, _> {
        salsa::with_query(db, |query| {
            query.detach(
                query
                    .adopt({ Interned::new(db, BadHash(input.field1(db))) })
                    .unwrap(),
            )
        })
        .unwrap()
    }

    // A query that creates an interned value.
    #[salsa::tracked(returns(copy))]
    fn create_nested_interned<'db>(
        db: &'db impl LocalNeeds,
        interned: Interned<'db>,
    ) -> salsa::Detached<NestedInterned<'static>, _> {
        salsa::with_query(db, |query| {
            query.detach(
                query
                    .adopt({
                        NestedInterned::new(db, query.detach(query.adopt(interned).unwrap()))
                    })
                    .unwrap(),
            )
        })
        .unwrap()
    }

    #[salsa::tracked(returns(copy))]
    fn use_interned<'db>(db: &'db impl LocalNeeds, interned: Interned<'db>) -> usize {
        interned.field1(db).0
    }

    // A query that reads an interned value.
    #[salsa::tracked(returns(copy))]
    fn use_nested_interned<'db>(
        db: &'db impl LocalNeeds,
        nested_interned: NestedInterned<'db>,
    ) -> usize {
        nested_interned.interned(db).to_db(db).field1(db).0
    }

    let mut db = EventLoggerDatabase::default();
    let input = Input::new(&db, 0);

    // Create and use NI0, which wraps I0, in R0.
    let interned = create_interned(&db, input);
    let i0_id = interned.id();
    let nested_interned = create_nested_interned(&db, interned.to_db(&db));
    let result = use_nested_interned(&db, nested_interned.to_db(&db));
    assert_eq!(result, 0);

    // Create and use I1 in a number of revisions, marking I0 as stale.
    input.set_field1(&mut db).to(1);
    for _ in 0..10 {
        let interned = create_interned(&db, input);
        let result = use_interned(&db, interned.to_db(&db));
        assert_eq!(result, 1);

        // Trigger a new revision.
        input.set_field1(&mut db).to(1);
    }

    // Create I2, reusing the stale slot of I0.
    input.set_field1(&mut db).to(2);
    let interned = create_interned(&db, input);

    let i2_id = interned.id();
    assert_ne!(i0_id, i2_id);

    // Create NI1 wrapping I2 instead of I0.
    let nested_interned = create_nested_interned(&db, interned.to_db(&db));

    // Use NI1. The function should not be memoized with the value of NI0,
    // despite I2 and I0 sharing the same ID.
    let result = use_nested_interned(&db, nested_interned.to_db(&db));
    assert_eq!(result, 2);
}

#[test]
fn test_durability_increase() {
    trait LocalNeeds: Needs + salsa::Has<intern> {}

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
    fn intern(
        db: &impl LocalNeeds,
        input: Input,
        value: usize,
    ) -> salsa::Detached<Interned<'static>, _> {
        salsa::with_query(db, |query| {
            query.detach(
                query
                    .adopt({
                        let _f = input.field1(db);
                        Interned::new(db, BadHash(value))
                    })
                    .unwrap(),
            )
        })
        .unwrap()
    }

    let mut db = EventLoggerDatabase::default();

    let high_durability = Input::builder(0).durability(Durability::HIGH).new(&db);
    let low_durability = Input::builder(1).durability(Durability::LOW).new(&db);

    // Intern `i0`.
    let _i0 = intern(&db, low_durability, 0);
    // Re-intern `i0`, this time using a high-durability.
    let _i0 = intern(&db, high_durability, 0);

    // Get the garbage collector to consider `i0` stale.
    for _ in 0..100 {
        let _dummy = intern(&db, low_durability, 1000).to_db(&db).field1(&db);
        db.synthetic_write(Durability::LOW);
    }

    // Intern `i1`.
    //
    // The slot of `i0` should not be reused as it is high-durability, and there
    // were no high-durability writes.
    let _i1 = intern(&db, low_durability, 1);

    // Re-intern and read `i0`.
    //
    // If the slot was reused, the memo would be shallow-verified and we would
    // read `i1` incorrectly.
    let value = intern(&db, high_durability, 0);
    assert_eq!(value.to_db(&db).field1(&db).0, 0);

    db.synthetic_write(Durability::LOW);

    // We should have the same issue even after a low-durability write.
    let value = intern(&db, high_durability, 0);
    assert_eq!(value.to_db(&db).field1(&db).0, 0);
}
