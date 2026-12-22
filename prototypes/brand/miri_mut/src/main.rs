mod epoch2;
use epoch2::*;
fn main(){ let host=Host::new(); host.epoch(|e|{ let dead=e.leaf(41); host.sweep(); std::hint::black_box(dead.kind().sum()); }); }
