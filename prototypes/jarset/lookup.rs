//! Prototype 3: what finding "the ingredient of jar J" costs. A: today (static cache holding nonce+index, then the registry, then a downcast).
//! B: the storage holds its ingredients as a typed list, and `HasJar<J>` projects the field.
use std::any::Any;
use std::hint::black_box;
use std::sync::atomic::{AtomicU64, Ordering};

pub struct IngA { pub v: u64 }
pub struct IngB { pub v: u64 }

// ---- A: erased registry, static cache ---------------------------------------------------------------------------------------
pub struct StorageA { nonce: u64, ingredients: Vec<Box<dyn Any + Send + Sync>> }
static CACHE_A: AtomicU64 = AtomicU64::new(0); // (nonce << 32) | (index + 1)
#[inline(never)]
pub fn get_a(s: &StorageA) -> &IngB {
    let packed = CACHE_A.load(Ordering::Relaxed);
    let index = if packed >> 32 == s.nonce && packed as u32 != 0 { (packed as u32 - 1) as usize } else { cold_a(s) };
    s.ingredients[index].downcast_ref::<IngB>().unwrap()
}
#[cold] #[inline(never)]
fn cold_a(s: &StorageA) -> usize {
    let i = s.ingredients.iter().position(|b| b.is::<IngB>()).unwrap();
    CACHE_A.store((s.nonce << 32) | (i as u64 + 1), Ordering::Relaxed);
    i
}

// ---- B: typed list, projection ----------------------------------------------------------------------------------------------
pub struct Cons<H, T> { pub h: H, pub t: T }
pub struct Nil;
pub struct Here; pub struct There<I>(std::marker::PhantomData<I>);
pub trait Proj<J, I> { fn proj(&self) -> &J; }
impl<J, T> Proj<J, Here> for Cons<J, T> { #[inline(always)] fn proj(&self) -> &J { &self.h } }
impl<J, H, T: Proj<J, I>, I> Proj<J, There<I>> for Cons<H, T> { #[inline(always)] fn proj(&self) -> &J { self.t.proj() } }
pub struct StorageB<L> { pub list: L }
#[inline(never)]
pub fn get_b<I>(s: &StorageB<Cons<IngA, Cons<IngB, Nil>>>) -> &IngB where Cons<IngA, Cons<IngB, Nil>>: Proj<IngB, I> { s.list.proj() }

fn main() {
    let n: u64 = std::env::args().nth(1).and_then(|a| a.parse().ok()).unwrap_or(1);
    let a = StorageA { nonce: 7, ingredients: vec![Box::new(IngA { v: 1 }), Box::new(IngB { v: 2 })] };
    let b = StorageB { list: Cons { h: IngA { v: 1 }, t: Cons { h: IngB { v: 2 }, t: Nil } } };
    let which = std::env::args().nth(2).unwrap_or_default();
    let mut sum = 0u64;
    if which == "a" { for _ in 0..n { sum += black_box(get_a(black_box(&a))).v; } }
    else { for _ in 0..n { sum += black_box(get_b::<There<Here>>(black_box(&b))).v; } }
    println!("{sum}");
}
