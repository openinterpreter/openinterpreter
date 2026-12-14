//! Compatibility advertised to model discovery, independent of package branding and versioning.

mod identity;

pub use identity::OPEN_INTERPRETER_BRAND_ENV_VAR;
pub use identity::Product;
pub use identity::is_open_interpreter_argv0;

// Use the Codex CLI 0.177.1 discovery profile for the Astra-capable catalog.
// Development builds still have package version 0.0.0; newer release versions
// must never be downgraded to the floor.
const MIN_MODEL_CATALOG_CLIENT_VERSION: (u64, u64, u64) = (0, 177, 1);

/// Return the minimum supported discovery profile, or the newer package version.
pub fn model_catalog_client_version(package: (u64, u64, u64)) -> String {
    let (major, minor, patch) = package.max(MIN_MODEL_CATALOG_CLIENT_VERSION);
    format!("{major}.{minor}.{patch}")
}

/// Parse Cargo package version components and return the compatibility profile.
pub fn parse_package_compatibility_version(major: &str, minor: &str, patch: &str) -> String {
    let parts = [major, minor, patch].map(|part| {
        part.parse::<u64>()
            .expect("Cargo version component is numeric")
    });
    model_catalog_client_version((parts[0], parts[1], parts[2]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn development_and_older_packages_use_the_validated_profile() {
        for version in [(0, 0, 0), (0, 166, 0), (0, 177, 0), (0, 177, 1)] {
            assert_eq!(model_catalog_client_version(version), "0.177.1");
        }
    }

    #[test]
    fn newer_package_versions_are_not_downgraded() {
        for (version, expected) in [
            ((0, 177, 2), "0.177.2"),
            ((0, 178, 0), "0.178.0"),
            ((1, 0, 0), "1.0.0"),
        ] {
            assert_eq!(model_catalog_client_version(version), expected);
        }
    }

    #[test]
    fn parse_package_compatibility_version_parses_package_components() {
        assert_eq!(
            parse_package_compatibility_version("0", "0", "72"),
            "0.177.1"
        );
        assert_eq!(
            parse_package_compatibility_version("0", "178", "0"),
            "0.178.0"
        );
    }
}
