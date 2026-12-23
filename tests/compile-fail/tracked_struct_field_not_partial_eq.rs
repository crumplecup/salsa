#[salsa::tracked]
struct MyInput<'db> {
    field: NotPartialEq,
}

#[derive(Clone, Debug, Hash)]
struct NotPartialEq;

fn main() {}
