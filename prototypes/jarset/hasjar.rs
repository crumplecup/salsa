//! Prototype 2: jar membership as a trait on the database, `impl HasJar<J> for Db`. No index types, no list; closure bundled in a supertrait.
use std::marker::PhantomData;

pub trait Jar: 'static { const NAME: &'static str; }
pub struct Registered<J>(PhantomData<J>);

pub trait Database: Sized { fn names(&self) -> Vec<&'static str>; }
/// The database has jar `J`, and says its proof; only a `HasJar` impl (macro-written from `jars(..)`, or the inventory blanket) makes one.
pub trait HasJar<J: Jar>: Database { fn registered(&self) -> Registered<J> { Registered(PhantomData) } }

pub struct NumberJar; impl Jar for NumberJar { const NAME: &'static str = "Number"; }
pub struct DoubleJar; impl Jar for DoubleJar { const NAME: &'static str = "double"; }
pub struct QuadJar;   impl Jar for QuadJar   { const NAME: &'static str = "quad"; }

pub struct Number(u32);
impl Number {
    pub fn new<Db: HasJar<NumberJar>>(db: &Db, v: u32) -> Number { let _ = db.registered(); Number(v) }
}

/// What the macro writes for a query: its own jar and what it needs, as ONE supertrait, so callers name one bound.
pub trait DoubleDb: HasJar<DoubleJar> + HasJar<NumberJar> {}
impl<Db: HasJar<DoubleJar> + HasJar<NumberJar>> DoubleDb for Db {}
pub fn double<Db: DoubleDb>(db: &Db, n: &Number) -> u32 { let _ = HasJar::<DoubleJar>::registered(db); n.0 * 2 + Number::new(db, 0).0 }

pub trait QuadDb: DoubleDb + HasJar<QuadJar> {}
impl<Db: DoubleDb + HasJar<QuadJar>> QuadDb for Db {}
pub fn quad<Db: QuadDb>(db: &Db, n: &Number) -> u32 { double(db, n) * 2 }

// A database that lists its jars: the macro writes one impl each.
pub struct Good;
impl Database for Good { fn names(&self) -> Vec<&'static str> { vec!["Number", "double", "quad"] } }
impl HasJar<NumberJar> for Good {}
impl HasJar<DoubleJar> for Good {}
impl HasJar<QuadJar> for Good {}

// Inventory: a marker, and a blanket over it. Does coherence accept both in one crate?
pub trait Inventory: Database {}
impl<Db: Inventory, J: Jar> HasJar<J> for Db {}
pub struct Inv;
impl Database for Inv { fn names(&self) -> Vec<&'static str> { vec!["all"] } }
impl Inventory for Inv {}

#[cfg(missing)]
pub struct Bad; #[cfg(missing)] impl Database for Bad { fn names(&self) -> Vec<&'static str> { vec![] } }
#[cfg(missing)] impl HasJar<DoubleJar> for Bad {} // forgot NumberJar

fn main() {
    println!("quad = {}", quad(&Good, &Number::new(&Good, 5)));
    println!("inv quad = {}", quad(&Inv, &Number::new(&Inv, 5)));
    #[cfg(missing)]
    println!("{}", double(&Bad, &Number(1)));
}
