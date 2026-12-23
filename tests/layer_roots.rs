#![cfg(feature = "persistence")]

//! What a memo layer holds is a root of a collection while it is held outside the database: it can be put back, and the
//! handles in it name what the collection must not free.
//!
//! The addresses are symbolic. Nothing is freed or read through them.

use std::collections::BTreeSet;
use std::marker::PhantomData;

use salsa::{Database, Handle, Setter, Tracer};

trait Needs:
    salsa::Database
    + salsa::Has<Input>
    + salsa::Has<Holder<'static>>
    + salsa::Has<borrowed>
    + salsa::Has<holder_of>
{
}

#[salsa::db(jars(Input, Holder<'static>, borrowed, holder_of))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Token<'db>(usize, PhantomData<&'db ()>);

impl Handle for Token<'_> {
    fn address(&self) -> usize {
        self.0
    }
}

salsa::handle! {
    impl<'db> Token<'db>;
}

#[salsa::input]
struct Input {
    value: usize,
}

#[salsa::tracked]
fn borrowed<'db>(db: &'db impl Needs, input: Input) -> Token<'db> {
    Token(*input.value(db), PhantomData)
}

#[derive(Default, Debug)]
struct Roots(BTreeSet<usize>);

impl Tracer for Roots {
    fn mark(&mut self, address: usize) {
        self.0.insert(address);
    }
}

fn roots(db: &mut TestDb) -> BTreeSet<usize> {
    let mut roots = Roots::default();
    db.exclusive().trace_handles(&mut roots);
    roots.0
}

fn set(addresses: impl IntoIterator<Item = usize>) -> BTreeSet<usize> {
    addresses.into_iter().collect()
}

/// A database that has read 100, then flipped to read 200 and flipped back, which leaves the layer of the flip.
fn flipped() -> (TestDb, Input, salsa::MemoLayer<TestDb>) {
    let mut db = TestDb::default();
    let input = Input::new(&db, 100);
    assert_eq!(borrowed(&db, input).0, 100);
    db.record_memo_layer();
    input.set_value(&mut db).to(200);
    assert_eq!(borrowed(&db, input).0, 200);
    input.set_value(&mut db).to(100);
    let layer = db.end_memo_layer();
    assert!(!layer.is_empty(), "the flipped memo is retained");
    (db, input, layer)
}

#[test]
fn a_resident_output_is_a_root() {
    let mut db = TestDb::default();
    let input = Input::new(&db, 100);
    assert_eq!(borrowed(&db, input).0, 100);
    assert_eq!(roots(&mut db), set([100]));
}

#[test]
fn an_output_in_a_layer_held_outside_is_a_root() {
    let (mut db, input, layer) = flipped();
    assert_eq!(roots(&mut db), set([100, 200]));

    // Put back, it is in its slot and the one it displaced is in the layer it gives: still both.
    input.set_value(&mut db).to(200);
    let ordinary = db.swap_memo_layer(layer);
    assert_eq!(borrowed(&db, input).0, 200);
    assert_eq!(roots(&mut db), set([100, 200]));
    drop(ordinary);
    assert_eq!(roots(&mut db), set([200]));
}

#[test]
fn a_layer_that_is_dropped_is_no_longer_a_root() {
    let (mut db, _input, layer) = flipped();
    assert_eq!(roots(&mut db), set([100, 200]));
    drop(layer);
    assert_eq!(roots(&mut db), set([100]));
}

#[test]
fn what_a_recording_has_replaced_is_a_root_before_it_ends() {
    let mut db = TestDb::default();
    let input = Input::new(&db, 100);
    assert_eq!(borrowed(&db, input).0, 100);
    db.record_memo_layer();
    input.set_value(&mut db).to(200);
    assert_eq!(borrowed(&db, input).0, 200);
    // The memo of 100 was replaced, and the recording keeps it for the end.
    assert_eq!(roots(&mut db), set([100, 200]));
    input.set_value(&mut db).to(100);
    drop(db.end_memo_layer());
}

#[test]
fn every_layer_that_is_held_is_traced() {
    let (mut db, input, first) = flipped();
    db.record_memo_layer();
    input.set_value(&mut db).to(300);
    assert_eq!(borrowed(&db, input).0, 300);
    input.set_value(&mut db).to(100);
    let second = db.end_memo_layer();
    assert_eq!(roots(&mut db), set([100, 200, 300]));
    drop(first);
    assert_eq!(roots(&mut db), set([100, 300]));
    drop(second);
    assert_eq!(roots(&mut db), set([100]));
}

#[salsa::tracked]
struct Holder<'db> {
    #[tracked]
    #[returns(copy)]
    token: Token<'db>,
}

#[salsa::tracked(returns(copy))]
fn holder_of<'db>(db: &'db impl Needs, input: Input) -> salsa::Detached<Holder<'static>, _> {
    salsa::with_query(db, |query| {
        query.detach(
            query
                .adopt({ Holder::new(db, Token(*input.value(db), PhantomData)) })
                .unwrap(),
        )
    })
    .unwrap()
}

fn database_that_keeps_fields() -> (TestDb, Input) {
    let mut db = TestDb::default();
    let input = Input::new(&db, 100);
    salsa::PersistenceExt::keep_fields_over_layers::<Holder<'static>, (Token<'static>,)>(&mut db);
    assert_eq!(holder_of(&db, input).to_db(&db).token(&db).0, 100);
    (db, input)
}

#[test]
fn the_fields_a_recording_keeps_are_roots_before_it_ends() {
    let (mut db, input) = database_that_keeps_fields();
    assert_eq!(roots(&mut db), set([100]));
    db.record_memo_layer();
    input.set_value(&mut db).to(200);
    assert_eq!(holder_of(&db, input).to_db(&db).token(&db).0, 200);
    // The struct holds 200 now, and the recording keeps the 100 that it held to put back.
    assert_eq!(roots(&mut db), set([100, 200]));
    input.set_value(&mut db).to(100);
    drop(db.end_memo_layer());
}

#[test]
fn the_fields_a_layer_holds_are_roots_while_it_is_held() {
    let (mut db, input) = database_that_keeps_fields();
    db.record_memo_layer();
    input.set_value(&mut db).to(200);
    assert_eq!(holder_of(&db, input).to_db(&db).token(&db).0, 200);
    input.set_value(&mut db).to(100);
    let layer = db.end_memo_layer();
    // The struct is as it was, and the layer holds the fields that the flip wrote.
    assert_eq!(roots(&mut db), set([100, 200]));
    drop(layer);
    assert_eq!(roots(&mut db), set([100]));
}
