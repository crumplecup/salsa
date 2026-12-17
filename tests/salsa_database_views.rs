#![cfg(all(feature = "persistence", feature = "inventory"))]

use salsa::plumbing::{AsId, FromId, ZalsaDatabase, current_revision, try_view};
use salsa::{Database, Id, QueryOwnership, Setter, Storage};

#[salsa::db]
trait View: Database {
    fn marker(&self) -> u32;
}

#[salsa::db]
#[derive(Clone, Default)]
struct SmallDb {
    storage: Storage<Self>,
    marker: u32,
}

#[salsa::db]
impl Database for SmallDb {}

#[salsa::db]
impl View for SmallDb {
    fn marker(&self) -> u32 {
        self.marker
    }
}

#[salsa::db]
#[derive(Clone, Default)]
struct WideDb {
    padding: [usize; 17],
    storage: Storage<Self>,
    marker: u64,
}

#[salsa::db]
impl Database for WideDb {}

#[salsa::db]
impl View for WideDb {
    fn marker(&self) -> u32 {
        assert_eq!(self.padding, [0; 17]);
        self.marker as u32
    }
}

#[salsa::input(persist)]
struct Root {
    value: u32,
}

#[salsa::input(persist)]
struct Source {
    root: Root,
    #[returns(copy)]
    value: u32,
}

#[salsa::tracked(persist, returns(copy))]
fn viewed(db: &dyn View, source: Source) -> u32 {
    source.value(db) + db.marker()
}

#[cfg(feature = "accumulator")]
#[salsa::accumulator]
#[derive(Debug)]
struct Diagnostic(u32);

#[cfg(feature = "accumulator")]
#[salsa::tracked(returns(copy))]
fn diagnosed(db: &dyn View, source: Source) -> u32 {
    use salsa::Accumulator;
    let value = viewed(db, source);
    Diagnostic(value).accumulate(db);
    value
}

fn classify(db: &dyn View, id: Id) -> QueryOwnership {
    assert!(matches!(db.marker(), 7 | 9001));
    QueryOwnership::owned([Source::from_id(id).root(db).as_id()])
}

fn small() -> SmallDb {
    SmallDb {
        marker: 7,
        ..Default::default()
    }
}

fn wide() -> WideDb {
    WideDb {
        marker: 9001,
        ..Default::default()
    }
}

#[test]
fn registered_views_follow_each_concrete_database_and_clone() {
    fn check(db: &impl View, expected: u32) {
        assert!(try_view::<dyn View>(db).is_none());
        View::zalsa_register_downcaster(db);
        assert_eq!(try_view::<dyn View>(db).unwrap().marker(), expected);
        assert!(std::ptr::addr_eq(
            try_view::<dyn Database>(db).unwrap(),
            db as &dyn Database
        ));
    }
    let small = small();
    let wide = wide();
    check(&small, 7);
    check(&wide, 9001);
    assert_eq!(try_view::<dyn View>(&small.clone()).unwrap().marker(), 7);
    assert_eq!(try_view::<dyn View>(&wide.clone()).unwrap().marker(), 9001);
}

#[test]
fn copied_downcasters_check_the_concrete_database_before_casting() {
    let small = small();
    let wide = wide();
    View::zalsa_register_downcaster(&small);
    View::zalsa_register_downcaster(&wide);
    let caster = *salsa::plumbing::views(&small).downcaster_for::<dyn View>();
    assert_eq!(caster.try_downcast(&small).unwrap().marker(), 7);
    assert!(caster.try_downcast(&wide).is_none());

    // A caster describes a concrete type, rather than one storage instance.
    // Its own borrow need not stay live while a resulting view is used.
    let mut second = small.clone();
    second.marker = 42;
    let view = {
        let local_caster = caster;
        local_caster.try_downcast(&second).unwrap()
    };
    assert_eq!(view.marker(), 42);
    assert_eq!(
        salsa::plumbing::views(&wide)
            .downcaster_for::<dyn View>()
            .try_downcast(&wide)
            .unwrap()
            .marker(),
        9001
    );
}

/// A fingerprint is asked of an ingredient through the database it is found in (`Linked`), so a database of another
/// storage cannot be given with it: that is not a case that is checked any more, it cannot be written.
#[test]
fn fingerprints_reject_unallocated_query_keys() {
    let db = small();
    let root = Root::new(&db, 0);
    let source = Source::new(&db, root, 10);
    assert_eq!(viewed(&db, source), 17);
    let query = salsa::plumbing::Linked::new(&db, db.zalsa().lookup_jar_by_type::<viewed>());
    assert!(query.fingerprint(source.as_id()).is_some());
    for key in [Id::from_bits(u64::MAX), root.as_id()] {
        assert!(query.fingerprint(key).is_none());
    }

    let other = wide();
    let other_root = Root::new(&other, 0);
    let other_source = Source::new(&other, other_root, 20);
    assert_eq!(viewed(&other, other_source), 9021);
    assert_eq!(viewed(&db, source), 17);
    assert_eq!(viewed(&other, other_source), 9021);
}

#[cfg(feature = "accumulator")]
#[test]
fn checked_accumulator_access_rejects_foreign_storage_before_casting() {
    let db = small();
    let root = Root::new(&db, 0);
    let source = Source::new(&db, root, 10);
    assert_eq!(diagnosed(&db, source), 17);
    let query = db
        .zalsa()
        .lookup_ingredient(db.zalsa().lookup_jar_by_type::<diagnosed>());
    let payloads = query.accumulated_in(&db, source.as_id()).0.unwrap();

    let other = wide();
    let other_root = Root::new(&other, 0);
    let other_source = Source::new(&other, other_root, 20);
    assert_eq!(diagnosed(&other, other_source), 9021);
    let rejected = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        query.accumulated_in(&other, other_source.as_id())
    }));
    assert!(rejected.is_err());

    // The rejected cast leaves both the retained header and the other database's
    // diagnostics usable, despite the concrete databases having different layouts.
    assert!(std::ptr::eq(
        payloads,
        query.accumulated_in(&db, source.as_id()).0.unwrap()
    ));
    assert_eq!(diagnosed::accumulated::<Diagnostic>(&db, source)[0].0, 17);
    assert_eq!(
        diagnosed::accumulated::<Diagnostic>(&other, other_source)[0].0,
        9021
    );

    // Non-function ingredients use the checked fallback to the erased API.
    let input = db
        .zalsa()
        .lookup_ingredient(db.zalsa().ingredient_index(source.as_id()));
    assert!(input.accumulated_in(&db, source.as_id()).0.is_none());
    assert!(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            input.accumulated_in(&other, other_source.as_id())
        }))
        .is_err()
    );
}

#[test]
fn verification_and_ownership_use_their_database_view() {
    fn check(mut db: impl View) {
        salsa::register_query_ownership::<viewed, dyn View>(&mut db, classify);
        let root = Root::new(&db, 0);
        salsa::activate_owner_roots(&mut db, &[root.as_id()]);
        let source = Source::new(&db, root, 10);
        assert_eq!(viewed(&db, source), 10 + db.marker());
        source.set_value(&mut db).to(20);
        let keys = <dyn Database>::unverified_persisted_memos(&db);
        assert_eq!(keys.len(), 1);
        let key = keys[0];
        <dyn Database>::verify_persisted_memos_part(&db, 0, 1);
        let revision = current_revision(&db);
        assert!(
            db.zalsa_mut_for_inspection()
                .exclusive_memos()
                .get(key)
                .unwrap()
                .is_verified_at(revision)
        );
        assert_eq!(viewed(&db, source), 20 + db.marker());

        // Only unrelated state changes: both non-executing paths must mark the
        // memo current, preserving the resolver's native dependencies.
        root.set_value(&mut db).to(1);
        <dyn Database>::verify_persisted_memos_by_closure_part(&db, 0, 1);
        let revision = current_revision(&db);
        assert!(
            db.zalsa_mut_for_inspection()
                .exclusive_memos()
                .get(key)
                .unwrap()
                .is_verified_at(revision)
        );
        root.set_value(&mut db).to(2);
        <dyn Database>::verify_memos_without_running(&db, &[key]);
        let revision = current_revision(&db);
        assert!(
            db.zalsa_mut_for_inspection()
                .exclusive_memos()
                .get(key)
                .unwrap()
                .is_verified_at(revision)
        );
        assert_eq!(salsa::owner_index_stats(&mut db).memberships, 1);
    }
    check(small());
    check(wide());
}

#[test]
fn verification_rejects_foreign_ingredients_before_accessing_storage() {
    let db = small();
    let other = wide();
    let index = db.zalsa().lookup_jar_by_type::<viewed>();
    let _ = other.zalsa().lookup_jar_by_type::<viewed>();
    let ingredient = db.zalsa().lookup_ingredient(index);
    for action in 0..3 {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match action {
            0 => ingredient.as_persist().verify_persisted(&other, 0, 1),
            1 => ingredient.as_persist().verify_persisted_by_closure(&other),
            _ => ingredient
                .as_persist()
                .verify_persisted_key(&other, Id::from_bits(1)),
        }));
        let panic = result.unwrap_err();
        assert_eq!(
            panic.downcast_ref::<&str>(),
            Some(&"ingredient belongs to a different database")
        );
    }
}

#[test]
fn targeted_verification_ignores_unallocated_and_unrelated_keys() {
    let mut db = small();
    let root = Root::new(&db, 0);
    let source = Source::new(&db, root, 10);
    viewed(&db, source);
    let query = db.zalsa().lookup_jar_by_type::<viewed>();
    let keys = [
        Id::from_bits(u64::MAX),
        Id::from_bits(source.as_id().as_bits() + 1),
        root.as_id(),
    ];
    root.set_value(&mut db).to(1);
    let ingredient = db.zalsa().lookup_ingredient(query);
    for key in keys {
        ingredient.as_persist().verify_persisted_key(&db, key);
    }
    assert_eq!(viewed(&db, source), 17);
}
