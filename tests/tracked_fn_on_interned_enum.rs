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
    query: &salsa::Query<'db, 'b, impl Needs>,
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
    query: &salsa::Query<'db, 'b, impl Needs>,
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
            let name = session
                .detach(Name::new_in(session, "Salsa".to_string()).key())
                .to_db(&db);
            let name_and_age = session
                .detach(NameAndAge::new_in(session, "Salsa 3".to_string()).key())
                .to_db(&db);
            let age = session.detach(Age::new_in(session, 123).key()).to_db(&db);
            let input = session
                .detach(Input::new_in(session, "Hello world!".to_string()).key())
                .to_db(&db);

            let ask = |key: Enum<'_>| {
                tracked_fn::in_session(session, session.adopt(key).unwrap()).unwrap()
            };
            let ask2 = |key: EnumOfEnum<'_>| {
                tracked_fn2::in_session(session, session.adopt(key).unwrap()).unwrap()
            };
            // Asked twice, so that the second is a hit.
            for _ in 0..2 {
                assert_eq!(ask(Enum::Name(name)), "Salsa");
                assert_eq!(ask(Enum::NameAndAge(name_and_age)), "Salsa 3");
                assert_eq!(ask(Enum::Age(age)), "123");

                assert_eq!(ask2(EnumOfEnum::Enum(Enum::Name(name))), "Salsa");
                assert_eq!(
                    ask2(EnumOfEnum::Enum(Enum::NameAndAge(name_and_age))),
                    "Salsa 3"
                );
                assert_eq!(ask2(EnumOfEnum::Enum(Enum::Age(age))), "123");
                assert_eq!(ask2(EnumOfEnum::Input(input)), "Hello world!");
            }
        })
        .unwrap();
}
