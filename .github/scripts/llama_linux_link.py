"""CMake linker launcher: inventory live LLD inputs from the actual server link."""

import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys

ZIG_COMMIT = "5ad91a646a753cc3eecd8751e61cf458dadd9ac4"
ZIG_VERSION = "0.14.0"
LINUX = ("aarch64-unknown-linux-musl", "x86_64-unknown-linux-musl")
# Ignore discarded sections, debug sections, symbol listings, and zero-sized
# inputs. A library appearing on the command line is not a contribution.
ROW = re.compile(r"\s*([\da-fA-F]+)\s+[\da-fA-F]+\s+([\da-fA-F]+)\s+\d+ (.+)")
INPUT = re.compile(r"\s+(.+):\((\..+)\)")
NON_RUNTIME = (".debug", ".zdebug", ".comment", ".gnu_debug", ".symtab", ".strtab", ".stab")
MEMBER = re.compile(r"([^()]+\.a)\(([^()]+)\)")
RUNTIME = re.compile(r"(?:lib)?compiler[_-]rt(?:\.a|\.o)|libclang_rt\.builtins[^/]*\.a")


def sha256(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def allocated_sections(binary: Path) -> set[tuple[str, int, int]]:
    """Match LLD output sections against the actual unstripped ELF's SHF_ALLOC table."""
    table = subprocess.check_output(
        ["readelf", "-WS", str(binary)], text=True, env={**os.environ, "LC_ALL": "C"}
    )
    sections = set()
    for row in table.splitlines():
        fields = row.partition("]")[2].split()
        # Name Type Address Offset Size EntrySize Flags Link Info Alignment
        if len(fields) == 10 and "A" in fields[6] and not fields[0].startswith(NON_RUNTIME):
            sections.add((fields[0], int(fields[2], 16), int(fields[4], 16)))
    if not sections:
        raise ValueError("no allocated sections in the server ELF")
    return sections


def live_inputs(lines, allocated: set[tuple[str, int, int]]) -> list[str]:
    names = set()
    headers = 0
    bounds = None
    for line in lines:
        if line.split() == ["VMA", "LMA", "Size", "Align", "Out", "In", "Symbol"]:
            headers += 1
            continue
        match = ROW.fullmatch(line.rstrip())
        if not match:
            continue
        address, size, label = int(match[1], 16), int(match[2], 16), match[3]
        # The Out column has a single separating space after Align. In and
        # Symbol are indented farther. Don't count a coincident debug VMA.
        if not label[0].isspace():
            bounds = (address, address + size) if (label, address, size) in allocated else None
            continue
        if not bounds or not size or not bounds[0] <= address < address + size <= bounds[1]:
            continue
        item = INPUT.fullmatch(label)
        if not item or item[2].startswith(NON_RUNTIME):
            continue
        name = item[1]
        if name == "<internal>":
            continue
        member = MEMBER.fullmatch(name)
        if member:
            name = f"{Path(member[1]).name}({Path(member[2]).name})"
        else:
            name = Path(name).name
        names.add(name)
    if headers != 1:
        raise ValueError("expected exactly one LLD map for llama-server")
    return sorted(names)


def components(names: list[str]) -> dict[str, bool]:
    if not isinstance(names, list) or not names or any(
        not isinstance(n, str) or "/" in n or not n for n in names
    ):
        raise ValueError("invalid final link inputs")
    if names != sorted(set(names)):
        raise ValueError("noncanonical final link inputs")
    libraries = {name.partition("(")[0] for name in names}
    if not {"libc.a", "libc++.a"} <= libraries:
        raise ValueError("missing musl or libc++ contributions in final link map")
    return {
        "compiler_rt": any(RUNTIME.fullmatch(lib) for lib in libraries),
        "libc++": "libc++.a" in libraries,
        "libc++abi": "libc++abi.a" in libraries,
        "libunwind": "libunwind.a" in libraries,
        "musl": "libc.a" in libraries,
    }


def launch(args: list[str]) -> None:
    # CMake also invokes the launcher for other executables. Never combine
    # their maps or infer runtime linkage from a compiler probe.
    output = Path(args[args.index("-o") + 1])
    if output.name != "llama-server":
        subprocess.run(args, check=True)
        return
    destination = Path(os.environ["LLAMA_LINK_DIR"])
    link_map = destination / "llama-server.map"
    with link_map.open("xb") as stream:
        subprocess.run([*args, "-Wl,--print-map"], stdout=stream, check=True)
    with link_map.open(encoding="utf-8") as stream:
        inputs = live_inputs(stream, allocated_sections(output))
    record = {
        "target": os.environ["TARGET"],
        "zigCommit": ZIG_COMMIT,
        "zigVersion": ZIG_VERSION,
        "mapSha256": sha256(link_map),
        "unstrippedSha256": sha256(output),
        "inputs": inputs,
        "components": components(inputs),
    }
    (destination / "link.json").write_text(json.dumps(record), encoding="utf-8")


def check_record(record: dict, target: str, *, stripped: bool = True) -> None:
    fields = {"target", "zigCommit", "zigVersion", "mapSha256", "unstrippedSha256",
              "components", "inputs"}
    if stripped:
        fields.add("binarySha256")
    if not isinstance(record, dict) or set(record) != fields:
        raise ValueError("unexpected Linux link fields")
    if target not in LINUX or record["target"] != target:
        raise ValueError("wrong Linux link target")
    if record.get("zigCommit") != ZIG_COMMIT or record.get("zigVersion") != ZIG_VERSION:
        raise ValueError("wrong Zig toolchain")
    for field in fields & {"mapSha256", "unstrippedSha256", "binarySha256"}:
        if not isinstance(record[field], str) or not re.fullmatch("[0-9a-f]{64}", record[field]):
            raise ValueError(f"invalid {field}")
    if record["components"] != components(record["inputs"]) or not all(
        isinstance(value, bool) for value in record["components"].values()
    ):
        raise ValueError("Linux link component mismatch")


def finish(directory: Path, binary: Path, target: str) -> None:
    record = json.loads((directory / "link.json").read_text(encoding="utf-8"))
    check_record(record, target, stripped=False)
    if record["mapSha256"] != sha256(directory / "llama-server.map"):
        raise ValueError("LLD map changed after linking")
    if record["unstrippedSha256"] != sha256(binary):
        raise ValueError("server changed after linking")
    with (directory / "llama-server.map").open(encoding="utf-8") as stream:
        inputs = live_inputs(stream, allocated_sections(binary))
    if inputs != record["inputs"] or components(inputs) != record["components"]:
        raise ValueError("link inventory differs from verified final map")
    subprocess.run(["strip", "--strip-unneeded", str(binary)], check=True)
    record["binarySha256"] = sha256(binary)
    destination = binary.parent / f"linux-linkage-{target}.json"
    destination.write_text(json.dumps(record, sort_keys=True, indent=2) + "\n", encoding="utf-8")
    print(f"{target} final link {record['binarySha256']}: {record['components']}")


if __name__ == "__main__":
    if sys.argv[1] == "finish":
        finish(Path(os.environ["LLAMA_LINK_DIR"]), Path(sys.argv[2]), os.environ["TARGET"])
    else:
        launch(sys.argv[1:])
