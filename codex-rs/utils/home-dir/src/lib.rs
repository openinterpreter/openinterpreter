use codex_product_info::Product;
use codex_utils_absolute_path::AbsolutePathBuf;
use dirs::home_dir;
use std::ffi::OsStr;
use std::path::PathBuf;

/// Returns the path to the configuration directory.
///
/// A nonempty `INTERPRETER_HOME` always wins. Open Interpreter (see
/// [`Product::current`]) otherwise defaults to `~/.openinterpreter` and
/// deliberately ignores `CODEX_HOME`, so the two products never share
/// config, caches or credentials. Any other build honours a nonempty
/// `CODEX_HOME` and defaults to `~/.codex`, as upstream does.
///
/// - An explicit path must exist and be a directory. The
///   value will be canonicalized and this function will Err otherwise.
/// - Without an explicit path, this function does not verify that the
///   directory exists.
pub fn find_codex_home() -> std::io::Result<AbsolutePathBuf> {
    let interpreter_home = std::env::var_os("INTERPRETER_HOME");
    let codex_home = std::env::var_os("CODEX_HOME");
    find_codex_home_from_env(
        Product::current(),
        interpreter_home.as_deref(),
        codex_home.as_deref(),
    )
}

fn find_codex_home_from_env(
    product: Product,
    interpreter_home: Option<&OsStr>,
    codex_home: Option<&OsStr>,
) -> std::io::Result<AbsolutePathBuf> {
    let open_interpreter = product == Product::OpenInterpreter;
    // Open Interpreter never reads CODEX_HOME: sharing the Codex home would
    // leak Codex config, update caches and credentials into this product.
    let codex_home = if open_interpreter { None } else { codex_home };
    // A bad explicit override must fail closed, not select a different user's home.
    let override_path = [
        ("INTERPRETER_HOME", interpreter_home),
        ("CODEX_HOME", codex_home),
    ]
    .into_iter()
    .find_map(|(name, value)| {
        value
            .filter(|value| !value.is_empty())
            .map(|value| (name, value))
    });
    match override_path {
        Some((variable, val)) => {
            let path = PathBuf::from(val);
            let metadata = std::fs::metadata(&path).map_err(|err| match err.kind() {
                std::io::ErrorKind::NotFound => std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!("{variable} points to {val:?}, but that path does not exist"),
                ),
                _ => std::io::Error::new(
                    err.kind(),
                    format!("failed to read {variable} {val:?}: {err}"),
                ),
            })?;

            if !metadata.is_dir() {
                Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!("{variable} points to {val:?}, but that path is not a directory"),
                ))
            } else {
                let canonical = path.canonicalize().map_err(|err| {
                    std::io::Error::new(
                        err.kind(),
                        format!("failed to canonicalize {variable} {val:?}: {err}"),
                    )
                })?;
                AbsolutePathBuf::from_absolute_path(canonical)
            }
        }
        None => {
            let mut p = home_dir().ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "Could not find home directory",
                )
            })?;
            p.push(if open_interpreter {
                ".openinterpreter"
            } else {
                ".codex"
            });
            AbsolutePathBuf::from_absolute_path(p)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::find_codex_home_from_env;
    use codex_product_info::Product;
    use codex_utils_absolute_path::AbsolutePathBuf;
    use dirs::home_dir;
    use pretty_assertions::assert_eq;
    use std::ffi::OsStr;
    use std::fs;
    use std::io::ErrorKind;
    use tempfile::TempDir;

    #[test]
    fn find_codex_home_env_missing_path_is_fatal() {
        let temp_home = TempDir::new().expect("temp home");
        let missing = temp_home.path().join("missing-codex-home");
        let missing_str = missing
            .to_str()
            .expect("missing codex home path should be valid utf-8");

        let err = find_codex_home_from_env(Product::Codex, None, Some(OsStr::new(missing_str)))
            .expect_err("missing CODEX_HOME");
        assert_eq!(err.kind(), ErrorKind::NotFound);
        assert!(
            err.to_string().contains("CODEX_HOME"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn find_codex_home_env_file_path_is_fatal() {
        let temp_home = TempDir::new().expect("temp home");
        let file_path = temp_home.path().join("codex-home.txt");
        fs::write(&file_path, "not a directory").expect("write temp file");
        let file_str = file_path
            .to_str()
            .expect("file codex home path should be valid utf-8");

        let err = find_codex_home_from_env(Product::Codex, None, Some(OsStr::new(file_str)))
            .expect_err("file CODEX_HOME");
        assert_eq!(err.kind(), ErrorKind::InvalidInput);
        assert!(
            err.to_string().contains("not a directory"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn find_codex_home_env_valid_directory_canonicalizes() {
        let temp_home = TempDir::new().expect("temp home");
        let temp_str = temp_home
            .path()
            .to_str()
            .expect("temp codex home path should be valid utf-8");

        let resolved = find_codex_home_from_env(Product::Codex, None, Some(OsStr::new(temp_str)))
            .expect("valid CODEX_HOME");
        let expected = temp_home
            .path()
            .canonicalize()
            .expect("canonicalize temp home");
        let expected = AbsolutePathBuf::from_absolute_path(expected).expect("absolute home");
        assert_eq!(resolved, expected);
    }

    #[test]
    fn find_codex_home_without_env_uses_default_home_dir() {
        let resolved =
            find_codex_home_from_env(Product::Codex, None, None).expect("default CODEX_HOME");
        let mut expected = home_dir().expect("home dir");
        expected.push(".codex");
        let expected = AbsolutePathBuf::from_absolute_path(expected).expect("absolute home");
        assert_eq!(resolved, expected);
    }

    #[test]
    fn interpreter_home_wins_and_invalid_override_does_not_fall_back() {
        let interpreter = TempDir::new().expect("interpreter home");
        let codex = TempDir::new().expect("codex home");
        let resolved = find_codex_home_from_env(
            Product::Codex,
            Some(interpreter.path().as_os_str()),
            Some(codex.path().as_os_str()),
        )
        .expect("valid INTERPRETER_HOME");
        assert_eq!(
            resolved,
            AbsolutePathBuf::from_absolute_path(interpreter.path().canonicalize().unwrap())
                .unwrap()
        );
        let missing = interpreter.path().join("missing");
        let error = find_codex_home_from_env(
            Product::Codex,
            Some(missing.as_os_str()),
            Some(codex.path().as_os_str()),
        )
        .expect_err("bad INTERPRETER_HOME must not fall back");
        assert_eq!(error.kind(), ErrorKind::NotFound);
        assert!(error.to_string().contains("INTERPRETER_HOME"));
    }

    #[test]
    fn open_interpreter_defaults_to_openinterpreter_and_ignores_codex_home() {
        let codex = TempDir::new().expect("codex home");
        let resolved = find_codex_home_from_env(
            Product::OpenInterpreter,
            None,
            Some(codex.path().as_os_str()),
        )
        .expect("default home");
        let mut expected = home_dir().expect("home dir");
        expected.push(".openinterpreter");
        assert_eq!(
            resolved,
            AbsolutePathBuf::from_absolute_path(expected).expect("absolute home")
        );

        // A broken CODEX_HOME is not even inspected.
        let missing = codex.path().join("missing");
        find_codex_home_from_env(Product::OpenInterpreter, None, Some(missing.as_os_str()))
            .expect("CODEX_HOME is ignored");
    }

    #[test]
    fn open_interpreter_honours_interpreter_home() {
        let interpreter = TempDir::new().expect("interpreter home");
        let codex = TempDir::new().expect("codex home");
        let resolved = find_codex_home_from_env(
            Product::OpenInterpreter,
            Some(interpreter.path().as_os_str()),
            Some(codex.path().as_os_str()),
        )
        .expect("valid INTERPRETER_HOME");
        assert_eq!(
            resolved,
            AbsolutePathBuf::from_absolute_path(interpreter.path().canonicalize().unwrap())
                .unwrap()
        );
        let missing = interpreter.path().join("missing");
        let error =
            find_codex_home_from_env(Product::OpenInterpreter, Some(missing.as_os_str()), None)
                .expect_err("bad INTERPRETER_HOME must fail closed");
        assert_eq!(error.kind(), ErrorKind::NotFound);
    }
}
