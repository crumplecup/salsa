//! Prototype: the registry with its capacity in the type.
//!
//! `Vec<Box<dyn T>>` indexed by a `u32`: one bounds check per lookup (`cmp; jae panic`).
//! `Directory`: `[Option<Box<[Option<Box<dyn T>>; SLOTS]>>; CHUNKS]` indexed by `Index`, whose two halves are `Chunk` (< CHUNKS) and
//! `Slot` (< SLOTS) by construction, so the two array accesses have no bounds check, and what is left is whether the entry is there.
//!
//! The question this answers: what does the lookup compile to, and is the left-over (occupancy) the same one check as before?
//!
//! Build: `rustc -O --crate-type=lib --emit=asm -o capacity.s capacity.rs` (scratch), read `vec_lookup` and `dir_lookup`.

pub trait Ingredient {
    fn name(&self) -> u32;
}

pub const CHUNK_BITS: u32 = 4; // 16 chunks
pub const SLOT_BITS: u32 = 8; // of 256 entries: 4096 ingredients, what a packed edge holds (12 bits)
pub const CHUNKS: usize = 1 << CHUNK_BITS;
pub const SLOTS: usize = 1 << SLOT_BITS;

/// A chunk number below `CHUNKS`, by construction: the mask is the type's range.
#[derive(Clone, Copy)]
pub struct Chunk(u8);
/// A slot number below `SLOTS`, by construction.
#[derive(Clone, Copy)]
pub struct Slot(u8);

/// A number below `CHUNKS * SLOTS`: its two halves are typed, so indexing by them cannot be out of range.
#[derive(Clone, Copy)]
pub struct Index(u16);

impl Index {
    /// Every `u32` is taken to the capacity, as `IngredientIndex::from_stored` does.
    #[inline(always)]
    pub const fn from_stored(v: u32) -> Self {
        Index((v & ((CHUNKS * SLOTS - 1) as u32)) as u16)
    }
    #[inline(always)]
    pub const fn chunk(self) -> Chunk {
        Chunk((self.0 >> SLOT_BITS) as u8)
    }
    #[inline(always)]
    pub const fn slot(self) -> Slot {
        Slot(self.0 as u8)
    }
}

pub struct Directory {
    chunks: [Option<Box<[Option<Box<dyn Ingredient>>; SLOTS]>>; CHUNKS],
}

impl Directory {
    #[inline(always)]
    pub fn get(&self, index: Index) -> Option<&dyn Ingredient> {
        // `% CHUNKS` and `% SLOTS` say to the compiler what the types say to us: both are in range.
        let chunk = self.chunks[index.chunk().0 as usize % CHUNKS].as_deref()?;
        chunk[index.slot().0 as usize % SLOTS].as_deref()
    }
}

#[inline(never)]
pub fn vec_lookup(v: &Vec<Box<dyn Ingredient>>, i: u32) -> u32 {
    v[i as usize].name()
}

#[inline(never)]
pub fn dir_lookup(d: &Directory, i: u32) -> u32 {
    match d.get(Index::from_stored(i)) {
        Some(x) => x.name(),
        None => 0,
    }
}
