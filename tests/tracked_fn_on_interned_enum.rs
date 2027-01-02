//! Test that a `tracked` fn on a `salsa::interned`
//! compiles and executes successfully.

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<Name>
    + salsa::Has<NameAndAge<'static>>
    + salsa::Has<Age>
    + salsa::Has<Input>
    + salsa::Has<tracked_fn>
    + salsa::Has<tracked_fn2>
{
}

#[salsa::db(jars(Name, NameAndAge<'static>, Age, Input, tracked_fn, tracked_fn2))]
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
#[salsa::interned(unsafe(no_lifetime), revisions = usize::MAX, debug)]
struct Name {
    name: String,
}

#[salsa::interned(debug)]
struct NameAndAge<'db> {
    name_and_age: String,
}

#[salsa::interned(unsafe(no_lifetime), revisions = usize::MAX, debug)]
struct Age {
    #[returns(copy)]
    age: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, salsa::Supertype)]
enum Enum<'db> {
    Name(Name),
    NameAndAge(NameAndAge<'db>),
    Age(Age),
}

#[salsa::input(debug)]
struct Input {
    value: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, salsa::Supertype)]
enum EnumOfEnum<'db> {
    Enum(Enum<'db>),
    Input(Input),
}

#[salsa::tracked(returns(clone))]
fn tracked_fn<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    enum_: salsa::Branded<'db, 'b, Enum<'db>>,
) -> Result<String, salsa::Stopped> {
    Ok(match Enum::split(enum_, query) {
        EnumSplit::Name(name) => Name::name_in(query.slotted(name), query).clone(),
        EnumSplit::NameAndAge(name_and_age) => {
            NameAndAge::name_and_age_in(query.slotted(name_and_age), query).clone()
        }
        EnumSplit::Age(age) => Age::age_in(query.slotted(age), query).to_string(),
    })
}

#[salsa::tracked(returns(clone))]
fn tracked_fn2<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    enum_: salsa::Branded<'db, 'b, EnumOfEnum<'db>>,
) -> Result<String, salsa::Stopped> {
    Ok(match EnumOfEnum::split(enum_, query) {
        EnumOfEnumSplit::Enum(enum_) => (*tracked_fn::in_query(query, enum_)?).clone(),
        EnumOfEnumSplit::Input(input) => Input::value_in(query.slotted(input), query).clone(),
    })
}

#[test]
fn execute() {
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
            let made = Name::new_in(session, "Salsa".to_string()).key();
            let name = session.detach(made);
            let name_and_age = {
                let made = NameAndAge::new_in(session, "Salsa 3".to_string()).key();
                session.detach(made)
            };
            let made = Age::new_in(session, 123).key();
            let age = session.detach(made);
            let made = Input::new_in(session, "Hello world!".to_string()).key();
            let input = session.detach(made);

            let ask = |session: &mut salsa::Session<'_, '_, '_, TestDb, salsa::Outer>,
                       key: salsa::Detached<Enum<'static>, TestDb>| {
                let key = session.attach(key).unwrap();
                tracked_fn::in_session(session, key).unwrap()
            };
            let ask2 = |session: &mut salsa::Session<'_, '_, '_, TestDb, salsa::Outer>,
                        key: salsa::Detached<EnumOfEnum<'static>, TestDb>| {
                let key = session.attach(key).unwrap();
                tracked_fn2::in_session(session, key).unwrap()
            };
            let of_enum = |key: salsa::Detached<Enum<'static>, TestDb>| {
                key.widen::<EnumOfEnum<'static>>().any()
            };
            let name_of = name.widen::<Enum<'static>>().any();
            let name_and_age_of = name_and_age.widen::<Enum<'static>>().any();
            let age_of = age.widen::<Enum<'static>>().any();
            // Asked twice, so that the second is a hit.
            for _ in 0..2 {
                assert_eq!(ask(session, name_of), "Salsa");
                assert_eq!(ask(session, name_and_age_of), "Salsa 3");
                assert_eq!(ask(session, age_of), "123");

                assert_eq!(ask2(session, of_enum(name_of)), "Salsa");
                assert_eq!(ask2(session, of_enum(name_and_age_of)), "Salsa 3");
                assert_eq!(ask2(session, of_enum(age_of)), "123");
                assert_eq!(
                    ask2(session, input.widen::<EnumOfEnum<'static>>().any()),
                    "Hello world!"
                );
            }
        })
        .unwrap();
}
