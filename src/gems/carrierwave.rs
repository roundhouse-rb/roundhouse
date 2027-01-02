//! carrierwave on the Spinel tree: `runtime/gems/carrierwave/`, the uploader base and the mounted column
//! that `lower::mount_uploader` writes a model's methods over.

pub(super) const PACKAGE: super::GemPackage = super::GemPackage {
    gem: "carrierwave",
    dir: "carrierwave",
    entry: "carrierwave",
    config_receiver: None,
    config_setters: &[],
    conditional_entries: &[("CarrierWave::Vips", "carrierwave_vips")],
    unrequired: false,
};
