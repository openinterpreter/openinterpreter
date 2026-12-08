//! Schema, validation and code generation for brand files.
//!
//! Shared by `build.rs` (which generates the crate's constants) and the
//! crate's tests (which check the generator against more than one brand).

use std::collections::BTreeSet;

/// How a value is validated.
#[derive(Clone, Copy)]
pub(crate) enum Kind {
    /// Prose shown to users.
    Text,
    /// A command, file or asset name: lowercase ASCII, digits, `.`, `_`, `-`.
    Name,
    /// A single path component such as a home directory name.
    DirName,
    /// An `https://` URL.
    Url,
    /// A GitHub `owner/name` repository.
    Repository,
}

pub(crate) struct Field {
    pub(crate) table: &'static str,
    pub(crate) key: &'static str,
    pub(crate) constant: &'static str,
    pub(crate) kind: Kind,
    pub(crate) doc: &'static str,
}

const fn field(
    table: &'static str,
    key: &'static str,
    constant: &'static str,
    kind: Kind,
    doc: &'static str,
) -> Field {
    Field {
        table,
        key,
        constant,
        kind,
        doc,
    }
}

pub(crate) const FIELDS: &[Field] = &[
    field(
        "product",
        "name",
        "PRODUCT_NAME",
        Kind::Text,
        "Full product name for headings, prose and help text.",
    ),
    field(
        "product",
        "short_name",
        "SHORT_NAME",
        Kind::Text,
        "Conversational product name.",
    ),
    field(
        "product",
        "vendor",
        "VENDOR",
        Kind::Text,
        "Organisation shown as author and publisher.",
    ),
    field(
        "product",
        "command",
        "COMMAND",
        Kind::Name,
        "Command users type; used in usage lines and suggested commands.",
    ),
    field(
        "product",
        "version_name",
        "VERSION_NAME",
        Kind::Name,
        "First word of `--version` output.",
    ),
    field(
        "product",
        "home_dir_name",
        "HOME_DIR_NAME",
        Kind::DirName,
        "Runtime home directory name as shown to users.",
    ),
    field(
        "package",
        "asset_stem",
        "PACKAGE_ASSET_STEM",
        Kind::Name,
        "Release archive name stem.",
    ),
    field(
        "package",
        "release_repository",
        "RELEASE_REPOSITORY",
        Kind::Repository,
        "Repository releases are published to.",
    ),
    field(
        "package",
        "release_tag_prefix",
        "RELEASE_TAG_PREFIX",
        Kind::Name,
        "Git tag prefix of releases.",
    ),
    field(
        "urls",
        "homepage",
        "HOMEPAGE_URL",
        Kind::Url,
        "Product home page.",
    ),
    field("urls", "docs", "DOCS_URL", Kind::Url, "Documentation."),
    field(
        "urls",
        "issues",
        "ISSUES_URL",
        Kind::Url,
        "Where users report problems.",
    ),
    field(
        "urls",
        "releases",
        "RELEASES_URL",
        Kind::Url,
        "Release notes of the latest release.",
    ),
    field(
        "urls",
        "latest_release_api",
        "LATEST_RELEASE_API_URL",
        Kind::Url,
        "API endpoint describing the latest release.",
    ),
    field(
        "urls",
        "install_sh",
        "INSTALL_SH_URL",
        Kind::Url,
        "Installer for macOS and Linux.",
    ),
    field(
        "urls",
        "install_ps1",
        "INSTALL_PS1_URL",
        Kind::Url,
        "Installer for Windows.",
    ),
    field(
        "upstream",
        "name",
        "UPSTREAM_NAME",
        Kind::Text,
        "Project this product is built on, for credit text.",
    ),
    field(
        "upstream",
        "short_name",
        "UPSTREAM_SHORT_NAME",
        Kind::Text,
        "Short name of the upstream project.",
    ),
    field(
        "upstream",
        "command",
        "UPSTREAM_COMMAND",
        Kind::Name,
        "Command name of the upstream project.",
    ),
    field(
        "upstream",
        "url",
        "UPSTREAM_URL",
        Kind::Url,
        "Upstream project home.",
    ),
];

/// The one list-valued field: additional command names.
const ALIASES: (&str, &str) = ("product", "command_aliases");

/// Parse and validate a brand file and render it as Rust constants.
pub(crate) fn generate(text: &str) -> Result<String, String> {
    let root: toml::Table = toml::from_str(text).map_err(|err| format!("invalid TOML: {err}"))?;
    let tables: BTreeSet<&str> = FIELDS.iter().map(|f| f.table).collect();
    for (name, value) in &root {
        if !tables.contains(name.as_str()) {
            return Err(format!("unknown table [{name}]"));
        }
        let Some(table) = value.as_table() else {
            return Err(format!("[{name}] must be a table"));
        };
        for key in table.keys() {
            let known = FIELDS.iter().any(|f| f.table == name && f.key == key)
                || (name.as_str(), key.as_str()) == ALIASES;
            if !known {
                return Err(format!("unknown key {name}.{key}"));
            }
        }
    }

    let mut out = String::from("// Generated by codex-brand's build script. Do not edit.\n");
    let mut command = "";
    for field in FIELDS {
        let path = format!("{}.{}", field.table, field.key);
        let value = root
            .get(field.table)
            .and_then(|table| table.get(field.key))
            .ok_or_else(|| format!("missing {path}"))?
            .as_str()
            .ok_or_else(|| format!("{path} must be a string"))?;
        check(field.kind, value).map_err(|err| format!("{path}: {err}"))?;
        if field.constant == "COMMAND" {
            command = value;
        }
        out.push_str(&format!(
            "/// {}\npub const {}: &str = {value:?};\n",
            field.doc, field.constant
        ));
    }

    let (table, key) = ALIASES;
    let aliases = match root.get(table).and_then(|t| t.get(key)) {
        None => Vec::new(),
        Some(value) => value
            .as_array()
            .ok_or_else(|| format!("{table}.{key} must be an array"))?
            .iter()
            .map(|alias| {
                alias
                    .as_str()
                    .ok_or_else(|| format!("{table}.{key} entries must be strings"))
            })
            .collect::<Result<Vec<_>, _>>()?,
    };
    let mut seen = BTreeSet::from([command]);
    for alias in &aliases {
        check(Kind::Name, alias).map_err(|err| format!("{table}.{key}: {err}"))?;
        if !seen.insert(alias) {
            return Err(format!("{table}.{key}: duplicate command name {alias:?}"));
        }
    }
    out.push_str(&format!(
        "/// Additional command names installed beside `COMMAND`.\npub const COMMAND_ALIASES: &[&str] = &{aliases:?};\n"
    ));
    Ok(out)
}

fn check(kind: Kind, value: &str) -> Result<(), String> {
    if value.is_empty() || value.trim() != value || value.chars().any(char::is_control) {
        return Err(format!(
            "{value:?} must be non-empty, trimmed and free of control characters"
        ));
    }
    let name_char = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || "._-".contains(c);
    let ok = match kind {
        Kind::Text => true,
        Kind::Name => {
            value.chars().all(name_char) && value.starts_with(|c: char| c.is_ascii_alphanumeric())
        }
        Kind::DirName => {
            !matches!(value, "." | "..") && !value.contains(['/', '\\']) && !value.contains(' ')
        }
        Kind::Url => value.starts_with("https://") && !value.contains(char::is_whitespace),
        Kind::Repository => {
            let parts: Vec<&str> = value.split('/').collect();
            parts.len() == 2
                && parts.iter().all(|part| {
                    !part.is_empty()
                        && part
                            .chars()
                            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
                })
        }
    };
    if ok {
        Ok(())
    } else {
        Err(format!("{value:?} is not a valid {}", kind_name(kind)))
    }
}

fn kind_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Text => "text value",
        Kind::Name => "name (lowercase letters, digits, '.', '_', '-')",
        Kind::DirName => "directory name",
        Kind::Url => "https URL",
        Kind::Repository => "owner/name repository",
    }
}
