//! A retained hook runs on the class at inclusion or inheritance time. A
//! declaration left in it needs a method on that class at that point.

use crate::App;
use crate::analyze::{ConstResolver, SourceMethodIndex};
use crate::build_target::BuildTarget;
use crate::det::{HashMap, HashSet};
use crate::diagnostic::Diagnostic;
use crate::dialect::{MethodDef, MethodReceiver, ModelBodyItem};
use crate::emit::audit::ModelHookRuntime;
use crate::expr::{Expr, ExprNode, LValue};
use crate::ident::{ClassId, Symbol};

pub(crate) fn diagnostics(app: &App, target: Option<BuildTarget>) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    // A later definition, including one in a reopening, replaces the hook.
    let included: HashMap<_, _> = app
        .library_classes
        .iter()
        .filter(|lc| lc.is_module)
        .flat_map(|lc| {
            lc.methods
                .iter()
                .filter(|m| m.receiver == MethodReceiver::Class && m.name.as_str() == "included")
                .map(|m| (&lc.name, m))
        })
        .collect();
    let inherited: HashMap<_, _> = app
        .library_classes
        .iter()
        .filter(|class| !class.is_module)
        .flat_map(|class| class.methods.iter().map(|m| (class.name.0.as_str(), m)))
        .chain(app.models.iter().flat_map(|model| model.methods().map(|m| (model.name.0.as_str(), m))))
        .filter(|(_, m)| m.receiver == MethodReceiver::Class && m.name.as_str() == "inherited")
        .collect();
    if included.is_empty() && inherited.is_empty() {
        return out;
    }

    let resolver = app.const_resolver.for_sources(&app.sources);
    let methods = SourceMethodIndex::new(app);
    let concerns: HashMap<_, _> = app
        .library_classes
        .iter()
        .filter(|lc| lc.is_module && crate::app::extends_active_support_concern(lc))
        .map(|lc| (&lc.name, &lc.includes))
        .collect();
    let parents = app.class_parents();
    let mut extended_by = HashMap::<&str, Vec<ClassId>>::default();
    for model in &app.models {
        for item in &model.body {
            if let ModelBodyItem::Unknown { expr, .. } = item {
                record_extend(expr, &resolver, extended_by.entry(model.name.0.as_str()).or_default());
            }
        }
    }
    // A library class between a model and its base replays its `extend` too.
    for class in app.library_classes.iter().filter(|class| !class.is_module) {
        for expr in &class.unknown_calls {
            record_extend(expr, &resolver, extended_by.entry(class.name.0.as_str()).or_default());
        }
    }
    let mut check =
        |hook: &MethodDef, model: &ClassId, answers: &dyn Fn(&str) -> bool, extensions: &mut Vec<ClassId>| {
            let Some(param) = hook.params.first().filter(|p| !p.keyword && !p.rest && !p.forwarding) else { return };
            let mut binding = Binding { on_model: true, extended: std::mem::take(extensions) };
            Hook { param: &param.name, model, methods: &methods, resolver: &resolver, answers, target, out: &mut out }
                .body(&hook.body, &mut binding, false);
            *extensions = binding.extended;
        };
    for model in &app.models {
        let parent = model.parent.as_ref();
        let parent_answers = |name: &str| parent.is_some_and(|p| methods.class_method(p, name));
        let mut extensions = crate::app::class_ancestors(&parents, model.name.0.as_str())
            .filter_map(|p| extended_by.get(p))
            .flatten()
            .cloned()
            .collect();
        // Ruby calls inherited before executing any of the subclass body.
        if parent.is_some() && !inherited.is_empty()
            && let Some(hook) = crate::app::class_ancestors(&parents, model.name.0.as_str()).find_map(|p| inherited.get(p))
        {
            check(hook, &model.name, &parent_answers, &mut extensions);
        }
        if included.is_empty() {
            continue;
        }

        let spliced = app.concern_spliced_class_methods.get(&model.name);
        let mut defined = HashSet::default();
        for item in &model.body {
            if let ModelBodyItem::Method { method, .. } = item
                && method.receiver == MethodReceiver::Class
                && !spliced.is_some_and(|names| names.contains_key(&method.name))
            {
                defined.insert(method.name.as_str());
            }
            let ModelBodyItem::Unknown { expr, .. } = item else { continue };
            record_extend(expr, &resolver, &mut extensions);
            let ExprNode::Send { recv: None, method, args, block: None, .. } = &*expr.node else { continue };
            if method.as_str() != "include" {
                continue;
            }

            let mut pending: Vec<_> = args.iter().filter_map(|a| namespace(a, &resolver)).map(|m| (m, false)).collect();
            let mut seen = HashSet::default();
            while let Some((module, run_hook)) = pending.pop() {
                if run_hook {
                    // The splice copies the module's ClassMethods onto the model and
                    // drops the hook's `base.extend ClassMethods`, so the rest of
                    // the hook, and the model body after this include, can call them.
                    if let Some(names) = spliced {
                        defined
                            .extend(names.iter().filter(|(_, owner)| *owner == module).map(|(name, _)| name.as_str()));
                    }
                    if let Some(hook) = included.get(module) {
                        let answers = |name: &str| defined.contains(name) || parent_answers(name);
                        check(hook, &model.name, &answers, &mut extensions);
                    }
                } else if seen.insert(module) {
                    pending.push((module, true));
                    // Concern includes its deferred dependencies on the model first.
                    // A plain module's included hook already ran on the wrapper.
                    if let Some(deps) = concerns.get(module) {
                        pending.extend(deps.iter().rev().filter(|dep| concerns.contains_key(dep)).map(|d| (d, false)));
                    }
                }
            }
        }
    }
    let mut seen = HashSet::default();
    out.retain(|d| d.span.is_synthetic() || seen.insert(d.span));
    out
}

fn namespace<'a>(expr: &Expr, resolver: &'a ConstResolver) -> Option<&'a ClassId> {
    let ExprNode::Const { path } = &*expr.node else {
        return None;
    };
    resolver.namespace(expr.span, path)
}

/// A `return`, a sequence that reaches one, or an `if` whose branches both do.
fn always_returns(expr: &Expr) -> bool {
    match &*expr.node {
        ExprNode::Return { .. } => true,
        ExprNode::Seq { exprs } => exprs.iter().any(always_returns),
        ExprNode::If { then_branch, else_branch, .. } => always_returns(then_branch) && always_returns(else_branch),
        _ => false,
    }
}

/// Only an extend that the model lowering replays can supply a hook method.
fn record_extend(expr: &Expr, resolver: &ConstResolver, modules: &mut Vec<ClassId>) {
    if expr.decisions & crate::expr::REPLAYED_CLASS_BODY != 0
        && let ExprNode::Send { recv, method, args, block: None, .. } = &*expr.node
        && recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef))
        && method.as_str() == "extend"
    {
        modules.extend(args.iter().filter_map(|arg| namespace(arg, resolver).cloned()));
    }
}

#[derive(Clone)]
struct Binding {
    on_model: bool,
    extended: Vec<ClassId>,
}

struct Hook<'a> {
    param: &'a Symbol,
    model: &'a ClassId,
    methods: &'a SourceMethodIndex<'a>,
    resolver: &'a ConstResolver,
    answers: &'a dyn Fn(&str) -> bool,
    target: Option<BuildTarget>,
    out: &'a mut Vec<Diagnostic>,
}

impl Hook<'_> {
    fn body(&mut self, expr: &Expr, binding: &mut Binding, value_used: bool) {
        match &*expr.node {
            ExprNode::Seq { exprs } => {
                for stmt in exprs {
                    self.body(stmt, binding, value_used);
                    // Ruby never runs the statements after one that always returns.
                    if always_returns(stmt) {
                        break;
                    }
                }
            }
            ExprNode::If { cond, then_branch, else_branch } => {
                self.body(cond, binding, true);
                let mut other = binding.clone();
                self.body(then_branch, binding, value_used);
                self.body(else_branch, &mut other, value_used);
                binding.on_model |= other.on_model;
                binding.extended.retain(|m| other.extended.contains(m));
            }
            ExprNode::Assign { target: LValue::Var { name, .. }, value } if name == self.param => {
                self.body(value, binding, true);
                // A constant with a different identity can no longer be the model.
                // An unknown value may still be it.
                binding.on_model = match &*value.node {
                    ExprNode::Var { name, .. } if name == self.param => binding.on_model,
                    ExprNode::SelfRef | ExprNode::Lit { .. } | ExprNode::Array { .. } | ExprNode::Hash { .. } => false,
                    _ => namespace(value, self.resolver).is_none_or(|id| id == self.model),
                };
            }
            ExprNode::Lambda { params, rest_param, extra_params, block_param, body, .. } => {
                if !params.contains(self.param)
                    && rest_param.as_ref() != Some(self.param)
                    && block_param.as_ref() != Some(self.param)
                    && !extra_params.iter().any(|p| &p.name == self.param)
                {
                    let mut block = binding.clone();
                    self.body(body, &mut block, false);
                    binding.on_model |= block.on_model;
                }
            }
            ExprNode::Send { recv, method, args, block, .. }
                if binding.on_model
                    && recv
                        .as_ref()
                        .is_some_and(|r| matches!(&*r.node, ExprNode::Var { name, .. } if name == self.param)) =>
            {
                for arg in args {
                    self.body(arg, binding, true);
                }
                if method.as_str() == "extend" {
                    binding.extended.extend(args.iter().filter_map(|a| namespace(a, self.resolver).cloned()));
                } else if !(value_used && args.is_empty() && block.is_none() && method.as_str().ends_with('?'))
                    && !crate::emit::audit::CLASS_METHODS.contains(&method.as_str())
                    && crate::catalog::lookup(method.as_str(), crate::catalog::ReceiverContext::Class).is_none()
                    && !(self.answers)(method.as_str())
                    && !binding.extended.iter().any(|m| self.methods.instance_method(m, method.as_str()))
                {
                    // Shared analysis reports a declaration absent everywhere. The
                    // selected target reports one supplied only by the Ruby overlay.
                    let provider = crate::emit::audit::model_hook_runtime(method.as_str());
                    if matches!((provider, self.target), (None, None) | (Some(ModelHookRuntime::RubyOverlay), Some(_)))
                    {
                        self.out.push(Diagnostic::unsupported(
                            expr.span, self.target.map(|t| t.as_str().into()), method.as_str(),
                            format!("the model hook calls `{}.{method}` on `{}`, where this declaration has no implementation",
                                self.param, self.model.0)));
                    }
                }
                if let Some(block) = block {
                    self.body(block, binding, false);
                }
            }
            _ => expr.node.for_each_child(&mut |child| {
                let mut branch = binding.clone();
                self.body(child, &mut branch, true);
                binding.on_model |= branch.on_model;
            }),
        }
    }
}
