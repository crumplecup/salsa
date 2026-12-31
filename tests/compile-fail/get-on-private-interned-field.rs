trait Needs: salsa::Database + salsa::Has<a::MyInterned<'static>> {}

mod a {
    #[salsa::interned]
    pub struct MyInterned<'db> {
        field: u32,
    }
}

fn test<'db, 'b>(
    session: &mut salsa::Session<'db, 'b, '_, impl Needs>,
    interned: salsa::Slotted<'db, 'b, a::MyInterned<'db>>,
) {
    a::MyInterned::field_in(interned, session);
}

fn main() {}
