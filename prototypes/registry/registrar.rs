//! Prototype: the registrar, three phases, and what they make unrepresentable.
//!
//! | guarantee                                         | type                 | issued by                              |
//! |---------------------------------------------------|----------------------|----------------------------------------|
//! | this index names a filled slot, for good          | `Tag`                | `Registrar::push*` (the one place)     |
//! | this tag is a struct's                            | `StructTag`          | `Registrar<Structs>::push_struct`      |
//! | the structs are all in: a function may ask for one| `Registrar<Functions>`| `Registrar<Structs>::close_structs`   |
//! | nothing grows any more                            | `Sealed`             | `Registrar<Functions>::seal`           |
//!
//! Misuse that no longer compiles: asking for a struct in the `Structs` phase (it may not be there yet); pushing a struct in the
//! `Functions` phase (the columns would grow after a function has read them); any `push` on `Sealed`.

use std::any::TypeId;
use std::collections::HashMap;
use std::marker::PhantomData;

pub trait Ingredient {
    fn name(&self) -> &'static str;
}

/// The tag. Only the registrar makes one.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Tag(u32);

/// A tag that is a struct's: the key of the column table, so indexing it cannot go past the table.
#[derive(Clone, Copy, Debug)]
pub struct StructTag(Tag);

pub struct Structs;
pub struct Functions;

pub struct Registrar<P> {
    entries: Vec<Box<dyn Ingredient>>,
    struct_of: HashMap<TypeId, StructTag>,
    /// One row per struct, made when the struct is pushed: the function phase only pushes into rows that are there.
    columns: Vec<Vec<&'static str>>,
    phase: PhantomData<P>,
}

#[derive(Debug)]
pub struct MissingStruct(pub &'static str);

impl Registrar<Structs> {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            struct_of: HashMap::new(),
            columns: Vec::new(),
            phase: PhantomData,
        }
    }

    pub fn push_struct(&mut self, id: TypeId, ingredient: Box<dyn Ingredient>) -> StructTag {
        let tag = StructTag(Tag(self.entries.len() as u32));
        self.entries.push(ingredient);
        self.columns.push(Vec::new());
        self.struct_of.insert(id, tag);
        tag
    }

    /// Every struct is in: the structs are fixed, and a function may ask for one.
    pub fn close_structs(self) -> Registrar<Functions> {
        Registrar {
            entries: self.entries,
            struct_of: self.struct_of,
            columns: self.columns,
            phase: PhantomData,
        }
    }
}

impl Registrar<Functions> {
    /// The struct of type `id`, which is in, or the typed error that says it is not: no ordering to rely on, no panic.
    pub fn struct_of(&self, id: TypeId, name: &'static str) -> Result<StructTag, MissingStruct> {
        self.struct_of.get(&id).copied().ok_or(MissingStruct(name))
    }

    pub fn push_function(&mut self, ingredient: Box<dyn Ingredient>) -> Tag {
        let tag = Tag(self.entries.len() as u32);
        self.entries.push(ingredient);
        tag
    }

    /// Hangs a column on a struct's row. The row is there because the struct was.
    pub fn register_column(&mut self, on: StructTag, column: &'static str) {
        self.columns[on.0.0 as usize].push(column);
    }

    pub fn seal(self) -> Sealed {
        Sealed {
            entries: self.entries.into_boxed_slice(),
            columns: self.columns.into_boxed_slice(),
        }
    }
}

/// Nothing grows: there is no `push`.
pub struct Sealed {
    entries: Box<[Box<dyn Ingredient>]>,
    columns: Box<[Vec<&'static str>]>,
}

impl Sealed {
    /// The one test left, for a tag of this registrar it cannot fail.
    pub fn get(&self, tag: Tag) -> &dyn Ingredient {
        self.entries[tag.0 as usize].as_ref()
    }

    pub fn columns_of(&self, on: StructTag) -> &[&'static str] {
        &self.columns[on.0.0 as usize]
    }
}

struct Named(&'static str);
impl Ingredient for Named {
    fn name(&self) -> &'static str {
        self.0
    }
}

struct S;
struct F;

pub fn build() -> Result<Sealed, MissingStruct> {
    let mut r = Registrar::new();
    let s = r.push_struct(TypeId::of::<S>(), Box::new(Named("S")));
    let mut r = r.close_structs();
    let found = r.struct_of(TypeId::of::<S>(), "S")?;
    let f = r.push_function(Box::new(Named("F")));
    r.register_column(found, "F.col");
    let _ = (s, f, TypeId::of::<F>());
    Ok(r.seal())
}

fn main() {
    let sealed = build().unwrap();
    assert_eq!(sealed.get(Tag(1)).name(), "F");
    assert_eq!(sealed.columns_of(StructTag(Tag(0))), ["F.col"]);
    // These do not compile; kept as the claim being tested:
    //   Registrar::new().struct_of(..)            // no such method in the Structs phase
    //   r.push_struct(..) after close_structs()   // no such method in the Functions phase
    //   sealed.push(..)                           // no such method on Sealed
    println!("ok");
}
