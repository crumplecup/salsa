use salsa::Pinned;

#[salsa::interned]
struct Name<'db> {
    text: String,
}

/// The pin of a `Pinned` that is not the whole type of its field is never given back.
#[salsa::interned]
struct Holds<'db, Is: 'static> {
    maybe: Option<Pinned<Name<'static>, Is>>,
}

fn main() {}
