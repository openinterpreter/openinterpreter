pub mod cache;
mod catalog;
pub mod collaboration_mode_presets;
pub(crate) mod config;
mod lookup;
pub mod manager;
pub mod model_info;
pub mod model_presets;
mod originator;
pub mod test_support;

pub use catalog::CatalogModel;
pub use catalog::ModelOrigin;
pub use codex_protocol::auth::AuthMode;
pub use config::ModelsManagerConfig;
pub use lookup::CatalogLookupPurpose;
pub use originator::ModelCatalogOriginator;

/// Load the bundled model catalog shipped with `codex-models-manager`.
pub fn bundled_models_response()
-> std::result::Result<codex_protocol::openai_models::ModelsResponse, serde_json::Error> {
    serde_json::from_str(include_str!("../models.json"))
}

/// Return the numeric compatibility profile used by model discovery and its cache.
pub fn client_version_to_whole() -> String {
    let parts = [
        env!("CARGO_PKG_VERSION_MAJOR"),
        env!("CARGO_PKG_VERSION_MINOR"),
        env!("CARGO_PKG_VERSION_PATCH"),
    ]
    .map(|part| {
        part.parse::<u64>()
            .expect("Cargo version component is numeric")
    });
    codex_product_info::model_catalog_client_version((parts[0], parts[1], parts[2]))
}

#[cfg(test)]
mod compatibility_tests {
    #[test]
    fn gpt_6_2_sol_is_listed_and_covered_by_the_catalog_profile() {
        assert_listed_and_covered("gpt-6.2-sol", "0.166.0");
    }

    #[test]
    fn gpt_6_3_astra_is_listed_and_covered_by_the_catalog_profile() {
        assert_listed_and_covered("gpt-6.3-astra", "0.177.0");
    }

    fn assert_listed_and_covered(slug: &str, expected_minimum: &str) {
        let catalog = super::bundled_models_response().expect("bundled model catalog");
        let matches = catalog
            .models
            .iter()
            .filter(|model| model.slug == slug)
            .collect::<Vec<_>>();
        assert_eq!(matches.len(), 1);
        let model = matches[0];
        assert_eq!(
            model.visibility,
            codex_protocol::openai_models::ModelVisibility::List
        );
        assert!(model.supported_in_api);
        // The service's minimum is catalog metadata, not a ModelInfo field.
        let raw: serde_json::Value =
            serde_json::from_str(include_str!("../models.json")).expect("model metadata");
        let minimum = raw["models"]
            .as_array()
            .expect("model metadata list")
            .iter()
            .find(|model| model["slug"] == slug)
            .and_then(|model| model["minimal_client_version"].as_str())
            .expect("minimum client version");
        assert_eq!(minimum, expected_minimum);
        let parts = |value: &str| {
            value
                .split('.')
                .map(|part| part.parse::<u64>().expect("numeric version component"))
                .collect::<Vec<_>>()
        };
        assert!(parts(&super::client_version_to_whole()) >= parts(minimum));
    }
}
