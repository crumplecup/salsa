//! A miniature of salsa's surface with a generative database brand.
//!
//! `'b` is the identity of one database: it is made by `scope`, fresh for each call, and invariant, so
//! two databases cannot share it. `'r` is a shared borrow of a database, as `'db` is today: it is what
//! stops a tracked handle from living across a `&mut` setter.
#![allow(dead_code)]

use std::collections::HashMap;
use std::marker::PhantomData;
use std::sync::Mutex;

/// Invariant in `'b`: it can neither be shortened nor lengthened, so it is exactly one database's.
#[derive(Clone, Copy)]
pub struct Brand<'b>(PhantomData<fn(&'b ()) -> &'b ()>);

impl Brand<'_> {
    fn new() -> Self {
        Brand(PhantomData)
    }
}

pub struct Db<'b> {
    _brand: Brand<'b>,
    inputs: Mutex<Vec<i32>>,
    memo: Mutex<HashMap<u32, i32>>,
    revision: u64,
}

/// Runs `f` with a database that nothing else's handles are of.
pub fn scope<R>(f: impl for<'b> FnOnce(&mut Db<'b>) -> R) -> R {
    let mut db = Db {
        _brand: Brand::new(),
        inputs: Mutex::default(),
        memo: Mutex::default(),
        revision: 0,
    };
    f(&mut db)
}

/// An input: it lives as long as the database does, across revisions, as an input's handle does.
#[derive(Clone, Copy)]
pub struct Cell<'b> {
    id: u32,
    _brand: Brand<'b>,
}

/// A tracked struct: of one database, and of one revision, which is the shared borrow `'r`.
#[derive(Clone, Copy)]
pub struct Foo<'b, 'r> {
    id: u32,
    _brand: Brand<'b>,
    _revision: PhantomData<&'r ()>,
}

impl<'b> Db<'b> {
    pub fn new_cell(&self, value: i32) -> Cell<'b> {
        let mut inputs = self.inputs.lock().unwrap();
        inputs.push(value);
        Cell {
            id: (inputs.len() - 1) as u32,
            _brand: Brand::new(),
        }
    }

    pub fn get(&self, cell: Cell<'b>) -> i32 {
        self.inputs.lock().unwrap()[cell.id as usize]
    }

    /// A setter: it needs the database exclusively, so no `Foo<'b, 'r>` of this revision is alive.
    pub fn set(&mut self, cell: Cell<'b>, value: i32) {
        self.inputs.get_mut().unwrap()[cell.id as usize] = value;
        self.memo.get_mut().unwrap().clear();
        self.revision += 1;
    }

    pub fn tracked<'r>(&'r self, cell: Cell<'b>) -> Foo<'b, 'r> {
        Foo {
            id: cell.id,
            _brand: Brand::new(),
            _revision: PhantomData,
        }
    }

    /// A query: its memo is looked up by an id that is of this database, because its type says so.
    pub fn double<'r>(&'r self, foo: Foo<'b, 'r>) -> i32 {
        let mut memo = self.memo.lock().unwrap();
        *memo
            .entry(foo.id)
            .or_insert_with(|| self.inputs.lock().unwrap()[foo.id as usize] * 2)
    }
}

/// What a user's own database trait looks like: the brand is a parameter of it.
pub trait HasDb<'b> {
    fn db(&self) -> &Db<'b>;
}

impl<'b> HasDb<'b> for Db<'b> {
    fn db(&self) -> &Db<'b> {
        self
    }
}

/// A user's query function over a trait object, as the macros would write it.
pub fn user_query<'b, 'r>(db: &'r dyn HasDb<'b>, foo: Foo<'b, 'r>) -> i32 {
    db.db().double(foo)
}
