//! audited's request state: `runtime/gems/audited/`.

pub(super) const PACKAGE: super::GemPackage = super::GemPackage {
    gem: "audited",
    dir: "audited",
    entry: "audited",
    // Its settings are read at ingest (`ingest::audited`).
    config_receiver: None,
    config_setters: &[],
    unrequired: true,
    conditional_entries: &[],
};
