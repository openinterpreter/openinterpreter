//! Compatibility advertised to model discovery, independent of package branding and versioning.

mod identity;

pub use identity::OPEN_INTERPRETER_BRAND_ENV_VAR;
pub use identity::Product;
pub use identity::is_open_interpreter_argv0;

// The prior runtime validated this profile against subscription model discovery.
// Keep the floor when building development versions (currently 0.0.0), but
// don't advertise an older version when the package version advances.
const MIN_MODEL_CATALOG_CLIENT_VERSION: (u64, u64, u64) = (0, 166, 0);

/// Return the minimum supported discovery profile, or the newer package version.
pub fn model_catalog_client_version(package: (u64, u64, u64)) -> String {
    let (major, minor, patch) = package.max(MIN_MODEL_CATALOG_CLIENT_VERSION);
    format!("{major}.{minor}.{patch}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn development_and_older_packages_use_the_validated_profile() {
        for version in [(0, 0, 0), (0, 159, 0), (0, 165, 99), (0, 166, 0)] {
            assert_eq!(model_catalog_client_version(version), "0.166.0");
        }
    }

    #[test]
    fn newer_package_versions_are_not_downgraded() {
        for (version, expected) in [
            ((0, 166, 1), "0.166.1"),
            ((0, 167, 0), "0.167.0"),
            ((1, 0, 0), "1.0.0"),
        ] {
            assert_eq!(model_catalog_client_version(version), expected);
        }
    }
}
