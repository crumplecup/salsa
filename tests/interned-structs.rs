//! Test that a `tracked` fn on a `salsa::input`
//! compiles and executes successfully.

use std::borrow::Cow;
use std::path::{Path, PathBuf};

use expect_test::expect;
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
    + salsa::Has<PackedString<'static>>
    + salsa::Has<InternedStringNoLifetimeForever>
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
    + salsa::Has<PackedString<'static>>
    + salsa::Has<InternedStringNoLifetimeForever>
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
    + salsa::Has<PackedString<'static>>
    + salsa::Has<InternedStringNoLifetimeForever>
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
    + salsa::Has<PackedString<'static>>
    + salsa::Has<InternedStringNoLifetimeForever>
    + salsa::Has<InternedOverGeneric<'static>>
    + salsa::Has<InternedCompactString<'static>>
    + salsa::Has<InternedTriompheArc<'static>>
    + salsa::Has<intern_stuff>
{
}

#[salsa::db(jars(InternedBoxed<'static>, InternedString<'static>, InternedPair<'static>, InternedTwoFields<'static>, InternedVec<'static>, InternedBoxedSlice<'static>, InternedPathBuf<'static>, InternedStringNoLifetime, InternedFoo<'static>, PackedString<'static>, InternedStringNoLifetimeForever, InternedOverGeneric<'static>, #[cfg(feature = "compact_str")] InternedCompactString<'static>, #[cfg(feature = "triomphe")] InternedTriompheArc<'static>, intern_stuff))]
#[derive(Clone)]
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

#[salsa::interned(debug)]
#[repr(Rust, packed)]
struct PackedString<'db> {
    data: String,
}

#[salsa::interned(
    unsafe(no_lifetime),
    revisions = usize::MAX,
    debug
)]
struct InternedStringNoLifetimeForever<'db> {
    data: String,
}

#[derive(Clone, Eq, PartialEq, Hash, Debug)]
struct Generic<T>(T);

#[salsa::interned(debug)]
struct InternedOverGeneric {
    value: Generic<String>,
}

#[salsa::tracked(returns(clone))]
fn intern_stuff<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<String, salsa::Stopped> {
    let s1 = InternedString::new_in(query, "Hello, ".to_string());
    let s2 = InternedString::new_in(query, "World, ");
    let kept = (query.detach(s1.key()), query.detach(s2.key()));
    let s3 = InternedPair::new_in(query, kept);

    Ok(format!("{:?}", InternedPair::debug_in(s3, query)))
}

#[test]
fn execute() {
    let (db, mut outside) = TestDb::open();
    expect![[r#"
        "InternedPair { data: (Detached(Id(80)), Detached(Id(81))) }"
    "#]]
    .assert_debug_eq(
        &outside
            .session(&db, |session| intern_stuff::in_session(session).unwrap())
            .unwrap(),
    );
}

#[test]
fn interning_returns_equal_keys_for_equal_data() {
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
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
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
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
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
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

    let (db, mut outside) = TestDb::open();
    let underlying_id = outside
        .session(&db, |session| {
            InternedString::new_in(session, String::from("Hello, world!"))
                .key()
                .tag()
        })
        .unwrap();

    let data = InternedString::ingredient(db.zalsa()).data(db.zalsa(), underlying_id);
    assert_eq!(data.0, "Hello, world!");
}

#[test]
fn interning_vec() {
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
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
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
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
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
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
fn interning_with_packed_handles() {
    // Place the handle one byte past an aligned address.
    #[repr(C, align(8))]
    struct Tagged<'db>(u8, PackedString<'db>);

    assert_eq!(align_of::<PackedString<'_>>(), 1);
    assert_eq!(std::mem::offset_of!(Tagged<'_>, 1), 1);

    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
            PackedString::new_in(session, "hello");
        })
        .unwrap();
    // The plain struct, as the database lists it.
    let entries = salsa::plumbing::interned::IngredientImpl::entries(
        PackedString::ingredient_bound(salsa::plumbing::ZalsaDatabase::zalsa(&db)),
    )
    .collect::<Vec<_>>();
    let tagged = Tagged(0, entries[0].as_struct());
    assert_eq!(tagged.1, entries[0].as_struct());
    let held = tagged.1;
    outside
        .session(&db, |session| {
            let slot = session.slotted(session.adopt(held).unwrap());
            assert_eq!(PackedString::data_in(slot, session), "hello");
        })
        .unwrap();
}

#[test]
fn interning_with_custom_ids_and_no_lifetime() {
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
            let s1 = InternedStringNoLifetimeForever::new_in(session, "Hello, ".to_string())
                .key()
                .id();
            let s2 = InternedStringNoLifetimeForever::new_in(session, "World, ".to_string())
                .key()
                .id();
            let s1_2 = InternedStringNoLifetimeForever::new_in(session, "Hello, ")
                .key()
                .id();
            let s2_2 = InternedStringNoLifetimeForever::new_in(session, "World, ")
                .key()
                .id();
            assert_eq!(s1, s1_2);
            assert_eq!(s2, s2_2);
        })
        .unwrap();
}

#[test]
fn interning_reference() {
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
            let s1 = InternedFoo::new_in(session, Foo).key().id();
            let s2 = InternedFoo::new_in(session, &Foo).key().id();
            assert_eq!(s1, s2);
        })
        .unwrap();
}

#[test]
fn interned_generic() {
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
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
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
            // Create an interned boxed slice using a boxed slice directly.
            let boxed: Box<[String]> = vec!["Hello".to_string(), "World".to_string()].into();
            let s1 = InternedBoxedSlice::new_in(session, boxed).key().id();

            // Looking up with a Cow::Borrowed should find the same interned value.
            let slice = ["Hello".to_string(), "World".to_string()];
            let borrowed: Cow<'_, [String]> = Cow::Borrowed(&slice);
            let s2 = InternedBoxedSlice::new_in(session, borrowed).key().id();
            assert_eq!(s1, s2);

            // Looking up with a Cow::Owned should also work and reuse the owned value.
            let owned: Cow<'_, [String]> =
                Cow::Owned(vec!["Hello".to_string(), "World".to_string()]);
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
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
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
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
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
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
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
            let owned: Cow<'_, [String]> =
                Cow::Owned(vec!["Hello".to_string(), "World".to_string()]);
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
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
            // Create an interned compact string using a CompactString directly.
            let s1 =
                InternedCompactString::new_in(session, compact_str::CompactString::new("Hello"))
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
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
            let borrowed = InternedTriompheArc::new_in(session, "Hello");
            let owned = InternedTriompheArc::new_in(session, triomphe::Arc::<str>::from("Hello"));
            let different = InternedTriompheArc::new_in(session, "World");

            assert_eq!(&**InternedTriompheArc::data_in(borrowed, session), "Hello");
            assert_eq!(borrowed.key().id(), owned.key().id());
            assert_ne!(borrowed.key().id(), different.key().id());
        })
        .unwrap();
}

#[test]
fn interning_with_type_parameters() {
    use std::marker::PhantomData;

    // The identity need not implement Copy, Hash, Eq, Debug, Send, or Sync.
    struct Identity(PhantomData<std::rc::Rc<()>>);

    #[salsa::interned(debug)]
    struct Generic<'db, T: Clone + Eq + std::hash::Hash + Send + Sync + 'static, Is: 'static> {
        value: T,
        identity: PhantomData<fn() -> Is>,
    }

    #[salsa::db(jars(Generic<'static, String, Identity>, Generic<'static, Vec<u8>, Identity>))]
    #[derive(Clone)]
    struct GenericDb {
        storage: salsa::Storage<Self>,
    }
    impl GenericDb {
        fn open() -> (Self, salsa::Outside<Self>) {
            let (storage, outside) = salsa::Storage::open();
            (Self { storage }, outside)
        }
    }
    impl salsa::Database for GenericDb {}

    let (db, mut outside) = GenericDb::open();
    outside
        .session(&db, |session| {
            let first = Generic::<String, Identity>::new_in(session, "text", PhantomData);
            let second = Generic::<String, Identity>::new_in(session, "text", PhantomData);
            let first = session.detach(first.key());
            let second = session.detach(second.key());
            assert_eq!(first, second);
            let mut handles = std::collections::HashSet::new();
            handles.insert(first);
            assert!(handles.contains(&second));

            let bytes = Generic::<Vec<u8>, Identity>::new_in(session, vec![1_u8, 2], PhantomData);
            assert_eq!(Generic::value_in(bytes, session), &[1, 2]);
        })
        .unwrap();
}
