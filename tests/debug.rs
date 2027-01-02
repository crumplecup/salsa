//! Test that `DeriveWithDb` is correctly derived.

use expect_test::expect;
use salsa::Setter;

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<MyInput>
    + salsa::Has<ComplexStruct>
    + salsa::Has<leak_debug_string>
    + salsa::Has<dep_a>
    + salsa::Has<dep_b>
    + salsa::Has<debug_branch_query>
{
}

#[salsa::db(jars(
    MyInput,
    ComplexStruct,
    leak_debug_string,
    dep_a,
    dep_b,
    debug_branch_query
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
struct MyInput {
    #[returns(copy)]
    field: u32,
}

#[derive(Debug, Eq, PartialEq, Clone)]
struct NotSalsa {
    field: String,
}

#[salsa::input(debug)]
struct ComplexStruct {
    #[returns(copy)]
    my_input: salsa::Detached<MyInput, TestDb>,
    not_salsa: NotSalsa,
}

#[test]
fn input() {
    let (db, mut outside) = TestDb::open();
    outside.session(&db, |session| {
        let input = MyInput::new_in(session, 22);
        let not_salsa = NotSalsa {
            field: "it's salsa time".to_string(),
        };
        let input_plain = session.detach(input.key());
        let complex_struct = ComplexStruct::new_in(session, input_plain, not_salsa);

        // debug includes all fields of the struct (a salsa struct inside one is shown by its id)
        let actual = format!("{:?}", ComplexStruct::debug_in(complex_struct, session));
        let expected = expect![[r#"ComplexStruct { [salsa id]: Id(80), my_input: Detached(Id(0)), not_salsa: NotSalsa { field: "it's salsa time" } }"#]];
        expected.assert_eq(&actual);
    })
    .unwrap();
}

#[salsa::tracked(returns(clone))]
fn leak_debug_string<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<String, salsa::Stopped> {
    Ok(format!(
        "{:?}",
        MyInput::debug_in(query.slotted(input), query)
    ))
}

fn new_input(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
    field: u32,
) -> salsa::Detached<MyInput, TestDb> {
    outside
        .session(db, |session| {
            let made = MyInput::new_in(session, field).key();
            session.detach(made)
        })
        .unwrap()
}

/// Test that field reads that occur as part of `Debug` are not tracked.
/// Intentionally leaks the debug string.
/// Don't try this at home, kids.
#[test]
fn untracked_dependencies() {
    let (mut db, mut outside) = TestDb::open();
    let input = new_input(&mut outside, &db, 22);
    let leak = |outside: &mut salsa::Outside<_>, db: &TestDb| {
        outside
            .session(db, |session| {
                leak_debug_string::in_session(session, session.attach(input).unwrap()).unwrap()
            })
            .unwrap()
    };

    let s = leak(&mut outside, &db);
    expect![[r#"
        "MyInput { [salsa id]: Id(0), field: 22 }"
    "#]]
    .assert_debug_eq(&s);

    MyInput::set_field(&mut outside, input, &mut db)
        .unwrap()
        .to(23);

    // check that we reuse the cached result for debug string
    // even though the dependency changed.
    let s = leak(&mut outside, &db);
    assert!(s.contains(", field: 22 }"));
}

#[salsa::tracked(returns(copy))]
fn dep_a<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<u32, salsa::Stopped> {
    Ok(MyInput::field_in(query.slotted(input), query))
}

#[salsa::tracked(returns(copy))]
fn dep_b<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<u32, salsa::Stopped> {
    Ok(MyInput::field_in(query.slotted(input), query))
}

#[salsa::tracked(returns(copy))]
fn debug_branch_query<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    selector: salsa::Branded<'db, 'b, MyInput>,
    a: salsa::Branded<'db, 'b, MyInput>,
    b: salsa::Branded<'db, 'b, MyInput>,
) -> Result<u32, salsa::Stopped> {
    // `Debug` for salsa structs is explicitly untracked; branching on it is unsound.
    // This test demonstrates it can break the backdate invariant.
    let s = format!("{:?}", MyInput::debug_in(query.slotted(selector), query));
    Ok(if s.contains("field: 0") {
        *dep_a::in_query(query, a)?
    } else {
        *dep_b::in_query(query, b)?
    })
}

/// Backdating warns about branching on the output of a Salsa struct's derived `Debug` output,
/// because it doesn't track its reads (can lead to stale results).
#[test]
#[cfg_attr(debug_assertions, should_panic(expected = "returned the same value"))]
fn debug_branch_can_trip_backdate_assertion() {
    let (mut db, mut outside) = TestDb::open();
    let selector = new_input(&mut outside, &db, 0);
    let a = new_input(&mut outside, &db, 0);
    let b = new_input(&mut outside, &db, 0);
    let branch = |outside: &mut salsa::Outside<_>, db: &TestDb| {
        outside
            .session(db, |session| {
                debug_branch_query::in_session(
                    session,
                    session.attach(selector).unwrap(),
                    session.attach(a).unwrap(),
                    session.attach(b).unwrap(),
                )
                .unwrap()
            })
            .unwrap()
    };

    // R1: depends on `a`, returns 0
    assert_eq!(branch(&mut outside, &db), 0);

    // R2: force `debug_branch_query` to change (0 -> 1) so its memo's changed_at advances.
    MyInput::set_field(&mut outside, a, &mut db).unwrap().to(1);
    assert_eq!(branch(&mut outside, &db), 1);

    // R3: change back to 0; memo value is 0 but changed_at is now "recent".
    MyInput::set_field(&mut outside, a, &mut db).unwrap().to(0);
    assert_eq!(branch(&mut outside, &db), 0);

    // R4/R5: change `selector` (untracked) so the query switches to `b`, and change `a`
    // to force re-execution. New execution returns 0 (equal) but depends only on older `b`,
    // so `new.changed_at < old.changed_at` and backdating asserts.
    MyInput::set_field(&mut outside, selector, &mut db)
        .unwrap()
        .to(1);
    MyInput::set_field(&mut outside, a, &mut db).unwrap().to(1);
    let _ = branch(&mut outside, &db);
}
