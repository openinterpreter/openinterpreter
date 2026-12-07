"""Keep default release archives and opt-in local engines wired correctly."""

from pathlib import Path
import re
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[2]
RELEASE_WORKFLOWS = (
    ROOT / ".github/workflows/rust-release.yml",
    ROOT / ".github/workflows/rust-release-windows.yml",
)


class LocalEngineReleaseInputsTest(unittest.TestCase):
    def test_windows_arm_baseline_requires_false_feature_probes(self) -> None:
        checker = ROOT / ".github/scripts/check-llama-arm64-baseline.sh"
        features = ("DOTPROD", "MATMUL_INT8", "SVE", "SME", "FP16_VECTOR_ARITHMETIC")

        def check(values: dict[str, str]) -> subprocess.CompletedProcess[str]:
            with tempfile.TemporaryDirectory() as directory:
                cache = Path(directory) / "CMakeCache.txt"
                cache.write_text(
                    "GGML_NATIVE:BOOL=OFF\nGGML_CPU_ARM_ARCH:UNINITIALIZED=armv8-a\n"
                    + "".join(f"HAVE_{name}:INTERNAL={value}\n" for name, value in values.items()),
                    encoding="utf-8",
                )
                return subprocess.run(["bash", str(checker), str(cache)], capture_output=True, text=True)

        all_false = dict.fromkeys(features, "")
        self.assertEqual(check(all_false).returncode, 0)
        for feature in features:
            with self.subTest(feature=feature):
                self.assertNotEqual(check({**all_false, feature: "1"}).returncode, 0)
                self.assertNotEqual(check({name: value for name, value in all_false.items() if name != feature}).returncode, 0)

    def test_default_release_archive_handles_empty_engine_args_on_bash_3(self) -> None:
        """Check the three exact archive steps, not unrelated array uses in a workflow."""
        expected = {
            RELEASE_WORKFLOWS[0]: ("Assemble Open Interpreter package archive", 2),
            RELEASE_WORKFLOWS[1]: ("Build Open Interpreter package archive", 1),
        }
        safe = '${llama_args[@]+"${llama_args[@]}"}'
        for workflow, (name, count) in expected.items():
            content = workflow.read_text(encoding="utf-8")
            matches = list(re.finditer(rf"(?m)^      - name: {re.escape(name)}$", content))
            self.assertEqual(len(matches), count, f"{workflow.name}: missing package step")
            for index, match in enumerate(matches):
                with self.subTest(workflow=workflow.name, package_step=index):
                    step = content[match.end():].split("\n      - ", 1)[0]
                    self.assertIn("set -euo pipefail", step)
                    self.assertIn("llama_args=()", step)
                    self.assertIn(safe, step)
                    self.assertNotRegex(step, r'(?m)^\s+"\$\{llama_args\[@\]\}"\s*\\\s*$')

    def test_windows_package_job_reaches_engine_fetch_and_open_interpreter_archive(self) -> None:
        windows = RELEASE_WORKFLOWS[1].read_text(encoding="utf-8")
        remainder = windows.split("\n  build-windows:\n", 1)[1]
        next_job = re.search(r"(?m)^  [a-z][a-z0-9-]*:\s*$", remainder)
        job = remainder[:next_job.start()] if next_job else remainder

        def step(name: str) -> str:
            pattern = rf"(?m)^      - name: {re.escape(name)}$"
            match = re.search(pattern, job)
            self.assertIsNotNone(match, f"missing Windows package step: {name}")
            return job[match.end():].split("\n      - ", 1)[0]

        fetch = step("Fetch pinned llama-server for Open Interpreter")
        archive = step("Build Open Interpreter package archive")
        self.assertIn("if: ${{ inputs.include_llama_server == true }}", fetch)
        self.assertNotIn("matrix.bundle", fetch)
        self.assertNotRegex(archive, r"(?m)^        if:")

    def test_default_tag_push_preserves_unbundled_open_interpreter_archives(self) -> None:
        workflow = RELEASE_WORKFLOWS[0].read_text(encoding="utf-8")

        def step(name: str) -> str:
            pattern = rf"(?m)^      - name: {re.escape(name)}$"
            match = re.search(pattern, workflow)
            self.assertIsNotNone(match, f"missing release step: {name}")
            return workflow[match.end():].split("\n      - ", 1)[0]

        for name in (
            "Validate Open Interpreter release assets",
            "Verify original Linux package provenance and prepare checksum manifest",
            "Attest Open Interpreter package checksum manifest",
            "Preserve original attested manifest for publish-existing",
        ):
            with self.subTest(step=name):
                self.assertNotRegex(step(name), r"(?m)^        if:")
        self.assertEqual(
            workflow.count("if: ${{ inputs.include_llama_server == true && matrix.bundle == 'primary'"),
            2,
            "only the two target-specific engine fetches must be opt-in",
        )
        self.assertIn(
            'if [[ "${{ matrix.bundle }}" == "primary" ]]; then\n            oi_package_dir=',
            workflow,
        )
        for expected_guard in (
            "if: ${{ matrix.bundle == 'primary' && runner.os != 'macOS' }}",
            "if: ${{ matrix.bundle == 'primary' && contains(matrix.target, 'linux') }}",
            "if: ${{ matrix.bundle == 'primary' }}",
        ):
            self.assertIn(expected_guard, workflow)
        self.assertNotIn("if: ${{ inputs.include_llama_server == true && matrix.bundle == 'primary' && contains(matrix.target, 'linux') }}", workflow)

    def test_opt_in_open_interpreter_archives_receive_pinned_engine(self) -> None:
        invocations = []
        for workflow in RELEASE_WORKFLOWS:
            content = workflow.read_text(encoding="utf-8")
            for match in re.finditer(r"--bundle open-interpreter[ \t]*\\\n", content):
                # The first shell line without a continuation ends this invocation.
                lines = []
                for line in content[match.end() :].splitlines():
                    lines.append(line)
                    if not line.rstrip().endswith("\\"):
                        break
                command = "\n".join(lines)
                invocations.append((workflow.name, command))
                with self.subTest(workflow=workflow.name, invocation=len(invocations)):
                    self.assertIn('${llama_args[@]+"${llama_args[@]}"}', command)
                    self.assertIn('llama_args+=(--llama-server-bin "$LLAMA_SERVER_BIN" --llama-server-sha256 "$LLAMA_SERVER_SHA256")', content)
        self.assertEqual(len(invocations), 3, "Linux, macOS, and Windows archives must be checked")

    def test_engine_is_default_off_for_all_release_targets(self) -> None:
        linux_macos = RELEASE_WORKFLOWS[0].read_text(encoding="utf-8")
        windows = RELEASE_WORKFLOWS[1].read_text(encoding="utf-8")
        self.assertIn("include_llama_server:\n        description:", linux_macos)
        self.assertIn("default: false", linux_macos.split("include_llama_server:", 1)[1].split("env:", 1)[0])
        self.assertIn("include_llama_server: ${{ inputs.include_llama_server == true }}", linux_macos)
        self.assertIn("include_llama_server:\n        description:", windows)
        self.assertIn("default: false", windows.split("include_llama_server:", 1)[1].split("env:", 1)[0])
        self.assertEqual(linux_macos.count("if: ${{ inputs.include_llama_server == true && matrix.bundle == 'primary'"), 2)
        self.assertIn("if: ${{ inputs.include_llama_server == true }}", windows)
        self.assertIn('if [[ "${{ inputs.include_llama_server }}" == "true"', linux_macos)
        self.assertIn('if [[ "${{ inputs.include_llama_server }}" == "true"', windows)
        self.assertIn("RELEASE_MANIFEST_SHA256 =", (ROOT / ".github/scripts/llama_server_artifacts.py").read_text())

    def test_engine_release_is_pinned_to_six_host_targets_and_verified_fetch(self) -> None:
        build = (ROOT / ".github/workflows/rust-release-llama-server.yml").read_text(encoding="utf-8")
        helper = (ROOT / ".github/scripts/llama_server_artifacts.py").read_text(encoding="utf-8")
        build_script = (ROOT / ".github/scripts/build-llama-server-artifact.sh").read_text(encoding="utf-8")
        smoke = (ROOT / ".github/workflows/public-ci.yml").read_text(encoding="utf-8")
        self.assertIn('"rust-release-llama-server.yml" => %w[pull_request push]', smoke)
        self.assertIn("  verify:\n    needs: build", build)
        self.assertIn("  publish:\n    if: github.event_name != 'pull_request'\n    needs: verify", build)
        self.assertIn("171527522610996f5f0acf12334e185156ca8f44", build)
        self.assertIn("171527522610996f5f0acf12334e185156ca8f44", helper)
        self.assertIn("171527522610996f5f0acf12334e185156ca8f44", build_script)
        for target in (
            "x86_64-unknown-linux-musl", "aarch64-unknown-linux-musl",
            "x86_64-apple-darwin", "aarch64-apple-darwin",
            "x86_64-pc-windows-msvc", "aarch64-pc-windows-msvc",
        ):
            with self.subTest(target=target):
                self.assertEqual(len(re.findall(r"target: " + target + r"\b", build)), 1)
        self.assertIn("-DBUILD_SHARED_LIBS=OFF", build_script)
        self.assertIn("-DGGML_METAL_EMBED_LIBRARY=ON", build_script)
        self.assertIn("-DCMAKE_MSVC_RUNTIME_LIBRARY=MultiThreaded", build_script)
        self.assertIn('if [[ "$TARGET" == aarch64-pc-windows-msvc ]]; then', build_script)
        self.assertIn('-DCMAKE_C_COMPILER=clang-cl -DCMAKE_CXX_COMPILER=clang-cl', build_script)
        self.assertIn('-DGGML_CPU_ARM_ARCH=armv8-a', build_script)
        self.assertNotIn('-DGGML_NATIVE=ON', build_script)
        self.assertIn('bash "${GITHUB_WORKSPACE}/.github/scripts/check-llama-arm64-baseline.sh" "$build_dir/CMakeCache.txt"', build_script)
        self.assertIn('- .github/scripts/check-llama-arm64-baseline.sh', build)
        self.assertIn("-static", build_script)
        for workflow in RELEASE_WORKFLOWS:
            self.assertIn('llama_server_artifacts.py" fetch', workflow.read_text(encoding="utf-8"))


if __name__ == "__main__":
    unittest.main()
