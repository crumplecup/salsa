//! Prototype: the registry as guarantees that are types.
//!
//! Each guarantee is a type that only this module can make:
//!
//! | guarantee                                        | type            | issued by                         |
//! |--------------------------------------------------|-----------------|-----------------------------------|
//! | this number names an entry of this registry      | `Index`         | `push`, `admit`                   |
//! | the registry only grows: an `Index` stays valid  | (no remove API) | the type has no way to shrink it  |
//! | this entry is exclusively held, out of the rest  | `Lease`         | `Registry::split`                 |
//! | this index is not the held one                   | `OtherIndex`    | `Others::classify`                |
//! | the held index                                   | `Held` (ZST)    | `Others::classify`                |
//!
//! Nothing here removes an entry, so there is no gap and no put-back: the lease and `Others` are two borrows of one `Vec`, and the
//! registry is whole when they end, because the borrow ends.

mod registry {
    use std::marker::PhantomData;

    pub trait Ingredient {
        fn index(&self) -> Index;
    }

    /// A number that names an entry. Only this module makes one.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub struct Index(u32);

    impl Index {
        pub fn as_u32(self) -> u32 {
            self.0
        }
    }

    pub struct Registry {
        entries: Vec<Box<dyn Ingredient>>,
    }

    impl Registry {
        pub fn new() -> Self {
            Self { entries: Vec::new() }
        }

        /// Adds an ingredient built for the index it will have: the index is not predicted and then asserted.
        pub fn push(&mut self, build: impl FnOnce(Index) -> Box<dyn Ingredient>) -> Index {
            let index = Index(self.entries.len() as u32);
            let ingredient = build(index);
            assert_eq!(ingredient.index(), index); // still a check here: closed in step 2 by the builder being given a `Slot`
            self.entries.push(ingredient);
            index
        }

        /// The cold boundary for a number from outside (a saved state): `None` if it names nothing.
        pub fn admit(&self, raw: u32) -> Option<Index> {
            ((raw as usize) < self.entries.len()).then_some(Index(raw))
        }

        /// The hot lookup. Infallible for an `Index` of this registry (branding it to one registry is step 2).
        pub fn get(&self, index: Index) -> &dyn Ingredient {
            &*self.entries[index.0 as usize]
        }

        /// Exchanges the registry's borrow for the guarantees of a decode: an exclusive lease of one entry, and the others.
        pub fn split(&mut self, index: Index) -> (Lease<'_>, Others<'_>) {
            let (before, rest) = self.entries.split_at_mut(index.0 as usize);
            let (held, after) = rest.split_first_mut().expect("an Index names an entry");
            (Lease { ingredient: &mut **held }, Others { before, after, held: index })
        }
    }

    /// The entry is exclusively ours, and the others cannot reach it.
    pub struct Lease<'a> {
        ingredient: &'a mut dyn Ingredient,
    }

    impl<'a> Lease<'a> {
        pub fn ingredient(&mut self) -> &mut dyn Ingredient {
            self.ingredient
        }
    }

    /// The held index, as a type that is only made by `classify`.
    pub struct Held(());

    /// An index that is not the held one: only `Others` accepts it, and its lookup is infallible.
    #[derive(Clone, Copy)]
    pub struct OtherIndex<'o>(Index, PhantomData<&'o ()>);

    pub enum Pick<'o> {
        Held(Held),
        Other(OtherIndex<'o>),
    }

    pub struct Others<'a> {
        before: &'a [Box<dyn Ingredient>],
        after: &'a [Box<dyn Ingredient>],
        held: Index,
    }

    impl<'a> Others<'a> {
        /// The one place an index meets the lease: a `match`, not a `None` to handle everywhere.
        pub fn classify(&self, index: Index) -> Pick<'_> {
            if index == self.held {
                Pick::Held(Held(()))
            } else {
                Pick::Other(OtherIndex(index, PhantomData))
            }
        }

        pub fn get(&self, other: OtherIndex<'_>) -> &dyn Ingredient {
            let i = other.0 .0 as usize;
            let held = self.held.0 as usize;
            // `classify` proved `i != held`, so exactly one of the two slices has it.
            if i < held { &*self.before[i] } else { &*self.after[i - held - 1] }
        }
    }
}

use registry::*;

struct Named(Index, &'static str);
impl Ingredient for Named {
    fn index(&self) -> Index {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn registry() -> (Registry, [Index; 4]) {
        let mut r = Registry::new();
        let names = ["input", "tracked", "fn", "interned"];
        let ix = names.map(|n| r.push(|i| Box::new(Named(i, n))));
        (r, ix)
    }

    /// The repro of bachata step 1: while one is held, an index finds its own ingredient.
    #[test]
    fn positions_do_not_move_while_one_is_held() {
        let (mut r, ix) = registry();
        let (mut lease, others) = r.split(ix[1]);
        assert_eq!(lease.ingredient().index(), ix[1]);
        for i in [ix[0], ix[2], ix[3]] {
            let Pick::Other(o) = others.classify(i) else { panic!("{i:?} is not held") };
            assert_eq!(others.get(o).index(), i);
        }
    }

    #[test]
    fn the_held_index_is_a_match_arm_not_a_lookup() {
        let (mut r, ix) = registry();
        let (_lease, others) = r.split(ix[2]);
        assert!(matches!(others.classify(ix[2]), Pick::Held(_)));
    }

    #[test]
    fn the_registry_is_whole_when_the_borrows_end() {
        let (mut r, ix) = registry();
        {
            let (_lease, _others) = r.split(ix[0]);
        }
        for i in ix {
            assert_eq!(r.get(i).index(), i);
        }
    }

    #[test]
    fn an_outside_number_is_admitted_once_or_refused() {
        let (r, _) = registry();
        assert!(r.admit(3).is_some());
        assert!(r.admit(4).is_none());
    }
}

fn main() {}
