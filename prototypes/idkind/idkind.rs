use std::marker::PhantomData;
use std::num::NonZeroU32;

pub enum Erased {}
pub struct Id<K = Erased> { index: NonZeroU32, generation: u32, kind: PhantomData<fn() -> K> }
impl<K> Clone for Id<K> { fn clone(&self) -> Self { *self } }
impl<K> Copy for Id<K> {}

/// The kind of struct an id names; only the macro's struct types are kinds.
pub trait Kind { }
pub struct Input; pub struct Tracked;
impl Kind for Input {} impl Kind for Tracked {}

impl<K: Kind> Id<K> { pub fn erase(self) -> Id { Id { index: self.index, generation: self.generation, kind: PhantomData } } }
impl Id {
    pub fn new(i: u32) -> Self { Id { index: NonZeroU32::new(i + 1).unwrap(), generation: 0, kind: PhantomData } }
    /// The one place a kind is asserted: a table lookup that found a slot of that kind's type.
    pub fn of<K: Kind>(self, found: &Slot<K>) -> Id<K> { let _ = found; Id { index: self.index, generation: self.generation, kind: PhantomData } }
}
pub struct Slot<K>(PhantomData<K>);

fn read_input(_: Id<Input>) {}
fn main() {
    assert_eq!(std::mem::size_of::<Id<Input>>(), std::mem::size_of::<Id>());
    assert_eq!(std::mem::size_of::<Option<Id<Input>>>(), std::mem::size_of::<Id>());
    let id = Id::new(3);
    let typed = id.of(&Slot::<Input>(PhantomData));
    read_input(typed);
    read_input(id.of(&Slot::<Tracked>(PhantomData)));
}
