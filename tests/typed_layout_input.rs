use salsa::Setter;

#[salsa::input]
struct Input {
    x: u32,
}

#[salsa::interned(debug)]
struct Name<'db> {
    text: String,
}

#[salsa::db(jars(Input, Name<'static>, Out<'static>, double, sum, answer, make_out))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

#[test]
fn reads_what_was_set() {
    let mut db = TestDb::default();
    let input = Input::new(&db, 1);
    assert_eq!(*input.x(&db), 1);
    input.set_x(&mut db).to(2);
    assert_eq!(*input.x(&db), 2);
}

#[test]
fn interns_equal_values_to_one() {
    let db = TestDb::default();
    let a = Name::new(&db, "a".to_string());
    let b = Name::new(&db, "a".to_string());
    assert_eq!(a, b);
    assert_eq!(a.text(&db), "a");
}

trait Db: salsa::Database + salsa::Has<Input> + salsa::Has<Out<'static>> + salsa::Has<double> {}
impl Db for TestDb {}

#[salsa::tracked]
fn double(db: &impl Db, input: Input) -> u32 {
    *input.x(db) * 2
}

#[salsa::tracked]
fn sum(db: &impl Db, a: Input, b: Input) -> u32 {
    *a.x(db) + *b.x(db)
}

#[salsa::tracked]
fn answer(_db: &impl salsa::Has<Input>) -> u32 {
    42
}

#[test]
fn queries_recompute_after_writes() {
    let mut db = TestDb::default();
    let a = Input::new(&db, 1);
    let b = Input::new(&db, 2);
    assert_eq!(*double(&db, a), 2);
    assert_eq!(*sum(&db, a, b), 3);
    assert_eq!(*answer(&db), 42);
    a.set_x(&mut db).to(10);
    assert_eq!(*double(&db, a), 20);
    assert_eq!(*sum(&db, a, b), 12);
}

#[salsa::tracked(debug)]
struct Out<'db> {
    v: u32,
}

#[salsa::tracked]
fn make_out<'db>(db: &'db impl Db, input: Input) -> salsa::Detached<Out<'static>, _> {
    salsa::with_query(db, |query| {
        query.detach(
            query
                .adopt({ Out::new(db, *double(db, input) + 1) })
                .unwrap(),
        )
    })
    .unwrap()
}

#[test]
fn tracked_structs_are_made_in_queries() {
    let mut db = TestDb::default();
    let a = Input::new(&db, 5);
    assert_eq!(*make_out(&db, a).to_db(&db).v(&db), 11);
    a.set_x(&mut db).to(7);
    assert_eq!(*make_out(&db, a).to_db(&db).v(&db), 15);
}
