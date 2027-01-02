//! rails_pulse remote mode on the Spinel tree: `runtime/gems/rails_pulse/`.

pub(super) const PACKAGE: super::GemPackage = super::GemPackage {
    gem: "rails_pulse",
    dir: "rails_pulse",
    entry: "rails_pulse",
    config_receiver: Some("RailsPulse.configuration"),
    config_setters: &[
        "enabled", "mount_dashboard", "track_jobs", "track_exceptions",
        "async", "mount_path", "ignored_routes",
    ],
    unrequired: false,
    conditional_entries: &[],
};
