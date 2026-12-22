
use expect_test::expect;
use salsa::{Backtrace, Database, };
use test_log::test;

trait Needs: salsa::Database + salsa::Has<Thing> + salsa::Has<query_a> + salsa::Has<query_b> + salsa::Has<query_c> + salsa::Has<query_d> + salsa::Has<query_e> + salsa::Has<query_f> + salsa::Has<query_cycle> {}

#[salsa::db(jars(Thing, query_a, query_b, query_c, query_d, query_e, query_f, query_cycle))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

#[salsa::input(debug)]
struct Thing {
    #[returns(copy)]
    detailed: bool,
}

#[salsa::tracked(returns(clone))]
fn query_a(db: &impl Needs, thing: Thing) -> String {
    query_b(db, thing)
}

#[salsa::tracked(returns(clone))]
fn query_b(db: &impl Needs, thing: Thing) -> String {
    query_c(db, thing)
}

#[salsa::tracked(returns(clone))]
fn query_c(db: &impl Needs, thing: Thing) -> String {
    query_d(db, thing)
}

#[salsa::tracked(returns(clone))]
fn query_d(db: &impl Needs, thing: Thing) -> String {
    query_e(db, thing)
}

#[salsa::tracked(returns(clone))]
fn query_e(db: &impl Needs, thing: Thing) -> String {
    if thing.detailed(db) {
        format!("{:#}", Backtrace::capture().unwrap())
    } else {
        format!("{}", Backtrace::capture().unwrap())
    }
}
#[salsa::tracked(returns(clone))]
fn query_f(db: &impl Needs, thing: Thing) -> String {
    query_cycle(db, thing)
}

#[salsa::tracked(returns(clone), cycle_initial=cycle_initial)]
fn query_cycle(db: &impl Needs, thing: Thing) -> String {
    let backtrace = query_cycle(db, thing);
    if backtrace.is_empty() {
        query_e(db, thing)
    } else {
        backtrace
    }
}

fn cycle_initial(
    _db: &impl Needs,
    _id: salsa::Id,
    _last_provisional_value: Option<&String>,
    _thing: Thing,
) -> String {
    String::new()
}

#[test]
fn backtrace_works() {
    let db = TestDb::default();

    let backtrace = query_a(&db, Thing::new(&db, false)).replace("\\", "/");
    expect![[r#"
        query stacktrace:
           0: query_e(Id(0))
                     at tests/backtrace.rs:33
           1: query_d(Id(0))
                     at tests/backtrace.rs:28
           2: query_c(Id(0))
                     at tests/backtrace.rs:23
           3: query_b(Id(0))
                     at tests/backtrace.rs:18
           4: query_a(Id(0))
                     at tests/backtrace.rs:13
    "#]]
    .assert_eq(&backtrace);

    let backtrace = query_a(&db, Thing::new(&db, true)).replace("\\", "/");
    expect![[r#"
        query stacktrace:
           0: query_e(Id(1)) -> (R1, Durability::LOW)
                     at tests/backtrace.rs:33
           1: query_d(Id(1)) -> (R1, Durability::NEVER_CHANGE)
                     at tests/backtrace.rs:28
           2: query_c(Id(1)) -> (R1, Durability::NEVER_CHANGE)
                     at tests/backtrace.rs:23
           3: query_b(Id(1)) -> (R1, Durability::NEVER_CHANGE)
                     at tests/backtrace.rs:18
           4: query_a(Id(1)) -> (R1, Durability::NEVER_CHANGE)
                     at tests/backtrace.rs:13
    "#]]
    .assert_eq(&backtrace);

    let backtrace = query_f(&db, Thing::new(&db, false)).replace("\\", "/");
    expect![[r#"
        query stacktrace:
           0: query_e(Id(2))
                     at tests/backtrace.rs:33
           1: query_cycle(Id(2))
                     at tests/backtrace.rs:46
                     cycle heads: query_cycle(Id(2)) -> iteration = 0
           2: query_f(Id(2))
                     at tests/backtrace.rs:41
    "#]]
    .assert_eq(&backtrace);

    let backtrace = query_f(&db, Thing::new(&db, true)).replace("\\", "/");
    expect![[r#"
        query stacktrace:
           0: query_e(Id(3)) -> (R1, Durability::LOW)
                     at tests/backtrace.rs:33
           1: query_cycle(Id(3)) -> (R1, Durability::NEVER_CHANGE)
                     at tests/backtrace.rs:46
                     cycle heads: query_cycle(Id(3)) -> iteration = 0
           2: query_f(Id(3)) -> (R1, Durability::NEVER_CHANGE)
                     at tests/backtrace.rs:41
    "#]]
    .assert_eq(&backtrace);
}
