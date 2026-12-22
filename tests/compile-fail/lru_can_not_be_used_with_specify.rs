trait Needs: salsa::Database + salsa::Has<MyInput> {}

#[salsa::input]
struct MyInput {
    #[returns(copy)]
    field: u32,
}

#[salsa::tracked(lru = 3, specify)]
fn lru_can_not_be_used_with_specify(db: &impl Needs, input: MyInput) -> u32 {
    input.field(db)
}

fn main() {}
