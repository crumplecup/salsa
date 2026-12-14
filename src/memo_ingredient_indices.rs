use crate::table::memo::{Memo, MemoEntryType};
use crate::zalsa::{MemoIngredientIndex, Zalsa};
use crate::{Id, IngredientIndex};
use std::marker::PhantomData;

/// An ingredient has an [ingredient index][IngredientIndex]. However, Salsa also supports
/// enums of salsa structs (and other salsa enums), and those don't have a constant ingredient index,
/// because they are not ingredients by themselves but rather composed of them. However, an enum can
/// be viewed as a *set* of [`IngredientIndex`], where each instance of the enum can belong
/// to one, potentially different, index. This is what this type represents: a set of
/// `IngredientIndex`.
#[derive(Clone)]
pub struct IngredientIndices {
    indices: Box<[IngredientIndex]>,
}

impl From<IngredientIndex> for IngredientIndices {
    #[inline]
    fn from(value: IngredientIndex) -> Self {
        Self {
            indices: Box::new([value]),
        }
    }
}

impl IngredientIndices {
    #[inline]
    pub fn empty() -> Self {
        Self {
            indices: Box::default(),
        }
    }

    pub fn merge(iter: impl IntoIterator<Item = Self>) -> Self {
        let mut indices = Vec::new();
        for index in iter {
            indices.extend(index.indices);
        }
        indices.sort_unstable();
        indices.dedup();
        Self {
            indices: indices.into_boxed_slice(),
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = IngredientIndex> + '_ {
        self.indices.iter().copied()
    }
}

pub trait NewMemoIngredientIndices {
    /// Registers the memo of `ingredient` for each of the structs, as a memo of the type `entry`
    /// says: the type of what is stored at each index is what is registered with it.
    fn create(
        zalsa: &mut Zalsa,
        struct_indices: IngredientIndices,
        ingredient: IngredientIndex,
        entry: MemoEntryType,
    ) -> Self;
}

impl NewMemoIngredientIndices for MemoIngredientIndices {
    fn create(
        zalsa: &mut Zalsa,
        struct_indices: IngredientIndices,
        ingredient: IngredientIndex,
        entry: MemoEntryType,
    ) -> Self {
        let Some(&last) = struct_indices.indices.last() else {
            unreachable!("Attempting to construct struct memo mapping for non tracked function?")
        };

        let mut indices = Vec::new();
        indices.resize(
            (last.as_u32() as usize) + 1,
            MemoIngredientIndex::from_usize((u32::MAX - 1) as usize),
        );

        for &struct_ingredient in &struct_indices.indices {
            let memo_ingredient_index =
                zalsa.next_memo_ingredient_index(struct_ingredient, ingredient, entry);
            indices[struct_ingredient.as_u32() as usize] = memo_ingredient_index;
        }

        MemoIngredientIndices {
            indices: indices.into_boxed_slice(),
        }
    }
}

/// This type is to `MemoIngredientIndex` what [`IngredientIndices`] is to [`IngredientIndex`]:
/// since enums can contain different ingredient indices, they can also have different memo indices,
/// so we need to keep track of them.
///
/// This acts a map from [`IngredientIndex`] to `MemoIngredientIndex` but implemented
/// via a slice for fast lookups, trading memory for speed. With these changes, lookups are `O(1)`
/// instead of `O(n)`.
///
/// A database tends to have few ingredients (i), less function ingredients and even less
/// function ingredients targeting `#[derive(Supertype)]` enums (e).
/// While this is bounded as `O(i * e)` memory usage, the average case is significantly smaller: a
/// function ingredient targeting enums only stores a slice whose length corresponds to the largest
/// ingredient index's _value_. For example, if we have the ingredient indices `[2, 6, 17]`, then we
/// will allocate a slice whose length is `17 + 1`.
///
/// Assuming a heavy example scenario of 1000 ingredients (500 of which are function ingredients, 100
/// of which are enum targeting functions) this would come out to a maximum possibly memory usage of
/// 4bytes * 1000 * 100 ~= 0.38MB which is negligible.
pub struct MemoIngredientIndices {
    indices: Box<[MemoIngredientIndex]>,
}

impl MemoIngredientMap for MemoIngredientIndices {
    #[inline(always)]
    fn get_zalsa_id(&self, zalsa: &Zalsa, id: Id) -> MemoIngredientIndex {
        self.get(zalsa.ingredient_index(id))
    }
    #[inline(always)]
    fn get(&self, index: IngredientIndex) -> MemoIngredientIndex {
        self.indices[index.as_u32() as usize]
    }
}

#[derive(Debug)]
pub struct MemoIngredientSingletonIndex(MemoIngredientIndex);

impl MemoIngredientMap for MemoIngredientSingletonIndex {
    #[inline(always)]
    fn get_zalsa_id(&self, _: &Zalsa, _: Id) -> MemoIngredientIndex {
        self.0
    }
    #[inline(always)]
    fn get(&self, _: IngredientIndex) -> MemoIngredientIndex {
        self.0
    }
}

impl NewMemoIngredientIndices for MemoIngredientSingletonIndex {
    #[inline]
    fn create(
        zalsa: &mut Zalsa,
        indices: IngredientIndices,
        ingredient: IngredientIndex,
        entry: MemoEntryType,
    ) -> Self {
        let &[struct_ingredient] = &*indices.indices else {
            unreachable!("Attempting to construct struct memo mapping from enum?")
        };

        let memo_ingredient_index =
            zalsa.next_memo_ingredient_index(struct_ingredient, ingredient, entry);
        Self(memo_ingredient_index)
    }
}

pub trait MemoIngredientMap: Send + Sync {
    fn get_zalsa_id(&self, zalsa: &Zalsa, id: Id) -> MemoIngredientIndex;
    fn get(&self, index: IngredientIndex) -> MemoIngredientIndex;
}

/// The position of a memo of type `M` in the memo table of a salsa struct.
///
/// It is made only with the registration of the memo, which says the type of what is stored there
/// (see [`TypedMemoMap`]), so a table that is read at it holds an `M` or nothing.
#[derive(Debug)]
pub struct MemoIndex<M>(MemoIngredientIndex, PhantomData<fn() -> M>);

impl<M> Clone for MemoIndex<M> {
    #[inline(always)]
    fn clone(&self) -> Self {
        *self
    }
}

impl<M> Copy for MemoIndex<M> {}

impl<M> MemoIndex<M> {
    /// The position, without what it is the position of.
    #[inline(always)]
    pub(crate) fn untyped(self) -> MemoIngredientIndex {
        self.0
    }
}

/// A [`MemoIngredientMap`] whose indices are of the memo type `M`: it makes them by registering `M`, and
/// has no other way to make one.
pub struct TypedMemoMap<Map, M> {
    map: Map,
    memo: PhantomData<fn() -> M>,
}

impl<Map: MemoIngredientMap + NewMemoIngredientIndices, M: Memo> TypedMemoMap<Map, M> {
    /// Register the memo `M` of `ingredient` for each of the structs.
    pub fn create(
        zalsa: &mut Zalsa,
        struct_indices: IngredientIndices,
        ingredient: IngredientIndex,
    ) -> Self {
        Self {
            map: Map::create(zalsa, struct_indices, ingredient, MemoEntryType::of::<M>()),
            memo: PhantomData,
        }
    }
}

impl<Map: MemoIngredientMap, M> TypedMemoMap<Map, M> {
    #[inline(always)]
    pub(crate) fn get_zalsa_id(&self, zalsa: &Zalsa, id: Id) -> MemoIndex<M> {
        MemoIndex(self.map.get_zalsa_id(zalsa, id), PhantomData)
    }

    #[inline(always)]
    pub(crate) fn get(&self, index: IngredientIndex) -> MemoIndex<M> {
        MemoIndex(self.map.get(index), PhantomData)
    }
}
