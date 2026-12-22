use up::*;
pub struct Good;
impl Database for Good { fn names(&self) -> Vec<&'static str> { vec![] } }
impl HasJar<NumberJar> for Good {}
impl HasJar<DoubleJar> for Good {}
pub struct Inv;
impl Database for Inv { fn names(&self) -> Vec<&'static str> { vec![] } }
impl Inventory for Inv {}
fn main() {
    println!("{}", double(&Good, &Number::new(&Good, 5)));
    println!("{}", double(&Inv, &Number::new(&Inv, 5)));
}
