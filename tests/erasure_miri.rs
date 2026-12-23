//! What the lifetime erasure and the leaked origin allocation do to memory, for Miri to watch: values that own heap
//! data and hold the database lifetime are erased into a slot, read back, replaced, backdated and dropped, and an
//! assigned query origin is made, replaced and freed. Run natively these only check the answers; under Miri
//! (`just miri-memos`) a wrong lifetime, a leak or a double free is an error.

use salsa::Setter;

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<Input>
    + salsa::Has<Name<'static>>
    + salsa::Has<Node<'static>>
    + salsa::Has<Made<'static>>
    + salsa::Has<names>
    + salsa::Has<node>
    + salsa::Has<summary>
    + salsa::Has<maker>
    + salsa::Has<specified>
{
}

#[salsa::db(jars(Input, Name<'static>, Node<'static>, Made<'static>, names, node, summary, maker, specified))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

#[salsa::input]
struct Input {
    n: usize,
    text: String,
}

#[salsa::interned]
struct Name<'db> {
    text: String,
    parts: Vec<String>,
}

#[salsa::tracked]
struct Node<'db> {
    name: salsa::Detached<Name<'static>, TestDb>,
    #[tracked]
    #[returns(ref)]
    items: Vec<String>,
    #[returns(ref)]
    label: String,
}

/// An output that owns heap data and holds the database lifetime through a handle.
#[salsa::tracked(returns(ref))]
fn names<'db>(db: &'db impl Needs, input: Input) -> Vec<salsa::Detached<Name<'static>, _>> {
    salsa::with_query(db, |query| {
        {
            (0..*input.n(db))
                .map(|i| Name::new(db, format!("{}{i}", input.text(db)), vec![i.to_string(); i]))
                .collect::<Vec<_>>()
        }
        .into_iter()
        .map(|made| query.detach(query.adopt(made).unwrap()))
        .collect()
    })
    .unwrap()
}

#[salsa::tracked]
fn node<'db>(db: &'db impl Needs, input: Input) -> salsa::Detached<Node<'static>, _> {
    salsa::with_query(db, |query| {
        query.detach(
            query
                .adopt({
                    let name = names(db, input).first().copied().unwrap_or_else(|| {
                        query.detach(
                            query
                                .adopt(Name::new(db, String::new(), Vec::new()))
                                .unwrap(),
                        )
                    });
                    Node::new(
                        db,
                        name,
                        (0..*input.n(db)).map(|i| format!("item {i}")).collect(),
                        input.text(db).clone(),
                    )
                })
                .unwrap(),
        )
    })
    .unwrap()
}

#[salsa::tracked(returns(ref))]
fn summary(db: &impl Needs, input: Input) -> String {
    let node = node(db, input);
    format!(
        "{} {} {}",
        node.to_db(db).name(db).to_db(db).text(db),
        node.to_db(db).items(db).join(","),
        node.to_db(db).label(db)
    )
}

#[test]
fn erased_outputs_and_fields_survive_replacement_and_drop() {
    let mut db = TestDb::default();
    let input = Input::new(&db, 3, "a".to_owned());

    assert_eq!(names(&db, input).len(), 3);
    assert_eq!(summary(&db, input), "a0 item 0,item 1,item 2 a");

    // The same tracked struct is made again with other fields (the slot's fields are replaced in place), the
    // interned names are made again, and the old memos are dropped.
    for round in 0..4 {
        input.set_n(&mut db).to(round + 1);
        input.set_text(&mut db).to(format!("b{round}"));
        assert_eq!(names(&db, input).len(), round + 1);
        let expected = format!(
            "b{round}0 {} b{round}",
            (0..=round)
                .map(|i| format!("item {i}"))
                .collect::<Vec<_>>()
                .join(",")
        );
        assert_eq!(summary(&db, input), &expected);
    }

    // A revision that changes nothing the output depends on: the memos are kept (backdated).
    input.set_text(&mut db).to("b3".to_owned());
    assert!(summary(&db, input).starts_with("b30 "));
}

#[salsa::tracked]
struct Made<'db> {
    value: String,
}

#[salsa::tracked(returns(copy))]
fn maker<'db>(db: &'db impl Needs, input: Input) -> salsa::Detached<Made<'static>, _> {
    salsa::with_query(db, |query| {
        query.detach(
            query
                .adopt({
                    let made = Made::new(db, input.text(db).clone());
                    if *input.n(db) != 0 {
                        specified::specify(db, made, format!("specified {}", input.text(db)));
                    }
                    made
                })
                .unwrap(),
        )
    })
    .unwrap()
}

#[salsa::tracked(specify, returns(ref))]
fn specified<'db>(_db: &'db impl Needs, made: Made<'db>) -> String {
    format!("computed {}", made.value(_db))
}

#[test]
fn an_assigned_origin_is_made_replaced_and_freed() {
    let mut db = TestDb::default();
    let input = Input::new(&db, 1, "x".to_owned());

    let made = maker(&db, input);
    assert_eq!(specified(&db, made.to_db(&db)), "specified x");

    // Specified again with other data: the assigned origin is replaced.
    input.set_text(&mut db).to("y".to_owned());
    let made = maker(&db, input);
    assert_eq!(specified(&db, made.to_db(&db)), "specified y");

    // No longer specified: the memo is computed, and the origin of the earlier one is dropped.
    input.set_n(&mut db).to(0);
    let made = maker(&db, input);
    assert_eq!(specified(&db, made.to_db(&db)), "computed y");

    // And specified once more, then the database is dropped with the origin live.
    input.set_n(&mut db).to(2);
    let made = maker(&db, input);
    assert_eq!(specified(&db, made.to_db(&db)), "specified y");
}
