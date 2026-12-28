use salsa::Pinned;

#[salsa::interned]
struct Name<'db> {
    text: String,
}

type Kept<Is> = Pinned<Name<'static>, Is>;

/// The macro looks for the field written `Pinned<..>`: an alias is not found, so its pin would never be given back.
#[salsa::interned]
struct Holds<'db, Is: 'static> {
    name: Kept<Is>,
}

fn main() {}
