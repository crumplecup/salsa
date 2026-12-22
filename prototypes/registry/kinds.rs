//! Prototype: an index that says its kind, and a key that composes it.
//!
//! | guarantee                              | type                  | issued by                                   |
//! |----------------------------------------|-----------------------|---------------------------------------------|
//! | a number names an entry                | `Index<Any>`          | `Registry::admit` (cold, from outside)      |
//! | the entry is of kind K                 | `Index<K>`            | the registrant of K, or `Registry::narrow`  |
//! | a key of a function                    | `Key<Function>`       | `Index<Function>::key(id)`                  |
//! | a function ingredient, no kind check   | `&dyn FunctionLike`   | `Registry::function(Index<Function>)`       |

use std::marker::PhantomData;

mod kinds {
    use super::*;

    mod sealed {
        pub trait Sealed {}
    }
    pub trait Kind: sealed::Sealed {
        const TAG: u8;
    }
    pub struct Any;
    pub struct Function;
    pub struct Struct;
    impl sealed::Sealed for Any {}
    impl sealed::Sealed for Function {}
    impl sealed::Sealed for Struct {}
    impl Kind for Any {
        const TAG: u8 = 0;
    }
    impl Kind for Function {
        const TAG: u8 = 1;
    }
    impl Kind for Struct {
        const TAG: u8 = 2;
    }

    /// A number that names an entry, and says the kind of the entry. Four bytes, as today's index is.
    pub struct Index<K = Any>(u32, PhantomData<fn() -> K>);
    impl<K> Clone for Index<K> {
        fn clone(&self) -> Self {
            *self
        }
    }
    impl<K> Copy for Index<K> {}
    impl<K> PartialEq for Index<K> {
        fn eq(&self, o: &Self) -> bool {
            self.0 == o.0
        }
    }
    impl<K> std::fmt::Debug for Index<K> {
        fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            write!(f, "Index({})", self.0)
        }
    }
    impl<K> Index<K> {
        /// Forgets the kind: free, and the way back is `Registry::narrow`.
        pub fn erase(self) -> Index<Any> {
            Index(self.0, PhantomData)
        }
        pub fn as_u32(self) -> u32 {
            self.0
        }
    }
    impl Index<Function> {
        pub fn key(self, id: u64) -> Key<Function> {
            Key { index: self, id }
        }
    }

    /// An index and an id: of the kind of its index.
    pub struct Key<K = Any> {
        index: Index<K>,
        id: u64,
    }
    impl<K> Clone for Key<K> {
        fn clone(&self) -> Self {
            *self
        }
    }
    impl<K> Copy for Key<K> {}
    impl<K> Key<K> {
        pub fn index(self) -> Index<K> {
            self.index
        }
        pub fn id(self) -> u64 {
            self.id
        }
        pub fn erase(self) -> Key<Any> {
            Key { index: self.index.erase(), id: self.id }
        }
    }

    pub trait FunctionLike {
        fn name(&self) -> &str;
    }
    pub trait StructLike {
        fn name(&self) -> &str;
    }

    enum Entry {
        Function(Box<dyn FunctionLike>),
        Struct(Box<dyn StructLike>),
    }

    pub struct Registry {
        entries: Vec<Entry>,
    }

    impl Registry {
        pub fn new() -> Self {
            Self { entries: Vec::new() }
        }
        /// The registrant of a function knows it is one: the index it is given says so.
        pub fn push_function(&mut self, build: impl FnOnce(Index<Function>) -> Box<dyn FunctionLike>) -> Index<Function> {
            let index = Index(self.entries.len() as u32, PhantomData);
            self.entries.push(Entry::Function(build(index)));
            index
        }
        pub fn push_struct(&mut self, build: impl FnOnce(Index<Struct>) -> Box<dyn StructLike>) -> Index<Struct> {
            let index = Index(self.entries.len() as u32, PhantomData);
            self.entries.push(Entry::Struct(build(index)));
            index
        }
        /// Cold: a number from outside names an entry or it does not.
        pub fn admit(&self, raw: u32) -> Option<Index<Any>> {
            ((raw as usize) < self.entries.len()).then_some(Index(raw, PhantomData))
        }
        /// Cold: the one check of a kind, for an index that did not come from its registrant.
        pub fn narrow<K: Kind>(&self, index: Index<Any>) -> Option<Index<K>> {
            let tag = match self.entries.get(index.0 as usize)? {
                Entry::Function(_) => Function::TAG,
                Entry::Struct(_) => Struct::TAG,
            };
            (tag == K::TAG || K::TAG == Any::TAG).then_some(Index(index.0, PhantomData))
        }
        /// Hot, and no kind check: the type of the index says the entry is a function. (The match's other arm is not reachable by a
        /// value of this type; in the real registry the functions' storage is the typed side of the registry and there is no match.)
        pub fn function(&self, index: Index<Function>) -> &dyn FunctionLike {
            match &self.entries[index.0 as usize] {
                Entry::Function(f) => &**f,
                Entry::Struct(_) => unreachable!("a Function index names a function"),
            }
        }
    }
}
use kinds::*;

struct F(&'static str);
impl FunctionLike for F {
    fn name(&self) -> &str {
        self.0
    }
}
struct S(&'static str);
impl StructLike for S {
    fn name(&self) -> &str {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn registry() -> (Registry, Index<Struct>, Index<Function>) {
        let mut r = Registry::new();
        let s = r.push_struct(|_| Box::new(S("input")));
        let f = r.push_function(|_| Box::new(F("query")));
        (r, s, f)
    }

    #[test]
    fn a_function_key_finds_its_function_with_no_kind_check() {
        let (r, _, f) = registry();
        let key: Key<Function> = f.key(7);
        assert_eq!(r.function(key.index()).name(), "query");
    }

    #[test]
    fn the_size_of_an_index_and_a_key_is_what_they_were() {
        assert_eq!(std::mem::size_of::<Index<Function>>(), 4);
        assert_eq!(std::mem::size_of::<Key<Function>>(), 16); // u32 + u64 padded: as the real DatabaseKeyIndex is (u32 + Id)
        assert_eq!(std::mem::size_of::<Index<Any>>(), std::mem::size_of::<Index<Struct>>());
    }

    #[test]
    fn a_number_from_outside_is_admitted_then_narrowed_once() {
        let (r, s, f) = registry();
        let outside = r.admit(f.as_u32()).expect("names an entry");
        assert!(r.narrow::<Function>(outside).is_some());
        assert!(r.narrow::<Struct>(outside).is_none(), "the function is not a struct");
        assert!(r.narrow::<Function>(s.erase()).is_none(), "the struct is not a function");
        assert!(r.admit(2).is_none());
    }
}

fn main() {}
