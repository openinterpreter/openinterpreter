use super::*;
use pretty_assertions::assert_eq;
use std::collections::BTreeMap;

macro_rules! constants {
    ($module:path) => {{
        use $module as m;
        BTreeMap::from([
            ("PRODUCT_NAME", m::PRODUCT_NAME),
            ("SHORT_NAME", m::SHORT_NAME),
            ("VENDOR", m::VENDOR),
            ("COMMAND", m::COMMAND),
            ("VERSION_NAME", m::VERSION_NAME),
            ("HOME_DIR_NAME", m::HOME_DIR_NAME),
            ("PACKAGE_ASSET_STEM", m::PACKAGE_ASSET_STEM),
            ("RELEASE_REPOSITORY", m::RELEASE_REPOSITORY),
            ("RELEASE_TAG_PREFIX", m::RELEASE_TAG_PREFIX),
            ("HOMEPAGE_URL", m::HOMEPAGE_URL),
            ("DOCS_URL", m::DOCS_URL),
            ("ISSUES_URL", m::ISSUES_URL),
            ("RELEASES_URL", m::RELEASES_URL),
            ("LATEST_RELEASE_API_URL", m::LATEST_RELEASE_API_URL),
            ("INSTALL_SH_URL", m::INSTALL_SH_URL),
            ("INSTALL_PS1_URL", m::INSTALL_PS1_URL),
            ("UPSTREAM_NAME", m::UPSTREAM_NAME),
            ("UPSTREAM_SHORT_NAME", m::UPSTREAM_SHORT_NAME),
            ("UPSTREAM_COMMAND", m::UPSTREAM_COMMAND),
            ("UPSTREAM_URL", m::UPSTREAM_URL),
        ])
    }};
}

fn read(path: &str) -> toml::Table {
    let text = std::fs::read_to_string(path).unwrap_or_else(|err| panic!("{path}: {err}"));
    toml::from_str(&text).unwrap_or_else(|err| panic!("{path}: {err}"))
}

fn expected(path: &str) -> (BTreeMap<&'static str, String>, Vec<String>) {
    let file = read(path);
    let values = spec::FIELDS
        .iter()
        .map(|field| {
            let value = file[field.table][field.key]
                .as_str()
                .unwrap_or_else(|| panic!("{}.{} missing", field.table, field.key));
            (field.constant, value.to_string())
        })
        .collect();
    let aliases = file["product"]
        .get("command_aliases")
        .and_then(toml::Value::as_array)
        .map(|aliases| {
            aliases
                .iter()
                .filter_map(|alias| alias.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    (values, aliases)
}

fn owned(constants: BTreeMap<&'static str, &str>) -> BTreeMap<&'static str, String> {
    constants
        .into_iter()
        .map(|(name, value)| (name, value.to_string()))
        .collect()
}

#[test]
fn constants_match_the_brand_file_selected_at_build_time() {
    let (values, aliases) = expected(env!("CODEX_BRAND_SELECTED_FILE"));
    assert_eq!(owned(constants!(crate)), values);
    assert_eq!(COMMAND_ALIASES, aliases.as_slice());
}

#[test]
fn a_second_brand_file_compiles_to_a_differently_named_product() {
    let (values, aliases) = expected(env!("CODEX_BRAND_EXAMPLE_FILE"));
    let example = owned(constants!(crate::example_fork));
    assert_eq!(example, values);
    assert_eq!(example_fork::COMMAND_ALIASES, aliases.as_slice());

    // Every product, package and URL value of the example differs from the
    // repository's brand; only the upstream credit is shared.
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../brand/brand.toml");
    let (official, _) = expected(path);
    for field in spec::FIELDS.iter().filter(|f| f.table != "upstream") {
        assert_ne!(
            example[field.constant], official[field.constant],
            "{} should differ in the example brand",
            field.constant
        );
    }
}

#[test]
fn official_brand_keeps_the_forms_clients_pin() {
    // Released clients detect the runtime by `--version` text and download
    // release archives by name. Forks publish elsewhere and skip this check.
    if RELEASE_REPOSITORY != "openinterpreter/openinterpreter" {
        return;
    }
    assert_eq!(PRODUCT_NAME, "Interpreter Code");
    assert_eq!(version_line("0.0.72"), "interpreter 0.0.72");
    assert_eq!(COMMAND, "interpreter");
    assert_eq!(COMMAND_ALIASES, &["i"]);
    assert_eq!(
        package_asset_name("x86_64-unknown-linux-musl"),
        "open-interpreter-package-x86_64-unknown-linux-musl.tar.gz"
    );
    assert_eq!(RELEASE_TAG_PREFIX, "rust-v");
    assert!(!PRODUCT_NAME.contains(UPSTREAM_SHORT_NAME));
    assert!(!SHORT_NAME.contains(UPSTREAM_SHORT_NAME));
}

fn official_text() -> String {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../brand/brand.toml");
    std::fs::read_to_string(path).unwrap_or_else(|err| panic!("{path}: {err}"))
}

#[test]
fn generator_accepts_the_official_brand() {
    let generated = spec::generate(&official_text()).expect("official brand is valid");
    assert!(generated.contains("pub const PRODUCT_NAME: &str = "));
    assert!(generated.contains("pub const COMMAND_ALIASES: &[&str] = &["));
}

#[test]
fn generator_rejects_invalid_brand_files() {
    let official = official_text();
    let cases = [
        (
            official.replace("command = \"interpreter\"", "command = \"Inter preter\""),
            "product.command",
        ),
        (
            official.replace("https://www.openinterpreter.com/install\"", "http://x\""),
            "urls.install_sh",
        ),
        (
            official.replace("vendor = ", "vendr = "),
            "unknown key product.vendr",
        ),
        (
            official.replace(
                "command_aliases = [\"i\"]",
                "command_aliases = [\"interpreter\"]",
            ),
            "duplicate command name",
        ),
        (
            official.replace(
                "release_repository = \"openinterpreter/openinterpreter\"",
                "release_repository = \"x\"",
            ),
            "package.release_repository",
        ),
        (
            official.replace(
                "home_dir_name = \".openinterpreter\"",
                "home_dir_name = \"a/b\"",
            ),
            "product.home_dir_name",
        ),
        (
            format!("{official}\n[extra]\nkey = \"v\"\n"),
            "unknown table [extra]",
        ),
    ];
    for (text, expected) in cases {
        assert_ne!(
            text, official,
            "case for {expected} did not change the file"
        );
        let err = spec::generate(&text).expect_err(expected);
        assert!(err.contains(expected), "{err} should mention {expected}");
    }
}
