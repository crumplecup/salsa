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

/// What a query gives, asked of a database: an input of the database is admitted by the session.
macro_rules! ask {
    ($outside:expr, $db:expr, $query:ident, $input:expr) => {{
        let input = $input;
        $outside
            .session($db, |session| {
                {
                    let arg = session.attach(input).unwrap();
                    $query::in_session(session, arg)
                }
                .unwrap()
                .clone()
            })
            .unwrap()
    }};
}

/// A new input, as the database holds it.
macro_rules! make_input {
    ($outside:expr, $db:expr, $n:expr, $text:expr) => {{
        let db = &*$db;
        $outside
            .session(db, |session| {
                let made = Input::new_in(session, $n, $text).key();
                session.detach(made)
            })
            .unwrap()
    }};
}

/// An output that owns heap data and holds the database lifetime through a handle.
#[salsa::tracked(returns(ref))]
fn names<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<Vec<salsa::Detached<Name<'static>, TestDb>>, salsa::Stopped> {
    let input = query.slotted(input);
    Ok((0..*Input::n_in(input, query))
        .map(|i| {
            let text = format!("{}{i}", Input::text_in(input, query));
            {
                let made = Name::new_in(query, text, vec![i.to_string(); i]).key();
                query.detach(made)
            }
        })
        .collect())
}

#[salsa::tracked]
fn node<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<salsa::Detached<Node<'static>, TestDb>, salsa::Stopped> {
    let slotted = query.slotted(input);
    let name = names::in_query(query, input)?.first().copied();
    let name = name.unwrap_or_else(|| {
        let made = Name::new_in(query, String::new(), Vec::new()).key();
        query.detach(made)
    });
    let items = (0..*Input::n_in(slotted, query))
        .map(|i| format!("item {i}"))
        .collect();
    let label = Input::text_in(slotted, query).clone();
    Ok({
        let made = Node::new_in(query, name, items, label).slotted().key();
        query.detach(made)
    })
}

#[salsa::tracked(returns(ref))]
fn summary<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<String, salsa::Stopped> {
    let detached = *node::in_query(query, input)?;
    let node = query.attach::<Node<'static>>(detached).unwrap();
    let node = query.slotted(node);
    let name = query
        .attach::<Name<'static>>(*Node::name_in(node, query))
        .unwrap();
    Ok(format!(
        "{} {} {}",
        Name::text_in(query.slotted(name), query),
        Node::items_in(node, query).join(","),
        Node::label_in(node, query)
    ))
}

#[test]
fn erased_outputs_and_fields_survive_replacement_and_drop() {
    let (mut db, mut outside) = TestDb::open();
    let input = make_input!(outside, &db, 3, "a".to_owned());

    assert_eq!(ask!(outside, &db, names, input).len(), 3);
    assert_eq!(
        ask!(outside, &db, summary, input),
        "a0 item 0,item 1,item 2 a"
    );

    // The same tracked struct is made again with other fields (the slot's fields are replaced in place), the
    // interned names are made again, and the old memos are dropped.
    for round in 0..4 {
        Input::set_n(&mut outside, input, &mut db)
            .unwrap()
            .to(round + 1);
        Input::set_text(&mut outside, input, &mut db)
            .unwrap()
            .to(format!("b{round}"));
        assert_eq!(ask!(outside, &db, names, input).len(), round + 1);
        let expected = format!(
            "b{round}0 {} b{round}",
            (0..=round)
                .map(|i| format!("item {i}"))
                .collect::<Vec<_>>()
                .join(",")
        );
        assert_eq!(ask!(outside, &db, summary, input), expected);
    }

    // A revision that changes nothing the output depends on: the memos are kept (backdated).
    Input::set_text(&mut outside, input, &mut db)
        .unwrap()
        .to("b3".to_owned());
    assert!(ask!(outside, &db, summary, input).starts_with("b30 "));
}

#[salsa::tracked]
struct Made<'db> {
    value: String,
}

#[salsa::tracked(returns(copy))]
fn maker<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<salsa::Detached<Made<'static>, TestDb>, salsa::Stopped> {
    let slotted = query.slotted(input);
    let made = {
        let arg = Input::text_in(slotted, query).clone();
        Made::new_in(query, arg)
    };
    let made_slot = made.slotted();
    if *Input::n_in(slotted, query) != 0 {
        {
            let arg = format!("specified {}", Input::text_in(slotted, query));
            specified::specify_in(query, made, arg)
        };
    }
    Ok(query.detach(made_slot.key()))
}

#[salsa::tracked(specify, returns(ref))]
fn specified<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    made: salsa::Branded<'db, 'b, Made<'db>>,
) -> Result<String, salsa::Stopped> {
    Ok(format!(
        "computed {}",
        Made::value_in(query.slotted(made), query)
    ))
}

/// What `specified` gives for the struct that `maker` made for an input.
macro_rules! specified_of_made {
    ($outside:expr, $db:expr, $input:expr) => {{
        let input = $input;
        $outside
            .session($db, |session| {
                let made = {
                    let arg = session.attach(input).unwrap();
                    maker::in_session(session, arg)
                }
                .unwrap();
                let made = session.attach::<Made<'static>>(made).unwrap();
                specified::in_session(session, made).unwrap().clone()
            })
            .unwrap()
    }};
}

#[test]
fn an_assigned_origin_is_made_replaced_and_freed() {
    let (mut db, mut outside) = TestDb::open();
    let input = make_input!(outside, &db, 1, "x".to_owned());

    assert_eq!(specified_of_made!(outside, &db, input), "specified x");

    // Specified again with other data: the assigned origin is replaced.
    Input::set_text(&mut outside, input, &mut db)
        .unwrap()
        .to("y".to_owned());
    assert_eq!(specified_of_made!(outside, &db, input), "specified y");

    // No longer specified: the memo is computed, and the origin of the earlier one is dropped.
    Input::set_n(&mut outside, input, &mut db).unwrap().to(0);
    assert_eq!(specified_of_made!(outside, &db, input), "computed y");

    // And specified once more, then the database is dropped with the origin live.
    Input::set_n(&mut outside, input, &mut db).unwrap().to(2);
    assert_eq!(specified_of_made!(outside, &db, input), "specified y");
}
