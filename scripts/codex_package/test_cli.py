#!/usr/bin/env python3

import argparse
from pathlib import Path
import platform
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from codex_package import llama_server
from codex_package.cli import parse_package_version
from codex_package.cli import archive_package, assemble_package, create_parser
from codex_package.cargo import SourceBuildOutputs
from codex_package.engine_fixture import engine_release
from codex_package.oix_candidate import validate_archive, validate_packaged_version


class PackageVersionTest(unittest.TestCase):
    def test_accepts_release_prerelease_and_build_versions(self) -> None:
        for version in (
            "0.0.0",
            "1.2.3",
            "0.0.0-internal.deadbeef",
            "1.2.3-alpha.1+build.01",
            "18446744073709551615.0.0",
        ):
            with self.subTest(version=version):
                self.assertEqual(parse_package_version(version), version)

    def test_rejects_versions_the_runtime_cannot_parse(self) -> None:
        for version in (
            "",
            "1",
            "1.2",
            "1.2.3.4",
            "v1.2.3",
            "01.2.3",
            "1.02.3",
            "1.2.03",
            "1.2.3-",
            "1.2.3-alpha..1",
            "1.2.3-01",
            "1.2.3+",
            "1.2.3+build..1",
            "18446744073709551616.0.0",
        ):
            with self.subTest(version=version):
                with self.assertRaises(argparse.ArgumentTypeError):
                    parse_package_version(version)


class EngineRequirementTest(unittest.TestCase):
    def test_missing_engine_in_pinned_fetch_stops_before_build(self):
        with (
            tempfile.TemporaryDirectory() as tmp,
            engine_release(Path(tmp)) as source,
            patch("codex_package.cli.build_source_binaries", side_effect=AssertionError("built")),
        ):
            target = "x86_64-unknown-linux-musl"
            (source / f"llama-server-{target}").unlink()
            args = create_parser().parse_args([
                "--target", target, "--variant", "open-interpreter",
                "--llama-server-dir", str(source), "--package-dir", str(Path(tmp) / "output"),
            ])
            with self.assertRaisesRegex(ValueError, "missing or linked"):
                assemble_package(args)
            self.assertFalse(args.package_dir.exists())

    def test_refuse_missing_engine_or_pin_before_build_or_archive(self):
        with (
            tempfile.TemporaryDirectory() as tmp,
            patch("codex_package.cli.build_source_binaries", side_effect=AssertionError("built")),
            patch("codex_package.cli.write_archive", side_effect=AssertionError("archived")),
            patch.object(llama_server, "RELEASE_MANIFEST_SHA256", None, create=True),
        ):
            package = Path(tmp) / "package"
            archive = Path(tmp) / "package.tar.gz"
            flags = [
                "--variant", "open-interpreter", "--target", "x86_64-unknown-linux-musl",
                "--cargo-profile", "release", "--package-dir", str(package),
                "--archive-output", str(archive),
            ]
            for extra, error in (([], "require.*--llama-server-dir"),
                                 (["--llama-server-dir", tmp], "not pinned")):
                args = create_parser().parse_args(flags + extra)
                with self.subTest(error=error, step="assemble"), self.assertRaisesRegex(ValueError, error):
                    assemble_package(args)
                with self.subTest(error=error, step="archive"), self.assertRaisesRegex(ValueError, error):
                    archive_package(package, args)
            self.assertFalse(package.exists())
            self.assertFalse(archive.exists())


@unittest.skipUnless(
    sys.platform == "linux" and platform.machine() == "x86_64"
    and shutil.which("cc") and shutil.which("strip"),
    "requires a Linux x86_64 ELF compiler and strip",
)
class EntrypointAliasStripTest(unittest.TestCase):
    def test_alias_matches_final_elf_in_all_strip_modes(self) -> None:
        target = "x86_64-unknown-linux-musl"
        with tempfile.TemporaryDirectory() as tmp, engine_release(Path(tmp)) as engine:
            root = Path(tmp)
            source, binary = root / "fixture.c", root / "fixture"
            source.write_text(
                '#include <stdio.h>\nint main(void) { puts("interpreter 1.2.3"); }\n',
                encoding="ascii",
            )
            subprocess.run(["cc", "-g", str(source), "-o", str(binary)], check=True)
            original = binary.read_bytes()
            self.assertTrue(original.startswith(b"\x7fELF"))
            for case in ("strip-all", "prebuilt-auto", "source-release-auto"):
                with self.subTest(case=case):
                    output, archive = root / case, root / f"{case}.tar.gz"
                    flags = [
                        "--target", target, "--variant", "open-interpreter",
                        "--llama-server-dir", str(engine),
                        "--package-version", "1.2.3", "--package-dir", str(output),
                        "--archive-output", str(archive), "--cargo-profile", "release",
                        "--strip-tool", shutil.which("strip"),
                        "--rg-bin", str(binary), "--bwrap-bin", str(binary),
                        "--code-mode-host-bin", str(binary), "--exec-server-bin", str(binary),
                    ]
                    if case != "source-release-auto":
                        flags.extend(("--entrypoint-bin", str(binary)))
                    if case == "strip-all":
                        flags.extend(("--strip", "all"))
                    args = create_parser().parse_args(flags)
                    if case == "source-release-auto":
                        # Substitute a real ELF for the Cargo output, not for strip.
                        with patch("codex_package.cli.build_source_binaries",
                                   return_value=SourceBuildOutputs(
                                       binary, binary, binary, binary, None, None)):
                            package_dir = assemble_package(args)
                    else:
                        package_dir = assemble_package(args)
                    archive_package(package_dir, args)
                    validate_archive(archive, target, "1.2.3")
                    validate_packaged_version(package_dir, target, "1.2.3")
                    staged = (output / "bin" / "interpreter").read_bytes()
                    if case == "prebuilt-auto":
                        self.assertEqual(staged, original)
                    else:
                        self.assertNotEqual(staged, original)
                    self.assertEqual(binary.read_bytes(), original)


if __name__ == "__main__":
    unittest.main()
