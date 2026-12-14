import hashlib
import io
import json
import os
import shutil
import subprocess
import tarfile
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

from codex_package import oix_candidate as candidate
from codex_package import llama_server, oix_engine
from codex_package.archive import write_archive
from codex_package.cli import archive_package, create_parser
from codex_package.engine_fixture import binary_fixture, engine_release
from codex_package.layout import build_package_dir
from codex_package.layout import copy_entrypoint_alias
from codex_package.layout import validate_package_dir
from codex_package.targets import PACKAGE_VARIANTS, TARGET_SPECS, PackageInputs


class OixCandidateTest(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.source = self.enterContext(engine_release(self.root))
        self.dist = self.root / "dist"
        self.dist.mkdir()
        self.binary = self.root / "input"
        self.binary.write_bytes(b"fixture, not a native binary")
        self.binary.chmod(0o755)

    def package(self, target, variant_name="open-interpreter"):
        spec = TARGET_SPECS[target]
        package = self.root / target
        package.mkdir()
        binary = self.binary
        inputs = PackageInputs(
            binary, binary, binary, binary,
            binary if spec.is_linux else None,
            binary if spec.is_windows else None,
            binary if spec.is_windows else None,
        )
        variant = PACKAGE_VARIANTS[variant_name]
        engine_dir = self.source if variant == candidate.VARIANT else None
        build_package_dir(package, "1.2.3", variant, spec, inputs, engine_dir=engine_dir)
        copy_entrypoint_alias(package, variant, spec)
        validate_package_dir(package, variant, spec)
        return package

    def make_archive(self, target, package):
        archive = self.dist / candidate.archive_name(target)
        write_archive(package, archive, force=True)
        return archive

    def test_stage_validation_rejects_alias_changed_before_archiving(self):
        target = "x86_64-unknown-linux-musl"
        package = self.package(target)
        alias = package / "bin" / "i"
        alias.write_bytes(b"modified after staging")
        with self.assertRaisesRegex(RuntimeError, "alias bytes differ"):
            validate_package_dir(package, candidate.VARIANT, TARGET_SPECS[target])

    def test_source_version_must_match_reviewed_workspace_and_be_inherited(self):
        cli = self.root / "cli"
        cli.mkdir()
        (self.root / "Cargo.toml").write_text(
            '[workspace.package]\nversion = "1.2.3"\n', encoding="utf-8")
        manifest = cli / "Cargo.toml"
        manifest.write_text("[package]\nversion.workspace = true\n", encoding="utf-8")
        candidate.validate_source_version(self.root, "1.2.3")
        with self.assertRaisesRegex(ValueError, "does not match reviewed workspace"):
            candidate.validate_source_version(self.root, "1.2.4")
        manifest.write_text('[package]\nversion = "1.2.4"\n', encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "must inherit"):
            candidate.validate_source_version(self.root, "1.2.3")

    def test_source_brand_rejects_overrides_and_changed_tracked_inputs(self):
        root = self.root.resolve()
        primary = root / candidate.BRAND_INPUT
        example = root / candidate.BRAND_EXAMPLE
        example.parent.mkdir(parents=True)
        brand = (b'[product]\ncommand = "interpreter"\nversion_name = "interpreter"\n'
                 b'home_dir_name = ".openinterpreter"\n')
        primary.write_bytes(brand)
        example.write_bytes(b"# example fixture\n")

        def git(*args):
            subprocess.run(["git", *args], cwd=root, check=True, capture_output=True)

        git("init", "-q")
        git("add", "--", candidate.BRAND_INPUT, candidate.BRAND_EXAMPLE)
        git("-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
            "-c", "commit.gpgsign=false", "commit", "-qm", "Fixture")
        candidate.validate_source_brand(root, candidate.BRAND_INPUT)
        for selected in (None, "brand/examples/example-fork.toml", str(primary)):
            with self.subTest(selected=selected), self.assertRaisesRegex(ValueError, "BRAND_FILE"):
                candidate.validate_source_brand(root, selected)
        primary.write_bytes(brand + b"# change even with identical product keys\n")
        with self.assertRaisesRegex(ValueError, "differs from HEAD: brand/brand.toml"):
            candidate.validate_source_brand(root, candidate.BRAND_INPUT)
        primary.write_bytes(brand)
        example.write_bytes(b"# modified example\n")
        with self.assertRaisesRegex(ValueError, "differs from HEAD: brand/examples/"):
            candidate.validate_source_brand(root, candidate.BRAND_INPUT)

    def test_smoke_requires_exact_packaged_name_and_version(self):
        with patch.object(candidate.subprocess, "run") as run:
            for target in candidate.TARGETS:
                suffix = TARGET_SPECS[target].exe_suffix
                output = b"interpreter 1.2.3\r\n" if suffix else b"interpreter 1.2.3\n"
                package = self.package(target)
                run.reset_mock()
                run.return_value = SimpleNamespace(stdout=output)
                candidate.validate_packaged_version(package, target, "1.2.3")
                self.assertEqual([call.args[0] for call in run.call_args_list], [
                    [str(package.resolve() / "bin" / f"{name}{suffix}"), "--version"]
                    for name in ("interpreter", "i")
                ])
            for output in (b"interpreter 0.0.0\n", b"codex 1.2.3\n",
                           b"interpreter 1.2.3 extra\n", b"interpreter 1.2.3\n\n"):
                with self.subTest(output=output), self.assertRaisesRegex(ValueError, "i.* exactly"):
                    run.side_effect = [
                        SimpleNamespace(stdout=b"interpreter 1.2.3\n"),
                        SimpleNamespace(stdout=output),
                    ]
                    candidate.validate_packaged_version(package, target, "1.2.3")

    @unittest.skipUnless(os.name == "posix", "POSIX shell fixture")
    def test_executes_both_packaged_paths(self):
        target = "x86_64-apple-darwin"
        self.binary.write_bytes(
            b'#!/bin/sh\ncase "$0" in */interpreter|*/i) ;; *) exit 1;; esac\n'
            b'[ "$1" = --version ] || exit 2\nprintf "interpreter 1.2.3\\n"\n'
        )
        candidate.validate_packaged_version(self.package(target), target, "1.2.3")

    def test_upstream_variants_do_not_add_alias(self):
        for target, variant in [("x86_64-apple-darwin", "codex"),
                                ("x86_64-pc-windows-msvc", "codex-app-server")]:
            with self.subTest(variant=variant):
                package = self.package(target, variant)
                self.assertFalse((package / "bin" / f"i{TARGET_SPECS[target].exe_suffix}").exists())
                self.assertFalse((package / oix_engine.RESOURCE_DIR).exists())
                (package / oix_engine.RESOURCE_DIR).mkdir()
                with self.assertRaisesRegex(ValueError, "unexpected engine"):
                    validate_package_dir(package, PACKAGE_VARIANTS[variant], TARGET_SPECS[target])

    def test_alias_archive_refusals(self):
        for target in candidate.TARGETS:
            with self.subTest(target=target):
                package = self.package(target)
                spec = TARGET_SPECS[target]
                primary = package / "bin" / f"interpreter{spec.exe_suffix}"
                alias = package / "bin" / f"i{spec.exe_suffix}"
                self.assertFalse(alias.is_symlink())
                self.assertEqual(alias.read_bytes(), primary.read_bytes())
                self.assertFalse(alias.samefile(primary))
                alias.write_bytes(b"x" * primary.stat().st_size)
                with self.assertRaisesRegex(ValueError, "alias bytes differ"):
                    candidate.validate_archive(self.make_archive(target, package), target, "1.2.3")
                alias.unlink()
                with self.assertRaisesRegex(ValueError, "missing executable"):
                    candidate.validate_archive(self.make_archive(target, package), target, "1.2.3")
                for linked, error in [(False, "alias mode differs"), (True, "invalid or duplicate")]:
                    archive_path = self.make_archive(target, package)
                    with tarfile.open(archive_path, "r:gz") as original:
                        with tarfile.open(self.root / "malformed.tar.gz", "w:gz") as malformed:
                            for member in original:
                                with_stream = original.extractfile(member) if member.isreg() else None
                                malformed.addfile(member, with_stream)
                                if with_stream is not None:
                                    with_stream.close()
                            added = tarfile.TarInfo(f"bin/{alias.name}")
                            added.mode = original.getmember(f"bin/{primary.name}").mode ^ 0o020
                            if linked:
                                added.type = tarfile.SYMTYPE
                                added.linkname = primary.name
                                malformed.addfile(added)
                            else:
                                added.size = primary.stat().st_size
                                with primary.open("rb") as stream:
                                    malformed.addfile(added, stream)
                    with self.assertRaisesRegex(ValueError, error):
                        candidate.validate_archive(self.root / "malformed.tar.gz", target, "1.2.3")

    def test_six_targets_and_identical_manifest_aliases(self):
        expected = {}
        self.assertEqual(len(candidate.TARGETS), 6)
        for target in candidate.TARGETS:
            with self.subTest(target=target):
                archive = self.make_archive(target, self.package(target))
                candidate.validate_archive(archive, target, "1.2.3")
                expected[archive.name] = hashlib.sha256(archive.read_bytes()).hexdigest()
        with patch("sys.argv", ["candidate", "prepare", "--dist", str(self.dist),
                                "--version", "1.2.3"]):
            candidate.main()
        first, second = (self.dist / name for name in candidate.MANIFESTS)
        self.assertEqual(first.read_bytes(), second.read_bytes())
        self.assertEqual({name: sha for sha, name in
                          (line.split() for line in first.read_text().splitlines())}, expected)
        verify_args = ["candidate", "verify", "--dist", str(self.dist),
                       "--version", "1.2.3", "--commit", "a" * 40,
                       "--run", "123", "--attempt", "2"]
        with patch("sys.argv", verify_args), patch.object(candidate, "verify_attestation") as verify:
            candidate.main()
            self.assertEqual(verify.call_count, 8)
            extra = self.dist / "manifest.json"
            extra.write_bytes(b"{}")
            with self.assertRaises(SystemExit):
                candidate.main()
            self.assertEqual(verify.call_count, 8)
            extra.unlink()
            second.write_bytes(first.read_bytes() + b"\n")
            with self.assertRaises(SystemExit) as error:
                candidate.main()
            self.assertEqual(error.exception.code, 1)
        with patch("sys.argv", ["candidate", "prepare", "--dist", str(self.dist),
                                "--version", "1.2.3"]), self.assertRaises(SystemExit):
            candidate.main()

    def test_all_targets_reject_missing_packaged_tool(self):
        for target in candidate.TARGETS:
            with self.subTest(target=target):
                package = self.package(target)
                (package / "codex-path" / TARGET_SPECS[target].rg_name).unlink()
                with self.assertRaisesRegex(ValueError, "missing executable"):
                    candidate.validate_archive(self.make_archive(target, package), target, "1.2.3")

    def test_archive_rechecks_staged_engine_after_assembly(self):
        target = "x86_64-unknown-linux-musl"
        package = self.package(target)
        output = self.root / "unchecked.tar.gz"
        args = create_parser().parse_args([
            "--target", target, "--variant", "open-interpreter",
            "--llama-server-dir", str(self.source), "--archive-output", str(output),
        ])
        (package / oix_engine.RESOURCE_DIR / "llama-server").unlink()
        with self.assertRaisesRegex(ValueError, "invalid staged engine inventory"):
            archive_package(package, args)
        self.assertFalse(output.exists())

    def test_engine_claims_cannot_replace_payload(self):
        for target in candidate.TARGETS:
            with self.subTest(target=target):
                package = self.package(target)
                shutil.rmtree(package / oix_engine.RESOURCE_DIR)
                with self.assertRaisesRegex(ValueError, "invalid staged engine inventory"):
                    validate_package_dir(package, candidate.VARIANT, TARGET_SPECS[target])
                with self.assertRaisesRegex(ValueError, "missing directory"):
                    candidate.validate_archive(self.make_archive(target, package), target, "1.2.3")
                descriptor = package / "codex-package.json"
                data = json.loads(descriptor.read_bytes())
                for key in ("llamaServer", "llamaServerSha256", "llamaServerNotices"):
                    del data[key]
                descriptor.write_text(json.dumps(data), encoding="utf-8")
                with self.assertRaisesRegex(ValueError, "metadata"):
                    validate_package_dir(package, candidate.VARIANT, TARGET_SPECS[target])
                with self.assertRaises(ValueError):
                    candidate.validate_archive(self.make_archive(target, package), target, "1.2.3")
                data.update(llamaServer="codex-resources/llama.cpp/llama-server"
                            + TARGET_SPECS[target].exe_suffix,
                            llamaServerSha256="0" * 64, llamaServerNotices={})
                descriptor.write_text(json.dumps(data), encoding="utf-8")
                with self.assertRaises(ValueError):
                    candidate.validate_archive(self.make_archive(target, package), target, "1.2.3")

    def test_engine_release_must_be_pinned_complete_and_unmodified(self):
        spec = TARGET_SPECS["x86_64-apple-darwin"]
        reviewed = oix_engine.MANIFEST
        original = reviewed.read_bytes()
        with patch.object(llama_server, "RELEASE_MANIFEST_SHA256", None):
            with self.assertRaisesRegex(ValueError, "not pinned"):
                oix_engine.reviewed_engine(spec)
        reviewed.write_bytes(original + b"\n")
        with self.assertRaisesRegex(ValueError, "manifest digest"):
            oix_engine.reviewed_engine(spec)
        for group in ("sha256", "notices", "linkage"):
            data = json.loads(original)
            data[group].pop(next(iter(data[group])))
            raw = json.dumps(data).encode()
            reviewed.write_bytes(raw)
            with self.subTest(group=group), patch.object(
                llama_server, "RELEASE_MANIFEST_SHA256", hashlib.sha256(raw).hexdigest()
            ), self.assertRaisesRegex(ValueError, group):
                oix_engine.reviewed_engine(spec)

    def test_reviewed_manifest_cannot_override_toolchain_notices(self):
        spec = TARGET_SPECS["aarch64-unknown-linux-musl"]
        package = self.package(spec.target)
        manifest = oix_engine.MANIFEST
        original = manifest.read_bytes()
        descriptor = package / "codex-package.json"
        claims = json.loads(descriptor.read_bytes())
        for name in ("LICENSE-zig", "LICENSE-llvm", "LICENSE-musl"):
            data = json.loads(original)
            path = package / oix_engine.RESOURCE_DIR / name
            content = path.read_bytes()
            path.write_bytes(b"substituted")
            data["notices"][name] = hashlib.sha256(path.read_bytes()).hexdigest()
            claims["llamaServerNotices"] = data["notices"]
            descriptor.write_text(json.dumps(claims), encoding="utf-8")
            archive = self.make_archive(spec.target, package)
            path.write_bytes(content)
            manifest.write_bytes(json.dumps(data).encode())
            with self.subTest(name=name), patch.object(
                llama_server, "RELEASE_MANIFEST_SHA256", hashlib.sha256(manifest.read_bytes()).hexdigest()
            ), self.assertRaisesRegex(ValueError, "pinned notice"):
                candidate.validate_archive(archive, spec.target, "1.2.3")

    def test_reject_unknown_manifest_keys(self):
        manifest = oix_engine.MANIFEST
        data = json.loads(manifest.read_bytes())
        data["unexpected"] = {}
        manifest.write_bytes(json.dumps(data).encode())
        with patch.object(
            llama_server, "RELEASE_MANIFEST_SHA256", hashlib.sha256(manifest.read_bytes()).hexdigest()
        ), self.assertRaisesRegex(ValueError, "release identity"):
            oix_engine.reviewed_engine(TARGET_SPECS["x86_64-apple-darwin"])

    def test_wrong_architecture_rejected_even_if_digest_matches(self):
        for target in candidate.TARGETS:
            spec = TARGET_SPECS[target]
            other = ("aarch64" if target.startswith("x86_64") else "x86_64") + target[target.index("-"):]
            payload = binary_fixture(TARGET_SPECS[other])
            (self.source / f"llama-server-{target}{spec.exe_suffix}").write_bytes(payload)
            manifest = oix_engine.MANIFEST
            data = json.loads(manifest.read_bytes())
            data["sha256"][target] = hashlib.sha256(payload).hexdigest()
            manifest.write_bytes(json.dumps(data).encode())
            with self.subTest(target=target), patch.object(
                llama_server, "RELEASE_MANIFEST_SHA256", hashlib.sha256(manifest.read_bytes()).hexdigest()
            ), self.assertRaisesRegex(RuntimeError, "CPU architecture"):
                self.package(target)

    def test_engine_fetch_inputs_are_checked_before_staging(self):
        target = "x86_64-unknown-linux-musl"
        spec = TARGET_SPECS[target]
        package = self.root / target
        (package / "codex-resources").mkdir(parents=True)
        for name in (f"llama-server-{target}", *oix_engine.reviewed_engine(spec).notices):
            with self.subTest(name=name):
                path = self.source / name
                original = path.read_bytes()
                path.unlink()
                with self.assertRaisesRegex(ValueError, "missing or linked"):
                    oix_engine.stage_engine(package, self.source, spec)
                path.write_bytes(b"x" * len(original))
                with self.assertRaises((ValueError, RuntimeError)):
                    oix_engine.stage_engine(package, self.source, spec)
                self.assertFalse((package / oix_engine.RESOURCE_DIR).exists())
                path.write_bytes(original)

    def test_exact_engine_inventory_and_digest_for_every_target(self):
        for target in candidate.TARGETS:
            spec = TARGET_SPECS[target]
            package = self.package(target)
            directory = package / oix_engine.RESOURCE_DIR
            binary = "llama-server" + spec.exe_suffix
            notices = {"LICENSE-llama.cpp", "LICENSE-jsonhpp", "LICENSE-httplib", "LICENSE-vendors"}
            if spec.is_linux:
                notices.update({"LICENSE-musl", "LICENSE-zig", "LICENSE-llvm"})
            self.assertEqual({p.name for p in directory.iterdir()}, notices | {binary})
            self.assertEqual((directory / binary).read_bytes(),
                             (self.source / f"llama-server-{target}{spec.exe_suffix}").read_bytes())
            descriptor = package / "codex-package.json"
            original = descriptor.read_bytes()
            for name in sorted(notices | {binary}):
                with self.subTest(target=target, name=name):
                    path = directory / name
                    data = path.read_bytes()
                    mode = path.stat().st_mode
                    path.unlink()
                    with self.assertRaisesRegex(ValueError, "missing"):
                        candidate.validate_archive(self.make_archive(target, package), target, "1.2.3")
                    forged = data[:-1] + bytes([data[-1] ^ 1])
                    path.write_bytes(forged)
                    path.chmod(mode)
                    with self.assertRaises((RuntimeError, ValueError)):
                        validate_package_dir(package, candidate.VARIANT, spec)
                    with self.assertRaisesRegex(ValueError, "engine digest mismatch"):
                        candidate.validate_archive(self.make_archive(target, package), target, "1.2.3")
                    # Matching a forged payload to a forged descriptor must not work.
                    claims = json.loads(original)
                    digest = hashlib.sha256(forged).hexdigest()
                    if name == binary:
                        claims["llamaServerSha256"] = digest
                    else:
                        claims["llamaServerNotices"][name] = digest
                    descriptor.write_text(json.dumps(claims), encoding="utf-8")
                    with self.assertRaisesRegex(ValueError, "metadata"):
                        validate_package_dir(package, candidate.VARIANT, spec)
                    with self.assertRaisesRegex(ValueError, "metadata"):
                        candidate.validate_archive(self.make_archive(target, package), target, "1.2.3")
                    descriptor.write_bytes(original)
                    path.write_bytes(data)
            extra = directory / (f"linux-linkage-{target}.json" if spec.is_linux else "LICENSE-musl")
            extra.write_bytes(b"not part of this target")
            with self.assertRaisesRegex(ValueError, "inventory"):
                validate_package_dir(package, candidate.VARIANT, spec)
            with self.assertRaisesRegex(ValueError, "unexpected archive members"):
                candidate.validate_archive(self.make_archive(target, package), target, "1.2.3")

    @unittest.skipUnless(os.name == "posix", "POSIX symlink and executable modes")
    def test_engine_cannot_be_linked_or_non_executable(self):
        target = "aarch64-apple-darwin"
        spec = TARGET_SPECS[target]
        package = self.package(target)
        engine = package / oix_engine.RESOURCE_DIR / "llama-server"
        engine.chmod(0o644)
        with self.assertRaisesRegex(ValueError, "not executable"):
            validate_package_dir(package, candidate.VARIANT, spec)
        with self.assertRaisesRegex(ValueError, "not executable"):
            candidate.validate_archive(self.make_archive(target, package), target, "1.2.3")
        engine.unlink()
        engine.symlink_to(self.source / f"llama-server-{target}")
        with self.assertRaisesRegex(ValueError, "linked"):
            validate_package_dir(package, candidate.VARIANT, spec)
        with self.assertRaisesRegex(ValueError, "invalid or duplicate"):
            candidate.validate_archive(self.make_archive(target, package), target, "1.2.3")

    def test_rejects_cross_target_and_nested_variant_override(self):
        target = "x86_64-apple-darwin"
        package = self.package(target)
        with self.assertRaisesRegex(ValueError, "metadata disagrees"):
            candidate.validate_archive(self.make_archive(target, package), "aarch64-apple-darwin", "1.2.3")
        metadata = package / "codex-package.json"
        data = json.loads(metadata.read_text(encoding="utf-8"))
        data.update(variant="codex", nested={"variant": "open-interpreter"})
        metadata.write_text(json.dumps(data), encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "metadata disagrees"):
            candidate.validate_archive(self.make_archive(target, package), target, "1.2.3")

    def test_rejects_link_duplicate_and_noncanonical_member(self):
        target = "x86_64-apple-darwin"
        path = self.dist / candidate.archive_name(target)
        for name, duplicate, linked in [
            ("codex-path/extra", False, True),
            ("codex-path/extra", True, False),
            ("bin/../interpreter", False, False),
        ]:
            with self.subTest(name=name, duplicate=duplicate, linked=linked):
                with tarfile.open(path, "w:gz") as archive:
                    member = tarfile.TarInfo(name)
                    if linked:
                        member.type = tarfile.SYMTYPE
                        member.linkname = "rg"
                    for _ in range(2 if duplicate else 1):
                        archive.addfile(member, io.BytesIO())
                with self.assertRaisesRegex(ValueError, "invalid or duplicate"):
                    candidate.validate_archive(path, target, "1.2.3")

    def test_rejects_incomplete_archive_matrix(self):
        with self.assertRaisesRegex(ValueError, "exactly the six"):
            candidate.checksum_rows(self.dist, "1.2.3")

    def test_rejects_unexpected_regular_payload(self):
        target = "x86_64-apple-darwin"
        package = self.package(target)
        (package / "bin" / "interpreter.exe").write_bytes(b"unexpected")
        with self.assertRaisesRegex(ValueError, "unexpected archive members"):
            candidate.validate_archive(self.make_archive(target, package), target, "1.2.3")

    def test_cryptographic_verifier_command_and_exact_attempt(self):
        asset = self.root / "manifest"
        commit = "a" * 40
        uri = f"https://github.com/{candidate.REPO}/actions/runs/123/attempts/"
        with patch.object(candidate.subprocess, "run") as verify:
            for actual, expected in [("2", "2"), ("1", "2")]:
                verify.return_value = SimpleNamespace(stdout=json.dumps([
                    {"verificationResult": {"signature": {"certificate": {
                        "runInvocationURI": uri + actual,
                    }}}},
                ]))
                if actual == expected:
                    candidate.verify_attestation(asset, commit, "123", expected)
                else:
                    with self.assertRaisesRegex(ValueError, "exact candidate run attempt"):
                        candidate.verify_attestation(asset, commit, "123", expected)
            command = verify.call_args.args[0]
            self.assertIn(commit, command)
            self.assertIn("--deny-self-hosted-runners", command)
            self.assertIn(f"https://github.com/{candidate.REPO}/{candidate.WORKFLOW}@refs/heads/main",
                          command)
