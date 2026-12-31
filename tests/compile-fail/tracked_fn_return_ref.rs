trait Needs: salsa::Database + salsa::Has<MyInput> {}


#[salsa::input]
struct MyInput {
    #[returns(ref)]
    text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ContainsRef<'db> {
    text: &'db str,
}

#[salsa::tracked]
fn tracked_fn_return_ref<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<&'db str, salsa::Stopped> {
    Ok(MyInput::text_in(query.slotted(input), query))
}

#[salsa::tracked]
fn tracked_fn_return_struct_containing_ref<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<ContainsRef<'db>, salsa::Stopped> {
    Ok(ContainsRef {
        text: MyInput::text_in(query.slotted(input), query),
    })
}

fn main() {}
