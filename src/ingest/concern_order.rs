//! The concerns a concern includes, included by its includer first, for the Ruby family (#2278).
//!
//! `ActiveSupport::Concern` records them and hands them to the includer. The runtime's concern is a plain module, since
//! Spinel has no `append_features`, so `include Both` after `include B` left `B` ahead of the `A` that `Both` names
//! before it. An `include` of one already there does nothing, so writing Rails' order out leaves the rest as it was.
//! `include A, B` is written as a line per module too, and Ruby takes `B` first.
//! Written only where two of the modules define one method and the order picks another definition.

use std::collections::{BTreeMap, BTreeSet};

use super::app::ModuleOrder;
use super::module_methods::{Modules, lookup_chain, modules_above, modules_of, named};
use crate::App;
use crate::det::HashSet;
use crate::dialect::{LibraryClass, ModelBodyItem};
use crate::expr::{Expr, ExprNode};
use crate::ident::{ClassId, Symbol};

pub(crate) fn write_out(app: &mut App) {
    if !app.library_classes.iter().any(|c| c.is_module) {
        return;
    }
    let several = names_several(app);
    if !several && !app.library_classes.iter().any(|c| c.is_module && !c.includes.is_empty()) {
        return;
    }
    let (modules, mut order) = modules_of(app);
    if !several && !order.defers() {
        return;
    }
    let mut openings: BTreeMap<ClassId, usize> = BTreeMap::new();
    for class in &app.library_classes {
        *openings.entry(class.name.clone()).or_default() += 1;
    }
    if several {
        let (ruby, emitted) = (order.undeferred(), order.emitted());
        // One opening's includes are not the class's order, but `include A, B` is
        for class in app.library_classes.iter_mut().filter(|c| c.is_module || openings[&c.name] > 1) {
            let statements = super::app::include_statements(class);
            if statements.iter().any(|group| group.len() > 1) && picks_another(&chain_of(&statements, &ruby, &modules), &chain_of(&statements, &emitted, &modules), &modules) {
                write_statements(class, |module, out| out.push(module.clone()));
            }
        }
        order = modules_of(app).1;
    }
    let (emitted, together) = (order.emitted(), order.undeferred());
    let above: Vec<[HashSet<ClassId>; 2]> = app.models.iter().map(|m| [&order, &emitted].map(|o| modules_above(app, m, &modules, o))).collect();
    for (model, [rails, ruby]) in app.models.iter_mut().zip(above) {
        let chain = |order: &ModuleOrder, above| lookup_chain(&model.name, &model.body, &modules, order, above);
        if !picks_another(&chain(&order, &rails), &chain(&emitted, &ruby), &modules) {
            continue;
        }
        let owner = model.name.clone();
        model.body = std::mem::take(&mut model.body).into_iter().flat_map(|item| spelled_out(item, &owner, &modules, &order)).collect();
    }
    for class in app.library_classes.iter_mut().filter(|c| !c.is_module && !c.includes.is_empty() && openings[&c.name] == 1) {
        let statements = super::app::include_statements(class);
        // A `Data.define` block is written with its statements as they are
        let factory = matches!(class.origin, Some(crate::dialect::LibraryClassOrigin::DataFactory { .. }));
        let written = if factory { &together } else { &emitted };
        if picks_another(&chain_of(&statements, &order, &modules), &chain_of(&statements, written, &modules), &modules) {
            write_statements(class, |module, out| order.with_dependencies(module, out));
        }
    }
}

/// Whether some `include` names more than one module.
fn names_several(app: &App) -> bool {
    let includes_several = |item: &ModelBodyItem| {
        matches!(item, ModelBodyItem::Unknown { expr, .. }
            if matches!(&*expr.node, ExprNode::Send { recv: None, method, args, block: None, .. } if args.len() > 1 && method.as_str() == "include"))
    };
    app.library_classes.iter().any(|c| c.includes.len() > 1 && super::app::include_statements(c).iter().any(|group| group.len() > 1))
        || app.models.iter().any(|m| m.body.iter().any(includes_several))
}

fn chain_of(statements: &[Vec<ClassId>], order: &ModuleOrder, modules: &Modules) -> Vec<ClassId> {
    let mut chain = order.chain(statements, &HashSet::default());
    chain.retain(|id| modules.contains_key(id));
    chain
}

/// Each module `class` includes as a statement of its own, in the order Ruby takes them, behind what `ahead` adds.
fn write_statements(class: &mut LibraryClass, ahead: impl Fn(&ClassId, &mut Vec<ClassId>)) {
    let mut includes = Vec::new();
    let mut spans = Vec::new();
    for (group, span) in super::app::include_statements(class).iter().zip(statement_spans(class)) {
        for module in group.iter().rev() {
            ahead(module, &mut includes);
            // A module written twice runs its `included` hook twice
            if includes.last() != Some(module) {
                includes.push(module.clone());
            }
            spans.resize(includes.len(), span);
        }
    }
    class.include_statements = (0..includes.len() as u32).collect();
    class.includes = includes;
    class.include_spans = spans;
}

/// The span of each of `include_statements`' groups.
fn statement_spans(class: &LibraryClass) -> Vec<crate::span::Span> {
    let mut at = 0;
    super::app::include_statements(class)
        .iter()
        .map(|group| {
            let span = class.include_spans.get(at).copied().unwrap_or_else(crate::span::Span::synthetic);
            at += group.len();
            span
        })
        .collect()
}

/// Whether some method's definitions stand in another order in one chain than in the other.
fn picks_another(rails: &[ClassId], ruby: &[ClassId], modules: &Modules) -> bool {
    if rails == ruby {
        return false;
    }
    let names: BTreeSet<&Symbol> = rails.iter().flat_map(|id| modules[id].method_names()).collect();
    names.into_iter().any(|name| {
        let definers = |chain: &[ClassId]| chain.iter().filter(|id| modules[*id].method_names().any(|n| n == name)).cloned().collect::<Vec<_>>();
        definers(rails) != definers(ruby)
    })
}

/// `include X, Both` as one statement per module, last first as Ruby takes them, each after the concerns it defers.
fn spelled_out(item: ModelBodyItem, owner: &ClassId, modules: &Modules, order: &ModuleOrder) -> Vec<ModelBodyItem> {
    let args: Vec<Expr> = match &item {
        ModelBodyItem::Unknown { expr, .. } => match &*expr.node {
            ExprNode::Send { recv: None, method, args, block: None, .. } if method.as_str() == "include" => args.clone(),
            _ => return vec![item],
        },
        _ => return vec![item],
    };
    // Not split where an argument is computed: Ruby runs them left to right before it includes any
    if args.iter().any(|arg| !matches!(&*arg.node, ExprNode::Const { .. })) {
        return vec![item];
    }
    let including = |arg: Expr| {
        let mut one = item.clone();
        if let ModelBodyItem::Unknown { expr, .. } = &mut one
            && let ExprNode::Send { args, .. } = &mut *expr.node
        {
            *args = vec![arg];
        }
        one
    };
    let mut out = Vec::new();
    for arg in args.into_iter().rev() {
        let mut ahead = Vec::new();
        if let Some(id) = named(owner, &arg, |id| modules.contains_key(id)) {
            order.with_dependencies(&id, &mut ahead);
            ahead.retain(|dependency| *dependency != id);
        }
        let rooted = |id: ClassId| {
            let path = std::iter::once(Symbol::from("")).chain(id.0.as_str().split("::").map(Symbol::from)).collect();
            Expr::new(arg.span, ExprNode::Const { path })
        };
        out.extend(ahead.into_iter().map(rooted).map(including));
        out.push(including(arg));
    }
    out
}
