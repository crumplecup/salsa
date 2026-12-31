trait Needs: salsa::Database + salsa::Has<MyInput> + salsa::Has<MyInterned<'static>> {}


#[salsa::input]
struct MyInput {
    field: u32,
}

#[salsa::tracked(data = Data)]
fn tracked_fn_with_data<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<u32, salsa::Stopped> {
    Ok(*MyInput::field_in(query.slotted(input), query) * 2)
}

#[salsa::tracked(db = Db)]
fn tracked_fn_with_db<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<u32, salsa::Stopped> {
    Ok(*MyInput::field_in(query.slotted(input), query) * 2)
}

#[salsa::tracked(revisions = 12)]
fn tracked_fn_with_revisions<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<u32, salsa::Stopped> {
    Ok(*MyInput::field_in(query.slotted(input), query) * 2)
}

#[salsa::tracked(constructor = TrackedFn3)]
fn tracked_fn_with_constructor<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<u32, salsa::Stopped> {
    Ok(*MyInput::field_in(query.slotted(input), query) * 2)
}

#[salsa::tracked]
fn tracked_fn_with_receiver_not_applied_to_impl_block<'db, 'b>(
    &self,
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<u32, salsa::Stopped> {
Ok(())}

#[salsa::tracked(specify)]
fn tracked_fn_with_too_many_arguments_for_specify<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<u32, salsa::Stopped> {
Ok(())
}

fn main() {}
