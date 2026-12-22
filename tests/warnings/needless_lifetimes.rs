trait Needs:
    salsa::Database
    + Db
    + salsa::Has<SourceTree<'static>>
    + salsa::Has<SourceTree_all_items>
    + salsa::Has<use_tree>
{
}
pub trait Db: salsa::Database {}

#[derive(Debug, PartialEq, Eq, Hash)]
pub struct Item {}

#[salsa::tracked]
pub struct SourceTree<'db> {}

#[salsa::tracked]
impl<'db> SourceTree<'db> {
    #[salsa::tracked(returns(ref))]
    pub fn all_items(self, _db: &'db impl Needs) -> Vec<Item> {
        todo!()
    }
}

#[salsa::tracked(returns(ref))]
fn use_tree<'db>(_db: &'db impl Needs, _tree: SourceTree<'db>) {}

#[allow(unused)]
fn use_it(db: &impl Needs, tree: SourceTree) {
    tree.all_items(db);
    use_tree(db, tree);
}
