#![cfg(feature = "salsa_unstable")]
// Expected sizes assume a 64-bit target.
#![cfg(target_pointer_width = "64")]

use salsa::{Database as _, Setter as _};

trait Needs:
    LengthNeeds
    + salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<MyInput>
    + salsa::Has<MyTracked<'static>>
    + salsa::Has<MyInterned<'static>>
    + salsa::Has<input_to_interned>
    + salsa::Has<input_to_tracked>
    + salsa::Has<maybe_input_to_tracked>
    + salsa::Has<tracked_field_length>
    + salsa::Has<interned_field_length>
    + salsa::Has<input_to_string>
    + salsa::Has<input_to_string_get_size>
    + salsa::Has<cycle_input_to_length>
    + salsa::Has<input_to_tracked_tuple>
{
}

#[salsa::db(jars(MyInput, MyTracked<'static>, MyInterned<'static>, input_to_interned, input_to_tracked, maybe_input_to_tracked, tracked_field_length, interned_field_length, input_to_string, input_to_string_get_size, input_to_length, cycle_input_to_length, input_to_tracked_tuple))]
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

#[salsa::input(heap_size = string_tuple_size_of)]
struct MyInput {
    #[returns(clone)]
    field: String,
}

#[salsa::tracked(heap_size = string_tuple_size_of)]
struct MyTracked<'db> {
    field: String,
}

#[salsa::interned(heap_size = string_tuple_size_of)]
struct MyInterned<'db> {
    field: String,
}

#[salsa::tracked(returns(clone))]
fn input_to_interned<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<salsa::Detached<MyInterned<'static>, TestDb>, salsa::Stopped> {
    let field = MyInput::field_in(query.slotted(input), query);
    Ok({
        let made = MyInterned::new_in(query, field).key();
        query.detach(made)
    })
}

#[salsa::tracked(returns(copy))]
fn input_to_tracked<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<salsa::Detached<MyTracked<'static>, TestDb>, salsa::Stopped> {
    let field = MyInput::field_in(query.slotted(input), query);
    Ok({
        let made = MyTracked::new_in(query, field).slotted().key();
        query.detach(made)
    })
}

#[salsa::tracked(returns(copy))]
fn maybe_input_to_tracked<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<Option<salsa::Detached<MyTracked<'static>, TestDb>>, salsa::Stopped> {
    let field = MyInput::field_in(query.slotted(input), query);
    Ok((!field.is_empty()).then(|| {
        let made = MyTracked::new_in(query, field).slotted().key();
        query.detach(made)
    }))
}

#[salsa::tracked(returns(copy))]
fn tracked_field_length<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    tracked: salsa::Branded<'db, 'b, MyTracked<'db>>,
) -> Result<usize, salsa::Stopped> {
    Ok(MyTracked::field_in(query.slotted(tracked), query).len())
}

#[salsa::tracked(returns(copy))]
fn interned_field_length<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    interned: salsa::Branded<'db, 'b, MyInterned<'db>>,
) -> Result<usize, salsa::Stopped> {
    Ok(MyInterned::field_in(query.slotted(interned), query).len())
}

#[salsa::tracked(returns(clone))]
fn input_to_string<'db, 'b>(
    _query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<String, salsa::Stopped> {
    Ok("a".repeat(1000))
}

#[salsa::tracked(returns(clone), heap_size = string_size_of)]
fn input_to_string_get_size<'db, 'b>(
    _query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<String, salsa::Stopped> {
    Ok("a".repeat(1000))
}

#[salsa::tracked(returns(copy))]
fn input_to_length<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl LengthNeeds>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<usize, salsa::Stopped> {
    Ok(MyInput::field_in(query.slotted(input), query).len())
}

#[salsa::tracked(returns(copy), cycle_fn = cycle_recover_length, cycle_initial = cycle_initial_length)]
fn cycle_input_to_length<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<usize, salsa::Stopped> {
    Ok((*cycle_input_to_length::in_query(query, input)?)
        .max(MyInput::field_in(query.slotted(input), query).len()))
}

fn cycle_recover_length(
    _query: &mut salsa::Query<'_, '_, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    _cycle: &salsa::Cycle,
    _last_provisional_value: salsa::Provisional<'_, usize>,
    value: usize,
    _input: MyInput,
) -> usize {
    value
}

fn cycle_initial_length(
    _query: &mut salsa::Query<'_, '_, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    _id: salsa::Id,
    _last_provisional_value: Option<salsa::Provisional<'_, usize>>,
    _input: MyInput,
) -> usize {
    0
}

fn string_size_of(x: &String) -> usize {
    x.capacity()
}

fn string_tuple_size_of((x,): &(String,)) -> usize {
    x.capacity()
}

/// Links to the two structs that are made.
type TrackedPair = (
    salsa::Detached<MyTracked<'static>, TestDb>,
    salsa::Detached<MyTracked<'static>, TestDb>,
);

#[salsa::tracked(returns(copy))]
fn input_to_tracked_tuple<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<TrackedPair, salsa::Stopped> {
    let field = MyInput::field_in(query.slotted(input), query);
    let first = MyTracked::new_in(query, field.clone());
    let second = MyTracked::new_in(query, field);
    Ok((
        query.detach(first.slotted().key()),
        query.detach(second.slotted().key()),
    ))
}

/// The queries that the database with the event sink has: a narrower set than `Needs`, which holds the database of the other tests.
trait LengthNeeds: salsa::Database + salsa::Has<MyInput> + salsa::Has<input_to_length> {}

impl LengthNeeds for TestDb {}

/// A new input, as the database holds it.
macro_rules! make_input {
    ($outside:ident, $db:expr, $field:expr) => {{
        let db = &*$db;
        $outside
            .session(db, |session| {
                let made = MyInput::new_in(session, $field).key();
                session.detach(made)
            })
            .unwrap()
    }};
}

/// What a query gives, asked of a database: a key that is a struct of the database is admitted by the session.
macro_rules! ask {
    ($outside:expr, $db:expr, $query:ident, $key:expr) => {{
        let key = $key;
        $outside
            .session($db, |session| {
                $query::in_session(session, session.attach(key).unwrap()).unwrap()
            })
            .unwrap()
    }};
}

#[rustversion::all(stable, since(1.91))]
#[test]
fn test() {
    use expect_test::expect;

    let (mut db, mut outside) = TestDb::open();

    let input1 = make_input!(outside, &db, "a".repeat(50));
    let input2 = make_input!(outside, &db, "a".repeat(150));
    let input3 = make_input!(outside, &db, "a".repeat(250));

    let _tracked1 = ask!(outside, &db, input_to_tracked, input1);
    let _tracked2 = ask!(outside, &db, input_to_tracked, input2);

    let _tracked_tuple = ask!(outside, &db, input_to_tracked_tuple, input1);

    let _interned1 = ask!(outside, &db, input_to_interned, input1);
    let _interned2 = ask!(outside, &db, input_to_interned, input2);
    let _interned3 = ask!(outside, &db, input_to_interned, input3);

    let _string1 = outside
        .session(&db, |session| input_to_string::in_session(session).unwrap())
        .unwrap();
    let _string2 = outside
        .session(&db, |session| {
            input_to_string_get_size::in_session(session).unwrap()
        })
        .unwrap();

    let memory_usage = salsa::MemoryUsageExt::memory_usage(&mut db, &mut outside);

    let input_info = memory_usage
        .structs
        .iter()
        .find(|ingredient| ingredient.debug_name() == "MyInput")
        .unwrap();
    let input_pages = input_info.page_info().unwrap();
    assert_eq!(input_pages.page_count(), 1);
    assert_eq!(input_pages.page_capacity(), 128);
    assert_eq!(input_pages.excess_capacity(), 125);
    assert_eq!(input_pages.p25_fill(), 3);
    assert_eq!(input_pages.p50_fill(), 3);
    assert_eq!(input_pages.p75_fill(), 3);
    assert_eq!(input_pages.p90_fill(), 3);
    assert_eq!(input_pages.p99_fill(), 3);
    assert!(
        memory_usage
            .queries
            .values()
            .all(|query| query.page_info().is_none())
    );

    // These metadata sizes assume the top byte of each memo address is zero.
    // A nonzero top byte requires a pointer array even for a single memo.
    // A tracked struct's slot also holds what saving it needs when persistence is on.
    #[cfg(all(target_arch = "x86_64", target_os = "linux", feature = "persistence"))]
    let expected_structs = expect![[r#"
        [
            IngredientInfo {
                debug_name: "MyInput",
                count: 3,
                size_of_metadata: 48,
                size_of_fields: 72,
                heap_size_of_fields: Some(
                    450,
                ),
                page_info: Some(
                    PageInfo {
                        page_count: 1,
                        page_capacity: 128,
                        excess_capacity: 125,
                        p25_fill: 3,
                        p50_fill: 3,
                        p75_fill: 3,
                        p90_fill: 3,
                        p99_fill: 3,
                    },
                ),
            },
            IngredientInfo {
                debug_name: "MyTracked",
                count: 4,
                size_of_metadata: 128,
                size_of_fields: 96,
                heap_size_of_fields: Some(
                    300,
                ),
                page_info: Some(
                    PageInfo {
                        page_count: 1,
                        page_capacity: 128,
                        excess_capacity: 124,
                        p25_fill: 4,
                        p50_fill: 4,
                        p75_fill: 4,
                        p90_fill: 4,
                        p99_fill: 4,
                    },
                ),
            },
            IngredientInfo {
                debug_name: "MyInterned",
                count: 3,
                size_of_metadata: 120,
                size_of_fields: 72,
                heap_size_of_fields: Some(
                    450,
                ),
                page_info: Some(
                    PageInfo {
                        page_count: 1,
                        page_capacity: 128,
                        excess_capacity: 125,
                        p25_fill: 3,
                        p50_fill: 3,
                        p75_fill: 3,
                        p90_fill: 3,
                        p99_fill: 3,
                    },
                ),
            },
            IngredientInfo {
                debug_name: "input_to_string::interned_arguments",
                count: 1,
                size_of_metadata: 40,
                size_of_fields: 0,
                heap_size_of_fields: None,
                page_info: Some(
                    PageInfo {
                        page_count: 1,
                        page_capacity: 128,
                        excess_capacity: 127,
                        p25_fill: 1,
                        p50_fill: 1,
                        p75_fill: 1,
                        p90_fill: 1,
                        p99_fill: 1,
                    },
                ),
            },
            IngredientInfo {
                debug_name: "input_to_string_get_size::interned_arguments",
                count: 1,
                size_of_metadata: 40,
                size_of_fields: 0,
                heap_size_of_fields: None,
                page_info: Some(
                    PageInfo {
                        page_count: 1,
                        page_capacity: 128,
                        excess_capacity: 127,
                        p25_fill: 1,
                        p50_fill: 1,
                        p75_fill: 1,
                        p90_fill: 1,
                        p99_fill: 1,
                    },
                ),
            },
        ]"#]];
    #[cfg(all(
        target_arch = "x86_64",
        target_os = "linux",
        not(feature = "persistence")
    ))]
    let expected_structs = expect![[r#"
        [
            IngredientInfo {
                debug_name: "MyInput",
                count: 3,
                size_of_metadata: 48,
                size_of_fields: 72,
                heap_size_of_fields: Some(
                    450,
                ),
                page_info: Some(
                    PageInfo {
                        page_count: 1,
                        page_capacity: 128,
                        excess_capacity: 125,
                        p25_fill: 3,
                        p50_fill: 3,
                        p75_fill: 3,
                        p90_fill: 3,
                        p99_fill: 3,
                    },
                ),
            },
            IngredientInfo {
                debug_name: "MyTracked",
                count: 4,
                size_of_metadata: 64,
                size_of_fields: 96,
                heap_size_of_fields: Some(
                    300,
                ),
                page_info: Some(
                    PageInfo {
                        page_count: 1,
                        page_capacity: 128,
                        excess_capacity: 124,
                        p25_fill: 4,
                        p50_fill: 4,
                        p75_fill: 4,
                        p90_fill: 4,
                        p99_fill: 4,
                    },
                ),
            },
            IngredientInfo {
                debug_name: "MyInterned",
                count: 3,
                size_of_metadata: 120,
                size_of_fields: 72,
                heap_size_of_fields: Some(
                    450,
                ),
                page_info: Some(
                    PageInfo {
                        page_count: 1,
                        page_capacity: 128,
                        excess_capacity: 125,
                        p25_fill: 3,
                        p50_fill: 3,
                        p75_fill: 3,
                        p90_fill: 3,
                        p99_fill: 3,
                    },
                ),
            },
            IngredientInfo {
                debug_name: "input_to_string::interned_arguments",
                count: 1,
                size_of_metadata: 40,
                size_of_fields: 0,
                heap_size_of_fields: None,
                page_info: Some(
                    PageInfo {
                        page_count: 1,
                        page_capacity: 128,
                        excess_capacity: 127,
                        p25_fill: 1,
                        p50_fill: 1,
                        p75_fill: 1,
                        p90_fill: 1,
                        p99_fill: 1,
                    },
                ),
            },
            IngredientInfo {
                debug_name: "input_to_string_get_size::interned_arguments",
                count: 1,
                size_of_metadata: 40,
                size_of_fields: 0,
                heap_size_of_fields: None,
                page_info: Some(
                    PageInfo {
                        page_count: 1,
                        page_capacity: 128,
                        excess_capacity: 127,
                        p25_fill: 1,
                        p50_fill: 1,
                        p75_fill: 1,
                        p90_fill: 1,
                        p99_fill: 1,
                    },
                ),
            },
        ]"#]];
    #[cfg(all(target_arch = "x86_64", target_os = "linux"))]
    expected_structs.assert_eq(&format!("{:#?}", memory_usage.structs));

    let mut queries_info = memory_usage.queries.into_iter().collect::<Vec<_>>();
    queries_info.sort();

    // A memo also holds where its value was spilled when persistence is on.
    #[cfg(feature = "persistence")]
    let expected = expect![[r#"
        [
            (
                "input_to_interned",
                IngredientInfo {
                    debug_name: "salsa::session::Detached<memory_usage::MyInterned<'_>, memory_usage::TestDb>",
                    count: 3,
                    size_of_metadata: 168,
                    size_of_fields: 24,
                    heap_size_of_fields: None,
                    page_info: None,
                },
            ),
            (
                "input_to_string",
                IngredientInfo {
                    debug_name: "alloc::string::String",
                    count: 1,
                    size_of_metadata: 40,
                    size_of_fields: 24,
                    heap_size_of_fields: None,
                    page_info: None,
                },
            ),
            (
                "input_to_string_get_size",
                IngredientInfo {
                    debug_name: "alloc::string::String",
                    count: 1,
                    size_of_metadata: 40,
                    size_of_fields: 24,
                    heap_size_of_fields: Some(
                        1000,
                    ),
                    page_info: None,
                },
            ),
            (
                "input_to_tracked",
                IngredientInfo {
                    debug_name: "salsa::session::Detached<memory_usage::MyTracked<'_>, memory_usage::TestDb>",
                    count: 2,
                    size_of_metadata: 272,
                    size_of_fields: 16,
                    heap_size_of_fields: None,
                    page_info: None,
                },
            ),
            (
                "input_to_tracked_tuple",
                IngredientInfo {
                    debug_name: "(salsa::session::Detached<memory_usage::MyTracked<'_>, memory_usage::TestDb>, salsa::session::Detached<memory_usage::MyTracked<'_>, memory_usage::TestDb>)",
                    count: 1,
                    size_of_metadata: 160,
                    size_of_fields: 16,
                    heap_size_of_fields: None,
                    page_info: None,
                },
            ),
        ]"#]];
    #[cfg(not(feature = "persistence"))]
    let expected = expect![[r#"
        [
            (
                "input_to_interned",
                IngredientInfo {
                    debug_name: "salsa::session::Detached<memory_usage::MyInterned<'_>, memory_usage::TestDb>",
                    count: 3,
                    size_of_metadata: 144,
                    size_of_fields: 24,
                    heap_size_of_fields: None,
                    page_info: None,
                },
            ),
            (
                "input_to_string",
                IngredientInfo {
                    debug_name: "alloc::string::String",
                    count: 1,
                    size_of_metadata: 32,
                    size_of_fields: 24,
                    heap_size_of_fields: None,
                    page_info: None,
                },
            ),
            (
                "input_to_string_get_size",
                IngredientInfo {
                    debug_name: "alloc::string::String",
                    count: 1,
                    size_of_metadata: 32,
                    size_of_fields: 24,
                    heap_size_of_fields: Some(
                        1000,
                    ),
                    page_info: None,
                },
            ),
            (
                "input_to_tracked",
                IngredientInfo {
                    debug_name: "salsa::session::Detached<memory_usage::MyTracked<'_>, memory_usage::TestDb>",
                    count: 2,
                    size_of_metadata: 176,
                    size_of_fields: 16,
                    heap_size_of_fields: None,
                    page_info: None,
                },
            ),
            (
                "input_to_tracked_tuple",
                IngredientInfo {
                    debug_name: "(salsa::session::Detached<memory_usage::MyTracked<'_>, memory_usage::TestDb>, salsa::session::Detached<memory_usage::MyTracked<'_>, memory_usage::TestDb>)",
                    count: 1,
                    size_of_metadata: 112,
                    size_of_fields: 16,
                    heap_size_of_fields: None,
                    page_info: None,
                },
            ),
        ]"#]];

    expected.assert_eq(&format!("{queries_info:#?}"));
}

#[test]
fn cancellation_does_not_allocate_extra_for_ordinary_memos() {
    let (mut db, mut outside) = TestDb::open();
    let input1 = make_input!(outside, &db, "a".repeat(50));
    let input2 = make_input!(outside, &db, "a".repeat(150));

    assert_eq!(ask!(outside, &db, input_to_length, input1), 50);
    let before = salsa::MemoryUsageExt::memory_usage(&mut db, &mut outside);
    let before = &before.queries["input_to_length"];
    assert_eq!(before.count(), 1);

    db.trigger_lru_eviction(&mut outside);

    assert_eq!(ask!(outside, &db, input_to_length, input2), 150);
    let after = salsa::MemoryUsageExt::memory_usage(&mut db, &mut outside);
    let after = &after.queries["input_to_length"];
    assert_eq!(after.count(), 2);
    assert_eq!(after.size_of_metadata(), before.size_of_metadata() * 2);
}

#[test]
#[cfg(not(feature = "persistence"))]
fn never_change_query_discards_edges() {
    let (mut db, mut outside) = TestDb::open();
    let never_change = outside
        .session(&db, |session| {
            let made = MyInput::builder("a".repeat(50))
                .durability(salsa::Durability::NEVER_CHANGE)
                .new_in(session)
                .key();
            session.detach(made)
        })
        .unwrap();
    let mutable = make_input!(outside, &db, "a".repeat(150));

    assert_eq!(ask!(outside, &db, input_to_length, never_change), 50);
    let before = salsa::MemoryUsageExt::memory_usage(&mut db, &mut outside);
    let before = &before.queries["input_to_length"];
    assert_eq!(before.count(), 1);

    assert_eq!(ask!(outside, &db, input_to_length, mutable), 150);
    let after = salsa::MemoryUsageExt::memory_usage(&mut db, &mut outside);
    let after = &after.queries["input_to_length"];
    assert_eq!(after.count(), 2);
    assert!(after.size_of_metadata() > before.size_of_metadata() * 2);
}

#[test]
#[cfg(not(feature = "persistence"))]
fn never_change_cycle_query_discards_edges_after_converging() {
    let (mut db, mut outside) = TestDb::open();
    let never_change = outside
        .session(&db, |session| {
            let made = MyInput::builder("a".repeat(50))
                .durability(salsa::Durability::NEVER_CHANGE)
                .new_in(session)
                .key();
            session.detach(made)
        })
        .unwrap();
    let mutable = make_input!(outside, &db, "a".repeat(150));

    assert_eq!(ask!(outside, &db, cycle_input_to_length, never_change), 50);
    let before = salsa::MemoryUsageExt::memory_usage(&mut db, &mut outside);
    let before = &before.queries["cycle_input_to_length"];
    assert_eq!(before.count(), 1);

    assert_eq!(ask!(outside, &db, cycle_input_to_length, mutable), 150);
    let after = salsa::MemoryUsageExt::memory_usage(&mut db, &mut outside);
    let after = &after.queries["cycle_input_to_length"];
    assert_eq!(after.count(), 2);
    assert!(after.size_of_metadata() > before.size_of_metadata() * 2);
}

/// Each kind of struct is measured through its slots, and the memos a slot holds are measured through
/// the slot: here every kind holds a memo of a query that it is the key of. The sizes are not asserted,
/// as they depend on the platform; this runs where the one above does not, such as under Miri, which
/// checks every read the measuring makes.
#[test]
fn structs_that_hold_memos_are_measured_through_their_slots() {
    let (mut db, mut outside) = TestDb::open();
    let input = make_input!(outside, &db, "a".repeat(10));
    assert_eq!(ask!(outside, &db, input_to_length, input), 10);
    let tracked = ask!(outside, &db, input_to_tracked, input);
    assert_eq!(
        outside
            .session(&db, |session| tracked_field_length::in_session(
                session,
                session.attach::<MyTracked<'static>>(tracked).unwrap()
            )
            .unwrap())
            .unwrap(),
        10
    );
    let interned = ask!(outside, &db, input_to_interned, input);
    assert_eq!(
        outside
            .session(&db, |session| interned_field_length::in_session(
                session,
                session.attach::<MyInterned<'static>>(interned).unwrap()
            )
            .unwrap())
            .unwrap(),
        10
    );

    let memory_usage = salsa::MemoryUsageExt::memory_usage(&mut db, &mut outside);
    for name in ["MyInput", "MyTracked", "MyInterned"] {
        let info = memory_usage
            .structs
            .iter()
            .find(|ingredient| ingredient.debug_name() == name)
            .unwrap_or_else(|| panic!("{name} is measured"));
        assert_eq!(info.count(), 1, "{name}");
        assert!(info.size_of_metadata() > 0, "{name}");
    }
}

#[test]
fn page_info_tracks_allocated_slots_after_tracked_struct_deletion() {
    let (mut db, mut outside) = TestDb::open();
    let input = make_input!(outside, &db, "value".to_owned());

    assert!(ask!(outside, &db, maybe_input_to_tracked, input).is_some());
    MyInput::set_field(&mut outside, input, &mut db)
        .unwrap()
        .to(String::new());
    assert!(ask!(outside, &db, maybe_input_to_tracked, input).is_none());

    let memory_usage = salsa::MemoryUsageExt::memory_usage(&mut db, &mut outside);
    let tracked = memory_usage
        .structs
        .iter()
        .find(|ingredient| ingredient.debug_name() == "MyTracked")
        .unwrap();

    assert_eq!(tracked.count(), 0);

    let pages = tracked.page_info().unwrap();
    assert_eq!(pages.page_count(), 1);
    assert_eq!(pages.excess_capacity(), pages.page_capacity() - 1);
    assert_eq!(pages.p25_fill(), 1);
    assert_eq!(pages.p50_fill(), 1);
    assert_eq!(pages.p75_fill(), 1);
    assert_eq!(pages.p90_fill(), 1);
    assert_eq!(pages.p99_fill(), 1);
}

#[cfg(not(shuttle))]
mod cancellation {
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    use super::{MyInput, input_to_length};

    /// Says that the cancellation flag was set.
    struct Cancelled(mpsc::Sender<()>);

    impl<Db> salsa::EventSink<Db> for Cancelled {
        fn event(&self, _zalsa: &salsa::plumbing::Zalsa<Db>, event: salsa::Event)
        where
            Db: salsa::Database,
        {
            if matches!(event.kind, salsa::EventKind::DidSetCancellationFlag) {
                self.0.send(()).unwrap();
            }
        }
    }

    #[salsa::db(jars(super::MyInput, super::input_to_length), events(Cancelled))]
    #[derive(Clone)]
    struct TestDatabase {
        storage: salsa::Storage<Self>,
    }

    impl super::LengthNeeds for TestDatabase {}

    impl salsa::Database for TestDatabase {
        fn trigger_cancellation(&mut self, _outside: &mut salsa::Outside<Self>) {
            panic!("memory usage must use the storage cancellation barrier directly");
        }
    }

    #[test]
    fn memory_usage_waits_for_snapshots() {
        let (cancelled_tx, cancelled_rx) = mpsc::channel();
        let (storage, mut outside) = salsa::Storage::open_with(Cancelled(cancelled_tx));
        let mut db = TestDatabase { storage };
        let input = make_input!(outside, &db, "value".to_owned());
        assert_eq!(ask!(outside, &db, input_to_length, input), 5);

        let snapshot = db.clone();
        let mut worker_outside = outside.another();
        let worker = thread::spawn(move || {
            let memory_usage = salsa::MemoryUsageExt::memory_usage(&mut db, &mut worker_outside);
            (db, memory_usage)
        });

        let cancelled = cancelled_rx.recv_timeout(Duration::from_secs(5));
        let finished_with_snapshot = worker.is_finished();
        // Release the snapshot before asserting, so failures don't strand the worker.
        drop(snapshot);
        let (db, memory_usage) = worker.join().unwrap();

        cancelled.expect("memory usage should cancel other database handles");
        assert!(!finished_with_snapshot);
        assert_eq!(memory_usage.queries["input_to_length"].count(), 1);
        assert_eq!(ask!(outside, &db, input_to_length, input), 5);
    }
}
