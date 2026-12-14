"""Bind package resources to the reviewed engine release, never to package claims."""

from dataclasses import dataclass
import hashlib
import json
from pathlib import Path
import re
import shutil
import stat

from . import llama_server
from .targets import HOST_RELEASE_TARGETS, TARGET_SPECS, TargetSpec


# The byte-exact released manifest is reviewed alongside the producer's shared
# pin. Neither is derived from a PR artifact, a command-line flag or a tarball.
MANIFEST = Path(__file__).with_name("llama-server-manifest.json")
RESOURCE_DIR = "codex-resources/llama.cpp"
TARGETS = frozenset(HOST_RELEASE_TARGETS.values())
LINUX_TARGETS = frozenset(t for t in TARGETS if TARGET_SPECS[t].is_linux)
LINUX_NOTICES = ("LICENSE-musl", "LICENSE-zig", "LICENSE-llvm")


def unique_object(pairs):
    result = dict(pairs)
    if len(result) != len(pairs):
        raise ValueError("duplicate JSON key")
    return result


def _regular(path: Path) -> None:
    if path.is_symlink() or not path.is_file():
        raise ValueError(f"missing or linked engine resource: {path.name}")


@dataclass(frozen=True)
class EngineInventory:
    binary: str
    sha256: str
    notices: dict[str, str]

    def metadata(self):
        return {
            "llamaServer": f"{RESOURCE_DIR}/{self.binary}",
            "llamaServerSha256": self.sha256,
            "llamaServerNotices": self.notices,
        }

    def files(self):
        return {self.binary: self.sha256, **self.notices}


def reviewed_engine(spec: TargetSpec) -> EngineInventory:
    pin = getattr(llama_server, "RELEASE_MANIFEST_SHA256", None)
    if not isinstance(pin, str) or not re.fullmatch("[0-9a-f]{64}", pin):
        raise ValueError("engine release manifest is not pinned in reviewed source")
    _regular(MANIFEST)
    raw = MANIFEST.read_bytes()
    if hashlib.sha256(raw).hexdigest() != pin:
        raise ValueError("engine release manifest digest mismatch")
    manifest = json.loads(raw, object_pairs_hook=unique_object)
    if (not isinstance(manifest, dict)
            or set(manifest) != {"sourceTag", "sourceCommit", "releaseTag", "sha256", "notices", "linkage"}
            or manifest.get("sourceTag") != "b12774"
            or manifest.get("sourceCommit") != "171527522610996f5f0acf12334e185156ca8f44"
            or manifest.get("releaseTag") != "llama-server-b12774-v1"
            or spec.target not in TARGETS):
        raise ValueError("unexpected engine release identity or target")
    # The package contract includes the toolchain notices even when reading an
    # older producer manifest. Linkage reports are attestations, not resources.
    notices = {*llama_server.LLAMA_CPP_NOTICES, *LINUX_NOTICES}
    for key, names in (("sha256", TARGETS), ("notices", notices),
                       ("linkage", LINUX_TARGETS)):
        group = manifest.get(key)
        if (not isinstance(group, dict) or set(group) != names
                or not all(isinstance(d, str) and re.fullmatch("[0-9a-f]{64}", d)
                           for d in group.values())):
            raise ValueError(f"invalid engine manifest {key} inventory")
    toolchain = getattr(llama_server, "TOOLCHAIN_NOTICES", {})
    if set(toolchain) != {"LICENSE-zig", "LICENSE-llvm"}:
        raise ValueError("missing engine toolchain notice pins")
    pinned = {llama_server.MUSL_NOTICE_NAME: llama_server.MUSL_NOTICE_SHA256, **toolchain}
    for name, digest in pinned.items():
        if manifest["notices"][name] != digest:
            raise ValueError(f"engine manifest differs from pinned notice: {name}")
    required = llama_server.LLAMA_CPP_NOTICES + (LINUX_NOTICES if spec.is_linux else ())
    return EngineInventory(
        "llama-server" + spec.exe_suffix,
        manifest["sha256"][spec.target],
        {name: manifest["notices"][name] for name in required},
    )


def _check_files(directory: Path, binary: Path, spec: TargetSpec, engine: EngineInventory):
    _regular(binary)
    llama_server.verify_llama_server_input(binary, engine.sha256, spec)
    for name, expected in engine.notices.items():
        path = directory / name
        _regular(path)
        if llama_server.llama_cpp_notice_digest(path) != expected:
            raise ValueError(f"engine notice digest mismatch: {name}")


def verify_engine_source(source: Path, spec: TargetSpec) -> tuple[EngineInventory, Path]:
    engine = reviewed_engine(spec)
    if source.is_symlink() or not source.is_dir():
        raise ValueError("invalid engine input directory")
    binary = source / f"llama-server-{spec.target}{spec.exe_suffix}"
    _check_files(source, binary, spec, engine)
    return engine, binary


def stage_engine(package: Path, source: Path, spec: TargetSpec) -> dict:
    engine, binary = verify_engine_source(source, spec)
    dest = package / RESOURCE_DIR
    dest.mkdir()
    staged = dest / engine.binary
    shutil.copyfile(binary, staged)
    if not spec.is_windows:
        staged.chmod(0o755)
    for name in engine.notices:
        shutil.copyfile(source / name, dest / name)
    return engine.metadata()


def validate_engine(package: Path, metadata: dict, spec: TargetSpec, *, required: bool):
    directory = package / RESOURCE_DIR
    claims = {k: v for k, v in metadata.items() if k.startswith("llamaServer")}
    if not required:
        if claims or directory.exists() or directory.is_symlink():
            raise ValueError("unexpected engine resources or metadata")
        return
    engine = reviewed_engine(spec)
    if claims != engine.metadata():
        raise ValueError("engine metadata differs from reviewed inventory")
    if (directory.parent.is_symlink() or directory.is_symlink() or not directory.is_dir()
            or {p.name for p in directory.iterdir()} != set(engine.files())):
        raise ValueError("invalid staged engine inventory")
    binary = directory / engine.binary
    _check_files(directory, binary, spec, engine)
    if not spec.is_windows and not (binary.stat().st_mode & stat.S_IXUSR):
        raise ValueError("staged engine is not executable")
