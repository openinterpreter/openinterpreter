//! Product identity compiled into the binary.
//!
//! The values come from `brand/brand.toml` at the repository root (or the file
//! named by the `BRAND_FILE` environment variable at build time). They are not
//! a user setting. Use these constants wherever user-visible text names the
//! product, its command, its URLs or its release assets; keep internal
//! identifiers (crate names, environment variables, protocol names,
//! configuration keys, on-disk file names) as they are.

include!(concat!(env!("OUT_DIR"), "/brand.rs"));

/// The `--version` line: `"<VERSION_NAME> <version>"`.
pub fn version_line(version: &str) -> String {
    format!("{VERSION_NAME} {version}")
}

/// Release archive name for a Rust target triple.
pub fn package_asset_name(target: &str) -> String {
    format!("{PACKAGE_ASSET_STEM}-{target}.tar.gz")
}

#[cfg(test)]
#[path = "spec.rs"]
mod spec;

#[cfg(test)]
mod example_fork {
    include!(concat!(env!("OUT_DIR"), "/example_fork.rs"));
}

#[cfg(test)]
#[path = "lib_tests.rs"]
mod tests;
