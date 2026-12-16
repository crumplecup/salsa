# Agent notes

## Benchmarks and checkpoints

This repository and its sibling `../rust-analyzer` (the fork that pins this one) are measured the same way. Read `benches/CHECKPOINTS.md`
before measuring anything or building a baseline; the sibling's is `../rust-analyzer/benches/CHECKPOINTS.md`.

- Measure in instructions (callgrind), not time, and compare only binaries built the same way (profile and flags).
- Keep a binary you will need again in `checkpoint-bins/<date>/` (git-ignored), named by the commit it was built from. Never leave
  one in `target/`: `cargo clean` removes it. Counts go in `benches/checkpoints/<date>-<bench>.tsv`, which is in git.
- Take a binary's path from cargo (`--message-format=json`, `executable`), not from `ls -t`, and check `--list` for the bench.
- Count as few runs of valgrind as the number needs, and run a bench natively first to see it works.
