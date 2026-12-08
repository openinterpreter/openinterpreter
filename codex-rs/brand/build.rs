//! Compile the selected brand file into Rust constants.
//!
//! The brand file is `brand/brand.toml` at the repository root unless the
//! `BRAND_FILE` environment variable names another file (absolute, or
//! relative to the repository root). The example fork brand is always
//! generated too, so the crate's tests prove a second brand compiles.

#[path = "src/spec.rs"]
mod spec;

use std::env;
use std::fs;
use std::path::Path;
use std::path::PathBuf;

const BRAND_FILE_ENV: &str = "BRAND_FILE";

fn main() {
    let manifest_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap_or_default());
    let repo_root = manifest_dir.join("..").join("..");
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").unwrap_or_default());

    println!("cargo:rerun-if-env-changed={BRAND_FILE_ENV}");
    let selected = match env::var_os(BRAND_FILE_ENV).filter(|value| !value.is_empty()) {
        Some(path) => repo_root.join(path),
        None => repo_root.join("brand").join("brand.toml"),
    };
    let example = repo_root
        .join("brand")
        .join("examples")
        .join("example-fork.toml");

    write_generated(&selected, &out_dir.join("brand.rs"));
    write_generated(&example, &out_dir.join("example_fork.rs"));
    println!(
        "cargo:rustc-env=CODEX_BRAND_SELECTED_FILE={}",
        selected.display()
    );
    println!(
        "cargo:rustc-env=CODEX_BRAND_EXAMPLE_FILE={}",
        example.display()
    );
}

fn write_generated(source: &Path, destination: &Path) {
    println!("cargo:rerun-if-changed={}", source.display());
    let text = match fs::read_to_string(source) {
        Ok(text) => text,
        Err(err) => panic!("cannot read brand file {}: {err}", source.display()),
    };
    let generated = match spec::generate(&text) {
        Ok(generated) => generated,
        Err(err) => panic!("invalid brand file {}: {err}", source.display()),
    };
    if let Err(err) = fs::write(destination, generated) {
        panic!("cannot write {}: {err}", destination.display());
    }
}
