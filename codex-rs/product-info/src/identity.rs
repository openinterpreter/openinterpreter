//! Which product a running binary belongs to.
//!
//! Carried from the old fork's `product-info`. Only the identity check is
//! carried here; branded strings and release channels are not part of this
//! crate yet.

use std::path::Path;
use std::sync::OnceLock;

/// Development override: any value marks the process as Open Interpreter.
pub const OPEN_INTERPRETER_BRAND_ENV_VAR: &str = "OPEN_INTERPRETER_BRAND";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Product {
    Codex,
    OpenInterpreter,
}

impl Product {
    /// A binary shipped inside an Open Interpreter package is Open
    /// Interpreter unconditionally; identity must never depend on what the
    /// executable happens to be named or aliased to. The argv0 and env-var
    /// checks only exist for development builds run straight out of the
    /// cargo target directory.
    pub fn current() -> Self {
        if std::env::var_os(OPEN_INTERPRETER_BRAND_ENV_VAR).is_some()
            || is_open_interpreter_argv0()
            || is_open_interpreter_install()
        {
            Self::OpenInterpreter
        } else {
            Self::Codex
        }
    }
}

/// Whether the process was started as `interpreter` (or the `i` alias).
pub fn is_open_interpreter_argv0() -> bool {
    std::env::args_os()
        .next()
        .and_then(|arg0| {
            Path::new(&arg0)
                .file_stem()
                .and_then(|name| name.to_str())
                .map(str::to_owned)
        })
        .is_some_and(|name| name.starts_with("interpreter") || name == "i")
}

/// Whether the running executable lives inside an installed Open Interpreter
/// package (bin/<exe> next to the package's codex-package.json metadata).
fn is_open_interpreter_install() -> bool {
    static IS_OPEN_INTERPRETER_INSTALL: OnceLock<bool> = OnceLock::new();
    *IS_OPEN_INTERPRETER_INSTALL.get_or_init(|| {
        std::env::current_exe()
            .ok()
            // current_exe can return the path the binary was invoked through
            // (for example a symlink elsewhere); resolve to the real location
            // so the package metadata next to the binary decides.
            .map(|exe| exe.canonicalize().unwrap_or(exe))
            .is_some_and(|exe| executable_is_in_open_interpreter_package(&exe))
    })
}

fn executable_is_in_open_interpreter_package(exe: &Path) -> bool {
    let Some(package_dir) = exe.parent().and_then(Path::parent) else {
        return false;
    };
    let Ok(metadata) = std::fs::read_to_string(package_dir.join("codex-package.json")) else {
        return false;
    };
    serde_json::from_str::<serde_json::Value>(&metadata).is_ok_and(|root| {
        root.get("variant").and_then(serde_json::Value::as_str) == Some("open-interpreter")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_variant_cannot_override_codex_package_identity() {
        let package = tempfile::tempdir().expect("tempdir");
        let exe = package.path().join("bin/codex");
        std::fs::write(
            package.path().join("codex-package.json"),
            br#"{"variant":"codex","nested":{"variant":"open-interpreter"}}"#,
        )
        .expect("metadata");
        assert!(!executable_is_in_open_interpreter_package(&exe));
    }

    #[test]
    fn binary_inside_open_interpreter_package_is_open_interpreter() {
        let package = tempfile::tempdir().expect("tempdir");
        let bin_dir = package.path().join("bin");
        std::fs::create_dir_all(&bin_dir).expect("bin dir");
        let exe = bin_dir.join("codex");
        std::fs::write(&exe, b"").expect("exe");

        assert!(!executable_is_in_open_interpreter_package(&exe));

        std::fs::write(
            package.path().join("codex-package.json"),
            br#"{ "layoutVersion": 1, "variant": "open-interpreter", "entrypoint": "bin/interpreter" }"#,
        )
        .expect("metadata");
        assert!(executable_is_in_open_interpreter_package(&exe));

        std::fs::write(
            package.path().join("codex-package.json"),
            br#"{ "layoutVersion": 1, "variant": "codex", "entrypoint": "bin/codex" }"#,
        )
        .expect("metadata");
        assert!(!executable_is_in_open_interpreter_package(&exe));
    }
}
