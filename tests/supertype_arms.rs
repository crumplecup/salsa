//! The tag of a supertype says which of its leaves it is of, so the variant is read from the tag and not looked for: every leaf of a nested
//! supertype is found again from its own tag, and a number whose arm names no leaf, or a leaf of another type, is refused.

#[salsa::db(jars(Name, Age, Input))]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, salsa::Supertype)]
enum Inner {
    Name(Name),
    Age(Age),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, salsa::Supertype)]
enum Outer {
    Input(Input),
    Inner(Inner),
}

/// The variant of a supertype that a key adopted from a number is.
fn leaf_of(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
    id: salsa::Id,
) -> Option<&'static str> {
    outside
        .session(db, |session| {
            let key = session.adopt_id::<Outer>(id).ok()?;
            Some(match Outer::split(key, session) {
                OuterSplit::Input(_) => "input",
                OuterSplit::Inner(inner) => match Inner::split(inner, session) {
                    InnerSplit::Name(_) => "name",
                    InnerSplit::Age(_) => "age",
                },
            })
        })
        .unwrap()
}

/// The id of the supertype's key for the leaf that `made` makes, found by widening it through the variants that lead to it.
fn ids_of_each_leaf(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
) -> (salsa::Id, salsa::Id, salsa::Id) {
    outside
        .session(db, |session| {
            let input = Input::new_in(session, 1).key();
            let input = session.detach(input).widen::<Outer>().any();
            let name = Name::new_in(session, "a".to_owned()).key();
            let name = session.detach(name).widen::<Inner>().any();
            let age = Age::new_in(session, 7).key();
            let age = session.detach(age).widen::<Inner>().any();
            let of = |session: &mut salsa::Session<'_, '_, '_, TestDb, _>, key| {
                session.attach::<Outer>(key).unwrap().id()
            };
            (
                of(session, input),
                of(session, name.widen::<Outer>().any()),
                of(session, age.widen::<Outer>().any()),
            )
        })
        .unwrap()
}

#[test]
fn every_leaf_of_a_nested_supertype_is_found_again_from_its_own_tag() {
    let (db, mut outside) = TestDb::open();
    let (input, name, age) = ids_of_each_leaf(&mut outside, &db);
    assert_eq!(leaf_of(&mut outside, &db, input), Some("input"));
    assert_eq!(leaf_of(&mut outside, &db, name), Some("name"));
    assert_eq!(leaf_of(&mut outside, &db, age), Some("age"));
}

#[test]
fn an_arm_that_names_no_leaf_or_another_type_is_refused() {
    let (db, mut outside) = TestDb::open();
    let (_, _, age) = ids_of_each_leaf(&mut outside, &db);
    // The age is the third leaf. The same slot with the arm of the first leaf (an input) is not an input's slot, and with an arm past the
    // last leaf there is no leaf at all.
    let of_input: salsa::Id = age.opened(salsa::plumbing::Arm::of_leaf(2));
    let past_the_end = of_input.enclosed(salsa::plumbing::Arm::of_leaf(9)).erase();
    assert_eq!(leaf_of(&mut outside, &db, of_input), None);
    assert_eq!(leaf_of(&mut outside, &db, past_the_end), None);
}
