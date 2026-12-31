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
    pub fn all_items<'db, 'b>(
        _query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
        _tree: salsa::Branded<'db, 'b, SourceTree<'db>>,
    ) -> Result<Vec<Item>, salsa::Stopped> {
        todo!()
    }
}

#[salsa::tracked(returns(ref))]
fn use_tree<'db, 'b>(
    _query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    _tree: salsa::Branded<'db, 'b, SourceTree<'db>>,
) -> Result<(), salsa::Stopped> {
    Ok(())
}

#[allow(unused)]
fn use_it(_db: &impl Needs) -> Item {
    Item {}
}
