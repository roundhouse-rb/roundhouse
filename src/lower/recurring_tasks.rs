//! The ledger for Solid Queue's recurring tasks (`config/recurring.yml`):
//! the ones `ingest::recurring_schedule` doesn't run in process, and the
//! targets that run none of them. Rails would enqueue each one's job on
//! its schedule, so each is a warning where the emitted app does not.

use crate::diagnostic::Diagnostic;
use crate::span::{FileId, Span};
use crate::App;

pub(super) fn diagnostics(app: &App, drains: bool) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    let Some((i, source)) = app.sources.iter().enumerate().find(|(_, s)| s.path.ends_with("config/recurring.yml")) else {
        return out;
    };
    let file = FileId(i as u32 + 1);
    let at = |start: usize, len: usize| Span { file, start: start as u32, end: (start + len) as u32 };
    let warn = |span: Span, reason: &str, message: String| {
        crate::lower::residue_diagnostic("recurring_tasks", "recurring-task", span, reason, message)
    };
    let recurring_job = app.library_classes.iter().any(|lc| lc.name.0.as_str() == "SolidQueue::RecurringJob");
    let plan = match crate::ingest::recurring_schedule::plan(&source.text, recurring_job) {
        Ok(plan) => plan,
        Err(why) => {
            out.push(warn(at(0, 0), "not read", format!("recurring_tasks: {why}; none of its tasks is run")));
            return out;
        }
    };
    // A task's key as a mapping key, the first place the file writes it.
    let key_span = |key: &str| {
        let mut offset = 0;
        for line in source.text.split_inclusive('\n') {
            let trimmed = line.trim_start();
            if trimmed.strip_prefix(key).is_some_and(|rest| rest.starts_with(':')) {
                return at(offset + line.len() - trimmed.len(), key.len());
            }
            offset += line.len();
        }
        at(0, 0)
    };
    let sidekiq = app.queue_adapter.as_deref() == Some("sidekiq");
    let mut seen = std::collections::BTreeSet::new();
    for task in plan.tasks() {
        let mut reasons: Vec<(&str, String)> = task.notes.iter().map(|n| ("option not modeled", n.clone())).collect();
        match &task.call {
            Err(why) => reasons.push(("not run", format!("{why}; it is not run"))),
            Ok(_) if sidekiq => reasons.push((
                "not run",
                "under queue_adapter :sidekiq no Solid Queue scheduler runs, so it is not run in process".to_string(),
            )),
            Ok(_) if !drains => reasons.push((
                "not run",
                "no server drains this target's job queue, so it is not run (the Ruby-family lanes run it)".to_string(),
            )),
            Ok(_) => {}
        }
        for (reason, why) in reasons {
            if seen.insert((task.key.clone(), why.clone())) {
                out.push(warn(key_span(&task.key), reason, format!("recurring_tasks: recurring task `{}`: {why}", task.key)));
            }
        }
    }
    out
}
