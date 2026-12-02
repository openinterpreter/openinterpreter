"""Keep every Open Interpreter release archive wired to its local engine."""

from pathlib import Path
import re
import unittest


ROOT = Path(__file__).resolve().parents[2]
RELEASE_WORKFLOWS = (
    ROOT / ".github/workflows/rust-release.yml",
    ROOT / ".github/workflows/rust-release-windows.yml",
)


class LocalEngineReleaseInputsTest(unittest.TestCase):
    def test_every_open_interpreter_archive_receives_pinned_engine(self) -> None:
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
                    self.assertIn("--llama-server-bin", command)
                    self.assertIn("--llama-server-sha256", command)
        self.assertEqual(len(invocations), 3, "Linux, macOS, and Windows archives must be checked")


if __name__ == "__main__":
    unittest.main()
