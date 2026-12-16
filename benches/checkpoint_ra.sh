#!/bin/zsh
# Instruction counts of the rust-analyzer fork's hir-ide cost benches, for a checkpoint: what asking for a result
# costs once it is made (`hit`) and what making and keeping it costs (`cold`), per item, in instructions, which are the
# same from one run to the next.
#
# usage: benches/checkpoint_ra.sh BIN LABEL [BENCH...] > counts.tsv
#        DRY=1 benches/checkpoint_ra.sh BIN LABEL [BENCH...]     (runs each bench once, without valgrind, to check it)
#
# BIN is the hir-ide test binary of the fork, a release build with symbols (the toggles need names; the counts do not
# change with them), from the commit being measured:
#
#   CARGO_PROFILE_RELEASE_DEBUG=1 cargo test --release -p hir-ide --no-run --message-format=json
#
# and the `executable` of the `hir-ide` unit tests is BIN. Take it from that line: the newest file of `target/release/deps` is
# not always the one just built. A binary built before a bench existed does not list it; that bench is left out, and
# a count is compared only with one of a binary built the same way.
#
# BENCH is one of the names below (all, if none is given). Each is two runs of valgrind: `hit` counts only `hit_loop`
# (RA_BENCH_ROUNDS=10 rounds, so the count is divided by ten times the items) and `cold` counts only `cold_loop`
# (RA_COLD=1). A line is `LABEL<TAB>bench:hit|cold<TAB>instructions per item`.
#
# To compare two binaries, take a file of each and `join -j1 <(cut -f2,3 a.tsv) <(cut -f2,3 b.tsv)`.
bin=$1; label=$2; shift 2 2>/dev/null
[ -x "$bin" ] && [ -n "$label" ] || { echo "usage: $0 BIN LABEL [BENCH...]" >&2; exit 1; }
RA=${RA:-$HOME/repos/rust-analyzer}
cd "$RA" || exit 1
tmp=$(mktemp -d "${TMPDIR:-/tmp}/checkpoint.XXXXXX") || exit 1

# bench name, items it touches in a round
benches=(benchmark_declared_type:128 benchmark_lowering_queries:896 benchmark_inference_results:65 benchmark_mir_bodies:65)
wanted=("$@")

count() { # test, toggle pattern, divisor, env...
  local test=$1 pat=$2 div=$3; shift 3
  env RUN_SLOW_TESTS=1 "$@" valgrind --tool=callgrind --callgrind-out-file=$tmp/out --toggle-collect="$pat" \
    $bin $test --exact --test-threads=1 >/dev/null 2>$tmp/err
  local n=$(awk '/Collected/ {print $NF}' $tmp/err)
  [ -n "$n" ] || { echo "no count for $test" >&2; return 1; }
  echo $(( n / div ))
}

for spec in $benches; do
  name=${spec%%:*}; items=${spec##*:}
  if [ ${#wanted} -gt 0 ] && [[ ${wanted[(Ie)$name]} -eq 0 ]]; then continue; fi
  test=$($bin --list 2>/dev/null | sed -n "s/^\(.*::$name\): test\$/\1/p" | head -1)
  [ -n "$test" ] || { echo "$name: not in this binary, left out" >&2; continue; }
  if [ -n "$DRY" ]; then
    env RUN_SLOW_TESTS=1 $bin $test --exact --test-threads=1 2>&1 | grep -E "^test " >&2
    continue
  fi
  printf '%s\t%s:hit\t%s\n'  "$label" $name $(count $test '*hit_loop*'  $(( 10 * items )) RA_BENCH_ROUNDS=10)
  printf '%s\t%s:cold\t%s\n' "$label" $name $(count $test '*cold_loop*' $items RA_COLD=1)
done
command rm -rf "$tmp"
