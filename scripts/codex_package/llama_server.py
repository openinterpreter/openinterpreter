"""Fail-closed binary and notice checks for standalone llama-server artifacts."""

import hashlib
from pathlib import Path
import re
import struct

from .targets import TargetSpec


# Only a separate review of promoted assets can set this. Never use a PR checksum.
RELEASE_MANIFEST_SHA256 = None
LLAMA_CPP_NOTICES = ("LICENSE-llama.cpp", "LICENSE-jsonhpp", "LICENSE-httplib", "LICENSE-vendors")
MUSL_NOTICE_NAME = "LICENSE-musl"
# Zig 0.14.0 (5ad91a646a753cc3eecd8751e61cf458dadd9ac4), bundled musl 1.2.5.
MUSL_NOTICE_SHA256 = "f9bc4423732350eb0b3f7ed7e91d530298476f8fec0c6c427a1c04ade22655af"
# Same Zig revision: root LICENSE and the ordered libcxx, libcxxabi, libunwind
# LICENSE.TXT inventory emitted by the Linux producer.
TOOLCHAIN_NOTICES = {
    "LICENSE-zig": "5c537d6853e005298a285d508cff9ac7192cea23576c840d485b2b586a7ff177",
    "LICENSE-llvm": "8a5e4a6738a4cf5f0f37429ced084a0e96594e8faddb9c9b235772e2ecb8dcf0",
}


def llama_cpp_notices(spec: TargetSpec) -> tuple[str, ...]:
    if spec.target.endswith("-linux-musl"):
        return (*LLAMA_CPP_NOTICES, MUSL_NOTICE_NAME, *TOOLCHAIN_NOTICES)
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
    if path.name in TOOLCHAIN_NOTICES and digest != TOOLCHAIN_NOTICES[path.name]:
        raise RuntimeError(f"Pinned {path.name} SHA-256 mismatch")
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
                verify_static_elf_interpreter(binary, header)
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


def verify_static_elf_interpreter(binary, header: bytes) -> None:
    """Require a static executable with an entry point in file-backed code."""
    if len(header) < 64:
        raise RuntimeError("llama-server has a truncated ELF header.")
    elf_type = struct.unpack_from("<H", header, 16)[0]
    if elf_type not in (2, 3):  # ET_EXEC, ET_DYN (static PIE)
        raise RuntimeError("llama-server has an unsupported ELF executable type.")
    entry_point, program_offset = struct.unpack_from("<QQ", header, 24)
    entry_size = struct.unpack_from("<H", header, 54)[0]
    entry_count = struct.unpack_from("<H", header, 56)[0]
    binary.seek(0, 2)
    size = binary.tell()
    if (not 0 < entry_count < 0xFFFF or entry_size != 56 or program_offset < 64
            or program_offset + entry_size * entry_count > size):
        raise RuntimeError("llama-server has an invalid ELF program header table.")
    binary.seek(program_offset)
    executable_entry = False
    for _ in range(entry_count):
        entry = binary.read(56)
        if len(entry) != 56:
            raise RuntimeError("llama-server has a truncated ELF program header table.")
        kind, flags, offset, address, _, file_size, memory_size, _ = struct.unpack(
            "<IIQQQQQQ", entry
        )
        if kind == 3:  # PT_INTERP
            raise RuntimeError("Static llama-server must have no PT_INTERP program header.")
        if kind == 1:  # PT_LOAD
            if file_size > memory_size or (file_size and offset + file_size > size):
                raise RuntimeError("llama-server has an invalid ELF load segment.")
            if flags & 1 and entry_point and 0 <= entry_point - address < file_size:  # PF_X
                executable_entry = True
    if not executable_entry:
        raise RuntimeError("llama-server entry point is not in a file-backed executable ELF segment.")
