trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<Input>
    + salsa::Has<SourceTree<'static>>
    + salsa::Has<Input_source_tree>
    + salsa::Has<SourceTree_inherent_item_name>
    + salsa::Has<SourceTree_ItemName_trait_item_name>
{
}

#[salsa::db(jars(Input, SourceTree<'static>, Input_source_tree, SourceTree_inherent_item_name, SourceTree_ItemName_trait_item_name))]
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

#[derive(Debug, PartialEq, Eq, Hash)]
pub struct Item {}

#[salsa::input]
pub struct Input {
    name: String,
}

#[salsa::tracked]
impl Input {
    #[salsa::tracked(returns(copy))]
    fn source_tree<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
        this: salsa::Branded<'db, 'b, Input>,
    ) -> Result<salsa::Detached<SourceTree<'static>, TestDb>, salsa::Stopped> {
        let name = Input::name_in(query.slotted(this), query).clone();
        Ok({
            let made = SourceTree::new_in(query, name).slotted().key();
            query.detach(made)
        })
    }
}

#[salsa::tracked]
pub struct SourceTree<'db> {
    name: String,
}

#[salsa::tracked]
impl<'db1> SourceTree<'db1> {
    #[salsa::tracked(returns(ref))]
    pub fn inherent_item_name<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
        this: salsa::Branded<'db, 'b, SourceTree<'db>>,
    ) -> Result<String, salsa::Stopped> {
        Ok(SourceTree::name_in(query.slotted(this), query).clone())
    }
}

pub trait ItemName {}

#[salsa::tracked]
impl<'db1> ItemName for SourceTree<'db1> {
    #[salsa::tracked(returns(ref))]
    fn trait_item_name<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
        this: salsa::Branded<'db, 'b, SourceTree<'db>>,
    ) -> Result<String, salsa::Stopped> {
        Ok(SourceTree::name_in(query.slotted(this), query).clone())
    }
}

/// What the method of the tracked struct that the input makes gives.
fn name_of(
    run: impl for<'s, 'b> FnOnce(
        &mut salsa::Session<'s, 'b, '_, TestDb, salsa::Outer>,
        salsa::Branded<'s, 'b, SourceTree<'s>>,
    ) -> String,
) -> String {
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
            let input = Input::new_in(session, "foo".to_string()).key();
            let source_tree = Input_source_tree::in_session(session, input).unwrap();
            let source_tree = session.attach::<SourceTree<'static>>(source_tree).unwrap();
            run(session, source_tree)
        })
        .unwrap()
}

#[test]
fn test_inherent() {
    let name = name_of(|session, source_tree| {
        SourceTree_inherent_item_name::in_session(session, source_tree)
            .unwrap()
            .clone()
    });
    expect_test::expect![[r#"
        "foo"
    "#]]
    .assert_debug_eq(&name);
}

#[test]
fn test_trait() {
    let name = name_of(|session, source_tree| {
        SourceTree_ItemName_trait_item_name::in_session(session, source_tree)
            .unwrap()
            .clone()
    });
    expect_test::expect![[r#"
        "foo"
    "#]]
    .assert_debug_eq(&name);
}
