use salsa::Database;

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
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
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
    fn source_tree(self, db: &impl Needs) -> salsa::Detached<SourceTree<'static>, TestDb> {
        salsa::with_query(db, |query| {
            query.detach(
                query
                    .adopt(SourceTree::new(db, self.name(db).clone()))
                    .unwrap(),
            )
        })
        .unwrap()
    }
}

#[salsa::tracked]
pub struct SourceTree<'db> {
    name: String,
}

#[salsa::tracked]
impl<'db1> SourceTree<'db1> {
    #[salsa::tracked(returns(ref))]
    pub fn inherent_item_name(self, db: &'db1 impl Needs) -> String {
        self.name(db).clone()
    }
}

trait ItemName<'db1> {
    fn trait_item_name(self, db: &'db1 impl Needs) -> &'db1 String;
}

#[salsa::tracked]
impl<'db1> ItemName<'db1> for SourceTree<'db1> {
    #[salsa::tracked(returns(ref))]
    fn trait_item_name(self, db: &'db1 impl Needs) -> String {
        self.name(db).clone()
    }
}

#[test]
fn test_inherent() {
    TestDb::default().attach(|db| {
        let input = Input::new(db, "foo".to_string());
        let source_tree = input.source_tree(db).to_db(db);
        expect_test::expect![[r#"
            "foo"
        "#]]
        .assert_debug_eq(source_tree.inherent_item_name(db));
    })
}

#[test]
fn test_trait() {
    TestDb::default().attach(|db| {
        let input = Input::new(db, "foo".to_string());
        let source_tree = input.source_tree(db).to_db(db);
        expect_test::expect![[r#"
            "foo"
        "#]]
        .assert_debug_eq(source_tree.trait_item_name(db));
    })
}
