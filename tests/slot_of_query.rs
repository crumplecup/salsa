//! The slot that a query says of itself is the place of its own ingredient in the database: for each query, whatever the place of its jar
//! among the others, the slot decodes to the index of the ingredient of that query.
#![allow(warnings)]

use salsa::plumbing::function::{IngredientImpl, Inputs};
use salsa::plumbing::{Bound, HasJars, Ingredient, Jars, SlotOf, Zalsa, ZalsaDatabase};

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<MyInput>
    + salsa::Has<first>
    + salsa::Has<second>
    + salsa::Has<third>
    + salsa::Has<fourth>
    + salsa::Has<fifth>
{
}

#[salsa::db(jars(MyInput, first, second, third, fourth, fifth))]
#[derive(Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

#[salsa::input]
struct MyInput {
    #[returns(copy)]
    field: u32,
}

#[salsa::tracked(returns(copy))]
fn first<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<u32, salsa::Stopped> {
    Ok(MyInput::field_in(query.slotted(input), query))
}

#[salsa::tracked(returns(copy))]
fn second<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<u32, salsa::Stopped> {
    Ok(MyInput::field_in(query.slotted(input), query))
}

#[salsa::tracked(returns(copy))]
fn third<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<u32, salsa::Stopped> {
    Ok(MyInput::field_in(query.slotted(input), query))
}

#[salsa::tracked(returns(copy))]
fn fourth<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<u32, salsa::Stopped> {
    Ok(MyInput::field_in(query.slotted(input), query))
}

#[salsa::tracked(returns(copy))]
fn fifth<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<u32, salsa::Stopped> {
    Ok(MyInput::field_in(query.slotted(input), query))
}

fn agrees<C: Inputs>(ingredient: Bound<'_, IngredientImpl<C>, C::DbView>) {
    let slot: SlotOf<C::DbView> = C::slot();
    let index = <<C::DbView as HasJars>::Jars as Jars<C::DbView>>::index_of(slot);
    assert_eq!(index, ingredient.ingredient().ingredient_index());
}

#[test]
fn a_query_says_where_its_ingredient_is() {
    let (storage, _outside) = salsa::Storage::open();
    let db = TestDb { storage };
    let zalsa = db.zalsa();
    agrees(first::fn_ingredient_::<TestDb>(&db, zalsa));
    agrees(second::fn_ingredient_::<TestDb>(&db, zalsa));
    agrees(third::fn_ingredient_::<TestDb>(&db, zalsa));
    agrees(fourth::fn_ingredient_::<TestDb>(&db, zalsa));
    agrees(fifth::fn_ingredient_::<TestDb>(&db, zalsa));
}
