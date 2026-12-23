//! `belongs_to counter_cache:` on a target whose models get no counter callbacks.

use crate::app::App;
use crate::build_target::BuildTarget;
use crate::diagnostic::Diagnostic;
use crate::dialect::Association;

// Not left silent: the callbacks run on the runtime Relation's targets only, so elsewhere the parent's count never moves.
pub fn counter_cache_target_warnings(app: &App, target: BuildTarget) -> Vec<Diagnostic> {
    if target.has_runtime_relation() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for model in &app.models {
        for assoc in model.associations() {
            let Association::BelongsTo { name, counter_cache: Some(_), .. } = assoc else { continue };
            out.push(super::residue_diagnostic(
                "counter_cache",
                "counter-cache-not-updated",
                model.span,
                "counter updates not modeled on this target",
                format!(
                    "`{}` declares `belongs_to :{}` with counter_cache:, which ruby-family targets update; \
                     on {} the parent's count is left as it is",
                    model.name.0.as_str(),
                    name.as_str(),
                    target.as_str()
                ),
            ));
        }
    }
    out
}
