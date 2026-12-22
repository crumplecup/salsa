//! Prototype 5: typed pages vs erased pages, for a read of slot `id` by something that knows its type.
//! A: today: one table of erased pages; a read checks the page's TypeId then casts (unsafe).
//! B: typed: the ingredient owns `Vec<Box<[T; LEN]>>`; the id's page maps to a local page index (owner proven by a typed id: no check).
//! B': same, but the owner is checked (what a bare Id costs).
use std::any::TypeId;
use std::hint::black_box;

const LEN: usize = 1024;

struct ErasedPage { type_id: TypeId, data: *const u8 }
struct Table { pages: Vec<ErasedPage>, local: Vec<(u32, u32)> /* (owner, local page) */ }
struct Typed<T> { owner: u32, pages: Vec<Box<[T; LEN]>> }

#[inline(never)]
fn read_a<T: 'static>(t: &Table, id: u32) -> &T {
    let (page, slot) = ((id as usize) / LEN, (id as usize) % LEN);
    let p = &t.pages[page];
    assert!(p.type_id == TypeId::of::<T>());
    unsafe { &*(p.data as *const T).add(slot) }
}

#[inline(never)]
fn read_b<'a, T>(t: &Table, o: &'a Typed<T>, id: u32) -> &'a T {
    let (page, slot) = ((id as usize) / LEN, (id as usize) % LEN);
    let (_owner, local) = t.local[page];
    &o.pages[local as usize][slot]
}

#[inline(never)]
fn read_b_checked<'a, T>(t: &Table, o: &'a Typed<T>, id: u32) -> &'a T {
    let (page, slot) = ((id as usize) / LEN, (id as usize) % LEN);
    let (owner, local) = t.local[page];
    assert!(owner == o.owner);
    &o.pages[local as usize][slot]
}

#[inline(never)]
fn read_d<T>(o: &Typed<T>, id: u32) -> &T {
    let (page, slot) = ((id as usize) / LEN, (id as usize) % LEN);
    &o.pages[page][slot]
}

use std::any::Any;
use std::sync::OnceLock;
struct TypedPage<T> { slots: Box<[OnceLock<T>]> }
struct AnyTable { pages: Vec<Box<dyn Any + Send + Sync>> }

#[inline(never)]
fn read_e<T: 'static>(t: &AnyTable, id: u32) -> Option<&T> {
    let (page, slot) = ((id as usize) / LEN, (id as usize) % LEN);
    t.pages.get(page)?.downcast_ref::<TypedPage<T>>()?.slots.get(slot)?.get()
}

fn main() {
    let n = 4usize;
    let mut typed = Typed::<u64> { owner: 7, pages: vec![] };
    let mut table = Table { pages: vec![], local: vec![] };
    for p in 0..n {
        typed.pages.push(Box::new([p as u64; LEN]));
        table.pages.push(ErasedPage { type_id: TypeId::of::<u64>(), data: typed.pages[p].as_ptr() as *const u8 });
        table.local.push((7, p as u32));
    }
    let mut any = AnyTable { pages: vec![] };
    for p in 0..n {
        let slots: Box<[OnceLock<u64>]> = (0..LEN).map(|_| { let c = OnceLock::new(); c.set(p as u64).unwrap(); c }).collect();
        any.pages.push(Box::new(TypedPage { slots }));
    }
    let which = std::env::args().nth(1).unwrap();
    let rounds = 100_000u32;
    let mut sum = 0u64;
    for r in 0..rounds {
        let id = black_box(r % (n * LEN) as u32);
        sum += match which.as_str() {
            "a" => *read_a::<u64>(&table, id),
            "b" => *read_b(&table, &typed, id),
            "e" => *read_e::<u64>(&any, id).unwrap(),
            "d" => *read_d(&typed, id),
            _ => *read_b_checked(&table, &typed, id),
        };
    }
    println!("{sum}");
}
