//! Prototype for `docs/planning/typed-memo-columns.md`: the erased per-slot memo table (A) against typed per-ingredient columns (B).
//!
//! A models what salsa does now: each struct slot has a one-word `MemoTable` (inline memo, or an array promoted on the second
//! query), entries are `*mut Dummy`, and a per-page list of `TypeId` is compared on every get/insert.
//! B models columns: the struct slot only has its lock; each query owns `Column<M>`, a directory of lazily allocated pages of
//! `AtomicPtr<M>`, addressed by the position the slot guard carries. No `TypeId`, no erased pointer in the column's own API.
//!
//! Both do the same slot protocol first (page type check, then the read lock of the slot), as `Table::memos::<T>` does.
//! Run one scenario per process under callgrind with `--toggle-collect=<fn>`: the functions are `#[no_mangle]` for that.
//!
//! Build: rustc --edition 2021 -C opt-level=3 -C codegen-units=1 -g -o <out> column_proto.rs

use std::any::TypeId;
use std::hint::black_box;
use std::sync::atomic::{AtomicPtr, AtomicU64, Ordering};

const PAGES: usize = 2048;
const PAGE_LEN: usize = 128;
const TYPES: usize = 4; // queries registered on the struct
const REV: u64 = 7;
const REPS: usize = 16;

struct StructS; // the slot type, for the page type check

#[allow(dead_code)]
struct Memo {
    value: u64,
    pad: [u64; 7],
}
struct Other(u64); // a second memo type, so the TypeId list is not all one type

fn split(id: u32) -> (usize, usize) {
    ((id as usize) / PAGE_LEN, (id as usize) % PAGE_LEN)
}

// ---------------------------------------------------------------- A: erased table

struct Dummy;

/// One word: 0 empty; low bit set = one inline memo (index in bits 48.., pointer in the middle); else a pointer to an array of
/// `TYPES` entries.
struct MemoTable {
    storage: AtomicPtr<Dummy>,
}

const INLINE: usize = 1;

struct ASlot {
    updated_at: AtomicU64,
    memos: MemoTable,
}
struct APage {
    type_id: TypeId,
    slots: Box<[ASlot]>,
    types: Box<[TypeId]>,
}
pub struct ATable {
    pages: Vec<APage>,
}

impl ATable {
    fn new() -> Self {
        let types: Vec<TypeId> = (0..TYPES)
            .map(|i| if i % 2 == 0 { TypeId::of::<Memo>() } else { TypeId::of::<Other>() })
            .collect();
        let pages = (0..PAGES)
            .map(|_| APage {
                type_id: TypeId::of::<StructS>(),
                slots: (0..PAGE_LEN)
                    .map(|_| ASlot {
                        updated_at: AtomicU64::new(REV),
                        memos: MemoTable { storage: AtomicPtr::new(std::ptr::null_mut()) },
                    })
                    .collect(),
                types: types.clone().into_boxed_slice(),
            })
            .collect();
        Self { pages }
    }

    #[inline(always)]
    fn slot_and_types(&self, id: u32) -> (&ASlot, &[TypeId]) {
        let (p, s) = split(id);
        let page = &self.pages[p];
        assert!(page.type_id == TypeId::of::<StructS>(), "wrong page type");
        let slot = &page.slots[s];
        assert!(slot.updated_at.load(Ordering::Acquire) == REV, "slot not locked");
        (slot, &page.types)
    }

    #[inline(always)]
    fn get<M: 'static>(&self, id: u32, index: usize) -> Option<&M> {
        let (slot, types) = self.slot_and_types(id);
        let word = slot.memos.storage.load(Ordering::Acquire);
        let ptr = if word.is_null() {
            return None;
        } else if (word as usize) & INLINE != 0 {
            if (word as usize) >> 48 != index {
                return None;
            }
            (((word as usize) & 0x0000_ffff_ffff_fffe) as *mut Dummy) as *const Dummy
        } else {
            // SAFETY (model): array of TYPES entries allocated by `promote`.
            let entries = unsafe { std::slice::from_raw_parts(word as *const AtomicPtr<Dummy>, TYPES) };
            let p = entries.get(index)?.load(Ordering::Acquire);
            if p.is_null() {
                return None;
            }
            p as *const Dummy
        };
        if types[index] != TypeId::of::<M>() {
            panic!("type mismatch");
        }
        // SAFETY (model): the TypeId was compared above.
        Some(unsafe { &*(ptr as *const M) })
    }

    #[inline(always)]
    fn insert<M: 'static>(&self, id: u32, index: usize, memo: Box<M>) {
        let (slot, types) = self.slot_and_types(id);
        if types[index] != TypeId::of::<M>() {
            panic!("type mismatch");
        }
        let raw = Box::into_raw(memo) as usize;
        let word = slot.memos.storage.load(Ordering::Acquire);
        if word.is_null() {
            let inline = (raw | INLINE) | (index << 48);
            slot.memos.storage.store(inline as *mut Dummy, Ordering::Release);
            return;
        }
        let entries: *mut AtomicPtr<Dummy> = if (word as usize) & INLINE != 0 {
            let arr: Box<[AtomicPtr<Dummy>]> = (0..TYPES).map(|_| AtomicPtr::new(std::ptr::null_mut())).collect();
            let arr = Box::leak(arr).as_mut_ptr();
            let old_index = (word as usize) >> 48;
            let old_ptr = ((word as usize) & 0x0000_ffff_ffff_fffe) as *mut Dummy;
            // SAFETY (model): arr has TYPES entries.
            unsafe { (*arr.add(old_index)).store(old_ptr, Ordering::Release) };
            slot.memos.storage.store(arr as *mut Dummy, Ordering::Release);
            arr
        } else {
            word as *mut AtomicPtr<Dummy>
        };
        // SAFETY (model): index < TYPES.
        unsafe { (*entries.add(index)).store(raw as *mut Dummy, Ordering::Release) };
    }

    /// Teardown of one slot's memos: drop everything it holds.
    fn clear(&self, id: u32) {
        let (slot, _) = self.slot_and_types(id);
        let word = slot.memos.storage.swap(std::ptr::null_mut(), Ordering::AcqRel);
        if word.is_null() {
            return;
        }
        if (word as usize) & INLINE != 0 {
            let index = (word as usize) >> 48;
            let p = ((word as usize) & 0x0000_ffff_ffff_fffe) as *mut Dummy;
            self.drop_typed(index, p);
        } else {
            for i in 0..TYPES {
                // SAFETY (model): array of TYPES entries.
                let p = unsafe { (*(word as *const AtomicPtr<Dummy>).add(i)).load(Ordering::Acquire) };
                if !p.is_null() {
                    self.drop_typed(i, p);
                }
            }
            // SAFETY (model): the array was leaked from a boxed slice of TYPES entries.
            drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(word as *mut AtomicPtr<Dummy>, TYPES)) });
        }
    }

    fn drop_typed(&self, index: usize, p: *mut Dummy) {
        // the registered type decides how to drop (the `to_dyn_fn` of the real table)
        // SAFETY (model): the entry was inserted as the registered type.
        unsafe {
            if index % 2 == 0 {
                drop(Box::from_raw(p as *mut Memo));
            } else {
                drop(Box::from_raw(p as *mut Other));
            }
        }
    }

    fn bytes(&self) -> usize {
        let mut total = 0;
        for page in &self.pages {
            total += std::mem::size_of_val(&*page.slots);
            for slot in page.slots.iter() {
                let w = slot.memos.storage.load(Ordering::Relaxed);
                if !w.is_null() && (w as usize) & INLINE == 0 {
                    total += TYPES * 8;
                }
            }
        }
        total
    }
}

// ---------------------------------------------------------------- B: typed columns

struct BSlot {
    updated_at: AtomicU64,
}
struct BPage {
    ing: u32,
    local: u32,
    type_id: TypeId,
    slots: Box<[BSlot]>,
}
struct BTable {
    pages: Vec<BPage>,
}

/// The proof that the slot is locked, carrying the position the columns read.
#[derive(Clone, Copy)]
struct SlotGuard {
    /// the struct ingredient (index into the column's per-struct directories) and the page's number among that ingredient's pages
    ing: usize,
    local: usize,
    slot: usize,
}

impl BTable {
    fn new() -> Self {
        let pages = (0..PAGES)
            .map(|i| BPage {
                ing: 0,
                local: i as u32,
                type_id: TypeId::of::<StructS>(),
                slots: (0..PAGE_LEN).map(|_| BSlot { updated_at: AtomicU64::new(REV) }).collect(),
            })
            .collect();
        Self { pages }
    }

    #[inline(always)]
    fn guard(&self, id: u32) -> SlotGuard {
        let (p, s) = split(id);
        let page = &self.pages[p];
        assert!(page.type_id == TypeId::of::<StructS>(), "wrong page type");
        assert!(page.slots[s].updated_at.load(Ordering::Acquire) == REV, "slot not locked");
        SlotGuard { ing: page.ing as usize, local: page.local as usize, slot: s }
    }
}

trait ErasedColumn {
    fn clear(&self, guard: SlotGuard);
    fn bytes(&self) -> usize;
}

const CHUNK: usize = 64; // pages per directory chunk

/// Per struct ingredient: a two-level directory, top level of chunk pointers, chunks of column-page pointers.
struct Dir<M> {
    top: Box<[AtomicPtr<AtomicPtr<AtomicPtr<M>>>]>,
}

struct Column<M> {
    per_struct: Box<[Dir<M>]>,
}

impl<M> Column<M> {
    fn new() -> Self {
        let top = (0..(PAGES + CHUNK - 1) / CHUNK).map(|_| AtomicPtr::new(std::ptr::null_mut())).collect();
        Self { per_struct: vec![Dir { top }].into_boxed_slice() }
    }

    #[inline(always)]
    fn get(&self, guard: SlotGuard) -> Option<&M> {
        let chunk = self.per_struct[guard.ing].top[guard.local / CHUNK].load(Ordering::Acquire);
        if chunk.is_null() {
            return None;
        }
        // SAFETY (model): a published chunk has CHUNK entries.
        let page = unsafe { (*chunk.add(guard.local % CHUNK)).load(Ordering::Acquire) };
        if page.is_null() {
            return None;
        }
        // SAFETY (model): a published page has PAGE_LEN entries and guard.slot < PAGE_LEN.
        let memo = unsafe { (*page.add(guard.slot)).load(Ordering::Acquire) };
        // SAFETY (model): the guard excludes deletion of this entry, and publication was Release.
        unsafe { memo.as_ref() }
    }

    #[inline(always)]
    fn insert(&self, guard: SlotGuard, memo: Box<M>) -> Option<Box<M>> {
        let top = &self.per_struct[guard.ing].top[guard.local / CHUNK];
        let mut chunk = top.load(Ordering::Acquire);
        if chunk.is_null() {
            let fresh: Box<[AtomicPtr<AtomicPtr<M>>]> =
                (0..CHUNK).map(|_| AtomicPtr::new(std::ptr::null_mut())).collect();
            chunk = Box::leak(fresh).as_mut_ptr();
            top.store(chunk, Ordering::Release);
        }
        // SAFETY (model): chunk has CHUNK entries.
        let entry = unsafe { &*chunk.add(guard.local % CHUNK) };
        let mut page = entry.load(Ordering::Acquire);
        if page.is_null() {
            let fresh: Box<[AtomicPtr<M>]> = (0..PAGE_LEN).map(|_| AtomicPtr::new(std::ptr::null_mut())).collect();
            page = Box::leak(fresh).as_mut_ptr();
            entry.store(page, Ordering::Release);
        }
        // SAFETY (model): as in `get`.
        let old = unsafe { (*page.add(guard.slot)).swap(Box::into_raw(memo), Ordering::AcqRel) };
        // SAFETY (model): what was there was a leaked Box<M>.
        (!old.is_null()).then(|| unsafe { Box::from_raw(old) })
    }
}

impl<M> ErasedColumn for Column<M> {
    fn clear(&self, guard: SlotGuard) {
        let chunk = self.per_struct[guard.ing].top[guard.local / CHUNK].load(Ordering::Acquire);
        if chunk.is_null() {
            return;
        }
        // SAFETY (model): as in `get`.
        let page = unsafe { (*chunk.add(guard.local % CHUNK)).load(Ordering::Acquire) };
        if page.is_null() {
            return;
        }
        // SAFETY (model): as in `get`; the write lock excludes readers.
        let old = unsafe { (*page.add(guard.slot)).swap(std::ptr::null_mut(), Ordering::AcqRel) };
        if !old.is_null() {
            // SAFETY (model): a leaked Box<M>.
            drop(unsafe { Box::from_raw(old) });
        }
    }

    fn bytes(&self) -> usize {
        let mut total = 0;
        for dir in self.per_struct.iter() {
            total += std::mem::size_of_val(&*dir.top);
            for top in dir.top.iter() {
                let chunk = top.load(Ordering::Relaxed);
                if chunk.is_null() {
                    continue;
                }
                total += CHUNK * 8;
                for i in 0..CHUNK {
                    // SAFETY (model): chunk has CHUNK entries.
                    if !unsafe { (*chunk.add(i)).load(Ordering::Relaxed) }.is_null() {
                        total += PAGE_LEN * 8;
                    }
                }
            }
        }
        total
    }
}

// ---------------------------------------------------------------- scenarios

fn ids() -> impl Iterator<Item = u32> {
    0..(PAGES * PAGE_LEN) as u32
}

/// `k` of the `TYPES` queries have run for every slot (the first k).
fn fill_a(t: &ATable, k: usize) {
    for id in ids() {
        for i in 0..k {
            if i % 2 == 0 {
                t.insert::<Memo>(id, i, Box::new(Memo { value: id as u64, pad: [0; 7] }));
            } else {
                t.insert::<Other>(id, i, Box::new(Other(id as u64)));
            }
        }
    }
}

pub struct BWorld {
    table: BTable,
    c0: Column<Memo>,
    c1: Column<Other>,
    c2: Column<Memo>,
    c3: Column<Other>,
}
impl BWorld {
    fn new() -> Self {
        Self { table: BTable::new(), c0: Column::new(), c1: Column::new(), c2: Column::new(), c3: Column::new() }
    }
    fn columns(&self) -> [&dyn ErasedColumn; TYPES] {
        [&self.c0, &self.c1, &self.c2, &self.c3]
    }
}

fn fill_b(w: &BWorld, k: usize) {
    for id in ids() {
        let g = w.table.guard(id);
        if k > 0 { w.c0.insert(g, Box::new(Memo { value: id as u64, pad: [0; 7] })); }
        if k > 1 { w.c1.insert(g, Box::new(Other(id as u64))); }
        if k > 2 { w.c2.insert(g, Box::new(Memo { value: id as u64, pad: [0; 7] })); }
        if k > 3 { w.c3.insert(g, Box::new(Other(id as u64))); }
    }
}

#[no_mangle]
#[inline(never)]
pub extern "C" fn a_hit_first(t: &ATable) -> u64 {
    let mut sum = 0;
    for _ in 0..REPS {
        for id in ids() {
            sum += t.get::<Memo>(id, 0).map_or(0, |m| m.value);
        }
    }
    sum
}
#[no_mangle]
#[inline(never)]
pub extern "C" fn a_hit_last(t: &ATable) -> u64 {
    let mut sum = 0;
    for _ in 0..REPS {
        for id in ids() {
            sum += t.get::<Other>(id, 3).map_or(0, |m| m.0);
        }
    }
    sum
}
#[no_mangle]
#[inline(never)]
pub extern "C" fn b_hit_first(w: &BWorld) -> u64 {
    let mut sum = 0;
    for _ in 0..REPS {
        for id in ids() {
            let g = w.table.guard(id);
            sum += w.c0.get(g).map_or(0, |m| m.value);
        }
    }
    sum
}
#[no_mangle]
#[inline(never)]
pub extern "C" fn b_hit_last(w: &BWorld) -> u64 {
    let mut sum = 0;
    for _ in 0..REPS {
        for id in ids() {
            let g = w.table.guard(id);
            sum += w.c3.get(g).map_or(0, |m| m.0);
        }
    }
    sum
}
const N: usize = PAGES * PAGE_LEN;
fn scatter(i: usize, r: usize) -> u32 {
    ((i * 40503 + r * 7919) % N) as u32
}
#[no_mangle]
#[inline(never)]
pub extern "C" fn a_rand(t: &ATable, idx: usize) -> u64 {
    let mut sum = 0;
    for r in 0..2 {
        for i in 0..N {
            let id = scatter(i, r);
            sum += if idx % 2 == 0 { t.get::<Memo>(id, idx).map_or(0, |m| m.value) } else { t.get::<Other>(id, idx).map_or(0, |m| m.0) };
        }
    }
    sum
}
#[no_mangle]
#[inline(never)]
pub extern "C" fn b_rand(w: &BWorld, idx: usize) -> u64 {
    let mut sum = 0;
    for r in 0..2 {
        for i in 0..N {
            let g = w.table.guard(scatter(i, r));
            sum += match idx {
                0 => w.c0.get(g).map_or(0, |m| m.value),
                _ => w.c3.get(g).map_or(0, |m| m.0),
            };
        }
    }
    sum
}
#[no_mangle]
#[inline(never)]
pub extern "C" fn a_insert(t: &ATable, k: usize) {
    fill_a(t, k)
}
#[no_mangle]
#[inline(never)]
pub extern "C" fn b_insert(w: &BWorld, k: usize) {
    fill_b(w, k)
}
#[no_mangle]
#[inline(never)]
pub extern "C" fn a_teardown(t: &ATable) {
    for id in ids() {
        t.clear(id);
    }
}
#[no_mangle]
#[inline(never)]
pub extern "C" fn b_teardown(w: &BWorld) {
    let cols = w.columns();
    for id in ids() {
        let g = w.table.guard(id);
        for c in cols {
            c.clear(g);
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let scenario = args.get(1).map(String::as_str).unwrap_or("memory");
    let k: usize = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(1);
    match scenario {
        "a_hit_first" => { let t = ATable::new(); fill_a(&t, k); black_box(a_hit_first(&t)); }
        "a_hit_last" => { let t = ATable::new(); fill_a(&t, k); black_box(a_hit_last(&t)); }
        "b_hit_first" => { let w = BWorld::new(); fill_b(&w, k); black_box(b_hit_first(&w)); }
        "b_hit_last" => { let w = BWorld::new(); fill_b(&w, k); black_box(b_hit_last(&w)); }
        "a_rand" => { let t = ATable::new(); fill_a(&t, k); black_box(a_rand(&t, if k == 1 { 0 } else { 3 })); }
        "b_rand" => { let w = BWorld::new(); fill_b(&w, k); black_box(b_rand(&w, if k == 1 { 0 } else { 3 })); }
        "a_insert" => { let t = ATable::new(); a_insert(&t, k); black_box(&t); }
        "b_insert" => { let w = BWorld::new(); b_insert(&w, k); black_box(&w); }
        "a_teardown" => { let t = ATable::new(); fill_a(&t, k); a_teardown(&t); }
        "b_teardown" => { let w = BWorld::new(); fill_b(&w, k); b_teardown(&w); }
        "memory" => {
            let slots = PAGES * PAGE_LEN;
            println!("slots={slots} memo={}B other={}B", std::mem::size_of::<Memo>(), std::mem::size_of::<Other>());
            for k in 0..=TYPES {
                let t = ATable::new();
                fill_a(&t, k);
                let w = BWorld::new();
                fill_b(&w, k);
                let a = t.bytes();
                let b = std::mem::size_of_val(&*w.table.pages[0].slots) * PAGES + w.columns().iter().map(|c| c.bytes()).sum::<usize>();
                println!("k={k} A={:.2} bytes/slot  B={:.2} bytes/slot", a as f64 / slots as f64, b as f64 / slots as f64);
            }
            // sparse: only 1 slot in 64 has memos (the first `kk` queries), spread across all pages
            for kk in [1usize, TYPES] {
                let t = ATable::new();
                let w = BWorld::new();
                for id in ids().step_by(64) {
                    let g = w.table.guard(id);
                    for i in 0..kk {
                        if i % 2 == 0 {
                            t.insert::<Memo>(id, i, Box::new(Memo { value: 1, pad: [0; 7] }));
                        } else {
                            t.insert::<Other>(id, i, Box::new(Other(1)));
                        }
                    }
                    if kk > 0 { w.c0.insert(g, Box::new(Memo { value: 1, pad: [0; 7] })); }
                    if kk > 1 { w.c1.insert(g, Box::new(Other(1))); }
                    if kk > 2 { w.c2.insert(g, Box::new(Memo { value: 1, pad: [0; 7] })); }
                    if kk > 3 { w.c3.insert(g, Box::new(Other(1))); }
                }
                let a = t.bytes();
                let b = std::mem::size_of_val(&*w.table.pages[0].slots) * PAGES + w.columns().iter().map(|c| c.bytes()).sum::<usize>();
                println!("sparse 1/64, k={kk}: A={:.2} B={:.2} bytes/slot", a as f64 / slots as f64, b as f64 / slots as f64);
            }
        }
        other => panic!("unknown scenario {other}"),
    }
}
