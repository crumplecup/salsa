#[path = "session.rs"]
mod session;
use session::*;
use std::sync::mpsc;

fn main() {
    let mut host = Host::new();
    let cell = host.new_cell(7);

    // A 'static pool: jobs are 'static closures that own a Snapshot and a RawCell, and open a session.
    let (tx, rx) = mpsc::channel::<Box<dyn FnOnce() -> i32 + Send + 'static>>();
    let worker = std::thread::spawn(move || {
        let mut sum = 0;
        while let Ok(job) = rx.recv() {
            sum += job();
        }
        sum
    });
    for _ in 0..3 {
        let snap = host.snapshot();
        tx.send(Box::new(move || {
            snap.session(|s| {
                let c = s.adopt(cell).expect("same database");
                s.get(c) // checked nowhere: the type says it is of this session
            })
        }))
        .unwrap();
    }
    drop(tx);
    assert_eq!(worker.join().unwrap(), 21);

    // A handle can be stored between sessions as a RawCell and adopted again.
    let snap = host.snapshot();
    let stored = snap.session(|s| s.raw(s.adopt(cell).unwrap()));
    host.set(stored, 8);
    assert_eq!(snap.session(|s| s.get(s.adopt(stored).unwrap())), 8);

    // The door refuses another database's name; that is the one runtime check left.
    let other = Host::new();
    let theirs = other.new_cell(1);
    assert!(snap.session(|s| s.adopt(theirs).is_err()));
    println!("session prototype: the positive cases hold");
}
