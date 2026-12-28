//! Not methods of the runtime's `SolidQueue`: naming RecurringTask there would bring the model, and fugit, into every app on solid_queue.

use std::path::Path;

use crate::app::App;
use crate::dialect::MethodReceiver;
use crate::expr::{Expr, ExprNode};
use crate::ident::Symbol;
use crate::vfs::Vfs;

const CALLS: &[(&str, &str)] =
    &[("schedule_recurring_task", "create_dynamic_task"), ("unschedule_recurring_task", "delete_dynamic_task")];

pub(super) fn named_in(text: &[u8]) -> bool {
    CALLS.iter().any(|(call, _)| {
        let named = format!("SolidQueue.{call}");
        text.windows(named.len()).any(|w| w == named.as_bytes())
    })
}

pub(super) fn expand<V: Vfs + ?Sized>(app: &mut App, vfs: &V, dir: &Path) {
    let Some(task) = app.models.iter().find(|m| m.name.0.as_str() == "SolidQueue::RecurringTask") else { return };
    // Not on a solid_queue before 1.4.0, which has neither, nor over a method the app itself gives the module.
    let calls: Vec<(&str, &str)> = CALLS
        .iter()
        .filter(|(call, sent)| {
            task.methods().any(|m| m.receiver == MethodReceiver::Class && m.name.as_str() == *sent)
                && !app.library_classes.iter().any(|lc| {
                    lc.name.0.as_str() == "SolidQueue" && lc.methods().any(|m| m.name.as_str() == *call)
                })
        })
        .copied()
        .collect();
    // A bare `SolidQueue` inside a namespace with one of its own may be that one.
    let shadowed = app
        .library_classes
        .iter()
        .map(|lc| lc.name.0.as_str())
        .chain(app.models.iter().map(|m| m.name.0.as_str()))
        .any(|name| name.contains("::SolidQueue::") || name.ends_with("::SolidQueue"));
    let mut scheduled: Vec<crate::span::Span> = Vec::new();
    let mut visit = |body: &mut Expr| rewrite(body, &calls, shadowed, &mut scheduled);
    crate::lower::for_each_hook_body(app, &mut visit);
    for tm in app.test_modules.iter_mut() {
        let bodies = tm.tests.iter_mut().map(|t| &mut t.body).chain(tm.setup.iter_mut()).chain(tm.helpers.iter_mut().map(|h| &mut h.body));
        bodies.for_each(&mut visit);
    }
    if polls_for_tasks(vfs, dir) {
        for span in scheduled {
            super::prism::push(crate::lower::residue_diagnostic(
                "recurring_tasks",
                "recurring-task",
                span,
                "not run",
                "recurring_tasks: the task is stored, but no solid_queue scheduler runs in the emitted app, so its job is not enqueued on its schedule".to_string(),
            ));
        }
    }
}

fn rewrite(e: &mut Expr, calls: &[(&str, &str)], shadowed: bool, scheduled: &mut Vec<crate::span::Span>) {
    if let ExprNode::Send { recv: Some(recv), method, .. } = &mut *e.node
        && let ExprNode::Const { path } = &mut *recv.node
    {
        let rooted = path.first().is_some_and(|p| p.as_str().is_empty());
        let names: Vec<&str> = path.iter().map(|p| p.as_str()).filter(|p| !p.is_empty()).collect();
        if names == ["SolidQueue"]
            && (rooted || !shadowed)
            && let Some((call, sent)) = calls.iter().find(|(call, _)| method.as_str() == *call)
        {
            *method = Symbol::from(*sent);
            path.push(Symbol::from("RecurringTask"));
            // Not resolved from the source at its span, which names the module.
            recv.decisions |= crate::expr::GENERATED_CONST_REF;
            if *call == "schedule_recurring_task" {
                scheduled.push(e.span);
            }
        }
    }
    e.node.for_each_child_mut(&mut |c| rewrite(c, calls, shadowed, scheduled));
}

// Not only a literal true: ERB may answer one.
fn polls_for_tasks<V: Vfs + ?Sized>(vfs: &V, dir: &Path) -> bool {
    let Ok(source) = vfs.read(&dir.join("config").join("queue.yml")) else { return false };
    String::from_utf8_lossy(&source).lines().any(|line| {
        // Not only at the line's start: `scheduler: { dynamic_tasks_enabled: true }`.
        line.split('#').next().unwrap_or_default().split_once("dynamic_tasks_enabled:").is_some_and(|(_, value)| {
            !matches!(value.split([',', '}']).next().unwrap_or_default().trim(), "" | "false" | "no" | "off")
        })
    })
}
