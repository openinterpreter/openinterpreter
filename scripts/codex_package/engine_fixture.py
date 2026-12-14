"""Offline package test inputs. No real release assets or trust pins."""

from contextlib import contextmanager
import hashlib
import json
import struct
from unittest.mock import patch

from . import llama_server, oix_engine
from .targets import TARGET_SPECS


def binary_fixture(spec):
    arm = spec.target.startswith("aarch64-")
    if spec.is_linux:
        # One static ELF load segment with a file-backed entry point.
        image = bytearray(121)
        image[:6] = b"\x7fELF\x02\x01"
        struct.pack_into("<HH", image, 16, 2, 183 if arm else 62)
        struct.pack_into("<QQ", image, 24, 0x400078, 64)
        struct.pack_into("<HH", image, 54, 56, 1)
        struct.pack_into("<IIQQQQQQ", image, 64, 1, 5, 0, 0x400000, 0, 121, 121, 4096)
        return bytes(image)
    if spec.is_windows:
        image = bytearray(70)
        image[:2] = b"MZ"
        struct.pack_into("<I4sH", image, 60, 64, b"PE\0\0", 0xAA64 if arm else 0x8664)
        return bytes(image)
    return b"\xcf\xfa\xed\xfe" + struct.pack("<I", 0x0100000C if arm else 0x01000007)


@contextmanager
def engine_release(root):
    """Model the flat verified fetch directory, not a user-supplied package digest."""
    source = root / "engine"
    source.mkdir()
    manifest = {
        "sourceTag": "b12774",
        "sourceCommit": "171527522610996f5f0acf12334e185156ca8f44",
        "releaseTag": "llama-server-b12774-v1",
        "sha256": {},
        "notices": {},
        "linkage": {},
    }
    for target in sorted(oix_engine.TARGETS):
        spec = TARGET_SPECS[target]
        payload = binary_fixture(spec)
        (source / f"llama-server-{target}{spec.exe_suffix}").write_bytes(payload)
        manifest["sha256"][target] = hashlib.sha256(payload).hexdigest()
        if spec.is_linux:
            manifest["linkage"][target] = hashlib.sha256(target.encode()).hexdigest()
    for name in ("LICENSE-llama.cpp", "LICENSE-jsonhpp", "LICENSE-httplib",
                 "LICENSE-vendors", "LICENSE-musl", "LICENSE-zig", "LICENSE-llvm"):
        content = f"fixture {name}\n".encode()
        (source / name).write_bytes(content)
        manifest["notices"][name] = hashlib.sha256(content).hexdigest()
    reviewed = root / "reviewed.json"
    reviewed.write_bytes(json.dumps(manifest, sort_keys=True).encode())
    pin = hashlib.sha256(reviewed.read_bytes()).hexdigest()
    with (
        patch.object(oix_engine, "MANIFEST", reviewed),
        patch.object(llama_server, "RELEASE_MANIFEST_SHA256", pin, create=True),
        patch.object(llama_server, "MUSL_NOTICE_SHA256", manifest["notices"]["LICENSE-musl"]),
        patch.object(llama_server, "TOOLCHAIN_NOTICES", {
            name: manifest["notices"][name] for name in ("LICENSE-zig", "LICENSE-llvm")
        }, create=True),
    ):
        yield source
