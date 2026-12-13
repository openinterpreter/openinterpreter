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
const PRIMARY: &str = "brand/brand.toml";
const EXAMPLE: &str = "brand/examples/example-fork.toml";

fn main() {
    let manifest_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap_or_default());
    let repo_root = manifest_dir.join("..").join("..");
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").unwrap_or_default());

    println!("cargo:rerun-if-env-changed={BRAND_FILE_ENV}");
    let selected = match env::var_os(BRAND_FILE_ENV).filter(|value| !value.is_empty()) {
        Some(path) => repo_root.join(path),
        None => repo_root.join(PRIMARY),
    };
    let example = repo_root.join(EXAMPLE);

    let primary_text = read_source(&selected);
    let example_text = read_source(&example);
    // The workflow selects this feature on Cargo's command line, outside
    // [env] configuration. Check the effective input buffers that the
    // generator will consume, including the separately generated example.
    #[cfg(feature = "candidate")]
    {
        check_candidate_input(&repo_root, &selected, PRIMARY, &primary_text);
        check_candidate_input(&repo_root, &example, EXAMPLE, &example_text);
    }

    write_generated(&selected, &primary_text, &out_dir.join("brand.rs"));
    write_generated(&example, &example_text, &out_dir.join("example_fork.rs"));
    println!(
        "cargo:rustc-env=CODEX_BRAND_SELECTED_FILE={}",
        selected.display()
    );
    println!(
        "cargo:rustc-env=CODEX_BRAND_EXAMPLE_FILE={}",
        example.display()
    );
}

fn read_source(source: &Path) -> String {
    println!("cargo:rerun-if-changed={}", source.display());
    match fs::read_to_string(source) {
        Ok(text) => text,
        Err(err) => panic!("cannot read brand file {}: {err}", source.display()),
    }
}

#[cfg(feature = "candidate")]
fn check_candidate_input(repo_root: &Path, source: &Path, reviewed_path: &str, text: &str) {
    let object = format!("HEAD:{reviewed_path}");
    let reviewed = std::process::Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["cat-file", "blob", &object])
        .output()
        .unwrap_or_else(|err| panic!("cannot read reviewed candidate input {object}: {err}"));
    assert!(
        reviewed.status.success(),
        "cannot read reviewed candidate input {object}"
    );
    assert!(
        text.as_bytes() == reviewed.stdout,
        "candidate input differs from {object}: {}",
        source.display()
    );
}

fn write_generated(source: &Path, text: &str, destination: &Path) {
    let generated = match spec::generate(text) {
        Ok(generated) => generated,
        Err(err) => panic!("invalid brand file {}: {err}", source.display()),
    };
    if let Err(err) = fs::write(destination, generated) {
        panic!("cannot write {}: {err}", destination.display());
    }
}
