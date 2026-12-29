//! Where the gems only the Ruby family ships are allowed to run.
//!
//! The analyzer types each of these gems from the gem catalog
//! (`catalog::gems`), and the Ruby and JRuby trees declare and require
//! the real gem (`gems::RUNTIME_GEMS`), so the app's own calls run there.
//! No other transpile target has anything behind the constant: each
//! reference is refused there, a `raise` with one unsupported diagnostic.
//!
//! A gem in [`SPIN_PACKAGED`] runs on spinel too: the spin-shaped tree
//! swaps its raising façade for a spin package that ports the gem
//! (`project::spin_shape`). It is refused on the remaining targets.

use crate::App;
use crate::build_target::BuildTarget;
use crate::dialect::ModelBodyItem;
use crate::expr::ExprNode;

/// (root constant, gem, what a reference would be written against). A root
/// may be nested (`Net::SSH`): `Net::HTTP` beside it is not the gem's.
const GEMS: &[(&str, &str, &str)] = &[
    ("Faye", "faye-websocket", "a missing WebSocket adapter"),
    ("EventMachine", "eventmachine", "a missing scheduler"),
    ("Faraday", "faraday", "a missing HTTP client"),
    ("Retryable", "retryable", "a missing retry helper"),
    ("JWT", "jwt", "a missing token codec"),
    ("RestClient", "rest-client", "a missing HTTP client"),
    ("ElasticAPM", "elastic-apm", "a missing APM agent"),
    ("Puma", "puma", "a missing Puma server"),
    ("Net::SSH", "net-ssh", "a missing SSH client"),
    ("Ed25519", "ed25519", "a missing signature library"),
    ("FactoryBot", "factory_bot", "a missing factory library"),
];

/// As [`GEMS`], for the gems spinel also ships, as a spin package.
const SPIN_PACKAGED: &[(&str, &str, &str)] = &[
    ("WebAuthn", "webauthn", "a missing passkey verifier"),
    ("RailsPulse", "rails_pulse", "a missing RailsPulse telemetry package"),
    ("PaperTrail", "paper_trail", "a missing PaperTrail auditing package"),
    ("Delayed", "delayed_job", "a missing delayed_job package"),
    ("Audited", "audited", "a missing audited package"),
];

/// Targets that run the real gem: Ruby and JRuby load it via
/// `gems::RUNTIME_GEMS`. Blog and Futamura keep the app's own Ruby and
/// Gemfile, so the gem stays if the app declared it. Roda emits a fresh
/// Gemfile without it and does not run that wiring — refuse there.
fn ships_gem(target: BuildTarget) -> bool {
    matches!(
        target,
        BuildTarget::Ruby | BuildTarget::Jruby | BuildTarget::Blog | BuildTarget::Futamura
    )
}

/// A model's `has_paper_trail`, which names no constant of the gem's.
fn is_audit_macro(item: &ModelBodyItem) -> bool {
    matches!(item, ModelBodyItem::Unknown { expr, .. }
        if expr.decisions & crate::expr::REPLAYED_CLASS_BODY != 0
            && matches!(&*expr.node, ExprNode::Send { method, .. } if method.as_str() == "has_paper_trail"))
}

fn refuse_audit_macros(app: &mut App, target: BuildTarget) {
    let refusal = crate::lower::gem_refusal::Refusal {
        root: "PaperTrail",
        construct: "has_paper_trail",
        why: "is the paper_trail gem's, which only the ruby, jruby and spinel trees ship. \
              No version of a record would be written",
        raised: "paper_trail is not shipped on this target",
    };
    for model in &mut app.models {
        model.body.retain(|item| {
            let ModelBodyItem::Unknown { expr, .. } = item else { return true };
            if !is_audit_macro(item) {
                return true;
            }
            crate::lower::gem_refusal::report_decl(expr.span, target.as_str(), &refusal, "has_paper_trail");
            false
        });
    }
}

/// `None` when `app` is already what `target` should emit. `Some` is a
/// copy with each call or constant of a gem in [`GEMS`] rewritten into a
/// refusal.
pub fn without_unshipped_gems(app: &App, target: BuildTarget) -> Option<App> {
    if ships_gem(target) {
        return None;
    }
    let spin_packaged: &[(&str, &str, &str)] = if target == BuildTarget::Spinel { &[] } else { SPIN_PACKAGED };
    let named: Vec<_> = GEMS
        .iter()
        .map(|gem| (gem, "only the ruby and jruby trees ship"))
        .chain(spin_packaged.iter().map(|gem| (gem, "only the ruby, jruby and spinel trees ship")))
        .filter(|((root, _, _), _)| !(target == BuildTarget::Spinel && matches!(*root, "Faye" | "EventMachine")))
        .filter(|((root, _, _), _)| !crate::lower::gem_refusal::app_defines_root(app, root))
        .filter(|((root, _, _), _)| crate::lower::gem_refusal::mentions(app, root))
        .collect();
    let audits = target != BuildTarget::Spinel && app.models.iter().any(|m| m.body.iter().any(is_audit_macro));
    if named.is_empty() && !audits {
        return None;
    }
    let mut app = app.clone();
    if audits {
        refuse_audit_macros(&mut app, target);
    }
    for ((root, gem, missing), shipped_by) in named {
        crate::lower::gem_refusal::refuse_references(
            &mut app,
            target.as_str(),
            &crate::lower::gem_refusal::Refusal {
                root,
                construct: root,
                why: &format!(
                    "is the {gem} gem, which {shipped_by}. \
                     The reference is refused instead of being written against {missing}"
                ),
                raised: &format!("{gem} is not shipped on this target"),
            },
        );
    }
    Some(app)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn app_owned_class_sharing_gem_root_is_not_refused() {
        let tree: std::collections::HashMap<PathBuf, Vec<u8>> = [
            (PathBuf::from("app/models/ed25519.rb"), b"class Ed25519\n  def self.value\n    42\n  end\nend\n".to_vec()),
            (PathBuf::from("app/models/caller.rb"), b"class Caller\n  def self.run\n    ::Ed25519.value\n  end\nend\n".to_vec()),
        ]
        .into_iter()
        .collect();
        let app = crate::ingest::ingest_app_from_tree(tree).expect("ingest");
        assert!(without_unshipped_gems(&app, BuildTarget::Python).is_none());
    }
}
