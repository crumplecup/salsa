# Agent notes

## Design by tokens: answer this before writing code

The strategy of this fork is type safety by type state, tokens and sidecars: a guarantee is a value, usually zero-sized, that only
whoever is entitled can hold, and the operation that needs the guarantee takes it. Misuse is a compile error. No new `unsafe`, no
locks, no flag or check standing in for a type. Inside the safe boundary (a hit, a walk of dependencies) the cost is neutral or
better; at the boundary (admission, a miss, what takes `&mut`, restore) it may be paid, to buy guarantees and not runtime checks.

**Show the user these three answers before each design, and wait to be heard on them before building.** Do it for a fix met on the
way too, which is where this has been skipped.

1. What must never happen?
2. What value could only someone entitled to do the thing be holding?
3. Who creates that value, and can anyone else get one from something everybody holds, such as `&db`?

**Alarm:** if you are about to write "check", "refuse", "flag", "assert" or "this shouldn't happen", a token is missing. Stop and
go back to the three questions; do not patch the code where it stands because the code around it does it that way.

## Benchmarks and checkpoints

This repository and its sibling `../rust-analyzer` (the fork that pins this one) are measured the same way. Read `benches/CHECKPOINTS.md`
before measuring anything or building a baseline; the sibling's is `../rust-analyzer/benches/CHECKPOINTS.md`.

- Measure in instructions (callgrind), not time, and compare only binaries built the same way (profile and flags).
- Keep a binary you will need again in `checkpoint-bins/<date>/` (git-ignored), named by the commit it was built from. Never leave
  one in `target/`: `cargo clean` removes it. Counts go in `benches/checkpoints/<date>-<bench>.tsv`, which is in git.
- Take a binary's path from cargo (`--message-format=json`, `executable`), not from `ls -t`, and check `--list` for the bench.
- Count as few runs of valgrind as the number needs, and run a bench natively first to see it works.
