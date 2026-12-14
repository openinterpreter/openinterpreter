#!/usr/bin/env python3
"""Fail-closed manifest and target checks for the pinned llama-server release."""

import argparse
from collections.abc import Callable
import hashlib
import json
import os
from pathlib import Path, PurePath
import re
import shutil
import struct
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[2]
os.environ.setdefault("CODEX_REPO_ROOT", str(ROOT))
sys.path.insert(0, str(ROOT / "scripts"))
sys.path.insert(0, str(Path(__file__).resolve().parent))
import llama_linux_link as linkage  # noqa: E402
from codex_package.llama_server import (  # noqa: E402
    LLAMA_CPP_NOTICES,
    MUSL_NOTICE_NAME,
    MUSL_NOTICE_SHA256,
    RELEASE_MANIFEST_SHA256,
    TOOLCHAIN_NOTICES,
    llama_cpp_notice_digest,
    llama_cpp_notices,
    verify_llama_server_input,
)
from codex_package.targets import HOST_RELEASE_TARGETS, TARGET_SPECS  # noqa: E402

SOURCE_COMMIT = "171527522610996f5f0acf12334e185156ca8f44"
SOURCE_TAG = "b12774"
RELEASE_TAG = "llama-server-b12774-v1"
TARGETS = frozenset(HOST_RELEASE_TARGETS.values())
NOTICE_FILES = LLAMA_CPP_NOTICES
ZIG_VERSION = linkage.ZIG_VERSION
MUSL_VERSION = "1.2.5"
VENDOR_LICENSE_PATHS = (
    "vendor/cpp-httplib/LICENSE",
    "vendor/hash/rotate-bits/LICENSE.md",
    "vendor/hash/xxhash/LICENSE",
    "licenses/LICENSE-jsonhpp",
)
VENDOR_COMPONENTS = ("hash", "miniaudio", "nlohmann", "sheredom", "stb", "cpp-httplib")
SYMBOL_PREFIXES = ("stbi_", "ma_", "subprocess_")
# These are separately reviewed upstream default-branch LICENSE resources,
# not assertions that the held vendored headers contain byte-identical text.
# Git blob IDs are from the independently checked public upstream resources.
UPSTREAM_VENDOR_LICENSES = {
    "miniaudio": ("mackron/miniaudio", "2f9423addfe68aa01449ba885d56d832f04b5e8e"),
    "stb": ("nothings/stb", "48b774af49c4a552d5593e005da685af27be2f20"),
    "subprocess": ("sheredom/subprocess.h", "68a49daad8ff7e35068f2b7a97d643aab440eaec"),
}


def upstream_license_text(name: str, blob: str) -> str:
    path = ROOT / ".github/licenses/llama-server" / f"{name}.LICENSE"
    # GitHub's Windows checkout may materialize a text file as CRLF. Match
    # the reviewed upstream Git blob's LF bytes before checking its identity.
    contents = path.read_bytes().replace(b"\r\n", b"\n")
    # The miniaudio upstream blob has no final newline; the checked-in text
    # adds one for a normal source file without changing the license prose.
    original = contents[:-1] if name == "miniaudio" else contents
    git_blob = hashlib.sha1(b"blob " + str(len(original)).encode() + b"\0" + original).hexdigest()
    if git_blob != blob:
        raise ValueError(f"upstream {name} license changed without source review")
    return contents.decode("utf-8")


def report_symbol_linkage(binary: Path) -> dict[str, bool]:
    """Record visible, defined vendor symbols before stripping the release binary.

    An absent symbol is not proof that an optimized or inlined component was
    never linked; the third-party notices are bundled regardless of this report.
    """
    nm = shutil.which("llvm-nm") or shutil.which("nm")
    if nm is None:
        raise ValueError("nm or llvm-nm is required for pre-strip vendor linkage inventory")
    result = subprocess.run([nm, "-C", str(binary)], check=True, text=True,
                            capture_output=True)
    lines = result.stdout.splitlines()
    report = {prefix: any(re.search(r"\s_?" + re.escape(prefix), line) and
                          not re.search(r"\s[Uu]\s", line) for line in lines)
              for prefix in SYMBOL_PREFIXES}
    print(json.dumps({"binary": binary.name, "defined_symbol_prefixes": report}, sort_keys=True))
    return report


def vendor_license_name(path: PurePath, source: PurePath) -> str:
    """Use one slash-separated manifest name on POSIX and Windows runners."""
    return path.relative_to(source).as_posix()


def assemble_vendor_notices(source: Path, destination: Path) -> None:
    """Conservatively include pinned vendor license files, not just known link edges."""
    cmake = (source / "vendor/CMakeLists.txt").read_text(encoding="utf-8")
    for component in VENDOR_COMPONENTS:
        if f"add_subdirectory({component})" not in cmake:
            raise ValueError(f"pinned vendor component inventory changed: {component}")
    paths = sorted({*VENDOR_LICENSE_PATHS,
                    *(vendor_license_name(path, source) for path in (source / "vendor").rglob("LICENSE*"))})
    pieces = ["llama.cpp b12774 third-party vendor license inventory\n",
              "Bundled source components: " + ", ".join(VENDOR_COMPONENTS) + "\n",
              "Supplemental default-branch upstream LICENSE texts are not independently confirmed byte-identical to b12774 vendored header notices.\n"]
    for name in paths:
        path = source / name
        contents = path.read_bytes().replace(b"\r\n", b"\n").decode("utf-8")
        if not contents.strip():
            raise ValueError(f"empty upstream vendor notice: {name}")
        pieces.extend((f"\n===== {name} =====\n", contents, "\n"))
    for name, (repository, blob) in UPSTREAM_VENDOR_LICENSES.items():
        pieces.extend((f"\n===== upstream {repository}/LICENSE (Git blob {blob}) =====\n",
                       upstream_license_text(name, blob), "\n"))
    destination.write_text("".join(pieces), encoding="utf-8")


def normalize_notices(directory: Path) -> None:
    """Keep the exact MIT text identical across Windows and Unix checkouts."""
    for name in NOTICE_FILES:
        path = directory / name
        contents = path.read_bytes().replace(b"\r\n", b"\n")
        if not contents.strip():
            raise ValueError(f"empty MIT notice: {name}")
        path.write_bytes(contents)


def binary_name(target: str) -> str:
    if target not in TARGETS:
        raise ValueError(f"unsupported release target: {target}")
    return f"llama-server-{target}{TARGET_SPECS[target].exe_suffix}"


def digest(path: Path) -> str:
    with path.open("rb") as binary:
        return hashlib.file_digest(binary, "sha256").hexdigest()


# Require explicit review of each additional dependency. In particular, CRT,
# OpenMP, app-local DLLs and unrecognized API-set names are not accepted.
WINDOWS_SYSTEM_IMPORTS = frozenset({
    "advapi32.dll", "bcrypt.dll", "crypt32.dll", "dbghelp.dll", "iphlpapi.dll",
    "kernel32.dll", "ntdll.dll", "ole32.dll", "psapi.dll", "secur32.dll",
    "shell32.dll", "user32.dll", "userenv.dll", "version.dll", "winmm.dll",
    "ws2_32.dll",
})


MAX_PE_FILE_BYTES = 512 * 1024 * 1024
MAX_PE_HEADER_OFFSET = 1024 * 1024
MAX_PE_IMPORT_BYTES = 4096 * 20


def windows_imports(path: Path) -> set[str]:
    with path.open("rb") as binary:
        size = os.fstat(binary.fileno()).st_size
        if not 64 <= size <= MAX_PE_FILE_BYTES:
            raise ValueError("invalid Windows file size")

        def read_at(offset: int, length: int, label: str) -> bytes:
            if offset < 0 or length > size - offset:
                raise ValueError(f"truncated Windows {label}")
            binary.seek(offset)
            data = binary.read(length)
            if len(data) != length:
                raise ValueError(f"truncated Windows {label}")
            return data

        return read_windows_imports(read_at, size)


def read_windows_imports(read_at: Callable[[int, int, str], bytes], size: int) -> set[str]:
    dos = read_at(0, 64, "DOS header")
    if dos[:2] != b"MZ":
        raise ValueError("invalid Windows DOS header")
    pe_offset = struct.unpack_from("<I", dos, 0x3C)[0]
    if not 64 <= pe_offset <= MAX_PE_HEADER_OFFSET:
        raise ValueError("invalid Windows PE header offset")
    pe = read_at(pe_offset, 24, "PE header")
    if pe[:4] != b"PE\0\0":
        raise ValueError("invalid Windows PE header")
    sections = struct.unpack_from("<H", pe, 6)[0]
    if not 1 <= sections <= 96:
        raise ValueError("invalid Windows section count")
    optional_size = struct.unpack_from("<H", pe, 20)[0]
    if not 112 <= optional_size <= 4096:
        raise ValueError("invalid Windows optional header")
    optional = read_at(pe_offset + 24, optional_size, "optional header")
    if struct.unpack_from("<H", optional)[0] != 0x20B:
        raise ValueError("Windows llama-server must be PE32+")
    directory_count = struct.unpack_from("<I", optional, 108)[0]
    if not 2 <= directory_count <= (optional_size - 112) // 8:
        raise ValueError("invalid Windows data-directory table")
    if directory_count > 13 and any(
        struct.unpack_from("<II", optional, 112 + 13 * 8)
    ):
        raise ValueError("Windows llama-server must have no delay import directory")
    import_rva, import_size = struct.unpack_from("<II", optional, 120)
    if not import_rva or not import_size:
        raise ValueError("Windows llama-server has no import directory")
    section_offset = pe_offset + 24 + optional_size
    section_table = read_at(section_offset, sections * 40, "section table")
    header_end = section_offset + len(section_table)
    section_info = []
    for index in range(sections):
        _, address, raw_size, raw_offset = struct.unpack_from("<IIII", section_table, index * 40 + 8)
        if not raw_size:
            continue
        if raw_offset < header_end or raw_offset + raw_size > size:
            raise ValueError("invalid Windows section raw range")
        section_info.append((address, raw_size, raw_offset))

    def raw_range(rva: int) -> tuple[int, int]:
        matches = [(raw_offset + rva - address, raw_offset + raw_size)
                   for address, raw_size, raw_offset in section_info
                   if address <= rva < address + raw_size]
        if len(matches) != 1:
            raise ValueError(f"invalid Windows import RVA: {rva}")
        return matches[0]

    imports = set()
    start, limit = raw_range(import_rva)
    if not 20 <= import_size <= MAX_PE_IMPORT_BYTES or start + import_size > limit:
        raise ValueError("invalid Windows import table size")
    table = read_at(start, import_size, "import table")
    for pos in range(0, import_size - 19, 20):
        descriptor = struct.unpack_from("<IIIII", table, pos)
        if not any(descriptor):
            return imports
        name_offset, name_limit = raw_range(descriptor[3])
        name = read_at(name_offset, min(256, name_limit - name_offset), "import name")
        end = name.find(b"\0")
        if end <= 0:
            raise ValueError("unterminated Windows import name")
        imports.add(name[:end].decode("ascii").lower())
    raise ValueError("unterminated Windows import table")


def macos_dependencies(path: Path) -> set[str]:
    """Inspect thin Mach-O load commands even on the Linux manifest runner."""
    with path.open("rb") as binary:
        data = binary.read(32)
        if len(data) < 32 or data[:4] != b"\xcf\xfa\xed\xfe":
            raise ValueError("expected thin 64-bit little-endian Mach-O")
        commands, commands_size = struct.unpack_from("<II", data, 16)
        if commands > 65536 or commands_size > 16 * 1024 * 1024:
            raise ValueError("invalid Mach-O load-command table")
        data += binary.read(commands_size)
        if len(data) != 32 + commands_size:
            raise ValueError("truncated Mach-O load-command table")
    cursor = 32
    end = cursor + commands_size
    dylib_commands = {0xC, 0x18, 0x1F, 0x20, 0x23}
    dependencies = set()
    for _ in range(commands):
        if cursor + 8 > end:
            raise ValueError("truncated Mach-O load command")
        command, size = struct.unpack_from("<II", data, cursor)
        if size < 8 or cursor + size > end:
            raise ValueError("invalid Mach-O load-command size")
        if command & 0x7FFFFFFF in dylib_commands:
            if size < 24:
                raise ValueError("truncated Mach-O dylib command")
            name_offset = struct.unpack_from("<I", data, cursor + 8)[0]
            if name_offset < 24 or name_offset >= size:
                raise ValueError("invalid Mach-O dylib name offset")
            terminator = data.find(b"\0", cursor + name_offset, cursor + size)
            if terminator < 0:
                raise ValueError("unterminated Mach-O dylib name")
            dependencies.add(data[cursor + name_offset : terminator].decode("utf-8"))
        cursor += size
    if cursor != end:
        raise ValueError("Mach-O load-command size mismatch")
    return dependencies


def check_closure(path: Path, target: str) -> None:
    if "linux" in target:
        dynamic = subprocess.run(["readelf", "-d", str(path)], capture_output=True, text=True, check=False)
        if dynamic.returncode and "There is no dynamic section" not in dynamic.stderr:
            raise ValueError(f"readelf could not inspect {path}: {dynamic.stderr}")
        if re.search(r"\(NEEDED\)|\(RPATH\)|\(RUNPATH\)", dynamic.stdout):
            raise ValueError("Linux llama-server must have no external shared-library dependencies")
    elif "apple" in target:
        for dependency in macos_dependencies(path):
            if not dependency.startswith(("/usr/lib/", "/System/Library/")):
                raise ValueError(f"macOS llama-server needs a non-system dylib: {dependency}")
    else:
        # The static MSVC CRT and no-OpenMP flags are enforced at build time;
        # inspect the import table as well so they cannot silently regress.
        imports = windows_imports(path)
        unexpected = imports - WINDOWS_SYSTEM_IMPORTS
        if unexpected:
            raise ValueError(f"Windows llama-server has non-standalone imports: {sorted(unexpected)}")
        print(f"Windows llama-server {target} system DLL imports: {', '.join(sorted(imports))}")


def check_binary(path: Path, target: str, sha256: str) -> None:
    if not re.fullmatch(r"[0-9a-f]{64}", sha256):
        raise ValueError("manifest SHA256 must be lower-case hex")
    verify_llama_server_input(path, sha256, TARGET_SPECS[target])
    check_closure(path, target)


def check_zig_version(zig_version: str) -> None:
    if zig_version != ZIG_VERSION:
        raise ValueError(f"Expected Zig version {ZIG_VERSION}, got {zig_version}")


def collect_musl_notice(lib_dir: Path, zig_version: str, destination: Path) -> None:
    check_zig_version(zig_version)
    musl = lib_dir / "libc/musl"
    version = (musl / "src/internal/version.h").read_text(encoding="utf-8")
    if not re.search(rf'^#define VERSION "{re.escape(MUSL_VERSION)}"$', version, re.MULTILINE):
        raise ValueError(f"Expected bundled musl version {MUSL_VERSION}")
    content = (musl / "COPYRIGHT").read_bytes()
    if hashlib.sha256(content).hexdigest() != MUSL_NOTICE_SHA256:
        raise ValueError("Pinned musl copyright SHA-256 mismatch")
    destination.write_bytes(content)
    print(f"Zig {ZIG_VERSION} bundles musl {MUSL_VERSION}; COPYRIGHT SHA-256 {MUSL_NOTICE_SHA256}")


def collect_toolchain_notices(source: Path, destination: Path) -> None:
    # The Zig distribution doesn't reliably include these source licenses.
    # Bound both the sparse source checkout and the exact distributed bytes.
    revision = subprocess.check_output(["git", "-C", str(source), "rev-parse", "HEAD"], text=True)
    if revision.strip() != linkage.ZIG_COMMIT:
        raise ValueError("unexpected Zig notice source")
    shutil.copyfile(source / "LICENSE", destination / "LICENSE-zig")
    with (destination / "LICENSE-llvm").open("wb") as out:
        for name in ("libcxx", "libcxxabi", "libunwind"):
            out.write(f"===== {name}/LICENSE.TXT =====\n".encode())
            out.write((source / "lib" / name / "LICENSE.TXT").read_bytes() + b"\n")
    for name in TOOLCHAIN_NOTICES:
        llama_cpp_notice_digest(destination / name)


def load_manifest(path: Path) -> dict:
    manifest = json.loads(path.read_text(encoding="utf-8"))
    if set(manifest) != {"sourceTag", "sourceCommit", "releaseTag", "sha256", "notices", "linkage"}:
        raise ValueError("unexpected manifest fields")
    if manifest.get("sourceTag") != SOURCE_TAG or manifest.get("sourceCommit") != SOURCE_COMMIT:
        raise ValueError("llama.cpp source revision differs from pinned build")
    if manifest.get("releaseTag") != RELEASE_TAG:
        raise ValueError("llama-server release tag differs from pinned build")
    for key, names in (("sha256", TARGETS), ("linkage", set(linkage.LINUX)),
                       ("notices", {*NOTICE_FILES, MUSL_NOTICE_NAME, *TOOLCHAIN_NOTICES})):
        values = manifest[key]
        if not isinstance(values, dict) or set(values) != names or not all(
            isinstance(v, str) and re.fullmatch("[0-9a-f]{64}", v) for v in values.values()
        ):
            raise ValueError(f"invalid manifest {key}")
    for name, expected in {MUSL_NOTICE_NAME: MUSL_NOTICE_SHA256, **TOOLCHAIN_NOTICES}.items():
        if manifest["notices"][name] != expected:
            raise ValueError(f"manifest {name} SHA-256 mismatch")
    return manifest


def inventory(directory: Path) -> dict:
    hashes = {}
    for target in sorted(TARGETS):
        path = directory / binary_name(target)
        hashes[target] = digest(path)
        check_binary(path, target, hashes[target])
    notices = {name: llama_cpp_notice_digest(directory / name)
               for name in (*NOTICE_FILES, MUSL_NOTICE_NAME, *TOOLCHAIN_NOTICES)}
    maps = {}
    for target in linkage.LINUX:
        path = directory / f"linux-linkage-{target}.json"
        record = json.loads(path.read_text(encoding="utf-8"))
        linkage.check_record(record, target)
        if record["binarySha256"] != hashes[target]:
            raise ValueError("link inventory does not match the staged server")
        maps[target] = digest(path)
    return {"sourceTag": SOURCE_TAG, "sourceCommit": SOURCE_COMMIT,
            "releaseTag": RELEASE_TAG, "sha256": hashes, "notices": notices, "linkage": maps}


def require_files(directory: Path, names: set[str]) -> None:
    paths = list(directory.iterdir())
    if {p.name for p in paths} != names or any(p.is_symlink() or not p.is_file() for p in paths):
        raise ValueError(f"unexpected file set in {directory}")


def assemble(incoming: Path, directory: Path, attempt: int) -> None:
    prefix = f"attempt-{attempt}-llama-server-"
    if attempt < 1 or {p.name for p in incoming.iterdir()} != {prefix + t for t in TARGETS}:
        raise ValueError("expected six target artifacts from the same attempt")
    directory.mkdir()
    for target in sorted(TARGETS):
        source = incoming / (prefix + target)
        names = {binary_name(target), *llama_cpp_notices(TARGET_SPECS[target])}
        if target in linkage.LINUX:
            names.add(f"linux-linkage-{target}.json")
        require_files(source, names)
        for name in names:
            dest = directory / name
            if dest.exists():
                if digest(dest) != digest(source / name):
                    raise ValueError(f"inconsistent {name} on {target}")
            else:
                shutil.copyfile(source / name, dest)
    (directory / "manifest.json").write_bytes(manifest_bytes(directory))
    (directory / "SHA256SUMS").write_bytes(checksums(directory))


def manifest_bytes(directory: Path) -> bytes:
    return (json.dumps(inventory(directory), indent=2, sort_keys=True) + "\n").encode()


def checksum_names() -> set[str]:
    return {"manifest.json", *NOTICE_FILES, MUSL_NOTICE_NAME, *TOOLCHAIN_NOTICES,
            *(binary_name(t) for t in TARGETS),
            *(f"linux-linkage-{t}.json" for t in linkage.LINUX)}


def checksums(directory: Path) -> bytes:
    return "".join(f"{digest(directory / n)}  {n}\n" for n in sorted(checksum_names())).encode()


def verify_set(directory: Path, signed: bool) -> None:
    names = checksum_names() | {"SHA256SUMS"}
    if signed:
        names.add("manifest.json.sigstore")
    require_files(directory, names)
    if (directory / "manifest.json").read_bytes() != manifest_bytes(directory):
        raise ValueError("manifest does not match engine inputs")
    if (directory / "SHA256SUMS").read_bytes() != checksums(directory):
        raise ValueError("checksum set does not match engine inputs")


def main() -> None:
    parser = argparse.ArgumentParser()
    sub = parser.add_subparsers(dest="operation", required=True)
    create = sub.add_parser("create")
    create.add_argument("directory", type=Path)
    create.add_argument("manifest", type=Path)
    for command in ("assemble", "toolchain-notices"):
        producer = sub.add_parser(command)
        producer.add_argument("source", type=Path)
        producer.add_argument("directory", type=Path)
        if command == "assemble":
            producer.add_argument("--attempt", required=True, type=int)
    bundle = sub.add_parser("verify-set")
    bundle.add_argument("directory", type=Path)
    bundle.add_argument("--signed", action="store_true")
    verify = sub.add_parser("verify")
    verify.add_argument("manifest", type=Path)
    verify.add_argument("target", choices=sorted(TARGETS))
    verify.add_argument("binary", type=Path)
    check = sub.add_parser("check")
    check.add_argument("target", choices=sorted(TARGETS))
    check.add_argument("binary", type=Path)
    fetch = sub.add_parser("fetch")
    fetch.add_argument("target", choices=sorted(TARGETS))
    normalize = sub.add_parser("normalize-notices")
    normalize.add_argument("directory", type=Path)
    vendor = sub.add_parser("vendor-notices")
    vendor.add_argument("source", type=Path)
    vendor.add_argument("destination", type=Path)
    symbols = sub.add_parser("symbol-linkage")
    symbols.add_argument("binary", type=Path)
    musl_notice = sub.add_parser("collect-musl-notice")
    musl_notice.add_argument("destination", type=Path)
    args = parser.parse_args()
    if args.operation == "normalize-notices":
        normalize_notices(args.directory)
    elif args.operation == "vendor-notices":
        assemble_vendor_notices(args.source, args.destination)
    elif args.operation == "symbol-linkage":
        report_symbol_linkage(args.binary)
    elif args.operation == "collect-musl-notice":
        zig_version = subprocess.check_output(["zig", "version"], text=True).strip()
        check_zig_version(zig_version)
        environment = json.loads(subprocess.check_output(["zig", "env"], text=True))
        collect_musl_notice(Path(environment["lib_dir"]), zig_version, args.destination)
    elif args.operation == "toolchain-notices":
        collect_toolchain_notices(args.source, args.directory)
    elif args.operation == "assemble":
        assemble(args.source, args.directory, args.attempt)
    elif args.operation == "verify-set":
        verify_set(args.directory, args.signed)
    elif args.operation == "create":
        args.manifest.write_bytes(manifest_bytes(args.directory))
    elif args.operation == "check":
        sha256 = digest(args.binary)
        check_binary(args.binary, args.target, sha256)
        print(sha256)
    elif args.operation == "fetch":
        if not isinstance(RELEASE_MANIFEST_SHA256, str) or not re.fullmatch(
            r"[0-9a-f]{64}", RELEASE_MANIFEST_SHA256
        ):
            raise ValueError("released llama-server manifest SHA-256 is not pinned in reviewed source")
        if not os.environ.get("GH_TOKEN") or not os.environ.get("GITHUB_REPOSITORY"):
            raise ValueError("GitHub workflow token and repository are required")
        directory = Path(os.environ["RUNNER_TEMP"]) / "llama-server" / args.target
        directory.mkdir(parents=True, exist_ok=True)
        required_notices = llama_cpp_notices(TARGET_SPECS[args.target])
        subprocess.run(["gh", "release", "download", RELEASE_TAG, "--repo", os.environ["GITHUB_REPOSITORY"],
                        "--dir", str(directory), "--pattern", "manifest.json", "--pattern", binary_name(args.target),
                        *[option for name in required_notices for option in ("--pattern", name)]], check=True)
        if digest(directory / "manifest.json") != RELEASE_MANIFEST_SHA256:
            raise ValueError("released llama-server manifest differs from reviewed SHA-256")
        manifest = load_manifest(directory / "manifest.json")
        binary = directory / binary_name(args.target)
        sha256 = manifest["sha256"][args.target]
        check_binary(binary, args.target, sha256)
        for name in required_notices:
            if llama_cpp_notice_digest(directory / name) != manifest["notices"][name]:
                raise ValueError(f"Notice digest mismatch: {name}")
        output = Path(os.environ["GITHUB_ENV"])
        with output.open("a", encoding="utf-8") as env_file:
            env_file.write(f"LLAMA_SERVER_BIN={binary}\nLLAMA_SERVER_SHA256={sha256}\n")
            env_file.write(f"LLAMA_SERVER_NOTICE_DIR={directory}\n")
    else:
        manifest = load_manifest(args.manifest)
        if args.binary.name != binary_name(args.target):
            raise ValueError("binary filename does not match target")
        sha256 = manifest["sha256"][args.target]
        check_binary(args.binary, args.target, sha256)
        print(sha256)


if __name__ == "__main__":
    main()
