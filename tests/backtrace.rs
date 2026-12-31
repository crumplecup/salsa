use expect_test::expect;
use test_log::test;

trait Needs:
    salsa::Database
    + salsa::Has<Thing>
    + salsa::Has<query_a>
    + salsa::Has<query_b>
    + salsa::Has<query_c>
    + salsa::Has<query_d>
    + salsa::Has<query_e>
    + salsa::Has<query_f>
    + salsa::Has<query_cycle>
{
}

#[salsa::db(jars(
    Thing,
    query_a,
    query_b,
    query_c,
    query_d,
    query_e,
    query_f,
    query_cycle
))]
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

#[salsa::input(debug)]
struct Thing {
    #[returns(copy)]
    detailed: bool,
}

#[salsa::tracked(returns(clone))]
fn query_a<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    thing: salsa::Branded<'db, 'b, Thing>,
) -> Result<String, salsa::Stopped> {
    Ok((*query_b::in_query(query, thing)?).clone())
}

#[salsa::tracked(returns(clone))]
fn query_b<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    thing: salsa::Branded<'db, 'b, Thing>,
) -> Result<String, salsa::Stopped> {
    Ok((*query_c::in_query(query, thing)?).clone())
}

#[salsa::tracked(returns(clone))]
fn query_c<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    thing: salsa::Branded<'db, 'b, Thing>,
) -> Result<String, salsa::Stopped> {
    Ok((*query_d::in_query(query, thing)?).clone())
}

#[salsa::tracked(returns(clone))]
fn query_d<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    thing: salsa::Branded<'db, 'b, Thing>,
) -> Result<String, salsa::Stopped> {
    Ok((*query_e::in_query(query, thing)?).clone())
}

#[salsa::tracked(returns(clone))]
fn query_e<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    thing: salsa::Branded<'db, 'b, Thing>,
) -> Result<String, salsa::Stopped> {
    Ok(if Thing::detailed_in(query.slotted(thing), query) {
        format!("{:#}", query.backtrace())
    } else {
        format!("{}", query.backtrace())
    })
}

#[salsa::tracked(returns(clone))]
fn query_f<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    thing: salsa::Branded<'db, 'b, Thing>,
) -> Result<String, salsa::Stopped> {
    Ok((*query_cycle::in_query(query, thing)?).clone())
}

#[salsa::tracked(returns(clone), cycle_initial=cycle_initial)]
fn query_cycle<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    thing: salsa::Branded<'db, 'b, Thing>,
) -> Result<String, salsa::Stopped> {
    let backtrace = (*query_cycle::in_query(query, thing)?).clone();
    Ok(if backtrace.is_empty() {
        (*query_e::in_query(query, thing)?).clone()
    } else {
        backtrace
    })
}

fn cycle_initial(
    _query: &mut salsa::Query<'_, '_, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    _id: salsa::Id,
    _last_provisional_value: Option<salsa::Provisional<'_, String>>,
    _thing: Thing,
) -> String {
    String::new()
}

/// A new thing, as the database holds it.
fn thing(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
    detailed: bool,
) -> salsa::Detached<Thing, TestDb> {
    outside
        .session(db, |session| {
            let made = Thing::new_in(session, detailed).key();
            session.detach(made)
        })
        .unwrap()
}

/// What a query that is keyed on a thing gives for it.
macro_rules! ask {
    ($outside:expr, $db:expr, $query:ident, $thing:expr) => {{
        let thing = $thing;
        $outside
            .session($db, |session| {
                $query::in_session(session, session.attach(thing).unwrap()).unwrap()
            })
            .unwrap()
    }};
}

#[test]
fn backtrace_works() {
    let (db, mut outside) = TestDb::open();

    let backtrace = ask!(outside, &db, query_a, thing(&mut outside, &db, false)).replace("\\", "/");
    expect![[r#"
        query stacktrace:
           0: query_e(Id(0))
           1: query_d(Id(0))
           2: query_c(Id(0))
           3: query_b(Id(0))
           4: query_a(Id(0))
    "#]]
    .assert_eq(&backtrace);

    let backtrace = ask!(outside, &db, query_a, thing(&mut outside, &db, true)).replace("\\", "/");
    expect![[r#"
        query stacktrace:
           0: query_e(Id(1)) -> (R1, Durability::LOW)
           1: query_d(Id(1)) -> (R1, Durability::NEVER_CHANGE)
           2: query_c(Id(1)) -> (R1, Durability::NEVER_CHANGE)
           3: query_b(Id(1)) -> (R1, Durability::NEVER_CHANGE)
           4: query_a(Id(1)) -> (R1, Durability::NEVER_CHANGE)
    "#]]
    .assert_eq(&backtrace);

    let backtrace = ask!(outside, &db, query_f, thing(&mut outside, &db, false)).replace("\\", "/");
    expect![[r#"
        query stacktrace:
           0: query_e(Id(2))
           1: query_cycle(Id(2))
                     cycle heads: query_cycle(Id(2)) -> iteration = 0
           2: query_f(Id(2))
    "#]]
    .assert_eq(&backtrace);

    let backtrace = ask!(outside, &db, query_f, thing(&mut outside, &db, true)).replace("\\", "/");
    expect![[r#"
        query stacktrace:
           0: query_e(Id(3)) -> (R1, Durability::LOW)
           1: query_cycle(Id(3)) -> (R1, Durability::NEVER_CHANGE)
                     cycle heads: query_cycle(Id(3)) -> iteration = 0
           2: query_f(Id(3)) -> (R1, Durability::NEVER_CHANGE)
    "#]]
    .assert_eq(&backtrace);
}
