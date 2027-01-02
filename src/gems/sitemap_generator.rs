//! sitemap_generator on the Spinel tree: `runtime/gems/sitemap_generator/`, the LinkSet the compiled
//! `config/sitemap.rb` (`ingest::sitemap_config`) drives.

pub(super) const PACKAGE: super::GemPackage = super::GemPackage {
    gem: "sitemap_generator",
    dir: "sitemap_generator",
    entry: "sitemap_generator",
    config_receiver: None,
    config_setters: &[],
    unrequired: false,
    conditional_entries: &[],
};
