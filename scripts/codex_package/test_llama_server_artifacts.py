"""The pinned engine manifest must reject target swaps and incomplete notices."""

import importlib.util
import hashlib
import json
import os
from pathlib import Path, PureWindowsPath
import struct
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
os.environ.setdefault("CODEX_REPO_ROOT", str(ROOT))
HELPER = ROOT / ".github/scripts/llama_server_artifacts.py"
spec = importlib.util.spec_from_file_location("llama_server_artifacts", HELPER)
assert spec and spec.loader
artifacts = importlib.util.module_from_spec(spec)
spec.loader.exec_module(artifacts)


class LlamaServerArtifactTest(unittest.TestCase):
    def test_wrong_zig_version_fails_before_reading_zig_environment(self) -> None:
        argv = [str(HELPER), "collect-musl-notice", "LICENSE-musl"]
        with patch.object(sys, "argv", argv), patch.object(
            artifacts.subprocess, "check_output", return_value="0.14.1\n"
        ) as check_output:
            with self.assertRaisesRegex(ValueError, "Expected Zig version 0.14.0"):
                artifacts.main()
            check_output.assert_called_once_with(["zig", "version"], text=True)

    def test_windows_arm_baseline_rejects_enabled_or_missing_features(self) -> None:
        checker = ROOT / ".github/scripts/check-llama-arm64-baseline.sh"
        features = ("DOTPROD", "MATMUL_INT8", "SVE", "SME", "FP16_VECTOR_ARITHMETIC")
        all_false = dict.fromkeys(features, "")

        with tempfile.TemporaryDirectory() as directory:
            cache = Path(directory) / "CMakeCache.txt"

            def check(values: dict[str, str]) -> subprocess.CompletedProcess[str]:
                cache.write_text(
                    "GGML_NATIVE:BOOL=OFF\nGGML_CPU_ARM_ARCH:UNINITIALIZED=armv8-a\n"
                    + "".join(f"HAVE_{name}:INTERNAL={value}\n" for name, value in values.items()),
                    encoding="utf-8",
                )
                return subprocess.run(["bash", str(checker), str(cache)], capture_output=True, text=True)

            baseline = check(all_false)
            self.assertEqual(baseline.returncode, 0, baseline.stderr)
            for feature in features:
                with self.subTest(feature=feature):
                    self.assertNotEqual(check({**all_false, feature: "1"}).returncode, 0)
                    missing = {name: value for name, value in all_false.items() if name != feature}
                    self.assertNotEqual(check(missing).returncode, 0)

    def test_collect_pinned_musl_copyright_from_zig(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            musl = root / "libc/musl"
            version = musl / "src/internal/version.h"
            version.parent.mkdir(parents=True)
            version.write_text('#define VERSION "1.2.5"\n', encoding="utf-8")
            notice = musl / "COPYRIGHT"
            notice.write_bytes(b"Bundled musl copyright\n")
            destination = root / "LICENSE-musl"
            with patch.object(
                artifacts, "MUSL_NOTICE_SHA256", hashlib.sha256(notice.read_bytes()).hexdigest()
            ):
                artifacts.collect_musl_notice(root, "0.14.0", destination)
                self.assertEqual(destination.read_bytes(), notice.read_bytes())
                with self.assertRaisesRegex(ValueError, "Zig version"):
                    artifacts.collect_musl_notice(root, "0.14.1", destination)
                notice.write_bytes(b"Altered notice")
                with self.assertRaisesRegex(ValueError, "copyright SHA-256"):
                    artifacts.collect_musl_notice(root, "0.14.0", destination)
                notice.unlink()
                with self.assertRaises(FileNotFoundError):
                    artifacts.collect_musl_notice(root, "0.14.0", destination)
                version.write_text('#define VERSION "1.2.4"\n', encoding="utf-8")
                with self.assertRaisesRegex(ValueError, "musl version"):
                    artifacts.collect_musl_notice(root, "0.14.0", destination)

    def test_vendor_license_name_has_one_cross_platform_spelling(self) -> None:
        self.assertEqual(artifacts.vendor_license_name(
            PureWindowsPath(r"C:\source\vendor\hash\xxhash\LICENSE"),
            PureWindowsPath(r"C:\source"),
        ), "vendor/hash/xxhash/LICENSE")
        self.assertEqual(artifacts.vendor_license_name(
            Path("/source/vendor/hash/xxhash/LICENSE"), Path("/source")
        ), "vendor/hash/xxhash/LICENSE")

    def test_vendor_symbol_inventory_reports_only_defined_prefixes(self) -> None:
        from subprocess import CompletedProcess
        with patch.object(artifacts.shutil, "which", return_value="nm"), patch.object(
            artifacts.subprocess, "run", return_value=CompletedProcess(
                ["nm"], 0, "0001 T _stbi_load\n         U _ma_init\n0002 T subprocess_create\n", ""
            ),
        ):
            self.assertEqual(artifacts.report_symbol_linkage(Path("llama-server")),
                             {"stbi_": True, "ma_": False, "subprocess_": True})

    def test_thin_macho_dependency_parser_rejects_non_system_dylib(self) -> None:
        def macho(dependency: str) -> bytes:
            name = dependency.encode() + b"\0"
            command = struct.pack("<IIIIII", 0xC, 24 + len(name), 24, 0, 0, 0) + name
            header = struct.pack("<IIIIIIII", 0xFEEDFACF, 0x0100000C, 0, 2, 1, len(command), 0, 0)
            return header + command

        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "llama-server"
            path.write_bytes(macho("/usr/lib/libSystem.B.dylib"))
            with patch.object(Path, "read_bytes", side_effect=AssertionError("unbounded read")):
                self.assertEqual(artifacts.macos_dependencies(path), {"/usr/lib/libSystem.B.dylib"})
            artifacts.check_closure(path, "aarch64-apple-darwin")
            oversized = bytearray(path.read_bytes())
            struct.pack_into("<I", oversized, 20, 0xFFFFFFFF)
            path.write_bytes(oversized)
            with self.assertRaisesRegex(ValueError, "load-command table"):
                artifacts.macos_dependencies(path)
            path.write_bytes(macho("@rpath/libggml.dylib"))
            with self.assertRaisesRegex(ValueError, "non-system dylib"):
                artifacts.check_closure(path, "aarch64-apple-darwin")

    def test_notice_normalization_preserves_text_across_windows_and_unix(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for name in artifacts.NOTICE_FILES:
                (root / name).write_bytes(b"MIT license\r\nCopyright holders\r\n")
            artifacts.normalize_notices(root)
            for name in artifacts.NOTICE_FILES:
                self.assertEqual((root / name).read_bytes(), b"MIT license\nCopyright holders\n")

    def test_vendor_notice_inventory_requires_pinned_components_and_licenses(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            vendor = root / "vendor"
            vendor.mkdir()
            (vendor / "CMakeLists.txt").write_text(
                "\n".join(f"add_subdirectory({name})" for name in artifacts.VENDOR_COMPONENTS),
                encoding="utf-8",
            )
            for name in artifacts.VENDOR_LICENSE_PATHS:
                path = root / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text("Copyright source\r\nMIT or BSD license\r\n", encoding="utf-8")
            dest = root / "LICENSE-vendors"
            artifacts.assemble_vendor_notices(root, dest)
            notice = dest.read_text(encoding="utf-8")
            self.assertIn("vendor/hash/xxhash/LICENSE", notice)
            self.assertIn("vendor/hash/rotate-bits/LICENSE.md", notice)
            for name, (repository, blob) in artifacts.UPSTREAM_VENDOR_LICENSES.items():
                self.assertIn(f"upstream {repository}/LICENSE (Git blob {blob})", notice)
                self.assertIn(artifacts.upstream_license_text(name, blob), notice)
            self.assertIn("not independently confirmed byte-identical", notice)
            self.assertNotIn("\r", notice)
            (root / "vendor/hash/xxhash/LICENSE").unlink()
            with self.assertRaises(FileNotFoundError):
                artifacts.assemble_vendor_notices(root, dest)

    def test_upstream_license_blob_guard_rejects_changed_source(self) -> None:
        with self.assertRaisesRegex(ValueError, "without source review"):
            artifacts.upstream_license_text("stb", "0" * 40)

    def test_upstream_license_blob_guard_accepts_windows_checkout_crlf(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            license_dir = root / ".github/licenses/llama-server"
            license_dir.mkdir(parents=True)
            source = (ROOT / ".github/licenses/llama-server/stb.LICENSE").read_bytes()
            (license_dir / "stb.LICENSE").write_bytes(source.replace(b"\n", b"\r\n"))
            with patch.object(artifacts, "ROOT", root):
                self.assertEqual(artifacts.upstream_license_text(
                    "stb", artifacts.UPSTREAM_VENDOR_LICENSES["stb"][1]
                ).encode(), source)

    def test_six_exact_release_targets_and_pinned_source(self) -> None:
        self.assertEqual(len(artifacts.TARGETS), 6)
        self.assertNotIn("x86_64-unknown-linux-gnu", artifacts.TARGETS)
        with tempfile.TemporaryDirectory() as directory:
            manifest_path = Path(directory) / "manifest.json"
            good = {"sourceTag": artifacts.SOURCE_TAG, "sourceCommit": artifacts.SOURCE_COMMIT,
                    "releaseTag": artifacts.RELEASE_TAG, "sha256": {target: "a" * 64 for target in artifacts.TARGETS},
                    "linkage": dict.fromkeys(artifacts.linkage.LINUX, "c" * 64),
                    "notices": {**dict.fromkeys(artifacts.NOTICE_FILES, "b" * 64),
                                **artifacts.TOOLCHAIN_NOTICES,
                                artifacts.MUSL_NOTICE_NAME: artifacts.MUSL_NOTICE_SHA256}}
            manifest_path.write_text(json.dumps(good), encoding="utf-8")
            self.assertEqual(artifacts.load_manifest(manifest_path), good)
            for changed in (
                {"sourceCommit": "0" * 40},
                {"sha256": {}},
                {"linkage": {}},
                {"linkage": dict.fromkeys(artifacts.TARGETS, "c" * 64)},
                {"notices": {**good["notices"], "LICENSE-zig": "0" * 64}},
                {"notices": {**good["notices"], "LICENSE-llvm": "0" * 64}},
                {"other": True},
                {"notices": dict.fromkeys(artifacts.NOTICE_FILES, "b" * 64)},
                {"notices": {**good["notices"], artifacts.MUSL_NOTICE_NAME: "0" * 64}},
            ):
                with self.subTest(changed=changed):
                    manifest_path.write_text(json.dumps(good | changed), encoding="utf-8")
                    with self.assertRaises(ValueError):
                        artifacts.load_manifest(manifest_path)

    @staticmethod
    def windows_import_fixture() -> bytearray:
        binary = bytearray(1024)
        binary[:2] = b"MZ"
        struct.pack_into("<I", binary, 0x3C, 0x80)
        binary[0x80:0x84] = b"PE\0\0"
        struct.pack_into("<H", binary, 0x86, 1)
        struct.pack_into("<H", binary, 0x94, 240)
        struct.pack_into("<H", binary, 0x98, 0x20B)
        struct.pack_into("<I", binary, 0x98 + 108, 16)
        struct.pack_into("<II", binary, 0x98 + 112 + 8, 0x1010, 40)
        struct.pack_into("<IIII", binary, 0x98 + 240 + 8, 0x200, 0x1000, 0x200, 0x200)
        struct.pack_into("<IIIII", binary, 0x210, 0, 0, 0, 0x1050, 0)
        binary[0x250:0x270] = b"KERNEL32.dll".ljust(32, b"\0")
        return binary

    def test_windows_imports_reject_nonstandalone_runtime(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "llama-server.exe"
            binary = self.windows_import_fixture()
            target = "x86_64-pc-windows-msvc"
            for dll in (b"VCRUNTIME140.dll", b"vendorengine.dll"):
                with self.subTest(dll=dll):
                    binary[0x250:0x270] = dll.ljust(32, b"\0")
                    path.write_bytes(binary)
                    self.assertIn(dll.decode().lower(), artifacts.windows_imports(path))
                    with self.assertRaisesRegex(ValueError, "non-standalone imports"):
                        artifacts.check_closure(path, target)
            binary[0x250:0x270] = b"KERNEL32.dll".ljust(32, b"\0")
            path.write_bytes(binary)
            artifacts.check_closure(path, target)
            struct.pack_into("<II", binary, 0x98 + 112 + 13 * 8, 0x1100, 64)
            path.write_bytes(binary)
            with self.assertRaisesRegex(ValueError, "delay import"):
                artifacts.check_closure(path, target)

    def test_windows_imports_and_digest_do_not_read_whole_file(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "llama-server.exe"
            binary = self.windows_import_fixture()
            path.write_bytes(binary)
            with patch.object(Path, "read_bytes", side_effect=AssertionError("unbounded read")):
                self.assertEqual(artifacts.windows_imports(path), {"kernel32.dll"})
                self.assertEqual(artifacts.digest(path), hashlib.sha256(binary).hexdigest())
            path.write_bytes(binary + bytes(1024))
            with patch.object(artifacts, "MAX_PE_FILE_BYTES", 1024, create=True):
                with self.assertRaisesRegex(ValueError, "file size"):
                    artifacts.windows_imports(path)

    def test_windows_import_table_section_and_name_bounds(self) -> None:
        cases = (
            ("import table size", 0x98 + 124, "<I", 0x10000),
            ("section count", 0x86, "<H", 97),
            ("section table", 0x86, "<H", 40),
            ("section raw range", 0x98 + 240 + 20, "<I", 0x300),
            ("import RVA", 0x21C, "<I", 0x1200),
            ("import name", 0x21C, "<I", 0x11FF),
        )
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "llama-server.exe"
            for error, offset, fmt, value in cases:
                with self.subTest(error=error):
                    binary = self.windows_import_fixture()
                    binary[-1] = ord("A")
                    struct.pack_into(fmt, binary, offset, value)
                    path.write_bytes(binary)
                    with self.assertRaisesRegex(ValueError, error):
                        artifacts.windows_imports(path)

    @staticmethod
    def static_elf_fixture(machine: int, elf_type: int = 2) -> bytearray:
        binary = bytearray(136)
        binary[:7] = b"\x7fELF\x02\x01\x01"
        entry = 0x400080 if elf_type == 2 else 0x80
        struct.pack_into("<HHIQ", binary, 16, elf_type, machine, 1, entry)
        struct.pack_into("<Q", binary, 32, 64)
        struct.pack_into("<HHH", binary, 52, 64, 56, 1)
        struct.pack_into("<IIQQQQQQ", binary, 64, 1, 5, 128, entry, entry, 8, 16, 1)
        binary[128:136] = bytes.fromhex(
            "1f2003d5c0035fd6" if machine == 183 else "90c3909090909090"
        )
        return binary

    def test_static_linux_input_requires_valid_program_table(self) -> None:
        for target, machine in (("x86_64-unknown-linux-musl", 62), ("aarch64-unknown-linux-musl", 183)):
            with self.subTest(target=target), tempfile.TemporaryDirectory() as directory:
                path = Path(directory) / "llama-server"
                spec = artifacts.TARGET_SPECS[target]
                valid = self.static_elf_fixture(machine)
                path.write_bytes(valid)
                artifacts.verify_llama_server_input(path, hashlib.sha256(valid).hexdigest(), spec)
                for offset, fmt, value in ((56, "<H", 0), (56, "<H", 2), (54, "<H", 57),
                                           (32, "<Q", 24), (32, "<Q", 2**63)):
                    with self.subTest(offset=offset, value=value):
                        invalid = bytearray(valid)
                        struct.pack_into(fmt, invalid, offset, value)
                        path.write_bytes(invalid)
                        with self.assertRaisesRegex(RuntimeError, "ELF program header table"):
                            artifacts.verify_llama_server_input(
                                path, hashlib.sha256(invalid).hexdigest(), spec
                            )
                for offset, fmt, value, error in (
                    (68, "<I", 4, "entry point is not in a file-backed executable ELF segment"),
                    (72, "<Q", 136, "invalid ELF load segment"),
                ):
                    with self.subTest(offset=offset, value=value):
                        invalid = bytearray(valid)
                        struct.pack_into(fmt, invalid, offset, value)
                        path.write_bytes(invalid)
                        with self.assertRaisesRegex(RuntimeError, error):
                            artifacts.verify_llama_server_input(
                                path, hashlib.sha256(invalid).hexdigest(), spec
                            )

    def test_static_linux_input_requires_executable_type_and_file_backed_entry(self) -> None:
        for target, machine in (("x86_64-unknown-linux-musl", 62), ("aarch64-unknown-linux-musl", 183)):
            with self.subTest(target=target), tempfile.TemporaryDirectory() as directory:
                path = Path(directory) / "llama-server"
                spec = artifacts.TARGET_SPECS[target]
                for elf_type in (2, 3):  # ET_EXEC, static PIE (ET_DYN without PT_INTERP)
                    valid = self.static_elf_fixture(machine, elf_type)
                    path.write_bytes(valid)
                    artifacts.verify_llama_server_input(path, hashlib.sha256(valid).hexdigest(), spec)
                for offset, fmt, value, error in (
                    (16, "<H", 1, "ELF executable type"),
                    (24, "<Q", 0, "entry point"),
                    (24, "<Q", 0x40007F, "entry point"),
                    (24, "<Q", 0x400088, "entry point"),  # first zero-fill byte
                    (24, "<Q", 0x400090, "entry point"),  # outside the mapping
                ):
                    with self.subTest(offset=offset, value=value):
                        invalid = self.static_elf_fixture(machine)
                        struct.pack_into(fmt, invalid, offset, value)
                        path.write_bytes(invalid)
                        with self.assertRaisesRegex(RuntimeError, error):
                            artifacts.verify_llama_server_input(
                                path, hashlib.sha256(invalid).hexdigest(), spec
                            )

    def test_static_linux_input_rejects_even_matching_musl_interpreter(self) -> None:
        for target, machine, arch in (
            ("x86_64-unknown-linux-musl", 62, "x86_64"),
            ("aarch64-unknown-linux-musl", 183, "aarch64"),
        ):
            with self.subTest(target=target), tempfile.TemporaryDirectory() as directory:
                path = Path(directory) / "llama-server"
                interp = f"/lib/ld-musl-{arch}.so.1\0".encode()
                binary = self.static_elf_fixture(machine)
                struct.pack_into("<I", binary, 64, 3)  # PT_INTERP
                struct.pack_into("<Q", binary, 72, len(binary))
                struct.pack_into("<Q", binary, 96, len(interp))
                binary.extend(interp)
                path.write_bytes(binary)
                with self.assertRaisesRegex(RuntimeError, "no PT_INTERP"):
                    artifacts.verify_llama_server_input(
                        path, hashlib.sha256(binary).hexdigest(), artifacts.TARGET_SPECS[target]
                    )

    @staticmethod
    def record(target: str) -> dict:
        inputs = ["libc++.a(cxx.o)", "libc.a(c.o)", "libcompiler_rt.a(runtime.o)"]
        return {
            "target": target, "zigVersion": "0.14.0", "zigCommit": artifacts.linkage.ZIG_COMMIT,
            "inputs": inputs, "components": artifacts.linkage.components(inputs),
            "mapSha256": "b" * 64, "unstrippedSha256": "c" * 64,
            "binarySha256": hashlib.sha256(target.encode()).hexdigest(),
        }

    def test_live_link_inputs_ignore_zero_size_and_discarded_sections(self) -> None:
        header = "VMA LMA Size Align Out In Symbol"
        allocated = {(".text", 0x100, 0x80)}
        rows = [
            header,
            "  100 100 80 16 .text",
            "  110 110 1a 16    /cache/libc.a(c.o):(.text)",
            "  120 120 10 16    ../libc++.a(cxx.o):(.rodata)",
            "    0   0 10 16    libcompiler_rt.a(rt.o):(.debug_info)",
            "  140 140 10 16    libcompiler_rt.a(rt.o):(.debug_info)",
            "  140 140  0 16    libcompiler_rt.a(rt.o):(.text)",
        ]
        names = artifacts.linkage.live_inputs(rows, allocated)
        self.assertEqual(names, ["libc++.a(cxx.o)", "libc.a(c.o)"])
        self.assertFalse(artifacts.linkage.components(names)["compiler_rt"])
        for index in (2, 3):
            debug = rows.copy()
            debug[index] = debug[index].split(":")[0] + ":(.debug_info)"
            with self.assertRaisesRegex(ValueError, "missing musl or libc"):
                artifacts.linkage.components(artifacts.linkage.live_inputs(debug, allocated))
        non_allocated = rows + ["  100 100 80 16 .other", "  140 140 10 16    libcompiler_rt.a(rt.o):(.text)"]
        self.assertEqual(artifacts.linkage.live_inputs(non_allocated, allocated), names)
        rows.append("  140 140 a0 16    /cache/libcompiler_rt.a(rt.o):(.text)")
        self.assertEqual(artifacts.linkage.live_inputs(rows, allocated), names)
        rows.append("  140 140 10 16    /cache/libcompiler_rt.a(rt.o):(.text)")
        self.assertTrue(artifacts.linkage.components(artifacts.linkage.live_inputs(rows, allocated))["compiler_rt"])
        for invalid in (rows[1:], rows + [header], rows[:3]):
            with self.assertRaises(ValueError):
                artifacts.linkage.components(artifacts.linkage.live_inputs(invalid, allocated))

    def test_finish_rejects_self_consistent_substitution_before_strip(self) -> None:
        with tempfile.TemporaryDirectory() as directory, patch.object(
            artifacts.linkage.subprocess, "run"
        ) as strip:
            root = Path(directory)
            target = artifacts.linkage.LINUX[0]
            binary = root / artifacts.binary_name(target)
            binary.write_bytes(b"unmodified server")
            link_map = root / "llama-server.map"
            link_map.write_text(
                "VMA LMA Size Align Out In Symbol\n"
                " 100 100 80 16 .text\n"
                " 110 110 10 16    libc.a(c.o):(.text)\n"
                " 120 120 10 16    libc++.a(cxx.o):(.text)\n"
                " 130 130 10 16    libcompiler_rt.a(runtime.o):(.text)\n"
            )
            record = self.record(target)
            del record["binarySha256"]
            record["inputs"].pop()
            record["components"] = artifacts.linkage.components(record["inputs"])
            record["mapSha256"] = artifacts.digest(link_map)
            record["unstrippedSha256"] = artifacts.digest(binary)
            (root / "link.json").write_text(json.dumps(record))
            with patch.object(artifacts.linkage, "allocated_sections",
                              return_value={(".text", 0x100, 0x80)}):
                with self.assertRaisesRegex(ValueError, "inventory differs"):
                    artifacts.linkage.finish(root, binary, target)
            strip.assert_not_called()
            self.assertFalse((root / f"linux-linkage-{target}.json").exists())

    def test_staged_map_and_server_must_match_before_strip(self) -> None:
        with tempfile.TemporaryDirectory() as directory, patch.object(
            artifacts.linkage.subprocess, "run"
        ) as strip:
            root = Path(directory)
            target = artifacts.linkage.LINUX[0]
            record = self.record(target)
            del record["binarySha256"]
            binary = root / artifacts.binary_name(target)
            binary.write_bytes(b"substituted server")
            link_map = root / "llama-server.map"
            link_map.write_bytes(b"substituted map")
            (root / "link.json").write_text(json.dumps(record))
            with self.assertRaisesRegex(ValueError, "map changed"):
                artifacts.linkage.finish(root, binary, target)
            record["mapSha256"] = artifacts.digest(link_map)
            (root / "link.json").write_text(json.dumps(record))
            with self.assertRaisesRegex(ValueError, "server changed"):
                artifacts.linkage.finish(root, binary, target)
            strip.assert_not_called()

    def test_verify_exact_set_and_final_binary_linkage(self) -> None:
        with tempfile.TemporaryDirectory() as directory, patch.object(artifacts, "check_binary"), patch.object(
            artifacts, "llama_cpp_notice_digest", side_effect=artifacts.digest
        ):
            root = Path(directory)
            for target in artifacts.TARGETS:
                source = root / "incoming" / f"attempt-2-llama-server-{target}"
                source.mkdir(parents=True)
                (source / artifacts.binary_name(target)).write_bytes(target.encode())
                for name in artifacts.llama_cpp_notices(artifacts.TARGET_SPECS[target]):
                    (source / name).write_bytes(name.encode())
                if target in artifacts.linkage.LINUX:
                    (source / f"linux-linkage-{target}.json").write_text(json.dumps(self.record(target)))
            output = root / "release"
            with self.assertRaisesRegex(ValueError, "same attempt"):
                artifacts.assemble(root / "incoming", output, 1)
            artifacts.assemble(root / "incoming", output, 2)
            artifacts.verify_set(output, signed=False)
            sums = (output / "SHA256SUMS").read_bytes()
            self.assertEqual(len(sums.splitlines()), 16)
            self.assertEqual([line[66:].decode() for line in sums.splitlines()], sorted(artifacts.checksum_names()))
            with self.assertRaises(ValueError):
                artifacts.verify_set(output, signed=True)
            (output / "manifest.json.sigstore").write_bytes(b"structural fixture only")
            artifacts.verify_set(output, signed=True)
            self.assertEqual(len(list(output.iterdir())), 18)
            target = artifacts.linkage.LINUX[0]
            path = output / f"linux-linkage-{target}.json"
            original = path.read_bytes()
            for change in ({"target": artifacts.linkage.LINUX[1]}, {"mapSha256": "invalid"},
                           {"components": {}}, {"binarySha256": "0" * 64}, {"zigVersion": "0.13.0"}):
                path.write_text(json.dumps(self.record(target) | change))
                with self.subTest(change=change), self.assertRaises(ValueError):
                    artifacts.inventory(output)
            path.write_bytes(original)
            for name in ("SHA256SUMS", "manifest.json", "LICENSE-vendors", "unexpected"):
                file = output / name
                previous = file.read_bytes() if file.exists() else None
                file.write_bytes(b"substitution")
                with self.subTest(name=name), self.assertRaises(ValueError):
                    artifacts.verify_set(output, signed=True)
                if previous is not None:
                    file.write_bytes(previous)

    def test_create_requires_each_binary_and_verified_notices(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for target in artifacts.TARGETS:
                (root / artifacts.binary_name(target)).write_bytes(target.encode())
            for target in artifacts.linkage.LINUX:
                (root / f"linux-linkage-{target}.json").write_text(json.dumps(self.record(target)))
            for name in artifacts.NOTICE_FILES:
                (root / name).write_text("MIT license", encoding="utf-8")
            manifest = root / "manifest.json"
            musl = root / artifacts.MUSL_NOTICE_NAME
            with (
                patch.object(artifacts, "check_binary") as check,
                patch.dict(artifacts.TOOLCHAIN_NOTICES, dict.fromkeys(
                    artifacts.TOOLCHAIN_NOTICES, hashlib.sha256(b"test notice").hexdigest())),
                patch.object(artifacts, "MUSL_NOTICE_SHA256", hashlib.sha256(b"test notice").hexdigest()),
                patch("codex_package.llama_server.MUSL_NOTICE_SHA256", hashlib.sha256(b"test notice").hexdigest()),
            ):
                with patch.object(sys, "argv", [str(HELPER), "create", str(root), str(manifest)]):
                    with self.assertRaisesRegex(RuntimeError, "Missing llama-server notice: LICENSE-musl"):
                        artifacts.main()
                    musl.write_bytes(b"altered notice")
                    with self.assertRaisesRegex(RuntimeError, "musl copyright SHA-256"):
                        artifacts.main()
                    musl.write_bytes(b"test notice")
                    for name in artifacts.TOOLCHAIN_NOTICES:
                        with self.assertRaisesRegex(RuntimeError, f"Missing llama-server notice: {name}"):
                            artifacts.main()
                        (root / name).write_bytes(b"changed")
                        with self.assertRaisesRegex(RuntimeError, f"Pinned {name} SHA-256"):
                            artifacts.main()
                        (root / name).write_bytes(b"test notice")
                    check.reset_mock()
                    artifacts.main()
                    self.assertEqual(check.call_count, 6)
                    self.assertEqual(set(artifacts.load_manifest(manifest)["sha256"]), artifacts.TARGETS)
                    (root / "LICENSE-jsonhpp").unlink()
                    with self.assertRaisesRegex(RuntimeError, "Missing llama-server notice: LICENSE-jsonhpp"):
                        artifacts.main()

    def test_fetch_never_trusts_an_unpinned_or_changed_release_manifest(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            env = {"RUNNER_TEMP": directory, "GITHUB_ENV": str(Path(directory) / "env"),
                   "GH_TOKEN": "test-token", "GITHUB_REPOSITORY": "openinterpreter/openinterpreter"}
            target = "x86_64-unknown-linux-musl"
            argv = [str(HELPER), "fetch", target]
            with patch.dict(os.environ, env), patch.object(sys, "argv", argv):
                with patch.object(artifacts, "RELEASE_MANIFEST_SHA256", None), patch.object(
                    artifacts.subprocess, "run"
                ) as download:
                    with self.assertRaisesRegex(ValueError, "not pinned in reviewed source"):
                        artifacts.main()
                    download.assert_not_called()

                def changed_release(_command: list[str], *, check: bool) -> None:
                    self.assertTrue(check)
                    downloaded = Path(directory) / "llama-server" / target / "manifest.json"
                    downloaded.write_text('{"unreviewed":"replacement"}', encoding="utf-8")

                with patch.object(artifacts, "RELEASE_MANIFEST_SHA256", "0" * 64), patch.object(
                    artifacts.subprocess, "run", side_effect=changed_release
                ):
                    with self.assertRaisesRegex(ValueError, "differs from reviewed SHA-256"):
                        artifacts.main()

    def test_fetch_requires_musl_notice_only_for_linux(self) -> None:
        common_notice = b"Common notice"
        musl_notice = b"Bundled musl copyright"
        musl_digest = hashlib.sha256(musl_notice).hexdigest()
        tools = dict.fromkeys(artifacts.TOOLCHAIN_NOTICES, hashlib.sha256(common_notice).hexdigest())
        manifest = json.dumps({
            "sourceTag": artifacts.SOURCE_TAG,
            "sourceCommit": artifacts.SOURCE_COMMIT,
            "releaseTag": artifacts.RELEASE_TAG,
            "sha256": dict.fromkeys(artifacts.TARGETS, "a" * 64),
            "linkage": dict.fromkeys(artifacts.linkage.LINUX, "c" * 64),
            "notices": {
                **tools,
                **dict.fromkeys(artifacts.NOTICE_FILES, hashlib.sha256(common_notice).hexdigest()),
                artifacts.MUSL_NOTICE_NAME: musl_digest,
            },
        }).encode()

        for target, musl_contents, error in (
            ("x86_64-unknown-linux-musl", None, "Missing llama-server notice"),
            ("aarch64-unknown-linux-musl", b"altered", "musl copyright SHA-256 mismatch"),
            ("x86_64-unknown-linux-musl", musl_notice, None),
            ("aarch64-apple-darwin", None, None),
            ("x86_64-pc-windows-msvc", None, None),
        ):
            with self.subTest(target=target, error=error), tempfile.TemporaryDirectory() as directory:
                output = Path(directory) / "env"
                env = {"RUNNER_TEMP": directory, "GITHUB_ENV": str(output),
                       "GH_TOKEN": "test-token", "GITHUB_REPOSITORY": "openinterpreter/openinterpreter"}

                def download(command: list[str], *, check: bool) -> None:
                    self.assertTrue(check)
                    self.assertEqual(artifacts.MUSL_NOTICE_NAME in command, target.endswith("-linux-musl"))
                    dest = Path(directory) / "llama-server" / target
                    (dest / "manifest.json").write_bytes(manifest)
                    for name in artifacts.NOTICE_FILES:
                        (dest / name).write_bytes(common_notice)
                    for name in tools:
                        self.assertEqual(name in command, target in artifacts.linkage.LINUX)
                        if name in command:
                            (dest / name).write_bytes(common_notice)
                    if musl_contents is not None:
                        (dest / artifacts.MUSL_NOTICE_NAME).write_bytes(musl_contents)

                with (
                    patch.dict(os.environ, env),
                    patch.object(sys, "argv", [str(HELPER), "fetch", target]),
                    patch.object(artifacts, "RELEASE_MANIFEST_SHA256", hashlib.sha256(manifest).hexdigest()),
                    patch.object(artifacts, "MUSL_NOTICE_SHA256", musl_digest),
                    patch.dict(artifacts.TOOLCHAIN_NOTICES, tools),
                    patch("codex_package.llama_server.MUSL_NOTICE_SHA256", musl_digest),
                    patch.object(artifacts, "check_binary"),
                    patch.object(artifacts.subprocess, "run", side_effect=download),
                ):
                    if error:
                        with self.assertRaisesRegex(RuntimeError, error):
                            artifacts.main()
                        self.assertFalse(output.exists())
                    else:
                        artifacts.main()
                        self.assertIn("LLAMA_SERVER_BIN=", output.read_text(encoding="utf-8"))


if __name__ == "__main__":
    unittest.main()
