#![cfg(feature = "accumulator")]

mod common;

use expect_test::expect;
use salsa::Accumulator;
use test_log::test;

trait Needs: salsa::Database + salsa::Has<MyInput> + salsa::Has<Log> + salsa::Has<push_logs> {}

#[salsa::db(jars(MyInput, Log, push_logs))]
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

#[salsa::input(debug)]
struct MyInput {
    #[returns(copy)]
    count: u32,
}

#[salsa::accumulator]
struct Log(String);

impl std::fmt::Debug for Log {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("CustomLog").field(&self.0).finish()
    }
}

#[salsa::tracked(returns(copy))]
fn push_logs<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<(), salsa::Stopped> {
    for i in 0..MyInput::count_in(query.slotted(input), query) {
        Log(format!("#{i}")).accumulate_in(query);
    }
    Ok(())
}

#[test]
fn accumulate_custom_debug() {
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
            let input = MyInput::new_in(session, 2).key();
            let logs = push_logs::accumulated_in::<Log, _>(session, input).unwrap();
            expect![[r##"
            [
                CustomLog(
                    "#0",
                ),
                CustomLog(
                    "#1",
                ),
            ]
        "##]]
            .assert_debug_eq(&logs);
        })
        .unwrap();
}
