//! Tests that overlapping variant types in supertype enums are detected.

#[salsa::db(jars(Name, Age, Input))]
#[derive(Default, Clone)]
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

#[salsa::interned(unsafe(no_lifetime), revisions = usize::MAX, debug)]
struct Name {
    text: String,
}

#[salsa::interned(unsafe(no_lifetime), revisions = usize::MAX, debug)]
struct Age {
    #[returns(copy)]
    value: u32,
}

#[salsa::input(debug)]
struct Input {
    #[returns(copy)]
    data: u32,
}

// ---- Test: direct overlap (same type in two variants) ----

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, salsa::Supertype)]
enum DirectOverlap {
    First(Name),
    Second(Name), // same type as First
}

#[test]
#[should_panic(expected = "overlapping variants")]
fn direct_overlap_detected() {
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
            Name::new_in(session, "hello".to_string());
        })
        .unwrap();
    let _ = <DirectOverlap as salsa::plumbing::InDb<TestDb>>::indices();
}

// ---- Test: transitive overlap (nested supertype contains same type) ----

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, salsa::Supertype)]
enum Inner {
    Name(Name),
    Age(Age),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, salsa::Supertype)]
enum TransitiveOverlap {
    Inner(Inner), // transitively contains Name and Age
    Name(Name),   // overlaps with Inner's Name variant
}

#[test]
#[should_panic(expected = "overlapping variants")]
fn transitive_overlap_detected() {
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
            Name::new_in(session, "hello".to_string());
        })
        .unwrap();
    let _ = <TransitiveOverlap as salsa::plumbing::InDb<TestDb>>::indices();
}

// ---- Test: no overlap (disjoint types) ----

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, salsa::Supertype)]
enum NoOverlap {
    Name(Name),
    Age(Age),
}

#[test]
fn no_overlap_is_fine() {
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
            Name::new_in(session, "hello".to_string());
        })
        .unwrap();
    // This should NOT panic
    let _ = <NoOverlap as salsa::plumbing::InDb<TestDb>>::indices();
}

// ---- Test: no overlap with nesting (disjoint nested supertypes) ----

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, salsa::Supertype)]
enum DisjointInner {
    Name(Name),
    Age(Age),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, salsa::Supertype)]
enum DisjointOuter {
    Inner(DisjointInner),
    Input(Input), // Input is not in DisjointInner, so no overlap
}

#[test]
fn disjoint_nesting_is_fine() {
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
            Name::new_in(session, "hello".to_string());
        })
        .unwrap();
    // This should NOT panic
    let _ = <DisjointOuter as salsa::plumbing::InDb<TestDb>>::indices();
}
