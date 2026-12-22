use std::any::TypeId;
use std::hint::black_box;
use std::sync::OnceLock;
const LEN: usize = 128;

struct Erased { type_id: TypeId, owner: u32, data: *const u64, len: u32 }
unsafe impl Sync for Erased {}
unsafe impl Send for Erased {}
struct Header { owner: u32, local: u32 }
struct TypedPage { slots: [OnceLock<u64>; LEN] }
struct Owner { index: u32, pages: boxcar::Vec<TypedPage> }

#[inline(never)]
fn read_today(t: &boxcar::Vec<Erased>, id: u32) -> Option<&u64> {
    let (p, s) = ((id as usize) / LEN, (id as usize) % LEN);
    let page = t.get(p)?;
    if page.type_id != TypeId::of::<u64>() { return None; }
    if s >= page.len as usize { return None; }
    Some(unsafe { &*page.data.add(s) })
}
#[inline(never)]
fn read_typed<'a>(t: &boxcar::Vec<Header>, o: &'a Owner, id: u32) -> Option<&'a u64> {
    let (p, s) = ((id as usize) / LEN, (id as usize) % LEN);
    let h = t.get(p)?;
    if h.owner != o.index { return None; }
    o.pages.get(h.local as usize)?.slots[s].get()
}
const B: usize = 9;
struct Leaf { pages: [OnceLock<Box<TypedPage>>; 1 << B] }
struct Mid { leaves: [OnceLock<Box<Leaf>>; 1 << B] }
struct Radix { top: [OnceLock<Box<Mid>>; 1 << B] }
impl Radix {
    fn new() -> Self { Radix { top: std::array::from_fn(|_| OnceLock::new()) } }
    fn insert(&self, p: usize, page: TypedPage) {
        let mid = self.top[(p >> (2*B)) & ((1<<B)-1)].get_or_init(|| Box::new(Mid { leaves: std::array::from_fn(|_| OnceLock::new()) }));
        let leaf = mid.leaves[(p >> B) & ((1<<B)-1)].get_or_init(|| Box::new(Leaf { pages: std::array::from_fn(|_| OnceLock::new()) }));
        let _ = leaf.pages[p & ((1<<B)-1)].set(Box::new(page));
    }
}
#[inline(never)]
fn read_radix(r: &Radix, id: u32) -> Option<&u64> {
    let (p, s) = ((id as usize) / LEN, (id as usize) % LEN);
    let mid = r.top[(p >> (2*B)) & ((1<<B)-1)].get()?;
    let leaf = mid.leaves[(p >> B) & ((1<<B)-1)].get()?;
    leaf.pages[p & ((1<<B)-1)].get()?.slots[s].get()
}
fn main() {
    let which = std::env::args().nth(1).unwrap();
    let n = 64usize;
    let leak: Vec<&'static [u64; LEN]> = (0..n).map(|p| &*Box::leak(Box::new([p as u64; LEN]))).collect();
    let today = boxcar::Vec::new(); let hdr = boxcar::Vec::new();
    let owner = Owner { index: 7, pages: boxcar::Vec::new() };
    for p in 0..n {
        today.push(Erased { type_id: TypeId::of::<u64>(), owner: 7, data: leak[p].as_ptr(), len: LEN as u32 });
        hdr.push(Header { owner: 7, local: p as u32 });
        let page = TypedPage { slots: std::array::from_fn(|_| OnceLock::new()) };
        for s in 0..LEN { page.slots[s].set(p as u64).unwrap(); }
        owner.pages.push(page);
    }
    let radix = Radix::new();
    for p in 0..n {
        let page = TypedPage { slots: std::array::from_fn(|_| OnceLock::new()) };
        for s in 0..LEN { page.slots[s].set(p as u64).unwrap(); }
        radix.insert(p, page);
    }
    let mut sum = 0u64;
    for r in 0..100_000u32 {
        let id = black_box(r % (n * LEN) as u32);
        sum += match which.as_str() {
            "radix" => *read_radix(&radix, id).unwrap(),
            "today" => *read_today(&today, id).unwrap(),
            _ => *read_typed(&hdr, &owner, id).unwrap(),
        };
    }
    println!("{sum}");
}
