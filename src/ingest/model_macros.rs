//! Specialize concern class-method macros that define instance methods
//! from interned literal names (Symbol or String) via `define_method`,
//! or from a statically interpolatable `class_eval` string/heredoc.
//!
//! A `class_methods do` / `module ClassMethods` macro with literal
//! arguments is partial-evaluated at the call site: bound names
//! substitute into parameterless `define_method` bodies, `send(:name)`
//! / `send("name")` / `__send__` with a literal first argument collapse
//! to a direct call, and named visibility applies to those definitions.
//! Dynamic `class_eval`, non-literal `define_method`, and `send` with a
//! computed name stay unexpanded. This is not a Ruby evaluator: mutable
//! captures, block parameters, nested blocks, control flow, side
//! effects outside the definitions and redefinitions stay unexpanded.

use crate::det::{HashMap, HashSet};

use crate::App;
use crate::dialect::{MethodDef, MethodReceiver, MethodVisibility, ModelBodyItem};
use crate::expr::{Expr, ExprNode, Literal};
use crate::ident::{ClassId, Symbol};
use crate::span::SourceFile;

use crate::ingest::prism_api::PrismLocation;
mod class_eval;

pub(crate) fn expand_model_macros(
    app: &mut App,
    sources: &[SourceFile],
) -> super::IngestResult<()> {
    if app.concern_spliced_class_methods.is_empty()
        && app.load_hook_class_macros.is_empty()
        && app.load_hook_extended_macros.is_empty()
    {
        return Ok(());
    }
    let mut params_specs =
        crate::lower::controller_to_library::params::collect_specs(&app.controllers);
    let app_names: HashSet<String> = app
        .library_classes
        .iter()
        .map(|c| c.name.0.as_str().to_string())
        .chain(app.models.iter().map(|m| m.name.0.as_str().to_string()))
        .collect();
    let mut shadowed_consts: HashSet<String> = app_names.clone();
    for c in &app.library_classes {
        shadowed_consts.extend(c.constants_by_full_name().map(|(name, _)| name));
    }
    for m in &app.models {
        for item in &m.body {
            if let ModelBodyItem::Unknown { expr, .. } = item
                && let ExprNode::Assign { target: crate::expr::LValue::Const { path }, .. } = &*expr.node
                && let [name] = path.as_slice()
            {
                shadowed_consts.insert(format!("{}::{}", m.name.0, name));
            }
        }
    }
    params_specs.mark_file_fields(&app.models);
    // Index once. Do not clone these defs onto every model, and do not
    // pretend the hook mixin was `include`d — availability is an
    // explicit load-hook origin check below.
    let hook_sources = app
        .load_hook_class_macros
        .iter()
        .map(|id| (id, MethodReceiver::Class))
        .chain(app.load_hook_extended_macros.iter().map(|id| (id, MethodReceiver::Instance)));
    let mut hook_macros: HashMap<Symbol, (ClassId, MethodDef)> = HashMap::default();
    let mut hook_providers: HashMap<Symbol, usize> = HashMap::default();
    for (id, receiver) in hook_sources {
        let Some(class) = app.library_classes.iter().find(|c| &c.name == id) else {
            if receiver == MethodReceiver::Instance {
                super::survey::record(&super::IngestError::Unsupported {
                    file: id.to_string(),
                    message: format!(
                        "`ActiveSupport.on_load(:active_record)` extends `{id}`, which is not ingested: the macros it gives every model are unknown"
                    ),
                });
            }
            continue;
        };
        for m in class.methods().filter(|m| m.receiver == receiver) {
            *hook_providers.entry(m.name.clone()).or_default() += 1;
            if has_definition(&m.body) {
                hook_macros.entry(m.name.clone()).or_insert_with(|| (id.clone(), m.clone()));
            }
        }
    }
    let hook_origins: HashSet<ClassId> = app
        .load_hook_class_macros
        .iter()
        .chain(&app.load_hook_extended_macros)
        .cloned()
        .collect();
    for model_index in 0..app.models.len() {
        let model = &app.models[model_index];
        let origins = app
            .concern_spliced_class_methods
            .get(&model.name)
            .cloned()
            .unwrap_or_default();
        let macros: HashMap<_, _> = model
            .methods()
            .filter(|m| {
                m.receiver == MethodReceiver::Class
                    && origins.contains_key(&m.name)
                    && has_definition(&m.body)
            })
            .map(|m| (m.name.clone(), m.clone()))
            .collect();
        if macros.is_empty() && hook_macros.is_empty() {
            continue;
        }
        let mut candidates = Vec::new();
        let mut calls = HashMap::<Symbol, usize>::default();
        let mut included = HashSet::default();
        for (index, item) in model.body.iter().enumerate() {
            let ModelBodyItem::Unknown { expr, .. } = item else {
                continue;
            };
            let mut occurrences = Vec::new();
            macro_calls(expr, &macros, &hook_macros, &mut occurrences);
            for name in &occurrences {
                *calls.entry(name.clone()).or_default() += 1;
            }
            let ExprNode::Send {
                recv,
                method,
                args,
                block,
                ..
            } = &*expr.node
            else {
                candidates.extend(occurrences.into_iter().map(|name| (index, name, None)));
                continue;
            };
            // Root calls are the only admitted placement. Calls nested
            // in conditionals/blocks must still poison partial expansion.
            let root_macro = (macros.contains_key(method) || hook_macros.contains_key(method))
                && recv
                    .as_ref()
                    .is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef));
            if root_macro {
                occurrences.remove(0);
            }
            candidates.extend(occurrences.into_iter().map(|name| (index, name, None)));
            if recv.is_none() && method.as_str() == "include" && block.is_none() {
                for arg in args {
                    if let ExprNode::Const { path } = &*arg.node {
                        include_closure(
                            app,
                            ClassId(Symbol::from(
                                path.iter()
                                    .map(|p| p.as_str())
                                    .collect::<Vec<_>>()
                                    .join("::"),
                            )),
                            &mut included,
                        );
                    }
                }
            }
            // Count opaque self/block invocations too: otherwise a valid
            // first invocation could hide a redefinition in the second.
            if recv
                .as_ref()
                .is_some_and(|r| !matches!(&*r.node, ExprNode::SelfRef))
            {
                continue;
            }
            // Bare `has_markdown :sym` is claimed by
            // `lower::plain_text_attr` as Unknown DSL — same shape as
            // `has_rich_text` — only when the Markdown storage table
            // exists. Skip concern `class_eval` expansion so the
            // leftover `has_one`/`scope` forms do not fail-close the
            // whole expansion into an ingest gap.
            if crate::lower::plain_text_attr::claims_call(method, args)
                && crate::lower::plain_text_attr::record_table_present(&app.schema)
            {
                continue;
            }
            let Some((origin, def)) = macro_provider(method, &macros, &origins, &hook_macros)
            else {
                continue;
            };
            let providers = app
                .library_classes
                .iter()
                .filter(|c| included.contains(&c.name) && !hook_origins.contains(&c.name))
                .flat_map(|c| c.methods())
                .filter(|m| m.receiver == MethodReceiver::Class && &m.name == method)
                .count()
                + hook_providers.get(method).copied().unwrap_or(0);
            let methods = (recv.is_none()
                && block.is_none()
                && (included.contains(origin) || hook_origins.contains(origin))
                && providers == 1
                && [
                    "define_method",
                    "private",
                    "protected",
                    "public",
                    "class_eval",
                ]
                .iter()
                .all(|name| {
                    !crate::lower::scope_chain::app_method(
                        app,
                        &model.name,
                        &Symbol::from(*name),
                        MethodReceiver::Class,
                    )
                })
                && supported_source_signature(def, sources, false, rest_each(def).is_some(), false)
                && supported_source_call(expr, sources))
            .then(|| expand(def, args, sources, &model.name, origin, &ancestors_of(app, &model.name), &app_names, &shadowed_consts))
            .flatten()
            .filter(|expansion| mixins_resolve_alike(app, origin, &expansion.items))
            .map(|mut expansion| {
                mark_mixin_constants(&mut expansion.items);
                expansion
            });
            // A load-hook macro this cannot expand is the partial evaluator's to run or refuse (`class_macros`)
            if methods.is_none() && hook_origins.contains(origin) && !macros.contains_key(method) {
                continue;
            }
            candidates.push((index, method.clone(), methods));
        }
        if candidates.is_empty() {
            continue;
        }
        // Reuse the actual target-neutral synthesis inventory, without
        // typing bodies. A second list of Rails APIs would miss private
        // hooks such as validate and silently lose a generated helper.
        let synthesized = crate::lower::model_to_library::build_methods(
            model,
            &app.models,
            &app.schema,
            &params_specs,
        );
        let mut reserved: HashSet<_> = crate::lower::model_to_library::build_class_info(
            model,
            &synthesized,
            app.schema.tables.get(&model.table.0),
        )
        .instance_methods
        .into_keys()
        .collect();
        reserved.extend(
            synthesized
                .iter()
                .filter(|m| m.receiver == MethodReceiver::Instance)
                .map(|m| m.name.clone()),
        );
        // Reject BOTH declarations of a repeated macro or helper name:
        // the model lowerer currently keeps the first definition, whereas
        // Ruby keeps the last. An invalid second call must not let the
        // first one become a misleading partial expansion either.
        let mut names = HashMap::<Symbol, usize>::default();
        for (_, _, methods) in &candidates {
            let Some(expansion) = methods else { continue };
            for m in &expansion.methods {
                *names.entry(m.name.clone()).or_default() += 1;
            }
        }
        let mut expansions = HashMap::default();
        // An opaque macro could define any of the same names. Do not
        // invent a partial class when one candidate's effects are unknown.
        let opaque = candidates.iter().any(|(_, _, methods)| methods.is_none());
        for (index, name, methods) in candidates {
            let methods = methods.filter(|expansion| {
                // A macro called again defines more methods, kept apart by name below; one that also declares
                // (`has_one`, a scope) stays to a single call.
                !opaque
                    && (calls[&name] == 1 || expansion.items.is_empty())
                    && expansion.methods.iter().all(|m| {
                        names[&m.name] == 1
                            && !reserved.contains(&m.name)
                            && !crate::lower::scope_chain::app_method(
                                app,
                                &model.name,
                                &m.name,
                                MethodReceiver::Instance,
                            )
                    })
            });
            if let Some(methods) = methods {
                expansions.insert(index, methods);
            } else {
                let span = model.body[index].span();
                let file = span
                    .file
                    .0
                    .checked_sub(1)
                    .and_then(|i| sources.get(i as usize))
                    .map(|s| s.path.clone())
                    .unwrap_or_else(|| model.name.to_string());
                super::survey::unwrap_or_record::<()>(Err(super::IngestError::Unsupported {
                    file,
                    message: format!(
                        "model macro `{name}` not expanded: requires distinct parameterless definitions, symbol bindings, named visibility on those definitions, and mixins whose constants name the same module from the caller"
                    ),
                }))?;
            }
        }
        if expansions.is_empty() {
            continue;
        }
        let model = &mut app.models[model_index];
        let mut body = Vec::new();
        for (index, item) in std::mem::take(&mut model.body).into_iter().enumerate() {
            let Some(expansion) = expansions.remove(&index) else {
                body.push(item);
                continue;
            };
            let ModelBodyItem::Unknown {
                mut leading_comments,
                mut leading_blank_line,
                ..
            } = item
            else {
                unreachable!()
            };
            for mut method in expansion.methods {
                method.enclosing_class = Some(model.name.0.clone());
                body.push(ModelBodyItem::Method {
                    method,
                    leading_comments: std::mem::take(&mut leading_comments),
                    leading_blank_line: std::mem::take(&mut leading_blank_line),
                });
            }
            body.extend(expansion.items);
        }
        model.body = body;
    }
    Ok(())
}

fn macro_provider<'a>(
    method: &Symbol,
    macros: &'a HashMap<Symbol, MethodDef>,
    origins: &'a HashMap<Symbol, ClassId>,
    hook_macros: &'a HashMap<Symbol, (ClassId, MethodDef)>,
) -> Option<(&'a ClassId, &'a MethodDef)> {
    if let Some(def) = macros.get(method) {
        return origins.get(method).map(|origin| (origin, def));
    }
    hook_macros.get(method).map(|(id, def)| (id, def))
}

pub(super) fn include_closure(app: &App, id: ClassId, included: &mut HashSet<ClassId>) {
    if !included.insert(id.clone()) {
        return;
    }
    if let Some(class) = app.library_classes.iter().find(|c| c.name == id) {
        for nested in class.includes() {
            include_closure(app, nested.clone(), included);
        }
    }
}

/// Library IR intentionally flattens some Ruby parameters. Expansion
/// needs the original signature: destructuring and anonymous rest may
/// otherwise disappear altogether and look like a simpler valid macro.
pub(super) fn supported_source_signature(def: &MethodDef, sources: &[SourceFile], optionals: bool, rest: bool, block: bool) -> bool {
    supported_source_signature_with(def, sources, optionals, rest, block, false)
}

/// [`supported_source_signature`], with a named keyword rest (`**opts`) admitted when `kwrest`.
pub(super) fn supported_source_signature_with(def: &MethodDef, sources: &[SourceFile], optionals: bool, rest: bool, block: bool, kwrest: bool) -> bool {
    let Some(source) = def
        .name_span
        .file
        .0
        .checked_sub(1)
        .and_then(|i| sources.get(i as usize))
    else {
        return false;
    };
    struct Signature {
        offset: usize,
        optionals: bool,
        rest: bool,
        block: bool,
        kwrest: bool,
        valid: bool,
    }
    impl<'pr> ruby_prism::Visit<'pr> for Signature {
        fn visit_def_node(&mut self, def: &ruby_prism::DefNode<'pr>) {
            if def.name_loc().start_offset() != self.offset {
                return;
            }
            self.valid = def.parameters().is_none_or(|params| {
                params.rest().is_none_or(|r| self.rest && r.as_rest_parameter_node().is_some_and(|r| r.name().is_some()))
                    && params.keyword_rest().is_none_or(|k| self.kwrest && k.as_keyword_rest_parameter_node().is_some_and(|k| k.name().is_some()))
                    // Not an anonymous `&`: the expansion binds the block by its name.
                    && params.block().is_none_or(|b| self.block && b.as_block_parameter_node().is_some_and(|b| b.name().is_some()))
                    && (self.optionals || params.optionals().iter().next().is_none())
                    && params.posts().iter().next().is_none()
                    && params
                        .requireds()
                        .iter()
                        .all(|p| p.as_required_parameter_node().is_some())
                    && params.keywords().iter().all(|p| {
                        p.as_required_keyword_parameter_node().is_some()
                            || p.as_optional_keyword_parameter_node().is_some()
                    })
            });
        }
    }
    let parsed = super::prism::parse_silent(source.text.as_bytes());
    let mut signature = Signature {
        offset: def.name_span.start as usize,
        optionals,
        rest,
        block,
        kwrest,
        valid: false,
    };
    ruby_prism::Visit::visit(&mut signature, &parsed.node());
    signature.valid && parsed.errors().next().is_none()
}

/// In particular, `install(**:title)` must not become `install(:title)`
/// merely because expression ingest erased the keyword splat wrapper.
fn supported_source_call(expr: &Expr, sources: &[SourceFile]) -> bool {
    let Some(source) = expr
        .span
        .file
        .0
        .checked_sub(1)
        .and_then(|i| sources.get(i as usize))
    else {
        return false;
    };
    let Some(bytes) = source
        .text
        .as_bytes()
        .get(expr.span.start as usize..expr.span.end as usize)
    else {
        return false;
    };
    let parsed = super::prism::parse_silent(bytes);
    if parsed.errors().next().is_some() {
        return false;
    }
    let root = parsed.node();
    let Some(program) = root.as_program_node() else {
        return false;
    };
    let nodes: Vec<_> = program.statements().body().iter().collect();
    let [node] = nodes.as_slice() else {
        return false;
    };
    let Some(call) = node.as_call_node() else {
        return false;
    };
    call.receiver().is_none()
        && call.block().is_none()
        && call.arguments().is_none_or(|args| {
            args.arguments().iter().all(|arg| {
                interned_prism_name(&arg)
                    || arg.as_keyword_hash_node().is_some_and(|hash| {
                        hash.elements().iter().all(|entry| {
                            entry.as_assoc_node().is_some_and(|entry| {
                                entry.key().as_symbol_node().is_some()
                                    && interned_prism_name(&entry.value())
                            })
                        })
                    })
            })
        })
}

pub(super) fn has_definition(body: &Expr) -> bool {
    if matches!(&*body.node, ExprNode::Send { method, .. }
        if matches!(method.as_str(), "define_method" | "class_eval"))
    {
        return true;
    }
    if mixin_args(body).is_some() {
        return true;
    }
    let mut found = false;
    body.node
        .for_each_child(&mut |child| found |= has_definition(child));
    found
}

/// A receiverless `include`/`extend` whose arguments are all constant
/// paths: the class-body mixin a macro runs on its caller.
pub(super) fn mixin_args(expr: &Expr) -> Option<Vec<&[Symbol]>> {
    let ExprNode::Send { recv: None, method, args, block: None, .. } = &*expr.node else { return None };
    // Not `prepend`: a model's `prepend` is neither a recorded include nor replayed in the emitted class body
    if !matches!(method.as_str(), "include" | "extend") || args.is_empty() {
        return None;
    }
    args.iter()
        .map(|arg| match &*arg.node {
            ExprNode::Const { path } => Some(path.as_slice()),
            _ => None,
        })
        .collect()
}

/// The expansion re-reads the macro's statements in the caller's body,
/// so a mixin constant must name the same module from there as from the
/// macro's own nesting: a known module, with no nearer one of that name.
fn mixins_resolve_alike(app: &App, origin: &ClassId, items: &[ModelBodyItem]) -> bool {
    let known = |name: &str| {
        app.library_classes.iter().any(|c| c.name.0.as_str() == name) || app.models.iter().any(|m| m.name.0.as_str() == name)
    };
    let scopes: Vec<&str> = {
        let full = origin.0.as_str();
        let mut out = vec![full];
        let mut rest = full;
        while let Some((outer, _)) = rest.rsplit_once("::") {
            out.push(outer);
            rest = outer;
        }
        out
    };
    items.iter().all(|item| {
        let ModelBodyItem::Unknown { expr, .. } = item else { return true };
        let Some(paths) = mixin_args(expr) else { return true };
        paths.iter().all(|path| {
            let rooted = path.first().is_some_and(|s| s.as_str().is_empty());
            let written = path.iter().filter(|s| !s.as_str().is_empty()).map(|s| s.as_str()).collect::<Vec<_>>().join("::");
            known(&written) && (rooted || scopes.iter().all(|scope| !known(&format!("{scope}::{written}"))))
        })
    })
}

// A re-read statement's span points into a fragment the constant resolver never indexed, so the checked path is read as written
fn mark_mixin_constants(items: &mut [ModelBodyItem]) {
    for item in items {
        let ModelBodyItem::Unknown { expr, .. } = item else { continue };
        if mixin_args(expr).is_none() {
            continue;
        }
        let ExprNode::Send { args, .. } = &mut *expr.node else { continue };
        for arg in args {
            if let ExprNode::Const { path } = &mut *arg.node {
                path.retain(|s| !s.as_str().is_empty());
            }
            arg.decisions |= crate::expr::GENERATED_CONST_REF;
        }
    }
}

fn macro_calls(
    expr: &Expr,
    macros: &HashMap<Symbol, MethodDef>,
    hook_macros: &HashMap<Symbol, (ClassId, MethodDef)>,
    out: &mut Vec<Symbol>,
) {
    if let ExprNode::Send { recv, method, .. } = &*expr.node {
        if (macros.contains_key(method) || hook_macros.contains_key(method))
            && recv
                .as_ref()
                .is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef))
        {
            out.push(method.clone());
        }
    }
    expr.node
        .for_each_child(&mut |child| macro_calls(child, macros, hook_macros, out));
}

pub(super) fn symbol(expr: &Expr) -> Option<&Symbol> {
    match &*expr.node {
        ExprNode::Lit {
            value: Literal::Sym { value },
        } => Some(value),
        _ => None,
    }
}

/// `define_method` / `send` names and bound macro arguments: interned
/// Symbol or String literals. Interpolation and other literals stay out.
pub(crate) fn interned_name(expr: &Expr) -> Option<Symbol> {
    match &*expr.node {
        ExprNode::Lit {
            value: Literal::Sym { value },
        } => Some(value.clone()),
        ExprNode::Lit {
            value: Literal::Str { value },
        } => Some(Symbol::from(value.as_str())),
        _ => None,
    }
}

fn interned_prism_name(arg: &ruby_prism::Node<'_>) -> bool {
    arg.as_symbol_node().is_some() || arg.as_string_node().is_some()
}

pub(super) fn valid_def_name(name: &Symbol) -> bool {
    let header = format!("def {name}\nend\n");
    let parsed = super::prism::parse_silent(header.as_bytes());
    let node = parsed.node();
    let Some(program) = node.as_program_node() else {
        return false;
    };
    let nodes: Vec<_> = program.statements().body().iter().collect();
    let [node] = nodes.as_slice() else {
        return false;
    };
    let Some(method_node) = node.as_def_node() else {
        return false;
    };
    parsed.errors().next().is_none()
        && method_node.receiver().is_none()
        && method_node.name().as_slice() == name.as_str().as_bytes()
}

/// Required positionals plus required/optional keywords. Optional
/// positionals, rest and forwarding need a fuller Ruby argument binder.
/// Keywords retain their SOURCE kind even where library ingest flattened
/// an optional keyword into a positional (`from_keyword`). A required
/// keyword with no default fails closed (`None`); an optional keyword
/// whose default is not a substitutable symbol is omitted so later
/// statements that need it decline.
pub(super) fn bindings(def: &MethodDef, args: &[Expr]) -> Option<HashMap<Symbol, Expr>> {
    if def.block_param.is_some()
        || def.params.iter().any(|p| {
            p.rest || p.from_kwrest || (!p.keyword && !p.from_keyword && p.default.is_some())
        })
    {
        return None;
    }
    let mut positional = args;
    let mut keywords = HashMap::default();
    if let Some(Expr { node, .. }) = args.last() {
        if let ExprNode::Hash {
            entries,
            kwargs: true,
        } = &**node
        {
            positional = &args[..args.len() - 1];
            for (key, value) in entries {
                if keywords
                    .insert(symbol(key)?.clone(), value.clone())
                    .is_some()
                {
                    return None;
                }
            }
        }
    }
    let mut positional = positional.iter();
    let mut out = HashMap::default();
    for param in &def.params {
        let value = if param.keyword || param.from_keyword {
            match keywords.remove(&param.name) {
                Some(value) => {
                    interned_name(&value)?;
                    value
                }
                None => match &param.default {
                    Some(default) => {
                        if interned_name(default).is_none() {
                            continue;
                        }
                        default.clone()
                    }
                    None => return None,
                },
            }
        } else {
            positional.next()?.clone()
        };
        // Symbols are interned, so substituting a bound Symbol as a
        // value keeps capture identity. String literals are interned
        // names only — a value read of a String binding declines
        // (`string_binding_read_as_value`), because substitution would
        // allocate a fresh unfrozen string on each call.
        interned_name(&value)?;
        out.insert(param.name.clone(), value);
    }
    (positional.next().is_none() && keywords.is_empty()).then_some(out)
}

pub(super) struct Expansion {
    pub(super) methods: Vec<MethodDef>,
    pub(super) items: Vec<ModelBodyItem>,
}

fn expand(
    def: &MethodDef,
    args: &[Expr],
    sources: &[SourceFile],
    owner: &ClassId,
    origin: &ClassId,
    ancestors: &[ClassId],
    app_names: &HashSet<String>,
    shadowed_consts: &HashSet<String>,
) -> Option<Expansion> {
    let scopes: Vec<&ClassId> = [owner, origin].into_iter().chain(ancestors.iter()).collect();
    if let Some(methods) = expand_rest_each(def, args, sources, &scopes, app_names) {
        return Some(Expansion { methods, items: Vec::new() });
    }
    if let Some(expansion) = expand_define_methods(def, args, sources, owner, &scopes, app_names, shadowed_consts) {
        return Some(expansion);
    }
    class_eval::expand(def, args, sources, owner)
}

fn expand_define_methods(
    def: &MethodDef,
    args: &[Expr],
    sources: &[SourceFile],
    owner: &ClassId,
    scopes: &[&ClassId],
    app_names: &HashSet<String>,
    shadowed_consts: &HashSet<String>,
) -> Option<Expansion> {
    let bindings = bindings(def, args)?;
    if string_binding_read_as_value(&def.body, &bindings) {
        return None;
    }
    let statements = match &*def.body.node {
        ExprNode::Seq { exprs } => exprs.as_slice(),
        _ => std::slice::from_ref(&def.body),
    };
    let mut methods: Vec<MethodDef> = Vec::new();
    let mut items: Vec<ModelBodyItem> = Vec::new();
    for statement in statements {
        let ExprNode::Send {
            recv,
            method,
            args,
            block,
            ..
        } = &*statement.node
        else {
            return None;
        };
        // Receiverless and `self.define_method` are the class-body
        // forms; an explicit receiver is dynamic metaprogramming.
        if recv
            .as_ref()
            .is_some_and(|r| !matches!(&*r.node, ExprNode::SelfRef))
        {
            return None;
        }
        if method.as_str() == "define_method" {
            let [name] = args.as_slice() else { return None };
            let name = substitute(name.clone(), &bindings, &HashSet::default(), scopes, app_names, shadowed_consts)?;
            let name = interned_name(&name)?;
            // Ruby accepts arbitrary interned names in define_method,
            // but an emitted `def` must be syntactically valid.
            if !valid_def_name(&name) || methods.iter().any(|m| m.name == name) {
                return None;
            }
            let ExprNode::Lambda { extra_params,
                params,
                rest_param: None,
                block_param: None,
                body,
                ..
            } = &*block.as_ref()?.node
            else {
                return None;
            };
            if !extra_params.is_empty() {
                return None;
            }
            if !params.is_empty()
                || !supported_source_statement(statement, sources, true, &bindings)
            {
                return None;
            }
            let mut generated = def.clone();
            generated.name = name.clone();
            generated.name_span = args[0].span;
            generated.receiver = MethodReceiver::Instance;
            generated.visibility = if matches!(
                generated.name.as_str(),
                "initialize" | "initialize_copy" | "initialize_dup" | "initialize_clone"
            ) {
                MethodVisibility::Private
            } else {
                MethodVisibility::Public
            };
            generated.params.clear();
            generated.block_param = None;
            generated.signature = None;
            // Same-expansion helpers (already defined in this macro, plus
            // this name) may appear as `positioning_parent.send(:leaves)`.
            // Only those call-chain roots collapse; bare `helper.send`
            // stays reflective.
            let mut helpers: HashSet<Symbol> =
                methods.iter().map(|m| m.name.clone()).collect();
            helpers.insert(name);
            generated.body = substitute(body.clone(), &bindings, &helpers, scopes, app_names, shadowed_consts)?;
            methods.push(generated);
        } else if matches!(method.as_str(), "private" | "protected" | "public") {
            let visibility = match method.as_str() {
                "private" => MethodVisibility::Private,
                "protected" => MethodVisibility::Protected,
                _ => MethodVisibility::Public,
            };
            if block.is_some()
                || args.is_empty()
                || !supported_source_statement(statement, sources, false, &bindings)
            {
                return None;
            }
            let helpers = HashSet::default();
            for arg in args {
                let name = substitute(arg.clone(), &bindings, &helpers, scopes, app_names, shadowed_consts)?;
                let name = interned_name(&name)?;
                methods.iter_mut().find(|m| m.name == name)?.visibility = visibility;
            }
        } else {
            let source = statement
                .span
                .file
                .0
                .checked_sub(1)
                .and_then(|i| sources.get(i as usize))?;
            let text = source
                .text
                .get(statement.span.start as usize..statement.span.end as usize)?;
            class_eval::ingest_bound_statement(text, def, &bindings, owner, source.path.as_str(), &mut items)?;
        }
    }
    (!methods.is_empty()).then_some(Expansion { methods, items })
}

/// `def monetize(*fields); fields.each do |field| … end; end`: the rest parameter's name, the block's, and the
/// block's statements.
fn rest_each(def: &MethodDef) -> Option<(&Symbol, &Symbol, &[Expr])> {
    let [param] = def.params.as_slice() else { return None };
    if !param.rest || param.keyword || def.block_param.is_some() {
        return None;
    }
    let stmt = match &*def.body.node {
        ExprNode::Seq { exprs } if exprs.len() == 1 => &exprs[0],
        _ => &def.body,
    };
    let ExprNode::Send { recv: Some(recv), method, args, block: Some(block), .. } = &*stmt.node else { return None };
    if method.as_str() != "each" || !args.is_empty() || !matches!(&*recv.node, ExprNode::Var { name, .. } if name == &param.name) {
        return None;
    }
    let ExprNode::Lambda { params, rest_param: None, extra_params, block_param: None, body, .. } = &*block.node else { return None };
    let [item] = params.as_slice() else { return None };
    if !extra_params.is_empty() {
        return None;
    }
    let statements = match &*body.node {
        ExprNode::Seq { exprs } => exprs.as_slice(),
        _ => std::slice::from_ref(body),
    };
    Some((&param.name, item, statements))
}

/// A `*rest` macro whose body walks its arguments (`fields.each do |field| define_method("#{field}_money") do |**args|
/// … end end`, maybe's `monetize`), unrolled over the call's literal names: each `define_method` is one method, its
/// block's parameters the method's, and its body read with the name bound (`send(field, **args)` the reader called
/// by name). Not a call with any other argument (a Hash would be one more element, whose name is no method's).
fn expand_rest_each(
    def: &MethodDef,
    args: &[Expr],
    sources: &[SourceFile],
    scopes: &[&ClassId],
    app_names: &HashSet<String>,
) -> Option<Vec<MethodDef>> {
    let (rest, item, statements) = rest_each(def)?;
    if args.is_empty() {
        return None;
    }
    let mut methods: Vec<MethodDef> = Vec::new();
    for arg in args {
        interned_name(arg)?;
        let mut bindings = HashMap::default();
        bindings.insert(item.clone(), arg.clone());
        for statement in statements {
            let ExprNode::Send { recv, method, args: call_args, block, .. } = &*statement.node else { return None };
            if recv.as_ref().is_some_and(|r| !matches!(&*r.node, ExprNode::SelfRef)) || method.as_str() != "define_method" {
                return None;
            }
            let [name] = call_args.as_slice() else { return None };
            let name = bound_name(name, &bindings)?;
            if !valid_def_name(&name) || methods.iter().any(|m| m.name == name) {
                return None;
            }
            let ExprNode::Lambda { params, rest_param: None, extra_params, block_param: None, body, .. } = &*block.as_ref()?.node else {
                return None;
            };
            if !plain_block_parameters(statement, sources) {
                return None;
            }
            let mut locals: HashSet<Symbol> = params.iter().cloned().chain(extra_params.iter().map(|p| p.name.clone())).collect();
            // A parameter or local of a bound name would be rewritten through it (`|field|`).
            if locals.contains(item) || locals.contains(rest) {
                return None;
            }
            // Not a String binding read as a value, which would allocate a fresh String per call (as the
            // parameterless path declines it).
            if string_binding_read_as_value(body, &bindings) {
                return None;
            }
            // Not a body that writes the walked rest itself: the block's write reaches the macro's local, a method's
            // only its own.
            if writes_name(body, rest) {
                return None;
            }
            let body = substitute_body(body.clone(), &bindings, &mut locals, scopes, app_names)?;
            let mut generated = def.clone();
            generated.name = name;
            generated.name_span = call_args[0].span;
            generated.receiver = MethodReceiver::Instance;
            generated.visibility = MethodVisibility::Public;
            generated.params = params.iter().cloned().map(crate::dialect::Param::positional).chain(extra_params.iter().cloned()).collect();
            generated.block_param = None;
            generated.signature = None;
            generated.body = body;
            methods.push(generated);
        }
    }
    (!methods.is_empty()).then_some(methods)
}

/// The model's superclasses, as its constant lookup walks them after its lexical scope.
fn ancestors_of(app: &App, model: &ClassId) -> Vec<ClassId> {
    let mut out = Vec::new();
    let mut current = app.models.iter().find(|m| &m.name == model).and_then(|m| m.parent.clone());
    while let Some(parent) = current {
        if out.contains(&parent) {
            break;
        }
        current = app.models.iter().find(|m| m.name == parent).and_then(|m| m.parent.clone());
        out.push(parent);
    }
    out
}

fn writes_name(e: &Expr, name: &Symbol) -> bool {
    if matches!(&*e.node, ExprNode::Assign { target: crate::expr::LValue::Var { name: n, .. }, .. } if n == name) {
        return true;
    }
    let mut found = false;
    e.node.for_each_child(&mut |c| found = found || writes_name(c, name));
    found
}

/// A method name as a bound name interpolates it: a Symbol or String, or `"#{field}_money"` with `field` bound.
fn bound_name(expr: &Expr, bindings: &HashMap<Symbol, Expr>) -> Option<Symbol> {
    match &*expr.node {
        ExprNode::StringInterp { parts } => {
            let mut out = String::new();
            for part in parts {
                match part {
                    crate::expr::InterpPart::Text { value } => out.push_str(value),
                    crate::expr::InterpPart::Expr { expr } => {
                        let ExprNode::Var { name, .. } = &*expr.node else { return None };
                        out.push_str(interned_name(bindings.get(name)?)?.as_str());
                    }
                }
            }
            Some(Symbol::from(out.as_str()))
        }
        _ => interned_name(&substitute(expr.clone(), bindings, &HashSet::default(), &[], &HashSet::default(), &HashSet::default())?),
    }
}

/// The `define_method` block's parameters as written: required names and a named `**rest` only, which the lambda IR
/// keeps as they are.
fn plain_block_parameters(statement: &Expr, sources: &[SourceFile]) -> bool {
    let Some(source) = statement.span.file.0.checked_sub(1).and_then(|i| sources.get(i as usize)) else { return false };
    let Some(text) = source.text.as_bytes().get(statement.span.start as usize..statement.span.end as usize) else { return false };
    let parsed = super::prism::parse_silent(text);
    if parsed.errors().next().is_some() {
        return false;
    }
    let root = parsed.node();
    let Some(program) = root.as_program_node() else { return false };
    let nodes: Vec<_> = program.statements().body().iter().collect();
    let [node] = nodes.as_slice() else { return false };
    let Some(block) = node.as_call_node().and_then(|c| c.block()).and_then(|b| b.as_block_node()) else { return false };
    let Some(params) = block.parameters() else { return true };
    let Some(params) = params.as_block_parameters_node().and_then(|p| p.parameters()) else { return false };
    params.optionals().iter().next().is_none()
        && params.rest().is_none()
        && params.posts().iter().next().is_none()
        && params.keywords().iter().next().is_none()
        && params.block().is_none()
        && params.requireds().iter().all(|p| p.as_required_parameter_node().is_some())
        && params.keyword_rest().is_none_or(|k| k.as_keyword_rest_parameter_node().is_some_and(|k| k.name().is_some()))
}

/// [`substitute`] for a `define_method` body that reads its own parameters and locals: those stay as written, a
/// bound name is its value, and the grammar adds a local's write, `if`, `return`, `||`/`&&`, `!`, a `**` of a local
/// and a top-level constant the includer resolves alike. No block or nested scope, as there.
fn substitute_body(
    mut expr: Expr,
    bindings: &HashMap<Symbol, Expr>,
    locals: &mut HashSet<Symbol>,
    scopes: &[&ClassId],
    app_names: &HashSet<String>,
) -> Option<Expr> {
    match &mut *expr.node {
        ExprNode::Var { name, .. } => {
            if locals.contains(name) {
                return Some(expr);
            }
            return bindings.get(name).cloned();
        }
        ExprNode::Lit { .. } | ExprNode::SelfRef | ExprNode::Ivar { .. } => return Some(expr),
        // Not a constant the includer's namespace holds its own of: moved there, the name would read that one.
        ExprNode::Const { path } => {
            let names: Vec<&str> = path.iter().map(|s| s.as_str()).collect();
            let rooted = names.first() == Some(&"");
            let written: Vec<&str> = names.into_iter().filter(|s| !s.is_empty()).collect();
            let [leaf] = written.as_slice() else { return None };
            // Nor one the macro's own module holds (a load hook's, whose body is not the includer's lexical scope), nor
            // a superclass's, which the includer's lookup reaches before the top level.
            if !rooted {
                for owner in scopes {
                    let mut scope = owner.0.as_str().to_string();
                    loop {
                        if app_names.contains(&format!("{scope}::{leaf}")) {
                            return None;
                        }
                        match scope.rsplit_once("::") {
                            Some((outer, _)) => scope = outer.to_string(),
                            None => break,
                        }
                    }
                }
            }
            return app_names.contains(*leaf).then_some(expr);
        }
        ExprNode::Assign { target: crate::expr::LValue::Var { name, .. }, value } => {
            if bindings.contains_key(name) {
                return None;
            }
            *value = substitute_body(value.clone(), bindings, locals, scopes, app_names)?;
            locals.insert(name.clone());
            return Some(expr);
        }
        ExprNode::Send { block: None, .. }
        | ExprNode::Seq { .. }
        | ExprNode::If { .. }
        | ExprNode::BoolOp { .. }
        | ExprNode::Return { .. }
        | ExprNode::KeywordSplat { .. } => {}
        _ => return None,
    }
    let mut valid = true;
    let mut children: Vec<Expr> = Vec::new();
    expr.node.for_each_child(&mut |child| children.push(child.clone()));
    let mut replaced = Vec::new();
    for child in children {
        match substitute_body(child, bindings, locals, scopes, app_names) {
            Some(c) => replaced.push(c),
            None => valid = false,
        }
    }
    if !valid {
        return None;
    }
    let mut next = replaced.into_iter();
    expr.node.for_each_child_mut(&mut |child| {
        if let Some(c) = next.next() {
            *child = c;
        }
    });
    if !collapse_literal_send(&mut expr, &HashSet::default()) {
        return None;
    }
    Some(expr)
}

/// Lambda IR erases optional/keyword parameters and block-local names.
/// Consult the real source rather than mistaking an erased header for a
/// zero-argument block. Missing source means no proof, not permission.
fn supported_source_statement(
    statement: &Expr,
    sources: &[SourceFile],
    defining: bool,
    bindings: &HashMap<Symbol, Expr>,
) -> bool {
    let Some(source) = statement
        .span
        .file
        .0
        .checked_sub(1)
        .and_then(|i| sources.get(i as usize))
    else {
        return false;
    };
    let Some(text) = source
        .text
        .as_bytes()
        .get(statement.span.start as usize..statement.span.end as usize)
    else {
        return false;
    };
    let parsed = super::prism::parse_silent(text);
    if parsed.errors().next().is_some() {
        return false;
    }
    let node = parsed.node();
    struct ErasedSyntax(bool);
    impl<'pr> ruby_prism::Visit<'pr> for ErasedSyntax {
        fn visit_branch_node_enter(&mut self, node: ruby_prism::Node<'pr>) {
            self.0 |= node.as_assoc_splat_node().is_some()
                || node.as_splat_node().is_some()
                || node.as_def_node().is_some()
                || node.as_defined_node().is_some();
        }
    }
    let mut erased = ErasedSyntax(false);
    ruby_prism::Visit::visit(&mut erased, &node);
    if erased.0 {
        return false;
    }
    let Some(program) = node.as_program_node() else {
        return false;
    };
    let nodes: Vec<_> = program.statements().body().iter().collect();
    let [node] = nodes.as_slice() else {
        return false;
    };
    let Some(call) = node.as_call_node() else {
        return false;
    };
    let recv_ok = call.receiver().is_none_or(|r| r.as_self_node().is_some());
    if !recv_ok || !call.arguments().is_some_and(|args| {
        args.arguments().iter().all(|arg| {
            interned_prism_name(&arg)
                || arg.as_local_variable_read_node().is_some()
                // This slice is parsed outside the enclosing def, so a
                // bound local name may parse as a bare receiverless call.
                || arg.as_call_node().is_some_and(|read| read.receiver().is_none()
                    && read.arguments().is_none() && read.block().is_none()
                    && std::str::from_utf8(read.name().as_slice()).is_ok_and(|name| bindings.contains_key(&Symbol::from(name))))
        })
    }) { return false; }
    if defining {
        call.block()
            .and_then(|block| block.as_block_node())
            .is_some_and(|block| block.parameters().is_none())
    } else {
        call.block().is_none()
    }
}

/// The supported body grammar has no local writes/bindings or nested
/// scopes. Never substitute by name through an arbitrary closure: ingest
/// has not assigned distinct VarIds to shadowed bindings yet.
///
/// `helpers` are method names defined by this same macro expansion —
/// the only call-chain receivers safe to collapse through `send`.
fn unshadowed_app_const(
    path: &[Symbol],
    scopes: &[&ClassId],
    app_names: &HashSet<String>,
    shadowed_consts: &HashSet<String>,
) -> bool {
    let names: Vec<&str> = path.iter().map(|s| s.as_str()).collect();
    let rooted = names.first() == Some(&"");
    let written: Vec<&str> = names.into_iter().filter(|s| !s.is_empty()).collect();
    let [leaf] = written.as_slice() else { return false };
    if !rooted {
        for owner in scopes {
            let mut scope = owner.0.as_str().to_string();
            loop {
                if shadowed_consts.contains(&format!("{scope}::{leaf}")) {
                    return false;
                }
                match scope.rsplit_once("::") {
                    Some((outer, _)) => scope = outer.to_string(),
                    None => break,
                }
            }
        }
    }
    app_names.contains(*leaf)
}

fn substitute(
    mut expr: Expr,
    bindings: &HashMap<Symbol, Expr>,
    helpers: &HashSet<Symbol>,
    scopes: &[&ClassId],
    app_names: &HashSet<String>,
    shadowed_consts: &HashSet<String>,
) -> Option<Expr> {
    match &mut *expr.node {
        ExprNode::Var { name, .. } => return bindings.get(name).cloned(),
        ExprNode::Const { path } => {
            return unshadowed_app_const(path, scopes, app_names, shadowed_consts).then_some(expr);
        }
        ExprNode::Lit { .. } | ExprNode::SelfRef | ExprNode::Ivar { .. } => {}
        ExprNode::Send { block: None, .. } | ExprNode::Seq { .. } => {
            let mut valid = true;
            expr.node.for_each_child_mut(&mut |child| {
                if let Some(replaced) = substitute(child.clone(), bindings, helpers, scopes, app_names, shadowed_consts) {
                    *child = replaced;
                } else {
                    valid = false;
                }
            });
            if !valid {
                return None;
            }
            if !collapse_literal_send(&mut expr, helpers) {
                return None;
            }
        }
        _ => return None,
    }
    Some(expr)
}

fn is_string_lit(expr: &Expr) -> bool {
    matches!(&*expr.node, ExprNode::Lit { value: Literal::Str { .. } })
}

/// A bound String used as a *value* (`define_method(:x) { field }` with
/// `field` a String) would replace one captured object with a fresh
/// literal. Name slots (`define_method(field)`, `send(field)`) are fine.
fn string_binding_read_as_value(expr: &Expr, bindings: &HashMap<Symbol, Expr>) -> bool {
    match &*expr.node {
        ExprNode::Var { name, .. } => bindings.get(name).is_some_and(is_string_lit),
        ExprNode::Send {
            method,
            args,
            recv,
            block,
            ..
        } => {
            let first_is_name =
                matches!(method.as_str(), "define_method" | "send" | "__send__" | "public_send");
            recv.iter().any(|r| string_binding_read_as_value(r, bindings))
                || args.iter().enumerate().any(|(i, a)| {
                    if first_is_name && i == 0 {
                        match &*a.node {
                            ExprNode::Var { name, .. }
                                if bindings.get(name).is_some_and(is_string_lit) =>
                            {
                                false
                            }
                            _ => string_binding_read_as_value(a, bindings),
                        }
                    } else {
                        string_binding_read_as_value(a, bindings)
                    }
                })
                || block
                    .iter()
                    .any(|b| string_binding_read_as_value(b, bindings))
        }
        _ => {
            let mut found = false;
            expr.node.for_each_child(&mut |child| {
                found |= string_binding_read_as_value(child, bindings);
            });
            found
        }
    }
}

/// True when `recv` is rooted at a receiverless call to a method this
/// same macro expansion defined (`positioning_parent.send(…)`).
fn send_recv_is_expansion_helper(recv: &Expr, helpers: &HashSet<Symbol>) -> bool {
    match &*recv.node {
        ExprNode::Send {
            recv: None,
            method,
            ..
        } => helpers.contains(method),
        ExprNode::Send {
            recv: Some(inner), ..
        } if !matches!(&*inner.node, ExprNode::SelfRef) => {
            send_recv_is_expansion_helper(inner, helpers)
        }
        _ => false,
    }
}

/// `send(:title)` / `send("title")` / `__send__` with a literal first
/// argument is a renamed call. Collapse after substitution so a bound
/// `send(field)` becomes `title`, not `send(:title)`. A leftover
/// computed name declines the whole expansion.
///
/// Safe receivers: none / `self` (becomes a receiverless call, which
/// can still invoke a private method on self), and call chains rooted
/// at a same-expansion helper (`positioning_parent.send(:leaves)` →
/// `positioning_parent.leaves`). Every other explicit receiver —
/// including bare `helper.send(:secret)` (a receiverless Send, not a
/// Var) and `@helper.send` — stays reflective. `public_send` is not
/// this method.
fn collapse_literal_send(expr: &mut Expr, helpers: &HashSet<Symbol>) -> bool {
    loop {
        let ExprNode::Send {
            recv,
            method,
            args,
            block: None,
            parenthesized,
        } = &*expr.node
        else {
            return true;
        };
        if !matches!(method.as_str(), "send" | "__send__") {
            return true;
        }
        let recv = match recv {
            None => None,
            Some(r) if matches!(&*r.node, ExprNode::SelfRef) => None,
            Some(r) if send_recv_is_expansion_helper(r, helpers) => Some(r.clone()),
            Some(_) => return true,
        };
        if args.is_empty() {
            return false;
        }
        let Some(name) = interned_name(&args[0]) else {
            return false;
        };
        if !valid_def_name(&name) {
            return false;
        }
        let rest = args[1..].to_vec();
        *expr.node = ExprNode::Send {
            recv,
            method: name,
            args: rest,
            block: None,
            parenthesized: *parenthesized,
        };
    }
}
