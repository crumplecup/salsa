#[salsa::input]
struct MyInput {
    field: u32,
}

impl MyInput {
    #[salsa::tracked]
    fn tracked_method_on_untracked_impl(self, db: &impl Db) -> Result<u32, salsa::Stopped> {
        Ok(input.field(db))
    }
}

fn main() {}
