// Ensure the `salsa::tracked` attribute macro doesn't conflict with local
// redefinition of the `Result` type.
//
// See: https://github.com/salsa-rs/salsa/pull/1025

/// An error of the user's own, which a failure can be made into.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Error(String);

impl From<salsa::Failed> for Error {
    fn from(failed: salsa::Failed) -> Self {
        Self(failed.to_string())
    }
}

type Result<T> = std::result::Result<T, Error>;

#[salsa::tracked(returns(clone))]
fn example_query(_db: &impl salsa::Database) -> Result<()> {
    Ok(())
}

fn main() {
    println!("Hello, world!");
}
