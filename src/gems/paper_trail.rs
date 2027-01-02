//! paper_trail auditing package: `runtime/gems/paper_trail/`.

pub(super) const PACKAGE: super::GemPackage = super::GemPackage {
    gem: "paper_trail",
    dir: "paper_trail",
    entry: "paper_trail",
    config_receiver: Some("PaperTrail.config"),
    config_setters: &[
        "enabled",
        "version_error_behavior",
        "has_paper_trail_defaults",
    ],
    unrequired: false,
    conditional_entries: &[],
};
