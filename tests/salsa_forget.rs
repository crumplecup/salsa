#![cfg(feature = "persistence")]

//! A memo keyed by something that no longer exists is forgotten, not verified.
//!
//! A tracked struct a query made is deleted when the query runs again without making it. A memo keyed by an
//! interned value that holds that struct is not: it stays, and a save that verifies every persisted memo runs it
//! again against a struct that is gone. Rust-analyzer's items are such values (an item's id holds its module), and
//! a cfg that is flipped and flipped back leaves the items of the modules it added in that state. Forgetting the
//! memos keyed by those items makes what read them find "no memo, so changed" without running them.

use salsa::{Database, Setter, Storage};

trait Needs:
    salsa::Database
    + salsa::Identity<Is = Db>
    + salsa::Has<Switch>
    + salsa::Has<Module<'static>>
    + salsa::Has<Item<'static>>
    + salsa::Has<modules>
    + salsa::Has<describe>
    + salsa::Has<stable>
{
}

impl Needs for Db {}

/// A new singleton, as the database holds it.
macro_rules! make_single {
    ($outside:expr, $db:expr, $input:ident $(, $arg:expr)*) => {{
        let db: &Db = &*$db;
        $outside.session(db, |session| {
            { let made = $input::new_in(session $(, $arg)*).unwrap().key(); session.detach(made) }
        })
        .unwrap()
    }};
}

#[salsa::input(persist, singleton)]
struct Switch {
    #[returns(copy)]
    on: bool,
}

#[salsa::tracked(persist)]
struct Module<'db> {
    #[returns(clone)]
    name: String,
}

/// An item of a module, as an item id holds its module.
#[salsa::interned(persist, revisions = usize::MAX)]
struct Item<'db> {
    module: salsa::Detached<Module<'static>, Db>,
    n: usize,
}

#[salsa::db(jars(Switch, Module<'static>, Item<'static>, modules, describe, stable))]
#[derive(Clone)]
struct Db {
    storage: Storage<Self>,
}

impl Db {
    fn open() -> (Self, salsa::Outside<Self>) {
        let (storage, outside) = salsa::Storage::open();
        (Self { storage }, outside)
    }
}

impl Database for Db {}

#[salsa::tracked(returns(ref))]
fn modules<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    switch: salsa::Branded<'db, 'b, Switch>,
) -> Result<Vec<salsa::Detached<Module<'static>, Db>>, salsa::Stopped> {
    let mut found = vec![{
        let made = Module::new_in(query, "a".to_owned()).slotted().key();
        query.detach(made)
    }];
    if Switch::on_in(query.slotted(switch), query) {
        found.push({
            let made = Module::new_in(query, "b".to_owned()).slotted().key();
            query.detach(made)
        });
    }
    Ok(found)
}

/// What is known of an item: it reads the switch, so it is stale when the switch is written, and the name of
/// the module its id holds.
#[salsa::tracked(persist)]
fn describe<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    item: salsa::Branded<'db, 'b, Item<'db>>,
) -> Result<String, salsa::Stopped> {
    let _ = Switch::on_in(Switch::get_in(query).unwrap(), query);
    let item = query.slotted(item);
    let module = *Item::module_in(item, query);
    let made = query.attach::<Module<'static>>(module).unwrap();
    let module = query.slotted(made);
    Ok(format!(
        "{}:{}",
        Module::name_in(module, query),
        Item::n_in(item, query)
    ))
}

/// The modules there are, as the switch says.
fn modules_of(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    switch: salsa::Detached<Switch, Db>,
) -> Vec<salsa::Detached<Module<'static>, Db>> {
    outside
        .session(db, |session| {
            {
                let arg = session.attach(switch).unwrap();
                modules::in_session(session, arg)
            }
            .unwrap()
            .clone()
        })
        .unwrap()
}

/// An item of the module, by the id it has.
fn item_of(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    module: salsa::Detached<Module<'static>, Db>,
    n: usize,
) -> salsa::Id {
    outside
        .session(db, |session| Item::new_in(session, module, n).key().id())
        .unwrap()
}

/// What `describe` says of the item that has the id.
fn describe_of(outside: &mut salsa::Outside<Db>, db: &Db, item: salsa::Id) -> String {
    outside
        .session(db, |session| {
            {
                let arg = session.adopt_id::<Item>(item).unwrap();
                describe::in_session(session, arg)
            }
            .unwrap()
            .clone()
        })
        .unwrap()
}

/// What `stable` says of the item that has the id.
fn stable_of(outside: &mut salsa::Outside<Db>, db: &Db, item: salsa::Id) -> usize {
    outside
        .session(db, |session| {
            {
                let arg = session.adopt_id::<Item>(item).unwrap();
                stable::in_session(session, arg)
            }
            .unwrap()
        })
        .unwrap()
}

#[test]
fn a_memo_of_an_item_of_a_module_that_is_gone_is_forgotten_and_not_run_again() {
    let (mut db, mut outside) = Db::open();
    let switch = make_single!(outside, &db, Switch, true);
    // The ids of the items, which outlive a borrow of the database.
    let (kept, gone) = {
        let all = modules_of(&mut outside, &db, switch);
        let (kept, gone) = (
            item_of(&mut outside, &db, all[0], 1),
            item_of(&mut outside, &db, all[1], 2),
        );
        assert_eq!(describe_of(&mut outside, &db, kept), "a:1");
        assert_eq!(describe_of(&mut outside, &db, gone), "b:2");
        (kept, gone)
    };

    // The switch goes off and the module `b` is not made again: it is deleted.
    Switch::set_on(&mut outside, switch, &mut db)
        .unwrap()
        .to(false);
    assert_eq!(modules_of(&mut outside, &db, switch).len(), 1);

    // What was computed for the item of the module that is gone is forgotten, and nothing else.
    let forgotten = salsa::Database::forget_memos_for_inputs(&mut db, &mut outside, &[gone]);
    assert_eq!(forgotten, 1);

    // Verifying every persisted memo, as a save does, does not run the memo of the item that is gone.
    salsa::PersistenceExt::verify_persisted_memos(&db, &mut outside);
    assert_eq!(describe_of(&mut outside, &db, kept), "a:1");
}

#[test]
fn a_tracked_struct_says_whether_it_exists_deleted_or_replaced_without_being_read() {
    use salsa::Existence;
    let (mut db, mut outside) = Db::open();
    let switch = make_single!(outside, &db, Switch, true);
    let b = {
        let all = modules_of(&mut outside, &db, switch);
        assert_eq!(
            salsa::Database::existence(&db, all[0].id()),
            Existence::Exists
        );
        assert_eq!(
            salsa::Database::existence(&db, all[1].id()),
            Existence::Exists
        );
        all[1].id()
    };

    // `b` is not made again: it is deleted, and asking says so; its fields are not read.
    Switch::set_on(&mut outside, switch, &mut db)
        .unwrap()
        .to(false);
    assert_eq!(modules_of(&mut outside, &db, switch).len(), 1);
    assert_eq!(salsa::Database::existence(&db, b), Existence::Deleted);

    // Made again, it takes the slot back with the next generation: the old id is not the new struct.
    Switch::set_on(&mut outside, switch, &mut db)
        .unwrap()
        .to(true);
    let again = modules_of(&mut outside, &db, switch)[1].id();
    assert_ne!(again, b);
    assert_eq!(salsa::Database::existence(&db, again), Existence::Exists);
    assert_eq!(salsa::Database::existence(&db, b), Existence::Replaced);
}

#[test]
fn a_query_says_which_keys_it_holds_a_memo_for() {
    let (mut db, mut outside) = Db::open();
    let switch = make_single!(outside, &db, Switch, true);
    let (asked, never) = {
        let all = modules_of(&mut outside, &db, switch);
        let items: Vec<_> = (0..3)
            .map(|n| item_of(&mut outside, &db, all[0], n))
            .collect();
        describe_of(&mut outside, &db, items[0]);
        describe_of(&mut outside, &db, items[2]);
        (vec![items[0], items[2]], items[1])
    };
    let mut held = salsa::Database::memo_keys(&mut db, &mut outside, &["describe"]);
    held.sort_by_key(|id| id.as_bits());
    let mut asked = asked;
    asked.sort_by_key(|id| id.as_bits());
    assert_eq!(
        held, asked,
        "the two that were asked, and not the one that was not"
    );
    assert!(!held.contains(&never));
}

/// What does not read the switch.
#[salsa::tracked(persist, returns(copy))]
fn stable<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    item: salsa::Branded<'db, 'b, Item<'db>>,
) -> Result<usize, salsa::Stopped> {
    Ok(Item::n_in(query.slotted(item), query) * 10)
}

#[test]
fn what_changed_while_a_switch_was_on_is_forgotten_and_what_did_not_is_kept() {
    let (mut db, mut outside) = Db::open();
    let switch = make_single!(outside, &db, Switch, false);
    let kept = {
        let all = modules_of(&mut outside, &db, switch);
        let kept = item_of(&mut outside, &db, all[0], 1);
        assert_eq!(describe_of(&mut outside, &db, kept), "a:1");
        assert_eq!(stable_of(&mut outside, &db, kept), 10);
        kept
    };
    let before = salsa::plumbing::current_revision(&db);

    // The switch is on for a while: `b` exists, and what reads the switch is computed for it.
    Switch::set_on(&mut outside, switch, &mut db)
        .unwrap()
        .to(true);
    let gone = {
        let all = modules_of(&mut outside, &db, switch);
        let gone = item_of(&mut outside, &db, all[1], 2);
        assert_eq!(describe_of(&mut outside, &db, gone), "b:2");
        // First computed while the switch was on, and it does not read the switch: what the earlier state would give.
        assert_eq!(stable_of(&mut outside, &db, gone), 20);
        // Verified again with the switch on, and the same: it did not change.
        assert_eq!(describe_of(&mut outside, &db, kept), "a:1");
        gone
    };
    Switch::set_on(&mut outside, switch, &mut db)
        .unwrap()
        .to(false);
    let _ = modules_of(&mut outside, &db, switch);

    let held = |outside: &mut salsa::Outside<Db>, db: &mut Db, name: &str| {
        salsa::Database::memo_keys(db, outside, &[name])
    };
    assert!(held(&mut outside, &mut db, "describe").contains(&gone));
    let forgotten = salsa::Database::forget_memos_changed_after(&mut db, &mut outside, before);
    assert!(
        forgotten >= 1,
        "what was made while the switch was on is forgotten"
    );
    assert!(!held(&mut outside, &mut db, "describe").contains(&gone));
    assert!(
        held(&mut outside, &mut db, "describe").contains(&kept),
        "a value that did not change is kept"
    );
    assert!(
        held(&mut outside, &mut db, "stable").contains(&gone),
        "what was first made while the switch was on and read nothing of it is not the switch's, and is kept"
    );
    assert!(held(&mut outside, &mut db, "stable").contains(&kept));
    // What made tracked structs is not forgotten: the structs are what other things hold ids of, and are the
    // same ones when the query runs again, which they would not be without its memo.
    assert!(
        !held(&mut outside, &mut db, "modules").is_empty(),
        "a query that makes tracked structs keeps its memo"
    );
}

#[test]
fn a_handle_to_a_tracked_struct_that_is_gone_is_refused_where_it_is_attached_and_nothing_reads_it()
{
    let (mut db, mut outside) = Db::open();
    let switch = make_single!(outside, &db, Switch, true);
    // An item of the module that will be gone, which nothing has asked about yet.
    let all = modules_of(&mut outside, &db, switch);
    let (b, item) = (all[1], item_of(&mut outside, &db, all[1], 9));
    Switch::set_on(&mut outside, switch, &mut db)
        .unwrap()
        .to(false);
    assert_eq!(modules_of(&mut outside, &db, switch).len(), 1);
    assert_eq!(
        salsa::Database::existence(&db, b.id()),
        salsa::Existence::Deleted
    );

    // The handle is of a struct that is gone, and the session says so where the handle is let in: a typed
    // refusal, and not a read that fails later.
    let gone = salsa::dead_reads();
    let refused = outside
        .session(&db, |session| session.attach::<Module<'static>>(b).err())
        .unwrap();
    assert_eq!(refused, Some(salsa::AttachError::Deleted));
    assert_eq!(salsa::dead_reads(), gone, "nothing read what is gone");

    // The item that holds the handle is still there, and what reads through the handle is refused in turn.
    let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        describe_of(&mut outside, &db, item)
    }))
    .is_err();
    assert!(failed);
}
