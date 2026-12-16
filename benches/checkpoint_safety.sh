#!/usr/bin/env bash
# Counts the unsafe sites and panic sites of a commit (see safety_census.py for what is counted), as rows
# `<commit>\t<area>::<metric>\t<count>` that go to benches/checkpoints/<date>-safety_census.tsv.
#
#   benches/checkpoint_safety.sh <repo> <rev> <area>=<dir>[,<dir>...] ...
#
# e.g. benches/checkpoint_safety.sh . HEAD salsa=src,components
#      benches/checkpoint_safety.sh ../rust-analyzer HEAD hir-ty=crates/hir-ty/src intern=crates/intern/src
#
# The commit is archived and counted, so the working tree is not read: it is what a commit holds that is counted.
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo="$1"; rev="$2"; shift 2
sha="$(git -C "$repo" rev-parse --short=10 "$rev")"
work="$(mktemp -d)"
trap 'command rm -rf "$work"' EXIT
for spec in "$@"; do
    area="${spec%%=*}"; dirs="${spec#*=}"
    IFS=, read -r -a list <<<"$dirs"
    git -C "$repo" archive "$rev" "${list[@]}" | tar -x -C "$work"
    json="$(cd "$work" && python3 "$here/safety_census.py" "${list[@]}" --json)"
    python3 - "$sha" "$area" "$json" <<'PY'
import json, sys
sha, area, data = sys.argv[1], sys.argv[2], json.loads(sys.argv[3])
u, p = data["unsafe"], data["panics"]
rows = {
    "unsafe_block": u["block"], "unsafe_fn": u["fn"], "unsafe_trait": u["trait"],
    "unsafe_impl": u["impl"] + u["send_sync"], "unsafe_marker": u["marker"],
    "panic_explicit": p["explicit"], "panic_assert": p["assert"], "panic_debug": p["debug"],
    "panic_expect": p["expect"], "panic_unwrap": p["unwrap"],
}
for k, v in rows.items():
    print(f"{sha}\t{area}::{k}\t{v}")
PY
    command rm -rf "$work"/*
done
