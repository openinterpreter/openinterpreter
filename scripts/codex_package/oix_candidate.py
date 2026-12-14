"""Validate the six candidate archives and bind their original checksums."""

import argparse
import hashlib
import json
import re
import subprocess
import tarfile
import tomllib
from pathlib import Path

from .cli import parse_package_version
from .oix_engine import RESOURCE_DIR, reviewed_engine, unique_object
from .targets import HOST_RELEASE_TARGETS
from .targets import PACKAGE_VARIANTS
from .targets import TARGET_SPECS


TARGETS = sorted(set(HOST_RELEASE_TARGETS.values()))
MANIFESTS = ("codex-package_SHA256SUMS", "open-interpreter-package_SHA256SUMS")
REPO = "openinterpreter/openinterpreter"
WORKFLOW = ".github/workflows/oix-package-candidate.yml"
REF = "refs/heads/main"
VARIANT = PACKAGE_VARIANTS["open-interpreter"]
BRAND_INPUT = "brand/brand.toml"
BRAND_EXAMPLE = "brand/examples/example-fork.toml"


def archive_name(target):
    return f"open-interpreter-package-{target}.tar.gz"


def require(condition, message):
    if not condition:
        raise ValueError(message)


def validate_source_version(cargo_root, requested):
    parse_package_version(requested)
    with (cargo_root / "Cargo.toml").open("rb") as source:
        version = tomllib.load(source).get("workspace", {}).get("package", {}).get("version")
    with (cargo_root / "cli" / "Cargo.toml").open("rb") as source:
        cli_version = tomllib.load(source).get("package", {}).get("version")
    require(cli_version == {"workspace": True}, "entrypoint must inherit the workspace version")
    require(version == requested,
            f"requested version {requested!r} does not match reviewed workspace version {version!r}")


def validate_source_brand(repo_root, selected):
    require(selected == BRAND_INPUT, "candidate BRAND_FILE must select brand/brand.toml")
    reviewed = {}
    for name in (BRAND_INPUT, BRAND_EXAMPLE):
        path = repo_root / name
        require(path.is_file() and not path.is_symlink() and path.resolve() == path.absolute(),
                f"candidate branding input is not a regular repository file: {name}")
        blob = subprocess.check_output(
            ["git", "cat-file", "blob", f"HEAD:{name}"], cwd=repo_root,
        )
        require(path.read_bytes() == blob, f"candidate branding input differs from HEAD: {name}")
        reviewed[name] = blob
    product = tomllib.loads(reviewed[BRAND_INPUT].decode("utf-8"))["product"]
    require(
        (product["command"], product["version_name"], product["home_dir_name"])
        == ("interpreter", "interpreter", ".openinterpreter"),
        "Open Interpreter branding must be integrated before candidate builds",
    )


def validate_packaged_version(package_dir, target, requested):
    spec = TARGET_SPECS[target]
    expected = f"interpreter {parse_package_version(requested)}".encode("ascii")
    for name in (VARIANT.entrypoint_name(spec), VARIANT.alias_name(spec)):
        path = package_dir.resolve(strict=True) / "bin" / name
        require(path.is_file() and not path.is_symlink(), f"not a regular executable: {path}")
        result = subprocess.run([str(path), "--version"],
                                check=True, stdout=subprocess.PIPE, timeout=30)
        require(result.stdout in (expected + b"\n", expected + b"\r\n"),
                f"{name} must report exactly {expected.decode('ascii')!r}")


def validate_archive(path, target, version):
    spec = TARGET_SPECS[target]
    engine = reviewed_engine(spec)
    suffix = spec.exe_suffix
    alias_name = f"bin/{VARIANT.alias_name(spec)}"
    metadata = {
        "layoutVersion": 1,
        "version": version,
        "target": target,
        "variant": "open-interpreter",
        "entrypoint": f"bin/{VARIANT.entrypoint_name(spec)}",
        "execServer": f"bin/codex-exec-server{suffix}",
        "resourcesDir": "codex-resources",
        "pathDir": "codex-path",
        **engine.metadata(),
    }
    executable = {
        metadata["entrypoint"],
        alias_name,
        metadata["execServer"],
        metadata["llamaServer"],
        f"bin/codex-code-mode-host{suffix}",
        f"codex-path/rg{suffix}",
    }
    if spec.is_linux:
        executable.add("codex-resources/bwrap")
    if spec.is_windows:
        executable.update(
            ["codex-resources/codex-command-runner.exe",
             "codex-resources/codex-windows-sandbox-setup.exe"]
        )
    directories = {"bin", "codex-path", "codex-resources", RESOURCE_DIR}
    resources = {f"{RESOURCE_DIR}/{name}": digest for name, digest in engine.files().items()}
    hashed = {metadata["entrypoint"], alias_name, *resources}
    with tarfile.open(path, mode="r:gz") as archive:
        entries = {}
        seen = set()
        digests = {}
        actual = None
        for member in archive:
            name = member.name
            require(
                re.fullmatch(r"[A-Za-z0-9_.-]+(?:/[A-Za-z0-9_.-]+)*", name)
                and not {".", ".."}.intersection(name.split("/"))
                and name.casefold() not in seen
                and (member.isdir() or (member.isreg() and not member.issparse())),
                f"{path.name}: invalid or duplicate archive member {name!r}",
            )
            entries[name] = member
            seen.add(name.casefold())
            # Read in tar order: seeking backwards repeatedly would inflate
            # the large engine and CLI binaries once per notice.
            if member.isreg() and name in hashed:
                with archive.extractfile(member) as stream:
                    digests[name] = hashlib.file_digest(stream, "sha256").hexdigest()
            if member.isreg() and name == "codex-package.json":
                require(member.size <= 16_384, f"{path.name}: oversized metadata")
                with archive.extractfile(member) as stream:
                    actual = json.load(stream, object_pairs_hook=unique_object)
        unexpected = set(entries) - directories - executable - resources.keys() - {"codex-package.json"}
        require(not unexpected, f"{path.name}: unexpected archive members {sorted(unexpected)!r}")
        for name in directories:
            require(name in entries and entries[name].isdir(), f"{path.name}: missing directory {name}")
        for name in executable:
            entry = entries.get(name)
            require(entry and entry.isreg() and entry.size > 0, f"{path.name}: missing executable {name}")
            require(spec.is_windows or entry.mode & 0o111, f"{path.name}: not executable: {name}")
        primary, alias = entries[metadata["entrypoint"]], entries[alias_name]
        require(primary.mode == alias.mode, f"{path.name}: alias mode differs from entrypoint")
        require(digests[primary.name] == digests[alias.name],
                f"{path.name}: alias bytes differ from entrypoint")
        require(isinstance(actual, dict) and type(actual.get("layoutVersion")) is int
                and actual == metadata,
                f"{path.name}: package metadata disagrees with candidate")
        for name, expected in resources.items():
            entry = entries.get(name)
            require(entry and entry.isreg() and entry.size > 0,
                    f"{path.name}: missing engine file {name}")
            require(digests[name] == expected, f"{path.name}: engine digest mismatch: {name}")


def checksum_rows(dist, version):
    names = {archive_name(target) for target in TARGETS}
    require({path.name for path in dist.glob("*.tar.gz")} == names,
            "expected exactly the six candidate tar.gz archives")
    rows = []
    for target in TARGETS:
        name = archive_name(target)
        path = dist / name
        require(path.is_file() and not path.is_symlink(), f"not a regular archive: {name}")
        validate_archive(path, target, version)
        with path.open("rb") as stream:
            rows.append(f"{hashlib.file_digest(stream, 'sha256').hexdigest()}  {name}\n")
    return "".join(rows).encode("ascii")


def verify_attestation(path, commit, run, attempt):
    result = subprocess.run(
        ["gh", "attestation", "verify", str(path), "--repo", REPO,
         "--cert-identity", f"https://github.com/{REPO}/{WORKFLOW}@{REF}",
         "--source-ref", REF, "--source-digest", commit, "--deny-self-hosted-runners",
         "--format", "json"],
        check=True, capture_output=True, text=True,
    )
    invocation = f"https://github.com/{REPO}/actions/runs/{run}/attempts/{attempt}"
    verified = json.loads(result.stdout)
    require(isinstance(verified, list) and any(
        item.get("verificationResult", {}).get("signature", {})
        .get("certificate", {}).get("runInvocationURI") == invocation
        for item in verified if isinstance(item, dict)
    ), f"{path.name}: no verified attestation from the exact candidate run attempt")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mode", choices=("prepare", "verify"))
    parser.add_argument("--dist", type=Path, required=True)
    parser.add_argument("--version", type=parse_package_version, required=True)
    parser.add_argument("--commit")
    parser.add_argument("--run")
    parser.add_argument("--attempt")
    args = parser.parse_args()
    try:
        subjects = {archive_name(t) for t in TARGETS}
        if args.mode == "verify":
            subjects.update(MANIFESTS)
        require({path.name for path in args.dist.iterdir()} == subjects,
                "distribution must contain only the exact candidate subjects for this step")
        if args.mode == "verify":
            require(re.fullmatch(r"[0-9a-f]{40}", args.commit or "")
                    and re.fullmatch(r"[1-9][0-9]*", args.run or "")
                    and re.fullmatch(r"[1-9][0-9]*", args.attempt or ""),
                    "verification requires the exact source commit, run and attempt")
            for name in [*MANIFESTS, *(archive_name(t) for t in TARGETS)]:
                path = args.dist / name
                require(path.is_file() and not path.is_symlink(), f"not a regular file: {name}")
                verify_attestation(path, args.commit, args.run, args.attempt)
        rows = checksum_rows(args.dist, args.version)
        if args.mode == "prepare":
            require(not any((args.dist / name).exists() or (args.dist / name).is_symlink()
                            for name in MANIFESTS), "refusing to overwrite manifests")
            for name in MANIFESTS:
                with (args.dist / name).open("xb") as output:
                    output.write(rows)
        else:
            for name in MANIFESTS:
                require((args.dist / name).read_bytes() == rows, f"{name}: checksum mismatch")
    except (ValueError, OSError, tarfile.TarError, subprocess.CalledProcessError) as exc:
        parser.exit(1, f"candidate verification failed: {exc}\n")


if __name__ == "__main__":
    main()
