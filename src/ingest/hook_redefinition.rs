//! Which definition stands when a concern's `included do` and its includer both define a name. Ruby runs the block where
//! the `include` is written, so the last of the two in the class body replaces the other (#1828).

use ruby_prism::Node;

use crate::dialect::{LibraryClass, MethodDef, MethodReceiver, MethodVisibility, Model, ModelBodyItem};
use crate::expr::{Expr, ExprNode, Literal};
use crate::ident::{ClassId, Symbol};
use crate::span::Span;

use super::util::{constant_id_str, find_all_classes_with_scope, flatten_statements, node_span, symbol_or_string_value};

/// What a class body's statement does to the instance methods it names.
enum Effect {
    Defines(Symbol),
    Alias { to: Symbol, from: Symbol },
    Marks(MethodVisibility, Vec<Symbol>),
}

/// The statements of the class body an `include` at `at` is written in, in source order.
pub(super) struct OwnBody {
    at: Span,
    effects: Vec<(Span, Effect)>,
}

impl OwnBody {
    pub(super) fn around(at: Span) -> Self {
        // A copy of the text: reading a span's file borrows the registry again.
        let source = super::sources::path_of(at.file).and_then(|path| Some((super::sources::with_text(&path, str::to_string)?, path)));
        let effects = source.map(|(text, path)| {
            let parsed = super::prism::parse_silent(text.as_bytes());
            let holds = |class: &ruby_prism::ClassNode<'_>| {
                let span = node_span(&class.as_node(), &path);
                span.start <= at.start && at.end <= span.end
            };
            let innermost = find_all_classes_with_scope(&parsed.node())
                .into_iter()
                .map(|(_, class)| class)
                .filter(holds)
                .min_by_key(|class| node_span(&class.as_node(), &path).end);
            innermost.and_then(|class| class.body()).map(|body| effects(&flatten_statements(body), &path)).unwrap_or_default()
        });
        let effects = effects.unwrap_or_default();
        OwnBody { at, effects }
    }

    /// Whether the body defines `name` above the `include`, and whether it does below it.
    pub(super) fn defines(&self, name: &Symbol) -> (bool, bool) {
        let at = |after: bool| {
            self.effects.iter().any(|(span, effect)| {
                (span.start > self.at.start) == after
                    && match effect {
                        Effect::Defines(defined) => defined == name,
                        Effect::Alias { to, .. } => to == name,
                        Effect::Marks(..) => false,
                    }
            })
        };
        (at(false), at(true))
    }

    /// The copies the aliases below the `include` make of `def`, which its hook defined, each with the alias's span; and
    /// the visibility a marker below it gives `def`.
    pub(super) fn copies_below(&self, def: &mut MethodDef) -> Vec<(Span, MethodDef)> {
        // (name, its copy's place in `copies`; `None` is `def` itself)
        let mut bound: Vec<(Symbol, Option<usize>)> = vec![(def.name.clone(), None)];
        let mut copies: Vec<(Span, MethodDef)> = Vec::new();
        for (span, effect) in self.effects.iter().filter(|(span, _)| span.start > self.at.start) {
            match effect {
                Effect::Defines(name) => bound.retain(|(n, _)| n != name),
                Effect::Alias { to, from } => {
                    let source = bound.iter().find(|(n, _)| n == from).map(|(_, at)| at.map_or_else(|| def.clone(), |at| copies[at].1.clone()));
                    bound.retain(|(n, _)| n != to);
                    if let Some(source) = source {
                        let mut copy = super::library_class::copy_aliased_method(&source, to.as_str());
                        copy.name_span = *span;
                        bound.push((to.clone(), Some(copies.len())));
                        copies.push((*span, copy));
                    }
                }
                Effect::Marks(visibility, names) => {
                    for (_, at) in bound.iter().filter(|(n, _)| names.contains(n)) {
                        match at {
                            Some(at) => copies[*at].1.visibility = *visibility,
                            None => def.visibility = *visibility,
                        }
                    }
                }
            }
        }
        if super::app::calls_super(&def.body) {
            for (span, copy) in copies.drain(..) {
                super::prism::push(crate::diagnostic::Diagnostic::unsupported(
                    span,
                    None,
                    "alias",
                    format!("`{}` is an alias of the `{}` an included block defines, whose `super` the copy would look up as `{}`", copy.name.as_str(), def.name.as_str(), copy.name.as_str()),
                ));
            }
        }
        copies
    }
}

fn effects(statements: &[Node<'_>], file: &str) -> Vec<(Span, Effect)> {
    let mut out = Vec::new();
    for stmt in statements {
        let span = node_span(stmt, file);
        if let Some(alias) = stmt.as_alias_method_node() {
            let name = |node: &Node<'_>| super::library_class::alias_keyword_name(node).map(|n| Symbol::from(n.as_str()));
            if let (Some(to), Some(from)) = (name(&alias.new_name()), name(&alias.old_name())) {
                out.push((span, Effect::Alias { to, from }));
            }
            continue;
        }
        if let Some(call) = stmt.as_call_node().filter(|call| call.receiver().is_none()) {
            let names: Vec<Symbol> = call
                .arguments()
                .map(|args| args.arguments().iter().filter_map(|arg| symbol_or_string_value(&arg)).map(|n| Symbol::from(n.as_str())).collect())
                .unwrap_or_default();
            let marked = match constant_id_str(&call.name()) {
                "alias_method" => {
                    if let [to, from] = names.as_slice() {
                        out.push((span, Effect::Alias { to: to.clone(), from: from.clone() }));
                    }
                    continue;
                }
                "public" => Some(MethodVisibility::Public),
                "protected" => Some(MethodVisibility::Protected),
                "private" => Some(MethodVisibility::Private),
                _ => None,
            };
            if let Some(visibility) = marked.filter(|_| !names.is_empty()) {
                out.push((span, Effect::Marks(visibility, names)));
                continue;
            }
        }
        let defined = super::library_class::hook_statement_definers(std::slice::from_ref(stmt), file);
        out.extend(defined.into_iter().filter_map(|(name, span)| Some((span, Effect::Defines(name?)))));
    }
    out
}

/// Whether `module`, outside its `included do`, defines the instance method `name`.
pub(super) fn module_defines(classes: &[LibraryClass], module: &ClassId, name: &Symbol) -> bool {
    classes.iter().filter(|c| c.is_module && c.name == *module).any(|c| {
        c.methods
            .iter()
            .any(|m| m.receiver == MethodReceiver::Instance && m.name == *name && !super::library_concern_items::in_included_hook(c, m))
    })
}

/// Read `def`'s constants where `module` writes it, not on the class that takes the copy.
pub(super) fn qualify(def: &mut MethodDef, classes: &[LibraryClass], module: &ClassId) {
    let consts: crate::det::HashSet<Symbol> =
        classes.iter().filter(|c| c.name == *module).flat_map(|c| c.constants.iter().map(|(name, _)| name.clone())).collect();
    super::app::qualify_lexical_consts(&mut def.body, module, &consts);
    for default in def.params.iter_mut().filter_map(|p| p.default.as_mut()) {
        super::app::qualify_lexical_consts(default, module, &consts);
    }
}

/// A def an `included do` block put into a model's body, and the `include` that ran the block.
pub(super) struct HookDef {
    pub name: Symbol,
    pub name_span: Span,
    pub at: Span,
}

/// Keep the last definition in `model`'s body of each name a hook defines there, the one Ruby leaves.
pub(super) fn settle_model(model: &mut Model, hooks: &[HookDef], classes: &[LibraryClass], schema: &crate::schema::Schema) {
    let mut names: Vec<&Symbol> = Vec::new();
    for hook in hooks {
        if !names.contains(&&hook.name) {
            names.push(&hook.name);
        }
    }
    for name in names {
        let method = |item: &ModelBodyItem| match item {
            ModelBodyItem::Method { method, .. } if method.receiver == MethodReceiver::Instance && method.name == *name && !method.name_span.is_synthetic() => Some(method.clone()),
            _ => None,
        };
        let accessor = |item: &ModelBodyItem| matches!(item, ModelBodyItem::Unknown { expr, .. } if super::app::attr_names(expr).contains(name));
        let definers: Vec<usize> = (0..model.body.len()).filter(|&at| method(&model.body[at]).is_some() || accessor(&model.body[at])).collect();
        let Some((&last, replaced)) = definers.split_last() else { continue };
        if replaced.is_empty() {
            continue;
        }
        let mut dropped: Vec<usize> = Vec::new();
        let mut dropped_bodies: Vec<Span> = Vec::new();
        for (k, &at) in replaced.iter().enumerate() {
            let Some(def) = method(&model.body[at]) else { continue };
            dropped.push(at);
            dropped_bodies.push(def.body.span);
            if super::app::calls_super(&def.body) {
                continue;
            }
            // The alias took the def that is dropped, so it becomes that def under its own name.
            for item in &mut model.body[at..definers[k + 1]] {
                if let ModelBodyItem::Alias { new, old, span, .. } = item
                    && old == name
                {
                    let mut copy = super::library_class::copy_aliased_method(&def, new.as_str());
                    copy.name_span = *span;
                    *item = ModelBodyItem::Method { method: copy, leading_comments: Vec::new(), leading_blank_line: true };
                }
            }
        }
        let hook = method(&model.body[last]).and_then(|def| hooks.iter().find(|h| h.name == *name && h.name_span == def.name_span).map(|h| (def, h.at)));
        if let Some((mut def, at)) = hook {
            let copies = OwnBody::around(at).copies_below(&mut def);
            let module = classes.iter().filter(|c| c.is_module).find(|c| c.methods.iter().any(|m| m.name == *name && m.name_span == def.name_span));
            let read_from_module = |mut def: MethodDef| {
                if let Some(module) = module {
                    qualify(&mut def, classes, &module.name);
                }
                def
            };
            for item in &mut model.body[last..] {
                let ModelBodyItem::Method { method, .. } = item else { continue };
                if method.receiver != MethodReceiver::Instance {
                    continue;
                }
                if method.name == *name {
                    *method = read_from_module(def.clone());
                } else if let Some((_, copy)) = copies.iter().find(|(_, copy)| copy.name == method.name && dropped_bodies.contains(&method.body.span)) {
                    *method = read_from_module(copy.clone());
                }
            }
            // The module carries the same def: a copy here would call it again with `super`.
            if super::app::calls_super(&def.body)
                && !dropped.is_empty()
                && !generates_accessor(model, schema, name)
                && module.is_some_and(|module| !module_defines(classes, &module.name, name))
            {
                dropped.push(last);
            }
        }
        // A reader below them stands as a def of the class: its generated one is an ancestor the concern is ahead of.
        let reader = accessor(&model.body[last]) && !dropped.is_empty();
        if reader {
            let attribute = Symbol::from(name.as_str().trim_end_matches('='));
            let synth = if attribute == *name { super::library_class::synth_attr_reader } else { super::library_class::synth_attr_writer };
            let mut method = synth(&model.name, &attribute, MethodReceiver::Instance);
            method.kind = crate::dialect::AccessorKind::Method;
            if let ModelBodyItem::Unknown { expr, .. } = &model.body[last] {
                method.name_span = expr.span;
            }
            model.body.insert(last + 1, ModelBodyItem::Method { method, leading_comments: Vec::new(), leading_blank_line: true });
        }
        let mut at = 0;
        model.body.retain(|_| {
            at += 1;
            !dropped.contains(&(at - 1))
        });
    }
}

/// Whether the model's own class has a generated method of the name, which a def's `super` reaches.
pub(super) fn generates_accessor(model: &Model, schema: &crate::schema::Schema, name: &Symbol) -> bool {
    let attribute = name.as_str().trim_end_matches('=');
    let declared = |expr: &Expr| {
        matches!(&*expr.node, ExprNode::Send { recv: None, method, args, .. }
            if method.as_str() == "attribute"
                && matches!(args.first().map(|a| &*a.node), Some(ExprNode::Lit { value: Literal::Sym { value } }) if value.as_str() == attribute))
    };
    schema.tables.get(&model.table.0).is_some_and(|table| table.columns.iter().any(|c| c.name.as_str() == attribute))
        || model.associations().any(|a| a.name().as_str() == attribute)
        || model.body.iter().any(|item| matches!(item, ModelBodyItem::Unknown { expr, .. } if declared(expr)))
}
