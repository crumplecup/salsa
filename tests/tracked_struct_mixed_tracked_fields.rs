mod common;

use salsa::Setter;

trait Needs:
    salsa::Database
    + salsa::Has<Tracked<'static>>
    + salsa::Has<MyInput>
    + salsa::Has<intermediate>
    + salsa::Has<accumulate>
    + salsa::Has<read_tracked_1>
    + salsa::Has<read_tracked_2>
{
}

#[salsa::db(jars(Tracked<'static>, MyInput, intermediate, accumulate, read_tracked_1, read_tracked_2))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

// A tracked struct with mixed tracked and untracked fields to ensure
// the correct field indices are used when tracking dependencies.
#[salsa::tracked]
struct Tracked<'db> {
    #[returns(copy)]
    untracked_1: usize,

    #[tracked]
    #[returns(copy)]
    tracked_1: usize,

    #[returns(copy)]
    untracked_2: usize,

    #[returns(copy)]
    untracked_3: usize,

    #[tracked]
    #[returns(copy)]
    tracked_2: usize,

    #[returns(copy)]
    untracked_4: usize,
}

#[salsa::input]
struct MyInput {
    #[returns(copy)]
    field1: usize,
    #[returns(copy)]
    field2: usize,
}

#[salsa::tracked(returns(copy))]
fn intermediate(db: &impl Needs, input: MyInput) -> salsa::Detached<Tracked<'static>, _> {
    salsa::with_query(db, |query| {
        query.detach(
            query
                .adopt({ Tracked::new(db, 0, input.field1(db), 0, 0, input.field2(db), 0) })
                .unwrap(),
        )
    })
    .unwrap()
}

#[salsa::tracked(returns(copy))]
fn accumulate(db: &impl Needs, input: MyInput) -> (usize, usize) {
    let tracked = intermediate(db, input);
    let one = read_tracked_1(db, tracked.to_db(db));
    let two = read_tracked_2(db, tracked.to_db(db));

    (one, two)
}

#[salsa::tracked(returns(copy))]
fn read_tracked_1<'db>(db: &'db impl Needs, tracked: Tracked<'db>) -> usize {
    tracked.tracked_1(db)
}

#[salsa::tracked(returns(copy))]
fn read_tracked_2<'db>(db: &'db impl Needs, tracked: Tracked<'db>) -> usize {
    tracked.tracked_2(db)
}

#[test]
fn execute() {
    let mut db = TestDb::default();
    let input = MyInput::new(&db, 1, 1);

    assert_eq!(accumulate(&db, input), (1, 1));

    // Should only re-execute `read_tracked_1`.
    input.set_field1(&mut db).to(2);
    assert_eq!(accumulate(&db, input), (2, 1));

    // Should only re-execute `read_tracked_2`.
    input.set_field2(&mut db).to(2);
    assert_eq!(accumulate(&db, input), (2, 2));
}
