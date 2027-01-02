//! delayed_job's settings and enqueue side: `runtime/gems/delayed_job/`.

pub(super) const PACKAGE: super::GemPackage = super::GemPackage {
    gem: "delayed_job",
    dir: "delayed_job",
    entry: "delayed_job",
    config_receiver: Some("Delayed::Worker"),
    config_setters: &[
        "max_attempts", "max_run_time", "default_priority", "default_queue_name", "delay_jobs", "destroy_failed_jobs", "sleep_delay",
        "read_ahead", "queue_attributes",
    ],
    unrequired: true,
    conditional_entries: &[],
};
