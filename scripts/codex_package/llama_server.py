"""Fail-closed binary and notice checks for standalone llama-server artifacts."""

import hashlib
from pathlib import Path
import re
import struct

from .targets import TargetSpec


LLAMA_CPP_NOTICES = ("LICENSE-llama.cpp", "LICENSE-jsonhpp", "LICENSE-httplib", "LICENSE-vendors")
MUSL_NOTICE_NAME = "LICENSE-musl"
# Zig 0.14.0 (5ad91a646a753cc3eecd8751e61cf458dadd9ac4), bundled musl 1.2.5.
MUSL_NOTICE_SHA256 = "f9bc4423732350eb0b3f7ed7e91d530298476f8fec0c6c427a1c04ade22655af"


def llama_cpp_notices(spec: TargetSpec) -> tuple[str, ...]:
    if spec.target.endswith("-linux-musl"):
        return (*LLAMA_CPP_NOTICES, MUSL_NOTICE_NAME)
    return LLAMA_CPP_NOTICES


def llama_cpp_notice_digest(path: Path) -> str:
    if not path.is_file():
        raise RuntimeError(f"Missing llama-server notice: {path.name}")
    content = path.read_bytes()
    if not content.strip():
        raise RuntimeError(f"Empty llama-server notice: {path.name}")
    digest = hashlib.sha256(content).hexdigest()
    if path.name == MUSL_NOTICE_NAME and digest != MUSL_NOTICE_SHA256:
        raise RuntimeError("Pinned musl copyright SHA-256 mismatch")
    return digest


def verify_llama_server_input(
    binary_path: Path | None, expected: str | None, spec: TargetSpec
) -> None:
    if binary_path is None:
        raise RuntimeError("open-interpreter packages require a llama-server binary.")
    if expected is None or re.fullmatch(r"[0-9a-fA-F]{64}", expected) is None:
        raise RuntimeError("open-interpreter packages require a pinned llama-server SHA-256.")
    with binary_path.open("rb") as binary:
        actual = hashlib.file_digest(binary, "sha256").hexdigest()
    if actual != expected.lower():
        raise RuntimeError("llama-server binary SHA-256 does not match the pinned digest.")
    with binary_path.open("rb") as binary:
        header = binary.read(64)
        if spec.is_linux:
            if not header.startswith(b"\x7fELF") or len(header) < 20:
                raise RuntimeError("llama-server is not an ELF executable for this target.")
            if header[4:6] != b"\x02\x01":
                raise RuntimeError("llama-server requires a little-endian 64-bit ELF executable.")
            machine = struct.unpack_from("<H", header, 18)[0]
            expected_machine = 183 if spec.target.startswith("aarch64-") else 62
            if spec.target.endswith("linux-musl"):
                verify_musl_elf_interpreter(binary, header, spec)
        elif spec.is_windows:
            if not header.startswith(b"MZ") or len(header) < 64:
                raise RuntimeError("llama-server is not a Windows PE executable.")
            pe_offset = struct.unpack_from("<I", header, 60)[0]
            if pe_offset > 1_048_576:
                raise RuntimeError("llama-server has an invalid PE header offset.")
            binary.seek(pe_offset)
            pe_header = binary.read(6)
            if not pe_header.startswith(b"PE\0\0") or len(pe_header) < 6:
                raise RuntimeError("llama-server has an invalid PE header.")
            machine = struct.unpack_from("<H", pe_header, 4)[0]
            expected_machine = 0xAA64 if spec.target.startswith("aarch64-") else 0x8664
        else:
            if header[:4] != b"\xcf\xfa\xed\xfe" or len(header) < 8:
                raise RuntimeError("llama-server requires a thin 64-bit macOS Mach-O executable.")
            machine = struct.unpack_from("<I", header, 4)[0]
            expected_machine = 0x0100000C if spec.target.startswith("aarch64-") else 0x01000007
        if machine != expected_machine:
            raise RuntimeError(f"llama-server CPU architecture does not match {spec.target}.")


def verify_musl_elf_interpreter(binary, header: bytes, spec: TargetSpec) -> None:
    """A glibc-linked ELF is not a valid Linux MUSL release input."""
    program_offset = struct.unpack_from("<Q", header, 32)[0]
    entry_size = struct.unpack_from("<H", header, 54)[0]
    entry_count = struct.unpack_from("<H", header, 56)[0]
    if not entry_count:
        return  # A statically linked executable has no interpreter.
    if not program_offset or entry_size < 56:
        raise RuntimeError("llama-server has an invalid ELF program header table.")
    for index in range(entry_count):
        binary.seek(program_offset + index * entry_size)
        entry = binary.read(56)
        if len(entry) != 56:
            raise RuntimeError("llama-server has a truncated ELF program header table.")
        if struct.unpack_from("<I", entry)[0] != 3:  # PT_INTERP
            continue
        offset = struct.unpack_from("<Q", entry, 8)[0]
        size = struct.unpack_from("<Q", entry, 32)[0]
        if not 1 <= size <= 4096:
            raise RuntimeError("llama-server has an invalid ELF interpreter.")
        binary.seek(offset)
        interpreter = binary.read(size)
        if len(interpreter) != size or not interpreter.endswith(b"\0"):
            raise RuntimeError("llama-server has a truncated ELF interpreter.")
        expected = (
            b"/lib/ld-musl-aarch64.so.1\0"
            if spec.target.startswith("aarch64-")
            else b"/lib/ld-musl-x86_64.so.1\0"
        )
        if interpreter != expected:
            raise RuntimeError("llama-server Linux MUSL target has an incompatible interpreter.")
        return
