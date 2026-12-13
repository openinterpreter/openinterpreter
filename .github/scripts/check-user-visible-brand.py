#!/usr/bin/env python3
"""Report or reject the upstream product name on user-visible string surfaces.

The product name users see comes from `brand/brand.toml` through the
`codex-brand` crate. This check scans the surfaces where upstream writes its
own product name and reports every occurrence that the allowlist in
`brand/user-visible-allowlist.toml` does not explain.

Surfaces:
  literal    Rust string literals in non-test sources under codex-rs/*/src.
  clap-doc   `///` doc comments in Rust files that derive clap parsers; clap
             turns them into `--help` text.
  installer  Non-comment lines of the public install scripts.

Internal identifiers are not findings: the match is the capitalised product
name as a whole word (so `CodexErr` and `codex_core` never match) plus the
upstream command in a command-shaped context (`codex login`, `` `codex` ``).

Without --strict the script reports and exits 0. With --strict it exits 1 on
any finding not covered by the allowlist.
"""

from __future__ import annotations

import argparse
import fnmatch
import json
import os
import re
import subprocess
import sys
import tomllib
from collections import Counter
from dataclasses import dataclass
from pathlib import Path

INSTALLER_GLOBS = ("scripts/install/*.sh", "scripts/install/*.ps1")
TEST_PATH_PARTS = {"tests", "benches", "examples", "test_support", "test-support", "testdata"}
CLAP_DERIVE = re.compile(r"derive\([^)]*\b(Parser|Subcommand|Args|ValueEnum)\b")
NON_CLAP_ITEM = re.compile(
    r"(pub(\([^)]*\))?\s+)?(const\s+|async\s+|unsafe\s+)*(fn|impl|static|mod|use|type|trait|macro_rules!)\b"
)
RUST_TOKEN = re.compile(
    r"//[^\n]*"
    r"|/\*.*?\*/"
    r'|(?<![\w])b?r(?P<hashes>#*)"(?P<raw>.*?)"(?P=hashes)'
    r'|(?<![\w])b?"(?P<str>(?:\\.|[^"\\])*)"'
    r"|'(?:\\.[^']*|[^\\'\n])'",
    re.S,
)
BRACE_OR_TOKEN = re.compile(RUST_TOKEN.pattern + r"|[{}]", re.S)
CONTINUATION = re.compile(r"\\\n\s*")
HIDDEN = re.compile(r"\bhide\s*=\s*true\b")
CFG_TEST_MOD = re.compile(r"^\s*#\[cfg\(test\)\]\s*\n\s*(pub(\([^)]*\))?\s+)?mod\s+\w+\s*(;|\{)", re.M)


@dataclass(frozen=True)
class Finding:
    path: str
    line: int
    kind: str
    text: str

    @property
    def crate(self) -> str:
        parts = self.path.split("/")
        if parts[0] == "codex-rs" and len(parts) > 2:
            return parts[1]
        return parts[0] if len(parts) == 1 else "/".join(parts[:2])


def repo_root() -> Path:
    out = subprocess.check_output(["git", "rev-parse", "--show-toplevel"])
    return Path(os.fsdecode(out.rstrip(b"\n")))


def tracked_files(root: Path) -> list[str]:
    out = subprocess.check_output(["git", "ls-files", "-z"], cwd=root)
    return [os.fsdecode(p) for p in out.split(b"\0") if p]


def is_test_path(path: str) -> bool:
    parts = path.split("/")
    name = parts[-1]
    if any(part in TEST_PATH_PARTS for part in parts[:-1]):
        return True
    return (
        name in {"tests.rs", "test_support.rs", "test_backend.rs"}
        or name.endswith("_tests.rs")
        or name.endswith("_test.rs")
        or name.startswith("test_")
    )


def strip_cfg_test_modules(source: str) -> str:
    """Blank inline `#[cfg(test)] mod x { ... }` bodies, keeping line numbers."""
    out = list(source)
    for match in CFG_TEST_MOD.finditer(source):
        if match.group(3) == ";":
            continue
        depth, i = 1, len(source)
        for token in BRACE_OR_TOKEN.finditer(source, match.end()):
            if token.group(0) == "{":
                depth += 1
            elif token.group(0) == "}":
                depth -= 1
            if not depth:
                i = token.end()
                break
        for j in range(match.start(), i):
            if out[j] != "\n":
                out[j] = " "
    return "".join(out)


def rust_literals(source: str):
    """Yield (line, text) for every string literal; skip comments and chars."""
    line, pos = 1, 0
    for match in RUST_TOKEN.finditer(source):
        line += source.count("\n", pos, match.start())
        pos = match.start()
        if match.group("raw") is not None:
            yield line, match.group("raw")
        elif match.group("str") is not None:
            yield line, CONTINUATION.sub("", match.group("str"))


def clap_doc_lines(source: str):
    """Yield `///` lines documenting items clap can render (not functions)."""
    if not CLAP_DERIVE.search(source):
        return
    lines = source.splitlines()
    block, hidden = [], False
    for number, text in enumerate(lines, 1):
        stripped = text.strip()
        if stripped.startswith("///"):
            block.append((number, stripped[3:].strip()))
            continue
        if block and (not stripped or stripped.startswith("#[")):
            hidden = hidden or HIDDEN.search(stripped) is not None
            continue
        if block and not hidden and not NON_CLAP_ITEM.match(stripped):
            yield from block
        block, hidden = [], False


def load_brand(root: Path) -> dict:
    with open(root / "brand" / "brand.toml", "rb") as handle:
        return tomllib.load(handle)


def name_patterns(brand: dict) -> list[re.Pattern]:
    upstream = brand["upstream"]
    short = re.escape(upstream["short_name"])
    command = re.escape(upstream["command"])
    return [
        re.compile(rf"(?<![\w-]){short}(?![\w-])"),
        re.compile(rf"`{command}`|`{command} |(?<![\w./-]){command} (?=[a-z][a-z-]+\b)(?!(?:home|rs|core|cli|session)\b)"),
    ]


def load_allowlist(root: Path) -> list[dict]:
    path = root / "brand" / "user-visible-allowlist.toml"
    with open(path, "rb") as handle:
        entries = tomllib.load(handle).get("allow", [])
    for entry in entries:
        if not entry.get("reason"):
            raise ValueError(f"allowlist entry without reason: {entry!r}")
        entry["_re"] = re.compile(entry.get("text", ".*"))
    return entries


def allowed(finding: Finding, allowlist: list[dict]) -> bool:
    for entry in allowlist:
        if not fnmatch.fnmatchcase(finding.path, entry.get("path", "*")):
            continue
        if entry.get("kind") not in (None, finding.kind):
            continue
        if entry["_re"].search(finding.text):
            return True
    return False


def scan(root: Path, brand: dict) -> list[Finding]:
    patterns = name_patterns(brand)
    findings = []
    quick = re.compile(re.escape(brand["upstream"]["command"]), re.I)

    def check(path, line, kind, text):
        if any(p.search(text) for p in patterns):
            findings.append(Finding(path, line, kind, " ".join(text.split())[:160]))

    for path in tracked_files(root):
        if path.startswith("codex-rs/") and path.endswith(".rs") and "/src/" in path:
            if is_test_path(path):
                continue
            try:
                source = (root / path).read_text(encoding="utf-8")
            except (OSError, UnicodeDecodeError):
                continue
            if not quick.search(source):
                continue
            body = strip_cfg_test_modules(source)
            for line, text in rust_literals(body):
                check(path, line, "literal", text)
            for line, text in clap_doc_lines(body):
                check(path, line, "clap-doc", text)
        elif any(fnmatch.fnmatchcase(path, g) for g in INSTALLER_GLOBS):
            source = (root / path).read_text(encoding="utf-8", errors="replace")
            for number, text in enumerate(source.splitlines(), 1):
                if text.lstrip().startswith("#"):
                    continue
                check(path, number, "installer", text)
    return findings


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--strict", action="store_true", help="fail on unexplained findings")
    parser.add_argument("--list", action="store_true", help="print every finding")
    parser.add_argument("--json", action="store_true", help="print findings as JSON")
    args = parser.parse_args(argv)

    root = repo_root()
    brand = load_brand(root)
    allowlist = load_allowlist(root)
    findings = [f for f in scan(root, brand) if not allowed(f, allowlist)]

    if args.json:
        json.dump([f.__dict__ for f in findings], sys.stdout, indent=1)
        print()
    elif args.list:
        for f in findings:
            print(f"{f.path}:{f.line}: {f.kind}: {f.text}")

    by_crate = Counter((f.crate, f.kind) for f in findings)
    if not args.json:
        print(f"user-visible upstream name: {len(findings)} unexplained occurrences")
        for (crate, kind), count in sorted(by_crate.items(), key=lambda kv: (-kv[1], kv[0])):
            print(f"  {count:5d}  {kind:9s}  {crate}")
    if findings and args.strict:
        print("::error title=brand::user-visible upstream product name found; use codex-brand", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
