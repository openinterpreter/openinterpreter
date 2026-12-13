#!/usr/bin/env python3
"""Unit tests for check-user-visible-brand.py."""

import importlib.util
import sys
import unittest
from pathlib import Path

SCRIPT = Path(__file__).with_name("check-user-visible-brand.py")
spec = importlib.util.spec_from_file_location("check_user_visible_brand", SCRIPT)
check = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = check
spec.loader.exec_module(check)

BRAND = {"upstream": {"short_name": "Codex", "command": "codex"}}


def hits(text):
    return [p.pattern for p in check.name_patterns(BRAND) if p.search(text)]


class NamePatternTest(unittest.TestCase):
    def test_product_name_and_command_are_found(self):
        self.assertTrue(hits("Update Codex to the latest version."))
        self.assertTrue(hits("Run `codex login` again."))
        self.assertTrue(hits("rerun codex doctor"))

    def test_internal_identifiers_are_not_found(self):
        for text in [
            "CodexErr",
            "codex_core::config",
            "CODEX_HOME",
            "~/.codex/config.toml",
            "gpt-5-codex",
            "codex-rs",
            "codex home",
            "x-codex-turn-state",
        ]:
            self.assertEqual(hits(text), [], text)


class TokenizerTest(unittest.TestCase):
    def test_literals_skip_comments_and_chars(self):
        source = (
            '// "Codex in comment"\n'
            "let c = '\"';\n"
            'let a = "first Codex";\n'
            '/* "block" */ let b = r#"raw "Codex""#;\n'
            'let d = "wrapped \\\n    line";\n'
        )
        self.assertEqual(
            list(check.rust_literals(source)),
            [(3, "first Codex"), (4, 'raw "Codex"'), (5, "wrapped line")],
        )

    def test_cfg_test_module_is_blanked_with_unbalanced_braces_in_strings(self):
        source = (
            'fn a() { let _ = "Codex"; }\n'
            "#[cfg(test)]\n"
            "mod tests {\n"
            '    fn t() { render("}} Codex"); }\n'
            "}\n"
            'fn b() { let _ = "after Codex"; }\n'
        )
        stripped = check.strip_cfg_test_modules(source)
        self.assertEqual(source.count("\n"), stripped.count("\n"))
        self.assertEqual(
            list(check.rust_literals(stripped)),
            [(1, "Codex"), (6, "after Codex")],
        )

    def test_clap_docs_skip_functions_and_hidden_items(self):
        source = (
            "#[derive(Debug, Parser)]\n"
            "struct Cli {\n"
            "    /// Shown Codex help.\n"
            "    #[arg(long)]\n"
            "    shown: bool,\n"
            "    /// Hidden Codex help.\n"
            "    #[arg(long, hide = true)]\n"
            "    hidden: bool,\n"
            "}\n"
            "/// Builds the Codex thing.\n"
            "pub(crate) fn build() {}\n"
        )
        self.assertEqual(list(check.clap_doc_lines(source)), [(3, "Shown Codex help.")])


class AllowlistTest(unittest.TestCase):
    def test_entries_match_path_kind_and_text(self):
        allowlist = [{"path": "codex-rs/x/*", "kind": "literal", "_re": check.re.compile("OpenAI Codex")}]
        finding = check.Finding("codex-rs/x/src/lib.rs", 1, "literal", "Built on OpenAI Codex")
        self.assertTrue(check.allowed(finding, allowlist))
        other = check.Finding("codex-rs/y/src/lib.rs", 1, "literal", "Built on OpenAI Codex")
        self.assertFalse(check.allowed(other, allowlist))


if __name__ == "__main__":
    unittest.main()
