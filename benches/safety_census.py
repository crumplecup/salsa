#!/usr/bin/env python3
"""Counts the unsafe sites and the panic sites of Rust sources, without the test code.

    benches/safety_census.py DIR... [--files] [--json]

What is counted, by kind:

  unsafe:  `unsafe {` (block), `unsafe fn`, `unsafe impl` (marker: Retained/SalsaValue; send_sync; other), `unsafe trait`, `unsafe extern`
  panics:  `panic!`, `unreachable!`, `unimplemented!`, `todo!` (explicit); `.expect(`, `.unwrap()` (unwrap);
           `assert!`, `assert_eq!`, `assert_ne!` (assert, which stay in release); `debug_assert*` (debug)

Not counted: comments, string and char literals, `mod _memory_usage` and `mod _static_assertions` (compile-time size checks over a dummy), anything under `#[cfg(test)]` (or `cfg(all(test, ..))`; but
not `cfg(not(test))`), and files named `tests.rs`, `test_*.rs`, or under `tests/`, `benches/`, `examples/`.

It is a count of sites to compare with itself over time (same script, same directories), and not a measure of risk.
"""

import json
import os
import re
import sys

UNSAFE_KINDS = ("fn", "impl", "trait", "extern")
PANIC_MACROS = {
    "panic": "explicit",
    "unreachable": "explicit",
    "unimplemented": "explicit",
    "todo": "explicit",
    "assert": "assert",
    "assert_eq": "assert",
    "assert_ne": "assert",
    "debug_assert": "debug",
    "debug_assert_eq": "debug",
    "debug_assert_ne": "debug",
}


def blank_comments_and_literals(src):
    """The source with comments and the insides of string and char literals replaced by spaces (newlines kept)."""
    out = []
    i, n = 0, len(src)
    while i < n:
        c = src[i]
        two = src[i : i + 2]
        if two == "//":
            j = src.find("\n", i)
            j = n if j < 0 else j
            out.append(" " * (j - i))
            i = j
        elif two == "/*":
            depth, j = 1, i + 2
            while j < n and depth:
                if src[j : j + 2] == "/*":
                    depth += 1
                    j += 2
                elif src[j : j + 2] == "*/":
                    depth -= 1
                    j += 2
                else:
                    j += 1
            out.append("".join(ch if ch == "\n" else " " for ch in src[i:j]))
            i = j
        elif c == "r" and re.match(r'r#*"', src[i:]) and (i == 0 or not (src[i - 1].isalnum() or src[i - 1] == "_")):
            m = re.match(r'r(#*)"', src[i:])
            hashes = m.group(1)
            end = src.find('"' + hashes, i + len(m.group(0)))
            end = n if end < 0 else end + 1 + len(hashes)
            out.append("".join(ch if ch == "\n" else " " for ch in src[i:end]))
            i = end
        elif c == '"':
            j = i + 1
            while j < n and src[j] != '"':
                j += 2 if src[j] == "\\" else 1
            j = min(j + 1, n)
            out.append('"' + "".join(ch if ch == "\n" else " " for ch in src[i + 1 : j - 1]) + '"')
            i = j
        elif c == "'":
            m = re.match(r"'(\\.[^']*|[^\\'])'", src[i:])
            if m:
                out.append("' '".ljust(len(m.group(0))))
                i += len(m.group(0))
            else:
                out.append(c)  # a lifetime
                i += 1
        else:
            out.append(c)
            i += 1
    return "".join(out)


def matching_brace(text, open_at):
    depth = 0
    for j in range(open_at, len(text)):
        if text[j] == "{":
            depth += 1
        elif text[j] == "}":
            depth -= 1
            if depth == 0:
                return j
    return len(text) - 1


def is_test_cfg(attr):
    """`#[cfg(test)]`, `#[cfg(all(test, ..))]`: yes. `#[cfg(not(test))]`, `#[cfg(feature = "x")]`: no."""
    m = re.match(r"#\s*\[\s*cfg\s*\((.*)\)\s*\]\s*$", attr, re.S)
    if not m:
        return False
    cond = re.sub(r"not\s*\([^()]*(\([^()]*\)[^()]*)*\)", " ", m.group(1))
    return re.search(r"\btest\b", cond) is not None


def blank_test_code(text):
    """Replaces items under a test cfg with spaces."""
    out = list(text)
    for m in re.finditer(r"#\s*\[\s*cfg\s*\((?:[^\[\]]|\[[^\]]*\])*\)\s*\]", text):
        if not is_test_cfg(m.group(0)):
            continue
        j = m.end()
        # Skip further attributes, then take the item: to its closing brace, or to the `;`.
        while True:
            k = re.match(r"\s*#\s*\[(?:[^\[\]]|\[[^\]]*\])*\]", text[j:])
            if not k:
                break
            j += k.end()
        brace = text.find("{", j)
        semi = text.find(";", j)
        if brace >= 0 and (semi < 0 or brace < semi):
            end = matching_brace(text, brace) + 1
        else:
            end = (semi + 1) if semi >= 0 else len(text)
        for p in range(m.start(), end):
            if out[p] != "\n":
                out[p] = " "
    # `mod _memory_usage { .. }` and `mod _static_assertions { .. }` are compile-time checks of sizes, over a dummy
    # configuration that is never run.
    joined = "".join(out)
    for m in re.finditer(r"\bmod\s+(?:_memory_usage|_static_assertions)\s*\{", joined):
        end = matching_brace(joined, m.end() - 1) + 1
        for q in range(m.start(), end):
            if out[q] != "\n":
                out[q] = " "
    return "".join(out)


def impl_kind(text, at):
    """`marker` for an impl of Retained or SalsaValue (each asserts that a Trace is exhaustive, or that a type
    holds nothing that goes stale: structural, one per type), `send_sync` for Send/Sync, else `impl`."""
    j = at
    while j < len(text) and text[j].isspace():
        j += 1
    if j < len(text) and text[j] == "<":  # skip the generics
        depth = 0
        while j < len(text):
            depth += (text[j] == "<") - (text[j] == ">") - (text[j - 1 : j + 1] == "->")
            j += 1
            if depth <= 0:
                break
    m = re.match(r"\s*(?:[\w:$]*::)?(\w+)\s*(?:<[^{]*?>)?\s+for\b", text[j:])
    name = m.group(1) if m else ""
    if name in ("Retained", "SalsaValue"):
        return "marker"
    if name in ("Send", "Sync"):
        return "send_sync"
    return "impl"


def census(path):
    src = open(path, encoding="utf-8", errors="replace").read()
    text = blank_test_code(blank_comments_and_literals(src))
    unsafe = {"block": 0, "fn": 0, "impl": 0, "marker": 0, "send_sync": 0, "trait": 0, "extern": 0}
    for m in re.finditer(r"\bunsafe\b\s*(\{|fn\b|impl\b|trait\b|extern\b)", text):
        word = m.group(1)
        if word == "impl":
            unsafe[impl_kind(text, m.end())] += 1
        else:
            unsafe["block" if word == "{" else word] += 1
    panics = {"explicit": 0, "assert": 0, "debug": 0, "expect": 0, "unwrap": 0}
    for m in re.finditer(r"\b([a-z_]+)!\s*[\(\[\{]", text):
        kind = PANIC_MACROS.get(m.group(1))
        if kind:
            panics[kind] += 1
    panics["expect"] = len(re.findall(r"\.expect\s*\(", text))
    panics["unwrap"] = len(re.findall(r"\.unwrap\s*\(\s*\)", text))
    return unsafe, panics


def skipped(path):
    parts = path.split(os.sep)
    name = parts[-1]
    return (
        any(p in ("tests", "benches", "examples", "target") for p in parts)
        or name == "tests.rs"
        or name.startswith("test_")
        or name.endswith("_tests.rs")
    )


def main(argv):
    show_files = "--files" in argv
    as_json = "--json" in argv
    roots = [a for a in argv if not a.startswith("--")]
    total_u, total_p, rows = {}, {}, []
    def walk(root):
        if os.path.isfile(root):
            yield os.path.dirname(root), [], [os.path.basename(root)]
            return
        for dirpath, dirnames, filenames in os.walk(root):
            dirnames[:] = [d for d in dirnames if d not in ("target", ".git")]
            yield dirpath, dirnames, filenames

    for root in roots:
        for dirpath, _, filenames in walk(root):
            for f in filenames:
                path = os.path.join(dirpath, f)
                if not f.endswith(".rs") or skipped(path):
                    continue
                u, p = census(path)
                for k, v in u.items():
                    total_u[k] = total_u.get(k, 0) + v
                for k, v in p.items():
                    total_p[k] = total_p.get(k, 0) + v
                if sum(u.values()) + sum(p.values()):
                    rows.append((path, u, p))
    if as_json:
        print(json.dumps({"unsafe": total_u, "panics": total_p}, sort_keys=True))
        return
    if show_files:
        for path, u, p in sorted(rows, key=lambda r: -sum(r[1].values())):
            print(f"{sum(u.values()):5} unsafe {sum(p.values()):5} panics  {path}")
    print(f"unsafe  total {sum(total_u.values()):5}  " + "  ".join(f"{k}={v}" for k, v in sorted(total_u.items())))
    print(f"panics  total {sum(total_p.values()):5}  " + "  ".join(f"{k}={v}" for k, v in sorted(total_p.items())))


if __name__ == "__main__":
    main(sys.argv[1:])
