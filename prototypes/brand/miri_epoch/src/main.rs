#[path = "../../epoch2.rs"]
mod epoch2;
use epoch2::*;
use std::sync::Arc;

fn main() {
    let mut host = Host::new();

    // Epoch 1: build, keep one root, and make something that no memo reaches.
    let root = host.epoch(|e| {
        let a = e.leaf(1);
        let b = e.leaf(2);
        let pair = e.pair(a, b);
        let _unreached = e.leaf(99);
        e.remember(pair)
    });
    assert_eq!(host.len(), 4);

    // The sweep needs `&mut`, so no epoch (and no handle) is open.
    assert_eq!(host.sweep(), 1);
    assert_eq!(FREED.load(std::sync::atomic::Ordering::Relaxed), 1);
    assert_eq!(host.len(), 3);

    // Epoch 2: the memo is read with no relabel, and its structure is read at the epoch's type.
    let sum = host.epoch(|e| e.recall(root).kind().sum());
    assert_eq!(sum, 3);

    // A memo id has no lifetime: it crosses threads and epochs freely.
    let back = std::thread::spawn(move || root).join().unwrap();
    assert_eq!(format!("{back:?}"), format!("{root:?}"));

    // A 'static worker pool owns the host and opens an epoch per job.
    let shared = Arc::new(host);
    let jobs: Vec<_> = (0..3)
        .map(|_| {
            let host = Arc::clone(&shared);
            std::thread::spawn(move || host.epoch(|e| e.recall(root).kind().sum()))
        })
        .collect();
    for job in jobs {
        assert_eq!(job.join().unwrap(), 3);
    }
    println!("epoch prototype: the positive cases hold");
}
