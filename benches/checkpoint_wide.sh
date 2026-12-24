#!/bin/zsh
# Instruction counts of the wide_queries cases, for a checkpoint: what a read costs through the paths a program takes, over
# 8, 32 and 128 functions. One case to a process (a storage is one to a process), whole-process counts, set-up included,
# which cases that share it share too, so it is the difference of two cases that says what the difference between them costs.
#
# usage: benches/checkpoint_wide.sh BIN LABEL > counts.tsv
#
# BIN is the wide_queries bench built with one codegen unit, so that the layout of the code does not move the counts:
#
#   CARGO_PROFILE_BENCH_CODEGEN_UNITS=1 cargo bench --features persistence --bench wide_queries --no-run
#
# A line is `LABEL<TAB>case<TAB>instructions`.
bin=$1; label=$2
[ -x "$bin" ] || { echo "usage: $0 BIN LABEL" >&2; exit 1; }
tmp=$(mktemp -d "${TMPDIR:-/tmp}/checkpoint.XXXXXX") || exit 1

count() { # the case and its argument, if it has one
  name="$*"
  valgrind --tool=callgrind --callgrind-out-file=$tmp/out $bin "$@" >/dev/null 2>$tmp/err
  n=$(awk '/Collected/ {print $NF}' $tmp/err)
  [ -n "$n" ] || { echo "no count for $name" >&2; return 1; }
  printf '%s\t%s\t%d\n' "$label" "${name// /::}" $n
}

for case in cached verified executed nested incremental; do
  for types in 8 32 128; do
    count $case $types
  done
done
for case in adopt_cells attach_cells players_sessions players_movement pairs_cached field_reads tracked_reads interned_reads; do
  count $case
done
command rm -rf "$tmp"
