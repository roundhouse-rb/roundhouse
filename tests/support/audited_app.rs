//! `audited`, `has_associated_audits` and a class derived from `Audited::Audit`, against what audited 5.8.0 does with the same
//! app (`audited/oracle.rb`).

#[path = "prerequisite.rs"]
mod prerequisite;

use super::emit_and_run::{Overlay, empty_app, ruby};

pub const LOCK: &str = "GEM\n  remote: https://rubygems.org/\n  specs:\n    audited (5.8.0)\n\nPLATFORMS\n  ruby\n\nDEPENDENCIES\n  audited\n";

pub fn files() -> Vec<(&'static str, &'static str)> {
    let mut files = vec![
        ("Gemfile.lock", LOCK),
        ("config/routes.rb", "Rails.application.routes.draw do\nend\n"),
        ("config/initializers/audited.rb", "Audited.config do |config|\n  config.audit_class = \"ShopAudit\"\nend\n"),
        ("db/schema.rb", include_str!("audited/schema.rb")),
    ];
    files.extend(include_str!("audited/app.rb").split("# file ").skip(1).map(|file| file.split_once('\n').expect("a path, then the file")));
    files
}

pub fn app() -> Overlay {
    files().into_iter().fold(empty_app(), |overlay, (path, text)| overlay.write(path, text))
}

pub fn script() -> String {
    format!(
        "WANT = {:?}.split(\"\\n\")\ngot = Recorder.changes + Recorder.redacted + Recorder.keyed + Recorder.readers\napart = WANT.zip(got).reject {{ |want, line| want == line }}\nraise apart.map {{ |want, line| \"want #{{want}}\\n got #{{line}}\" }}.join(\"\\n\") unless apart.empty? && got.size == WANT.size\nputs \"audited passed\"\n",
        include_str!("audited/gem.txt")
    )
}

pub fn oracle(args: &[&str]) {
    let out = ruby()
        .args(["-W0", concat!(env!("CARGO_MANIFEST_DIR"), "/tests/support/audited/oracle.rb")])
        .args(args)
        .output()
        .expect("ruby runs");
    if out.status.code() == Some(77) {
        prerequisite::missing(String::from_utf8_lossy(&out.stdout).trim());
        return;
    }
    assert!(out.status.success(), "{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
}
