# Open Interpreter package candidate

`oix-package-candidate.yml` builds on protected `main` only, for the exact
dispatch source SHA. It produces a workflow artifact, not a GitHub release.
All six jobs must succeed in the same attempt; a partial rerun cannot reuse
previous-attempt archives. The dispatch version must already be the exact
version in the reviewed Cargo workspace, inherited by the CLI. The workflow
requires the Open Interpreter brand configuration and builds with the
reviewed lockfile; it does not stamp a version, modify Cargo inputs, or
create a release tag. Each job requires both packaged command paths to print exactly
`interpreter <version>` before it uploads an archive.

The matrix is `{aarch64,x86_64}` × `{apple-darwin,unknown-linux-musl,pc-windows-msvc}`.
Each target emits `open-interpreter-package-<target>.tar.gz`, with the
Open Interpreter entrypoint and the following exact package layout:

- Root `codex-package.json` has `layoutVersion: 1`, `version`, `target`,
  `variant: "open-interpreter"`, `entrypoint`, `execServer`, `resourcesDir`,
  `pathDir`, `llamaServer` (slash-separated relative path), `llamaServerSha256`
  and `llamaServerNotices` (notice basename to SHA-256). Descriptor fields
  are top-level and cannot substitute for files.
- `bin/`: `interpreter`, `i`, `codex-code-mode-host`, `codex-exec-server`;
  `codex-path/`: `rg`. Append `.exe` on Windows.
  The alias is a regular copy of the entrypoint. The verifier requires
  identical archived modes and compares streamed SHA-256 member digests.
- `codex-resources/`: `bwrap` on Linux, or `codex-command-runner.exe`
  and `codex-windows-sandbox-setup.exe` on Windows.
- `codex-resources/llama.cpp/`: `llama-server` (add `.exe` on Windows),
  `LICENSE-llama.cpp`, `LICENSE-jsonhpp`, `LICENSE-httplib` and
  `LICENSE-vendors`. Linux additionally requires `LICENSE-musl`,
  `LICENSE-zig` and `LICENSE-llvm`.
- Member paths are relative, slash-separated ASCII names without dot or
  parent segments, unique even under case folding. Links and special files
  are refused. Required binaries are nonempty regular files; on POSIX their
  archived mode must have an execute bit. Any member outside the paths listed
  above (including the four directory entries) is refused.

The candidate requires an independently verified engine release. A subsequent
review must bind its byte-exact `manifest.json` as
`scripts/codex_package/llama-server-manifest.json` and set the single
`RELEASE_MANIFEST_SHA256` in `llama_server.py`. No flag or package field
sets this pin. Until then the workflow stops before fetching or building.
The manifest covers six binaries, seven notices and the two Linux linkage
reports; the reports, manifest and signature are not package members.
The Open Interpreter builder requires `--llama-server-dir` for every profile.
It checks the target fetch before building, never strips the engine, and
rechecks staged bytes before archiving. The archive verifier independently
checks each resource against the reviewed manifest and the Linux musl, Zig
and LLVM notices against the producer's source digests.

`codex-package_SHA256SUMS` and `open-interpreter-package_SHA256SUMS` are
byte-identical. Each row is the lowercase SHA-256 of the exact compressed
archive bytes, two ASCII spaces, its canonical basename, and LF. The eight
files (six archives, two manifests) are attested as subjects by the candidate
workflow on a GitHub-hosted runner. Verification binds repository, workflow,
protected ref, exact source commit and run attempt, then recomputes both
manifests and checks every archive's layout without extracting it:

```sh
CODEX_REPO_ROOT="$PWD" PYTHONPATH=scripts python3 -m codex_package.oix_candidate \
  verify --dist ./candidate --version 1.2.3 \
  --commit "$source_commit" --run "$run_id" --attempt "$run_attempt"
```

Supply the expected tuple from the authenticated successful candidate run, not
from a downloaded file. The synthetic fixtures build all six layouts without
running native package binaries. A POSIX script fixture exercises both version
paths. Neither the fixtures nor candidate provenance establishes OS
code signing, runtime home isolation, engine or provider acceptance, downstream
package binding, or installed identity. Check those independently before any
release or consumer pin.
