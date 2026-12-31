trait Needs: salsa::Database + salsa::Has<a::MyTracked<'static>> {}

mod a {
    #[salsa::tracked]
    pub struct MyTracked<'db> {
        field: u32,
    }
}

fn test<'db, 'b>(
    session: &mut salsa::Session<'db, 'b, '_, impl Needs>,
    tracked: salsa::Slotted<'db, 'b, a::MyTracked<'db>>,
) {
    a::MyTracked::field_in(tracked, session);
}

fn main() {}
