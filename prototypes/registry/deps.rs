//! Prototype: jars bring their dependencies. No phases, no ordering, no `MissingStruct`.
//!
//! | guarantee                                    | type            | issued by                                          |
//! |----------------------------------------------|-----------------|----------------------------------------------------|
//! | this index names a filled slot, for good     | `Tag`           | `Registrar::add_jar` (the one place)               |
//! | this tag is a struct's, and has a column row | `StructTag`     | `Registrar::add_struct_jar`                        |
//! | a jar's dependencies are in                  | `J::Deps`       | `Jar::dependencies`, run by `add_jar` before `J`   |
//! | nothing grows any more                       | `Sealed`        | `Registrar::seal`                                  |
//!
//! `register_column` takes a `StructTag`, which exists only after the struct's jar was added, so the row is there. A function
//! jar added first adds its struct jar first, so the order the jars were given in is not a fact anything depends on.

use std::any::TypeId;
use std::collections::HashMap;

pub trait Ingredient {
    fn name(&self) -> &'static str;
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Tag(u32);

#[derive(Clone, Copy, Debug)]
pub struct StructTag(Tag);

pub trait Jar: 'static {
    /// What this jar needs registered before it, as tags.
    type Deps;

    /// Adds what this jar depends on (idempotent), and says where it is.
    fn dependencies(registrar: &mut Registrar) -> Self::Deps;

    /// Makes the ingredients of the jar. `first` is the index of the first.
    fn create(registrar: &mut Registrar, first: Tag, deps: Self::Deps) -> Vec<Box<dyn Ingredient>>;
}

/// A jar that is a struct's: it has a row of columns.
pub trait StructJar: Jar<Deps = ()> {}

pub struct Registrar {
    entries: Vec<Box<dyn Ingredient>>,
    jars: HashMap<TypeId, Tag>,
    /// One row per struct, made when the struct's jar is added.
    columns: HashMap<u32, Vec<&'static str>>,
    order: Vec<&'static str>,
}

impl Registrar {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            jars: HashMap::new(),
            columns: HashMap::new(),
            order: Vec::new(),
        }
    }

    /// Adds `J` after its dependencies, once. The index of a jar is taken after its dependencies are in, so a dependency cannot take it.
    pub fn add_jar<J: Jar>(&mut self) -> Tag {
        if let Some(&tag) = self.jars.get(&TypeId::of::<J>()) {
            return tag;
        }
        let deps = J::dependencies(self);
        let first = Tag(self.entries.len() as u32);
        let made = J::create(self, first, deps);
        self.order.push(std::any::type_name::<J>());
        // Registered before its ingredients are pushed: a jar that creates others while it is made would see itself in.
        self.jars.insert(TypeId::of::<J>(), first);
        for ingredient in made {
            self.entries.push(ingredient);
        }
        first
    }

    pub fn add_struct_jar<J: StructJar>(&mut self) -> StructTag {
        let tag = self.add_jar::<J>();
        self.columns.entry(tag.0).or_default();
        StructTag(tag)
    }

    pub fn register_column(&mut self, on: StructTag, column: &'static str) {
        // The row is there: `StructTag` is made by `add_struct_jar`, which makes it.
        self.columns.get_mut(&on.0.0).expect("a struct tag has a row").push(column);
    }

    pub fn seal(self) -> Sealed {
        Sealed {
            entries: self.entries.into_boxed_slice(),
            columns: self.columns,
            order: self.order,
        }
    }
}

pub struct Sealed {
    entries: Box<[Box<dyn Ingredient>]>,
    columns: HashMap<u32, Vec<&'static str>>,
    pub order: Vec<&'static str>,
}

impl Sealed {
    pub fn get(&self, tag: Tag) -> &dyn Ingredient {
        self.entries[tag.0 as usize].as_ref()
    }
    pub fn columns_of(&self, on: StructTag) -> &[&'static str] {
        self.columns.get(&on.0.0).map_or(&[], |c| c)
    }
}

struct Named(&'static str);
impl Ingredient for Named {
    fn name(&self) -> &'static str {
        self.0
    }
}

struct SJar;
impl Jar for SJar {
    type Deps = ();
    fn dependencies(_: &mut Registrar) {}
    fn create(_: &mut Registrar, _: Tag, _: ()) -> Vec<Box<dyn Ingredient>> {
        vec![Box::new(Named("struct"))]
    }
}
impl StructJar for SJar {}

struct FnJar;
impl Jar for FnJar {
    type Deps = StructTag;
    fn dependencies(r: &mut Registrar) -> StructTag {
        r.add_struct_jar::<SJar>()
    }
    fn create(r: &mut Registrar, _: Tag, on: StructTag) -> Vec<Box<dyn Ingredient>> {
        r.register_column(on, "fn.col");
        vec![Box::new(Named("fn"))]
    }
}

fn main() {
    // The function jar is added FIRST: today that is a panic or an ordering the sort must provide.
    let mut r = Registrar::new();
    let f = r.add_jar::<FnJar>();
    let s = r.add_struct_jar::<SJar>(); // already in: idempotent
    r.add_jar::<FnJar>();
    let sealed = r.seal();
    assert_eq!(sealed.get(s.0).name(), "struct");
    assert_eq!(sealed.get(f).name(), "fn");
    assert_eq!(sealed.columns_of(s), ["fn.col"]);
    assert_eq!(sealed.order.len(), 2);
    println!("ok: struct at {:?}, fn at {:?}", s.0, f);
    // Does not compile: `register_column(StructTag(..))` (private tuple field), `Sealed::add_jar`, `Tag(7)` from outside.
}
