//! Test that a `tracked` fn on a `salsa::input`
//! compiles and executes successfully.

use std::borrow::Cow;
use std::path::{Path, PathBuf};

use expect_test::expect;
use salsa::plumbing::{AsId, FromId};
use test_log::test;

#[cfg(all(not(feature = "compact_str"), not(feature = "triomphe")))]
trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<InternedBoxed<'static>>
    + salsa::Has<InternedString<'static>>
    + salsa::Has<InternedPair<'static>>
    + salsa::Has<InternedTwoFields<'static>>
    + salsa::Has<InternedVec<'static>>
    + salsa::Has<InternedBoxedSlice<'static>>
    + salsa::Has<InternedPathBuf<'static>>
    + salsa::Has<InternedStringNoLifetime>
    + salsa::Has<InternedFoo<'static>>
    + salsa::Has<InternedStringWithCustomId<'static>>
    + salsa::Has<PackedString<'static>>
    + salsa::Has<InternedStringWithCustomIdAndNoLifetime>
    + salsa::Has<InternedOverGeneric<'static>>
    + salsa::Has<intern_stuff>
{
}

#[cfg(all(feature = "compact_str", not(feature = "triomphe")))]
trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<InternedBoxed<'static>>
    + salsa::Has<InternedString<'static>>
    + salsa::Has<InternedPair<'static>>
    + salsa::Has<InternedTwoFields<'static>>
    + salsa::Has<InternedVec<'static>>
    + salsa::Has<InternedBoxedSlice<'static>>
    + salsa::Has<InternedPathBuf<'static>>
    + salsa::Has<InternedStringNoLifetime>
    + salsa::Has<InternedFoo<'static>>
    + salsa::Has<InternedStringWithCustomId<'static>>
    + salsa::Has<PackedString<'static>>
    + salsa::Has<InternedStringWithCustomIdAndNoLifetime>
    + salsa::Has<InternedOverGeneric<'static>>
    + salsa::Has<InternedCompactString<'static>>
    + salsa::Has<intern_stuff>
{
}

#[cfg(all(not(feature = "compact_str"), feature = "triomphe"))]
trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<InternedBoxed<'static>>
    + salsa::Has<InternedString<'static>>
    + salsa::Has<InternedPair<'static>>
    + salsa::Has<InternedTwoFields<'static>>
    + salsa::Has<InternedVec<'static>>
    + salsa::Has<InternedBoxedSlice<'static>>
    + salsa::Has<InternedPathBuf<'static>>
    + salsa::Has<InternedStringNoLifetime>
    + salsa::Has<InternedFoo<'static>>
    + salsa::Has<InternedStringWithCustomId<'static>>
    + salsa::Has<PackedString<'static>>
    + salsa::Has<InternedStringWithCustomIdAndNoLifetime>
    + salsa::Has<InternedOverGeneric<'static>>
    + salsa::Has<InternedTriompheArc<'static>>
    + salsa::Has<intern_stuff>
{
}

#[cfg(all(feature = "compact_str", feature = "triomphe"))]
trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<InternedBoxed<'static>>
    + salsa::Has<InternedString<'static>>
    + salsa::Has<InternedPair<'static>>
    + salsa::Has<InternedTwoFields<'static>>
    + salsa::Has<InternedVec<'static>>
    + salsa::Has<InternedBoxedSlice<'static>>
    + salsa::Has<InternedPathBuf<'static>>
    + salsa::Has<InternedStringNoLifetime>
    + salsa::Has<InternedFoo<'static>>
    + salsa::Has<InternedStringWithCustomId<'static>>
    + salsa::Has<PackedString<'static>>
    + salsa::Has<InternedStringWithCustomIdAndNoLifetime>
    + salsa::Has<InternedOverGeneric<'static>>
    + salsa::Has<InternedCompactString<'static>>
    + salsa::Has<InternedTriompheArc<'static>>
    + salsa::Has<intern_stuff>
{
}

#[salsa::db(jars(InternedBoxed<'static>, InternedString<'static>, InternedPair<'static>, InternedTwoFields<'static>, InternedVec<'static>, InternedBoxedSlice<'static>, InternedPathBuf<'static>, InternedStringNoLifetime, InternedFoo<'static>, InternedStringWithCustomId<'static>, PackedString<'static>, InternedStringWithCustomIdAndNoLifetime, InternedOverGeneric<'static>, #[cfg(feature = "compact_str")] InternedCompactString<'static>, #[cfg(feature = "triomphe")] InternedTriompheArc<'static>, intern_stuff))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

#[salsa::interned(debug)]
struct InternedBoxed<'db> {
    data: Box<str>,
}

#[salsa::interned(debug)]
struct InternedString<'db> {
    data: String,
}

#[salsa::interned(debug)]
struct InternedPair<'db> {
    #[returns(copy)]
    data: (
        salsa::Detached<InternedString<'static>, TestDb>,
        salsa::Detached<InternedString<'static>, TestDb>,
    ),
}

#[salsa::interned(debug)]
struct InternedTwoFields<'db> {
    data1: String,
    data2: String,
}

#[salsa::interned(debug)]
struct InternedVec<'db> {
    data1: Vec<String>,
}

#[salsa::interned(debug)]
struct InternedBoxedSlice<'db> {
    data: Box<[String]>,
}

#[salsa::interned(debug)]
struct InternedPathBuf<'db> {
    data1: PathBuf,
}

#[salsa::interned(unsafe(no_lifetime), revisions = usize::MAX, debug)]
struct InternedStringNoLifetime {
    data: String,
}

#[derive(Debug, Eq, PartialEq, Hash, Clone)]
struct Foo;

#[salsa::interned(debug)]
struct InternedFoo<'db> {
    data: Foo,
}

#[derive(Clone, Copy, Hash, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct SalsaIdWrapper(salsa::Id);

impl AsId for SalsaIdWrapper {
    fn as_id(&self) -> salsa::Id {
        self.0
    }
}

impl FromId for SalsaIdWrapper {
    fn from_id(id: salsa::Id) -> Self {
        SalsaIdWrapper(id)
    }
}

#[salsa::interned(id = SalsaIdWrapper, debug)]
struct InternedStringWithCustomId<'db> {
    data: String,
}

#[salsa::interned(debug)]
#[repr(Rust, packed)]
struct PackedString<'db> {
    data: String,
}

#[salsa::interned(
    id = SalsaIdWrapper,
    unsafe(no_lifetime),
    revisions = usize::MAX,
    debug
)]
struct InternedStringWithCustomIdAndNoLifetime<'db> {
    data: String,
}

#[derive(Clone, Eq, PartialEq, Hash, Debug)]
struct Generic<T>(T);

#[salsa::interned(debug)]
struct InternedOverGeneric {
    value: Generic<String>,
}

#[salsa::tracked(returns(clone))]
fn intern_stuff<'db, 'b>(query: &salsa::Query<'db, 'b, impl Needs>) -> String {
    let s1 = InternedString::new_in(query, "Hello, ".to_string());
    let s2 = InternedString::new_in(query, "World, ");
    let kept = (query.detach(s1.key()), query.detach(s2.key()));
    let s3 = InternedPair::new_in(query, kept);

    format!("{:?}", InternedPair::debug_in(s3, query))
}

#[test]
fn execute() {
    let db = TestDb::default();
    expect![[r#"
        "InternedPair { data: (Detached(Id(80)), Detached(Id(81))) }"
    "#]]
    .assert_debug_eq(
        &salsa::with_session(&db, |session| intern_stuff::in_session(session)).unwrap(),
    );
}

#[test]
fn interning_returns_equal_keys_for_equal_data() {
    let db = TestDb::default();
    salsa::with_session(&db, |session| {
        let s1 = InternedString::new_in(session, "Hello, ".to_string())
            .key()
            .id();
        let s2 = InternedString::new_in(session, "World, ".to_string())
            .key()
            .id();
        let s1_2 = InternedString::new_in(session, "Hello, ").key().id();
        let s2_2 = InternedString::new_in(session, "World, ").key().id();
        assert_eq!(s1, s1_2);
        assert_eq!(s2, s2_2);
    })
    .unwrap();
}
#[test]
fn interning_returns_equal_keys_for_equal_data_multi_field() {
    let db = TestDb::default();
    salsa::with_session(&db, |session| {
        let s1 = InternedTwoFields::new_in(session, "Hello, ".to_string(), "World")
            .key()
            .id();
        let s2 = InternedTwoFields::new_in(session, "World, ", "Hello".to_string())
            .key()
            .id();
        let s1_2 = InternedTwoFields::new_in(session, "Hello, ", "World")
            .key()
            .id();
        let s2_2 = InternedTwoFields::new_in(session, "World, ", "Hello")
            .key()
            .id();
        let new = InternedTwoFields::new_in(session, "Hello, World", "")
            .key()
            .id();

        assert_eq!(s1, s1_2);
        assert_eq!(s2, s2_2);
        assert_ne!(s1, s2_2);
        assert_ne!(s1, new);
    })
    .unwrap();
}

#[test]
fn interning_boxed() {
    let db = TestDb::default();
    salsa::with_session(&db, |session| {
        assert_eq!(
            InternedBoxed::new_in(session, "Hello").key().id(),
            InternedBoxed::new_in(session, Box::from("Hello"))
                .key()
                .id()
        );
    })
    .unwrap();
}

#[test]
fn interned_structs_have_public_ingredients() {
    use salsa::plumbing::ZalsaDatabase;

    let db = TestDb::default();
    let underlying_id = salsa::with_session(&db, |session| {
        InternedString::new_in(session, String::from("Hello, world!"))
            .key()
            .id()
    })
    .unwrap();

    let data = InternedString::ingredient(db.zalsa()).data(db.zalsa(), underlying_id);
    assert_eq!(data.0, "Hello, world!");
}

#[test]
fn interning_vec() {
    let db = TestDb::default();
    salsa::with_session(&db, |session| {
        let s1 = InternedVec::new_in(
            session,
            ["Hello, ".to_string(), "World".to_string()].as_slice(),
        )
        .key()
        .id();
        let s2 = InternedVec::new_in(session, ["Hello, ", "World"].as_slice())
            .key()
            .id();
        let s3 = InternedVec::new_in(session, vec!["Hello, ".to_string(), "World".to_string()])
            .key()
            .id();
        let s4 = InternedVec::new_in(session, ["Hello, ", "World"].as_slice())
            .key()
            .id();
        let s5 = InternedVec::new_in(session, ["Hello, ", "World", "Test"].as_slice())
            .key()
            .id();
        let s6 = InternedVec::new_in(session, ["Hello, ", "World", ""].as_slice())
            .key()
            .id();
        let s7 = InternedVec::new_in(session, ["Hello, "].as_slice())
            .key()
            .id();
        assert_eq!(s1, s2);
        assert_eq!(s1, s3);
        assert_eq!(s1, s4);
        assert_ne!(s1, s5);
        assert_ne!(s1, s6);
        assert_ne!(s5, s6);
        assert_ne!(s6, s7);
    })
    .unwrap();
}

#[test]
fn interning_path_buf() {
    let db = TestDb::default();
    salsa::with_session(&db, |session| {
        let s1 = InternedPathBuf::new_in(session, PathBuf::from("test_path".to_string()))
            .key()
            .id();
        let s2 = InternedPathBuf::new_in(session, Path::new("test_path"))
            .key()
            .id();
        let s3 = InternedPathBuf::new_in(session, Path::new("test_path/"))
            .key()
            .id();
        let s4 = InternedPathBuf::new_in(session, Path::new("test_path/a"))
            .key()
            .id();
        assert_eq!(s1, s2);
        assert_eq!(s1, s3);
        assert_ne!(s1, s4);
    })
    .unwrap();
}

#[test]
fn interning_without_lifetimes() {
    let db = TestDb::default();
    salsa::with_session(&db, |session| {
        let s1 = InternedStringNoLifetime::new_in(session, "Hello, ".to_string())
            .key()
            .id();
        let s2 = InternedStringNoLifetime::new_in(session, "World, ".to_string())
            .key()
            .id();
        let s1_2 = InternedStringNoLifetime::new_in(session, "Hello, ")
            .key()
            .id();
        let s2_2 = InternedStringNoLifetime::new_in(session, "World, ")
            .key()
            .id();
        assert_eq!(s1, s1_2);
        assert_eq!(s2, s2_2);
    })
    .unwrap();
}

#[test]
fn interning_with_custom_ids() {
    let db = TestDb::default();
    salsa::with_session(&db, |session| {
        let s1 = InternedStringWithCustomId::new_in(session, "Hello, ".to_string())
            .key()
            .id();
        let s2 = InternedStringWithCustomId::new_in(session, "World, ".to_string())
            .key()
            .id();
        let s1_2 = InternedStringWithCustomId::new_in(session, "Hello, ")
            .key()
            .id();
        let s2_2 = InternedStringWithCustomId::new_in(session, "World, ")
            .key()
            .id();
        assert_eq!(s1, s1_2);
        assert_eq!(s2, s2_2);
    })
    .unwrap();
}

#[test]
fn interning_with_packed_handles() {
    // Place the handle one byte past an aligned address.
    #[repr(C, align(8))]
    struct Tagged<'db>(u8, PackedString<'db>);

    assert_eq!(align_of::<PackedString<'_>>(), 1);
    assert_eq!(std::mem::offset_of!(Tagged<'_>, 1), 1);

    let db = TestDb::default();
    let handle = |text: &'static str| {
        salsa::with_session(&db, |session| {
            session
                .detach(PackedString::new_in(session, text).key())
                .to_db(&db)
        })
        .unwrap()
    };
    let tagged = Tagged(0, handle("hello"));
    assert_eq!(tagged.1, handle("hello"));
    let held = tagged.1;
    salsa::with_session(&db, |session| {
        let slot = session.slotted(session.adopt(held).unwrap());
        assert_eq!(PackedString::data_in(slot, session), "hello");
    })
    .unwrap();

    let next = tagged.1.as_id().next_generation().unwrap();
    assert_eq!(PackedString::from_id(next).as_id(), next);
}

#[test]
fn interning_with_custom_ids_and_no_lifetime() {
    let db = TestDb::default();
    salsa::with_session(&db, |session| {
        let s1 = InternedStringWithCustomIdAndNoLifetime::new_in(session, "Hello, ".to_string())
            .key()
            .id();
        let s2 = InternedStringWithCustomIdAndNoLifetime::new_in(session, "World, ".to_string())
            .key()
            .id();
        let s1_2 = InternedStringWithCustomIdAndNoLifetime::new_in(session, "Hello, ")
            .key()
            .id();
        let s2_2 = InternedStringWithCustomIdAndNoLifetime::new_in(session, "World, ")
            .key()
            .id();
        assert_eq!(s1, s1_2);
        assert_eq!(s2, s2_2);
    })
    .unwrap();
}

#[test]
fn interning_reference() {
    let db = TestDb::default();
    salsa::with_session(&db, |session| {
        let s1 = InternedFoo::new_in(session, Foo).key().id();
        let s2 = InternedFoo::new_in(session, &Foo).key().id();
        assert_eq!(s1, s2);
    })
    .unwrap();
}

#[test]
fn interned_generic() {
    let db = TestDb::default();
    salsa::with_session(&db, |session| {
        let s1 = InternedOverGeneric::new_in(session, Generic("test".to_string()))
            .key()
            .id();
        let s2 = InternedOverGeneric::new_in(session, Generic("test".to_string()))
            .key()
            .id();
        assert_eq!(s1, s2);
    })
    .unwrap();
}

#[test]
fn interning_boxed_slice_with_cow() {
    let db = TestDb::default();
    salsa::with_session(&db, |session| {
        // Create an interned boxed slice using a boxed slice directly.
        let boxed: Box<[String]> = vec!["Hello".to_string(), "World".to_string()].into();
        let s1 = InternedBoxedSlice::new_in(session, boxed).key().id();

        // Looking up with a Cow::Borrowed should find the same interned value.
        let slice = ["Hello".to_string(), "World".to_string()];
        let borrowed: Cow<'_, [String]> = Cow::Borrowed(&slice);
        let s2 = InternedBoxedSlice::new_in(session, borrowed).key().id();
        assert_eq!(s1, s2);

        // Looking up with a Cow::Owned should also work and reuse the owned value.
        let owned: Cow<'_, [String]> = Cow::Owned(vec!["Hello".to_string(), "World".to_string()]);
        let s3 = InternedBoxedSlice::new_in(session, owned).key().id();
        assert_eq!(s1, s3);

        // Different values should result in different interned structs.
        let different_slice = ["Different".to_string()];
        let different: Cow<'_, [String]> = Cow::Borrowed(&different_slice);
        let s4 = InternedBoxedSlice::new_in(session, different).key().id();
        assert_ne!(s1, s4);
    })
    .unwrap();
}

#[test]
fn interning_string_with_cow() {
    let db = TestDb::default();
    salsa::with_session(&db, |session| {
        // Create an interned string using a String directly.
        let s1 = InternedString::new_in(session, "Hello".to_string())
            .key()
            .id();

        // Looking up with a Cow::Borrowed should find the same interned value.
        let borrowed: Cow<'_, str> = Cow::Borrowed("Hello");
        let s2 = InternedString::new_in(session, borrowed).key().id();
        assert_eq!(s1, s2);

        // Looking up with a Cow::Owned should also work.
        let owned: Cow<'_, str> = Cow::Owned("Hello".to_string());
        let s3 = InternedString::new_in(session, owned).key().id();
        assert_eq!(s1, s3);

        // Different values should result in different interned structs.
        let different: Cow<'_, str> = Cow::Borrowed("Different");
        let s4 = InternedString::new_in(session, different).key().id();
        assert_ne!(s1, s4);
    })
    .unwrap();
}

#[test]
fn interning_pathbuf_with_cow() {
    let db = TestDb::default();
    salsa::with_session(&db, |session| {
        // Create an interned path using a PathBuf directly.
        let s1 = InternedPathBuf::new_in(session, PathBuf::from("test_path"))
            .key()
            .id();

        // Looking up with a Cow::Borrowed should find the same interned value.
        let borrowed: Cow<'_, Path> = Cow::Borrowed(Path::new("test_path"));
        let s2 = InternedPathBuf::new_in(session, borrowed).key().id();
        assert_eq!(s1, s2);

        // Looking up with a Cow::Owned should also work.
        let owned: Cow<'_, Path> = Cow::Owned(PathBuf::from("test_path"));
        let s3 = InternedPathBuf::new_in(session, owned).key().id();
        assert_eq!(s1, s3);

        // Different values should result in different interned structs.
        let different: Cow<'_, Path> = Cow::Borrowed(Path::new("different_path"));
        let s4 = InternedPathBuf::new_in(session, different).key().id();
        assert_ne!(s1, s4);
    })
    .unwrap();
}

#[test]
fn interning_vec_with_cow() {
    let db = TestDb::default();
    salsa::with_session(&db, |session| {
        // Create an interned vec using a Vec directly.
        let s1 = InternedVec::new_in(session, vec!["Hello".to_string(), "World".to_string()])
            .key()
            .id();

        // Looking up with a Cow::Borrowed should find the same interned value.
        let slice = ["Hello".to_string(), "World".to_string()];
        let borrowed: Cow<'_, [String]> = Cow::Borrowed(&slice);
        let s2 = InternedVec::new_in(session, borrowed).key().id();
        assert_eq!(s1, s2);

        // Looking up with a Cow::Owned should also work.
        let owned: Cow<'_, [String]> = Cow::Owned(vec!["Hello".to_string(), "World".to_string()]);
        let s3 = InternedVec::new_in(session, owned).key().id();
        assert_eq!(s1, s3);

        // Different values should result in different interned structs.
        let different: Cow<'_, [String]> = Cow::Owned(vec!["Different".to_string()]);
        let s4 = InternedVec::new_in(session, different).key().id();
        assert_ne!(s1, s4);
    })
    .unwrap();
}

#[cfg(feature = "compact_str")]
#[salsa::interned(debug)]
struct InternedCompactString<'db> {
    data: compact_str::CompactString,
}

#[cfg(feature = "compact_str")]
#[test]
fn interning_compact_string_with_cow() {
    let db = TestDb::default();
    salsa::with_session(&db, |session| {
        // Create an interned compact string using a CompactString directly.
        let s1 = InternedCompactString::new_in(session, compact_str::CompactString::new("Hello"))
            .key()
            .id();

        // Looking up with a Cow::Borrowed should find the same interned value.
        let borrowed: Cow<'_, str> = Cow::Borrowed("Hello");
        let s2 = InternedCompactString::new_in(session, borrowed).key().id();
        assert_eq!(s1, s2);

        // Looking up with a Cow::Owned should also work.
        let owned: Cow<'_, str> = Cow::Owned("Hello".to_string());
        let s3 = InternedCompactString::new_in(session, owned).key().id();
        assert_eq!(s1, s3);

        // Different values should result in different interned structs.
        let different: Cow<'_, str> = Cow::Borrowed("Different");
        let s4 = InternedCompactString::new_in(session, different).key().id();
        assert_ne!(s1, s4);
    })
    .unwrap();
}

#[cfg(feature = "triomphe")]
#[salsa::interned(debug)]
struct InternedTriompheArc<'db> {
    data: triomphe::Arc<str>,
}

#[cfg(feature = "triomphe")]
#[test]
fn interning_triomphe_arc_with_str() {
    let db = TestDb::default();
    salsa::with_session(&db, |session| {
        let borrowed = InternedTriompheArc::new_in(session, "Hello");
        let owned = InternedTriompheArc::new_in(session, triomphe::Arc::<str>::from("Hello"));
        let different = InternedTriompheArc::new_in(session, "World");

        assert_eq!(&**InternedTriompheArc::data_in(borrowed, session), "Hello");
        assert_eq!(borrowed.key().id(), owned.key().id());
        assert_ne!(borrowed.key().id(), different.key().id());
    })
    .unwrap();
}
