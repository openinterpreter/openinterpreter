//! Compatibility advertised to model discovery, independent of package branding and versioning.

// Use the Codex CLI 0.177.1 discovery profile for the Astra-capable catalog.
// Development builds still have package version 0.0.0; newer release versions
// must never be downgraded to the floor.
const MIN_MODEL_CATALOG_CLIENT_VERSION: (u64, u64, u64) = (0, 177, 1);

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
}
