//! `X = Class.new(Parent)` as the class a `class X < Parent` would make.
//!
//! At file level Ruby sets the constant on Object; in a class or module body
//! the constant is under the owner. A parameterless block of class-body
//! statements (`def`, `attr_*`, visibility, `include`/`extend` of a constant,
//! alias) is the class body — Ruby runs it with the new class as `self`. A
//! constant, class variable or nested `class`/`module` in the block belongs
//! to the enclosing scope, so those blocks stay constants.

use crate::effect::EffectSet;
use crate::app::{App, ClassMethodFactoryFallback};
use crate::build_target::BuildTarget;
use crate::det::{HashMap, HashSet};
use crate::dialect::{
    AccessorKind, ControllerBodyItem, LibraryClass, MethodDef, MethodReceiver, MethodVisibility,
    ModelBodyItem,
};
use crate::expr::{
    BoolOpKind, BoolOpSurface, Expr, ExprNode, HashRest, LValue, Literal, MatchPattern, Pattern,
};
use crate::ident::{ClassId, Symbol, VarId};
use crate::library_class_order;
use crate::span::Span;

use super::library_class::{DeclBody, DeclBodyMode, walk_decl_body};
use super::util::{constant_id_str, constant_path_of, flatten_statements, node_span, symbol_value};

/// Classes a body defines through `X = Class.new(…)`, with the constant names
/// they replace. `owner` is `None` at file level (top-level class on Object).
pub(super) fn constant_classes(
    owner: Option<&ClassId>,
    body: Option<ruby_prism::Node<'_>>,
    file: &str,
) -> Vec<(Symbol, LibraryClass)> {
    let mut out: Vec<(Symbol, LibraryClass)> = Vec::new();
    let Some(body) = body else { return out };
    let qualified = |name: &str| match owner {
        Some(owner) => format!("{}::{name}", owner.0.as_str()),
        None => name.to_string(),
    };
    for stmt in flatten_statements(body) {
        let Some(ClassNewFactory { name, parent: parent_node, body: block_body }) = factory(&stmt) else {
            continue;
        };
        let Some(written) = constant_path_of(&parent_node) else { continue };
        let rooted = parent_node
            .as_constant_path_node()
            .is_some_and(|p| super::util::constant_path_is_rooted(&p));
        let written: Vec<String> = written.into_iter().filter(|s| !s.is_empty()).collect();
        let parent = match written.as_slice() {
            [one] if !rooted && out.iter().any(|(n, _)| n.as_str() == one) => qualified(one),
            // Kept `::`-rooted: emitted inside the owner, a bare name would resolve to the sibling.
            _ if rooted && owner.is_some() => format!("::{}", written.join("::")),
            _ => written.join("::"),
        };
        let id = ClassId(Symbol::from(qualified(name.as_str())));
        // A block the class-body walk refuses stays a constant, as before.
        let Ok(DeclBody {
            includes,
            include_spans, include_statements,
            methods,
            constants,
            unknown_calls,
            class_initializers,
            class_attributes: _, conditional_definitions, is_sorbet_generic,
        }) = walk_decl_body(block_body, &id, file, DeclBodyMode::Instance)
        else {
            continue;
        };
        out.push((
            name,
            LibraryClass {
                name: id,
                is_module: false,
                parent: Some(ClassId(Symbol::from(parent))),
                parent_span: node_span(&parent_node, file),
                includes,
                include_spans, include_statements,
                methods,
                nullable_columns: Vec::new(),
                unopened_name_segments: Vec::new(),
                origin: None,
                constants,
                conditional_definitions,
                unknown_calls,
                class_ivar_initializers: class_initializers,
                is_sorbet_generic,
            },
        ));
    }
    out
}

/// True when the program body has a `Class.new` factory this module admits.
pub(super) fn file_has_factory(root: &ruby_prism::Node<'_>) -> bool {
    root.as_program_node().is_some_and(|program| {
        flatten_statements(program.statements().as_node())
            .iter()
            .any(|stmt| factory(stmt).is_some())
    })
}

/// Combine file-level factories with the file's other classes so a same-file
/// superclass is defined before any subclass that names it. Factories whose
/// parents are outside the file still precede classes that depend on them.
pub(super) fn order_with_file_classes(
    factories: Vec<LibraryClass>,
    rest: Vec<LibraryClass>,
) -> Vec<LibraryClass> {
    if factories.is_empty() {
        return rest;
    }
    let mut pending = factories;
    pending.extend(rest);
    library_class_order::order_by_deps(
        pending,
        |class| class.name.0.as_str(),
        |class| {
            class
                .parent
                .iter()
                .chain(class.includes.iter())
                .map(|dep| dep.0.as_str().to_string())
                .collect()
        },
    )
}

/// `NAME = Class.new(Parent)` with one constant argument, and no block or a
/// parameterless block of class-body statements: the class a
/// `class NAME < Parent` with that body makes. An empty block stays a
/// constant for the checker's `Class.new` pass and its mutation guards.
struct ClassNewFactory<'pr> {
    name: Symbol,
    parent: ruby_prism::Node<'pr>,
    body: Option<ruby_prism::Node<'pr>>,
}

fn factory<'pr>(stmt: &ruby_prism::Node<'pr>) -> Option<ClassNewFactory<'pr>> {
    let cw = stmt.as_constant_write_node()?;
    let call = cw.value().as_call_node()?;
    if constant_id_str(&call.name()) != "new"
        || constant_path_of(&call.receiver()?)?
            .into_iter()
            .filter(|s| !s.is_empty())
            .ne(["Class".to_string()])
    {
        return None;
    }
    let mut args = call.arguments()?.arguments().iter();
    let (Some(parent), None) = (args.next(), args.next()) else {
        return None;
    };
    constant_path_of(&parent)?;
    let body = match call.block() {
        None => None,
        Some(block) => {
            let block = block.as_block_node()?;
            let body = block.body()?;
            let statements = body.as_statements_node()?.body();
            if block.parameters().is_some()
                || statements.iter().next().is_none()
                || !statements.iter().all(|stmt| class_body_statement(&stmt))
            {
                return None;
            }
            Some(body)
        }
    };
    Some(ClassNewFactory {
        name: Symbol::from(constant_id_str(&cw.name())),
        parent,
        body,
    })
}

/// A statement that does in a `Class.new` block what it does in a `class`
/// body. Ruby runs the block with the new class as `self`, so a `def`, an
/// `attr_*` accessor, a visibility marker, an `include` or `extend` of a
/// constant, or an alias acts on that class. A constant, a class variable
/// or a `class`/`module` written in the block belongs to the enclosing
/// scope instead, so a block with one of those, or with any other
/// statement, does not make the class a `class` body makes.
fn class_body_statement(stmt: &ruby_prism::Node<'_>) -> bool {
    if stmt.as_def_node().is_some() || stmt.as_alias_method_node().is_some() {
        return true;
    }
    let Some(call) = stmt.as_call_node() else {
        return false;
    };
    if call.receiver().is_some() || call.block().is_some() {
        return false;
    }
    let args: Vec<_> = call
        .arguments()
        .map(|args| args.arguments().iter().collect())
        .unwrap_or_default();
    let symbols = |args: &[ruby_prism::Node<'_>]| args.iter().all(|arg| symbol_value(arg).is_some());
    match constant_id_str(&call.name()) {
        "attr_reader" | "attr_writer" | "attr_accessor" => !args.is_empty() && symbols(&args),
        "private" | "protected" | "public" => {
            symbols(&args) || matches!(args.as_slice(), [def] if def.as_def_node().is_some())
        }
        "include" | "extend" => !args.is_empty() && args.iter().all(|arg| constant_path_of(arg).is_some()),
        "alias_method" => args.len() == 2 && symbols(&args),
        _ => false,
    }
}

struct ClassMethodFactorySpec {
    base: ClassId,
    base_opening_idx: usize,
    factory_method: Symbol,
    method_name_span: Span,
    param_name: Symbol,
    attrs: Vec<Symbol>,
}

struct FactorySpecialization {
    owner: ClassId,
    const_name: Symbol,
    sub_id: ClassId,
    arg_path: Vec<Symbol>,
    span: Span,
}

#[derive(Clone, Debug)]
enum SpecializedAttrValue {
    /// Materialized constant value (inherited from a factory-generated getter).
    Const(Vec<Symbol>),
    /// Descendant's own class getter (`::ChildOverride.setting`), preserving
    /// subclass overrides and dynamic hooks instead of falling into the base
    /// `NotImplementedError` branch.
    ClassGetter { class_path: Vec<Symbol>, attr: Symbol },
}

struct BaseSubSpecialization {
    sub_id: ClassId,
    attr_values: HashMap<Symbol, SpecializedAttrValue>,
}

struct ConstIndex {
    known_classes: HashSet<String>,
    known_bindings: HashSet<String>,
    ancestors: HashMap<String, Vec<String>>,
    const_write_counts: HashMap<(ClassId, Symbol), usize>,
    /// Qualified names of constants assigned via `C = ...`, `const_set`, or `remove_const`.
    assigned_const_paths: HashSet<String>,
    /// Simple leaf names of constants mutated/removed inside executable expressions
    /// (methods, class body calls, conditional defs, models, controllers, jobs, mailers).
    mutated_simple_consts: HashSet<String>,
    /// True if the app declares or reopens `Class` with `self.new`, `initialize`, or unknown calls.
    app_redefines_class_factory: bool,
}

fn add_binding_with_prefixes(bindings: &mut HashSet<String>, qualified: &str) {
    let clean = qualified.trim_start_matches("::");
    if clean.is_empty() {
        return;
    }
    bindings.insert(clean.to_string());
    let mut cur = clean;
    while let Some((outer, _)) = cur.rsplit_once("::") {
        if outer.is_empty() {
            break;
        }
        bindings.insert(outer.to_string());
        cur = outer;
    }
}

fn record_const_path_write(
    path: &[Symbol],
    owner: &ClassId,
    counts: &mut HashMap<(ClassId, Symbol), usize>,
    assigned_const_paths: &mut HashSet<String>,
    mutated_simple_consts: &mut HashSet<String>,
) {
    let parts: Vec<&str> = path
        .iter()
        .map(|s| s.as_str())
        .filter(|s| !s.is_empty())
        .collect();
    let Some(&leaf) = parts.last() else {
        return;
    };
    mutated_simple_consts.insert(leaf.to_string());
    let rooted = path.first().is_some_and(|s| s.as_str().is_empty());
    if !rooted && parts.len() == 1 {
        *counts.entry((owner.clone(), Symbol::from(leaf))).or_insert(0) += 1;
        if owner.0.as_str().is_empty() {
            assigned_const_paths.insert(leaf.to_string());
        } else {
            assigned_const_paths.insert(format!("{}::{leaf}", owner.0.as_str()));
        }
    } else {
        let joined = parts.join("::");
        assigned_const_paths.insert(joined.clone());
        if !rooted && !owner.0.as_str().is_empty() {
            assigned_const_paths.insert(format!("{}::{joined}", owner.0.as_str()));
        }
    }
}

fn count_const_writes_in_expr(
    e: &Expr,
    owner: &ClassId,
    counts: &mut HashMap<(ClassId, Symbol), usize>,
    assigned_const_paths: &mut HashSet<String>,
    mutated_simple_consts: &mut HashSet<String>,
) {
    match &*e.node {
        ExprNode::Assign { target, .. } | ExprNode::OpAssign { target, .. } => {
            if let LValue::Const { path } = target {
                record_const_path_write(
                    path,
                    owner,
                    counts,
                    assigned_const_paths,
                    mutated_simple_consts,
                );
            }
        }
        ExprNode::MultiAssign { targets, .. } => {
            for target in targets {
                if let LValue::Const { path } = target {
                    record_const_path_write(
                        path,
                        owner,
                        counts,
                        assigned_const_paths,
                        mutated_simple_consts,
                    );
                }
            }
        }
        ExprNode::Send {
            recv,
            method,
            args,
            ..
        } if matches!(method.as_str(), "const_set" | "remove_const") => {
            let name_str = args.first().and_then(|first| match &*first.node {
                ExprNode::Lit {
                    value: Literal::Sym { value },
                } => Some(value.as_str().to_string()),
                ExprNode::Lit {
                    value: Literal::Str { value },
                } => Some(value.clone()),
                _ => None,
            });
            if let Some(name) = name_str {
                mutated_simple_consts.insert(name.clone());
                if recv
                    .as_ref()
                    .is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef))
                {
                    *counts
                        .entry((owner.clone(), Symbol::from(name.as_str())))
                        .or_insert(0) += 1;
                    if owner.0.as_str().is_empty() {
                        assigned_const_paths.insert(name);
                    } else {
                        assigned_const_paths.insert(format!("{}::{name}", owner.0.as_str()));
                    }
                } else if let Some(r) = recv
                    && let ExprNode::Const { path } = &*r.node
                {
                    let prefix: Vec<&str> = path
                        .iter()
                        .map(|s| s.as_str())
                        .filter(|s| !s.is_empty())
                        .collect();
                    if !prefix.is_empty() {
                        assigned_const_paths.insert(format!("{}::{name}", prefix.join("::")));
                    }
                }
            }
        }
        _ => {}
    }
    e.node.for_each_child(&mut |c| {
        count_const_writes_in_expr(c, owner, counts, assigned_const_paths, mutated_simple_consts)
    });
}

fn collect_const_index(app: &App) -> ConstIndex {
    let mut known_classes = HashSet::default();
    let mut known_bindings = HashSet::default();
    let mut ancestors: HashMap<String, Vec<String>> = HashMap::default();
    let mut const_write_counts: HashMap<(ClassId, Symbol), usize> = HashMap::default();
    let mut assigned_const_paths: HashSet<String> = HashSet::default();
    let mut mutated_simple_consts: HashSet<String> = HashSet::default();
    let mut app_redefines_class_factory = false;

    for lc in &app.library_classes {
        let name = lc.name.0.as_str();
        known_classes.insert(name.to_string());
        add_binding_with_prefixes(&mut known_bindings, name);
        if name.trim_start_matches("::") == "Class"
            && (!lc.unknown_calls.is_empty()
                || lc.methods.iter().any(|m| {
                    (m.receiver == MethodReceiver::Class && m.name.as_str() == "new")
                        || (m.receiver == MethodReceiver::Instance
                            && m.name.as_str() == "initialize")
                }))
        {
            app_redefines_class_factory = true;
        }
        let entry = ancestors.entry(name.to_string()).or_default();
        for inc in lc.includes.iter().rev() {
            entry.push(inc.0.as_str().trim_start_matches("::").to_string());
        }
        if let Some(parent) = &lc.parent {
            entry.push(parent.0.as_str().trim_start_matches("::").to_string());
        }
        for (cname, cexpr) in &lc.constants {
            let qualified = format!("{name}::{}", cname.as_str());
            add_binding_with_prefixes(&mut known_bindings, &qualified);
            assigned_const_paths.insert(qualified);
            *const_write_counts
                .entry((lc.name.clone(), cname.clone()))
                .or_insert(0) += 1;
            count_const_writes_in_expr(
                cexpr,
                &lc.name,
                &mut const_write_counts,
                &mut assigned_const_paths,
                &mut mutated_simple_consts,
            );
        }
        for call in &lc.unknown_calls {
            count_const_writes_in_expr(
                call,
                &lc.name,
                &mut const_write_counts,
                &mut assigned_const_paths,
                &mut mutated_simple_consts,
            );
        }
        for init in &lc.class_ivar_initializers {
            count_const_writes_in_expr(
                init,
                &lc.name,
                &mut const_write_counts,
                &mut assigned_const_paths,
                &mut mutated_simple_consts,
            );
        }
        fn count_cond_defs(
            defs: &[crate::dialect::ConditionalDefinitions],
            owner: &ClassId,
            counts: &mut HashMap<(ClassId, Symbol), usize>,
            assigned_const_paths: &mut HashSet<String>,
            mutated_simple_consts: &mut HashSet<String>,
        ) {
            for cd in defs {
                for arm in &cd.arms {
                    if let Some(cond) = &arm.condition {
                        count_const_writes_in_expr(
                            cond,
                            owner,
                            counts,
                            assigned_const_paths,
                            mutated_simple_consts,
                        );
                    }
                    for stmt in &arm.statements {
                        count_const_writes_in_expr(
                            stmt,
                            owner,
                            counts,
                            assigned_const_paths,
                            mutated_simple_consts,
                        );
                    }
                    count_cond_defs(
                        &arm.nested,
                        owner,
                        counts,
                        assigned_const_paths,
                        mutated_simple_consts,
                    );
                }
            }
        }
        count_cond_defs(
            &lc.conditional_definitions,
            &lc.name,
            &mut const_write_counts,
            &mut assigned_const_paths,
            &mut mutated_simple_consts,
        );
        for m in &lc.methods {
            count_const_writes_in_expr(
                &m.body,
                &lc.name,
                &mut const_write_counts,
                &mut assigned_const_paths,
                &mut mutated_simple_consts,
            );
        }
    }
    for m in &app.models {
        let name = m.name.0.as_str();
        known_classes.insert(name.to_string());
        add_binding_with_prefixes(&mut known_bindings, name);
        let entry = ancestors.entry(name.to_string()).or_default();
        if let Some(parent) = &m.parent {
            entry.push(parent.0.as_str().trim_start_matches("::").to_string());
        }
        for item in &m.body {
            match item {
                ModelBodyItem::Unknown { expr, .. } => {
                    if let ExprNode::Assign {
                        target: LValue::Const { path },
                        ..
                    } = &*expr.node
                        && let [cname] = path.as_slice()
                        && !cname.as_str().is_empty()
                    {
                        add_binding_with_prefixes(
                            &mut known_bindings,
                            &format!("{name}::{}", cname.as_str()),
                        );
                    }
                    count_const_writes_in_expr(
                        expr,
                        &m.name,
                        &mut const_write_counts,
                        &mut assigned_const_paths,
                        &mut mutated_simple_consts,
                    );
                }
                ModelBodyItem::Method { method, .. } => {
                    count_const_writes_in_expr(
                        &method.body,
                        &m.name,
                        &mut const_write_counts,
                        &mut assigned_const_paths,
                        &mut mutated_simple_consts,
                    );
                }
                _ => {}
            }
        }
    }
    for c in &app.controllers {
        let name = c.name.0.as_str();
        known_classes.insert(name.to_string());
        add_binding_with_prefixes(&mut known_bindings, name);
        let entry = ancestors.entry(name.to_string()).or_default();
        if let Some(parent) = &c.parent {
            entry.push(parent.0.as_str().trim_start_matches("::").to_string());
        }
        for item in &c.body {
            match item {
                ControllerBodyItem::Unknown { expr, .. } => {
                    if let ExprNode::Assign {
                        target: LValue::Const { path },
                        ..
                    } = &*expr.node
                        && let [cname] = path.as_slice()
                        && !cname.as_str().is_empty()
                    {
                        add_binding_with_prefixes(
                            &mut known_bindings,
                            &format!("{name}::{}", cname.as_str()),
                        );
                    }
                    count_const_writes_in_expr(
                        expr,
                        &c.name,
                        &mut const_write_counts,
                        &mut assigned_const_paths,
                        &mut mutated_simple_consts,
                    );
                }
                ControllerBodyItem::Action { action, .. } => {
                    count_const_writes_in_expr(
                        &action.body,
                        &c.name,
                        &mut const_write_counts,
                        &mut assigned_const_paths,
                        &mut mutated_simple_consts,
                    );
                }
                ControllerBodyItem::ClassMethod { method, .. } => {
                    count_const_writes_in_expr(
                        &method.body,
                        &c.name,
                        &mut const_write_counts,
                        &mut assigned_const_paths,
                        &mut mutated_simple_consts,
                    );
                }
                _ => {}
            }
        }
    }

    ConstIndex {
        known_classes,
        known_bindings,
        ancestors,
        const_write_counts,
        assigned_const_paths,
        mutated_simple_consts,
        app_redefines_class_factory,
    }
}

fn base_defines_class_method(app: &App, base: &ClassId, attr: &Symbol) -> bool {
    let mut visited = HashSet::default();
    let mut cur = Some(base.0.as_str().trim_start_matches("::").to_string());
    while let Some(name) = cur {
        if !visited.insert(name.clone()) {
            break;
        }
        let mut next_parent: Option<String> = None;
        for lc in &app.library_classes {
            if lc.name.0.as_str().trim_start_matches("::") == name {
                if lc
                    .methods
                    .iter()
                    .any(|m| m.receiver == MethodReceiver::Class && m.name == *attr)
                {
                    return true;
                }
                if next_parent.is_none()
                    && let Some(p) = &lc.parent
                {
                    next_parent = Some(p.0.as_str().trim_start_matches("::").to_string());
                }
            }
        }
        cur = next_parent;
    }
    false
}

/// Expand constant assignments of the shape `Sub = Base.factory(ConstOrSelf)`
/// when `Base.factory(param)` builds a subclass via
/// `Class.new(self) { define_singleton_method(:attr) { param } }`.
///
/// Materializes each eligible `Owner::Sub` as a real `LibraryClass` inheriting
/// from `Base` with `def self.<attr>; ::<ResolvedConst>; end`, rewrites
/// `Base.factory` to dispatch statically over the materialized subclasses,
/// and specializes `Base` instance methods reading `self.class.<attr>` via
/// `self.instance_of?(::Sub)` so AOT targets such as Spinel neither see
/// `Class.new(self)` nor dispatch dynamically on runtime `Module` values.
///
/// For targets that can execute the original factory / getter dynamically
/// (Ruby and JRuby), [`restore_runtime_fallbacks`] restores the original
/// bodies into the `else` branches during post-analyze lowering.
pub(super) fn expand_class_method_factories(
    app: &mut App,
    resolver: &crate::analyze::ConstResolver,
) {
    let has_candidate_factory = app.library_classes.iter().any(|lc| {
        !lc.is_module
            && lc
                .methods
                .iter()
                .any(|m| looks_like_factory_method_shape(m))
    });
    if !has_candidate_factory {
        return;
    }

    let index = collect_const_index(app);

    let mut class_method_def_counts: HashMap<(ClassId, Symbol), usize> = HashMap::default();
    for lc in &app.library_classes {
        if lc.is_module {
            continue;
        }
        for m in &lc.methods {
            if m.receiver == MethodReceiver::Class {
                *class_method_def_counts
                    .entry((lc.name.clone(), m.name.clone()))
                    .or_insert(0) += 1;
            }
        }
    }

    let index_ref = &index;
    let specs: Vec<ClassMethodFactorySpec> = app
        .library_classes
        .iter()
        .enumerate()
        .filter(|(_, lc)| !lc.is_module)
        .flat_map(|(lc_idx, lc)| {
            let counts = &class_method_def_counts;
            lc.methods.iter().filter_map(move |m| {
                if counts.get(&(lc.name.clone(), m.name.clone())) != Some(&1)
                    || lc.conditional_definitions.iter().any(|cd| cd.contains(m))
                {
                    return None;
                }
                extract_factory_spec(lc, lc_idx, m, index_ref, resolver)
            })
        })
        .collect();
    if specs.is_empty() {
        return;
    }

    let mut by_spec: Vec<Vec<FactorySpecialization>> = (0..specs.len()).map(|_| Vec::new()).collect();
    for owner_lc in &app.library_classes {
        let owner_str = owner_lc.name.0.as_str();
        for (const_name, const_expr) in &owner_lc.constants {
            // Decline materialization if this constant binding has any other write.
            if index
                .const_write_counts
                .get(&(owner_lc.name.clone(), const_name.clone()))
                != Some(&1)
            {
                continue;
            }
            let call = unwrap_single_seq(const_expr);
            let ExprNode::Send {
                recv: Some(recv),
                method,
                args,
                block: None,
                ..
            } = &*call.node
            else {
                continue;
            };
            if args.len() != 1 {
                continue;
            }
            let Some(resolved_recv) = resolve_expr_class(owner_str, recv, &index, resolver) else {
                continue;
            };
            let Some((spec_idx, _spec)) = specs.iter().enumerate().find(|(_, s)| {
                s.base.0.as_str() == resolved_recv && s.factory_method == *method
            }) else {
                continue;
            };
            let Some(arg_path) = resolve_arg_const_path(owner_str, &args[0], &index, resolver) else {
                continue;
            };
            let sub_name = format!("{owner_str}::{}", const_name.as_str());
            if index.known_classes.contains(&sub_name)
                || by_spec.iter().flatten().any(|s| s.sub_id.0.as_str() == sub_name)
            {
                continue;
            }
            by_spec[spec_idx].push(FactorySpecialization {
                owner: owner_lc.name.clone(),
                const_name: const_name.clone(),
                sub_id: ClassId(Symbol::from(sub_name.as_str())),
                arg_path,
                span: const_expr.span,
            });
        }
    }

    let mut removed_consts: HashSet<(ClassId, Symbol, Span)> = HashSet::default();
    let mut new_classes: Vec<LibraryClass> = Vec::new();
    let mut sites_by_base: HashMap<ClassId, Vec<BaseSubSpecialization>> = HashMap::default();
    let mut base_preexisting_attrs: HashMap<(ClassId, Symbol), bool> = HashMap::default();
    let mut aot_attrs_seen: HashSet<(ClassId, Symbol)> = HashSet::default();

    for (spec, mut sites) in specs.into_iter().zip(by_spec.into_iter()) {
        if sites.is_empty() {
            continue;
        }
        sites.sort_by(|a, b| a.sub_id.0.as_str().cmp(b.sub_id.0.as_str()));

        // Locate the exact defining opening and factory MethodDef before committing
        // any materialized subclasses or removing constant initializers.
        let Some(base_lc) = app.library_classes.get(spec.base_opening_idx) else {
            continue;
        };
        if base_lc.is_module || base_lc.name != spec.base {
            continue;
        }
        let Some(factory_method_idx) = base_lc.methods.iter().position(|m| {
            m.receiver == MethodReceiver::Class
                && m.name == spec.factory_method
                && m.name_span == spec.method_name_span
        }) else {
            continue;
        };

        for attr in &spec.attrs {
            base_preexisting_attrs
                .entry((spec.base.clone(), attr.clone()))
                .or_insert_with(|| base_defines_class_method(app, &spec.base, attr));
        }

        let base_span = app.library_classes[spec.base_opening_idx].methods[factory_method_idx]
            .name_span;

        for attr in &spec.attrs {
            let already = base_preexisting_attrs
                .get(&(spec.base.clone(), attr.clone()))
                .copied()
                .unwrap_or(false);
            if !already && aot_attrs_seen.insert((spec.base.clone(), attr.clone())) {
                app.class_method_factory_aot_attrs.push((
                    spec.base.clone(),
                    attr.clone(),
                    base_span,
                ));
            }
        }

        // Rewrite `Base.factory(param)` in the exact opening that defines it to
        // static AOT dispatch over the materialized subclasses, saving the original
        // factory body so Ruby/JRuby targets keep dynamic Class.new(self) freshness.
        let fm = &mut app.library_classes[spec.base_opening_idx].methods[factory_method_idx];
        let original_body = fm.body.clone();
        let span = fm.body.span;
        let mut branch = build_not_implemented_raise(
            span,
            format!(
                "dynamic {}.{} subclass factory is not supported",
                spec.base.0.as_str(),
                spec.factory_method.as_str()
            ),
        );
        for site in sites.iter().rev() {
            let self_matches_base = Expr::new(
                span,
                ExprNode::Send {
                    recv: Some(Expr::new(span, ExprNode::SelfRef)),
                    method: Symbol::from("equal?"),
                    args: vec![const_path_expr(span, spec.base.0.as_str())],
                    block: None,
                    parenthesized: true,
                },
            );
            let param_matches_arg = Expr::new(
                span,
                ExprNode::Send {
                    recv: Some(Expr::new(
                        span,
                        ExprNode::Var {
                            id: VarId(0),
                            name: spec.param_name.clone(),
                        },
                    )),
                    method: Symbol::from("equal?"),
                    args: vec![generated_const(span, site.arg_path.clone())],
                    block: None,
                    parenthesized: true,
                },
            );
            let cond = Expr::new(
                span,
                ExprNode::BoolOp {
                    op: BoolOpKind::And,
                    surface: BoolOpSurface::Symbol,
                    left: self_matches_base,
                    right: param_matches_arg,
                },
            );
            let then_branch = const_path_expr(span, site.sub_id.0.as_str());
            branch = Expr::new(
                span,
                ExprNode::If {
                    cond,
                    then_branch,
                    else_branch: branch,
                },
            );
        }
        fm.body = branch;
        app.class_method_factory_fallbacks
            .push(ClassMethodFactoryFallback {
                base: spec.base.clone(),
                method: spec.factory_method.clone(),
                receiver: MethodReceiver::Class,
                name_span: spec.method_name_span,
                original_body,
            });

        for site in &sites {
            removed_consts.insert((site.owner.clone(), site.const_name.clone(), site.span));
            let mut attr_values = HashMap::default();
            let methods: Vec<MethodDef> = spec
                .attrs
                .iter()
                .map(|attr| {
                    attr_values.insert(
                        attr.clone(),
                        SpecializedAttrValue::Const(site.arg_path.clone()),
                    );
                    MethodDef {
                        name: attr.clone(),
                        receiver: MethodReceiver::Class,
                        visibility: MethodVisibility::Public,
                        params: Vec::new(),
                        unsupported_formals: None,
                        has_anonymous_block: false,
                        block_param: None,
                        name_span: site.span,
                        body: generated_const(site.span, site.arg_path.clone()),
                        signature: None,
                        effects: EffectSet::pure(),
                        enclosing_class: None,
                        kind: AccessorKind::Method,
                        is_async: false,
                        mutates_self: false,
                    }
                })
                .collect();
            sites_by_base
                .entry(spec.base.clone())
                .or_default()
                .push(BaseSubSpecialization {
                    sub_id: site.sub_id.clone(),
                    attr_values,
                });
            new_classes.push(LibraryClass {
                name: site.sub_id.clone(),
                is_module: false,
                parent: Some(spec.base.clone()),
                parent_span: site.span,
                includes: Vec::new(),
                include_spans: Vec::new(),
                include_statements: Vec::new(),
                methods,
                nullable_columns: Vec::new(),
                unopened_name_segments: Vec::new(),
                origin: None,
                constants: Vec::new(),
                conditional_definitions: Vec::new(),
                unknown_calls: Vec::new(),
                class_ivar_initializers: Vec::new(),
            });
        }
    }

    // Specialize Base instance methods across all openings of each base,
    // using exact-class `self.instance_of?(::Sub)` checks for materialized
    // subclasses and any descendants whose inherited getter ownership is proven.
    let mut base_entries: Vec<(ClassId, Vec<BaseSubSpecialization>)> =
        sites_by_base.into_iter().collect();
    base_entries.sort_by(|a, b| a.0.0.as_str().cmp(b.0.0.as_str()));

    for (base, mut sub_sites) in base_entries {
        let descendant_sites =
            collect_proven_descendants(&app.library_classes, &sub_sites, &index, resolver);
        sub_sites.extend(descendant_sites);
        sub_sites.sort_by(|a, b| a.sub_id.0.as_str().cmp(b.sub_id.0.as_str()));
        let mut all_base_attrs: Vec<Symbol> = Vec::new();
        for site in &sub_sites {
            for attr in site.attr_values.keys() {
                if !all_base_attrs.contains(attr) {
                    all_base_attrs.push(attr.clone());
                }
            }
        }

        let mut new_fallbacks: Vec<ClassMethodFactoryFallback> = Vec::new();
        for base_lc in app
            .library_classes
            .iter_mut()
            .filter(|lc| !lc.is_module && lc.name == base)
        {
            for im in &mut base_lc.methods {
                if im.receiver != MethodReceiver::Instance {
                    continue;
                }
                let used_attrs = collect_used_self_class_attrs(&im.body, &all_base_attrs);
                if used_attrs.is_empty() {
                    continue;
                }
                let relevant_sites: Vec<&BaseSubSpecialization> = sub_sites
                    .iter()
                    .filter(|site| used_attrs.iter().any(|a| site.attr_values.contains_key(a)))
                    .collect();
                if relevant_sites.is_empty() {
                    continue;
                }

                let original_body = im.body.clone();
                let span = original_body.span;
                let base_has_all_used_attrs = used_attrs.iter().all(|a| {
                    base_preexisting_attrs
                        .get(&(base.clone(), a.clone()))
                        .copied()
                        .unwrap_or(false)
                });

                // Record original body so Ruby/JRuby targets restore native dispatch.
                new_fallbacks.push(ClassMethodFactoryFallback {
                    base: base.clone(),
                    method: im.name.clone(),
                    receiver: MethodReceiver::Instance,
                    name_span: im.name_span,
                    original_body: original_body.clone(),
                });

                let mut dispatch = if base_has_all_used_attrs {
                    original_body.clone()
                } else {
                    build_not_implemented_raise(
                        span,
                        format!(
                            "{}#{} requires a subclass created by a {} factory",
                            base.0.as_str(),
                            im.name.as_str(),
                            base.0.as_str(),
                        ),
                    )
                };

                for site in relevant_sites.iter().rev() {
                    let site_attr_map: HashMap<Symbol, SpecializedAttrValue> = used_attrs
                        .iter()
                        .filter_map(|a| {
                            site.attr_values
                                .get(a)
                                .map(|val| (a.clone(), val.clone()))
                        })
                        .collect();
                    let attr_locals =
                        collect_dominating_attr_locals(&original_body, im, &site_attr_map);
                    let mut cloned = original_body.clone();
                    substitute_attr_reads(
                        &mut cloned,
                        &attr_locals,
                        &site_attr_map,
                        &HashSet::default(),
                        true,
                    );
                    let cond = Expr::new(
                        span,
                        ExprNode::Send {
                            recv: Some(Expr::new(span, ExprNode::SelfRef)),
                            method: Symbol::from("instance_of?"),
                            args: vec![const_path_expr(span, site.sub_id.0.as_str())],
                            block: None,
                            parenthesized: true,
                        },
                    );
                    dispatch = Expr::new(
                        span,
                        ExprNode::If {
                            cond,
                            then_branch: cloned,
                            else_branch: dispatch,
                        },
                    );
                }
                im.body = dispatch;
            }
        }
        app.class_method_factory_fallbacks.extend(new_fallbacks);
    }

    if !removed_consts.is_empty() {
        for lc in &mut app.library_classes {
            let owner = lc.name.clone();
            lc.constants.retain(|(name, expr)| {
                !removed_consts.contains(&(owner.clone(), name.clone(), expr.span))
            });
        }
    }
    app.library_classes.extend(new_classes);
}

/// Find declared subclasses inheriting from a materialized factory subclass whose
/// getter ownership is statically proven (no override, unknown calls, conditional
/// defs, or dynamic include hooks along the chain down to the materialized subclass).
fn collect_proven_descendants(
    library_classes: &[LibraryClass],
    materialized: &[BaseSubSpecialization],
    index: &ConstIndex,
    resolver: &crate::analyze::ConstResolver,
) -> Vec<BaseSubSpecialization> {
    let mut openings_by_name: HashMap<String, Vec<&LibraryClass>> = HashMap::default();
    let mut parent_by_name: HashMap<String, String> = HashMap::default();
    for lc in library_classes {
        let cname = lc.name.0.as_str().trim_start_matches("::").to_string();
        openings_by_name.entry(cname.clone()).or_default().push(lc);
        if !lc.is_module
            && let Some(parent) = &lc.parent
            && !parent_by_name.contains_key(&cname)
        {
            let owner = cname.rsplit_once("::").map_or("", |(outer, _)| outer);
            let pstr = parent.0.as_str();
            let resolved = if !lc.parent_span.is_synthetic() {
                let path: Vec<Symbol> = if pstr.starts_with("::") {
                    let mut segs = vec![Symbol::from("")];
                    segs.extend(pstr.trim_start_matches("::").split("::").map(Symbol::from));
                    segs
                } else {
                    pstr.split("::").map(Symbol::from).collect()
                };
                resolver
                    .namespace(lc.parent_span, &path)
                    .map(|id| id.0.as_str().trim_start_matches("::").to_string())
                    .or_else(|| {
                        resolve_const_name(owner, &path, index)
                            .map(|s| s.trim_start_matches("::").to_string())
                    })
                    .unwrap_or_else(|| pstr.trim_start_matches("::").to_string())
            } else {
                pstr.trim_start_matches("::").to_string()
            };
            parent_by_name.insert(cname, resolved);
        }
    }

    let mat_by_name: HashMap<String, &BaseSubSpecialization> = materialized
        .iter()
        .map(|s| (s.sub_id.0.as_str().trim_start_matches("::").to_string(), s))
        .collect();

    let module_has_class_hooks = |mod_name: &str| -> bool {
        let Some(openings) = openings_by_name.get(mod_name) else {
            return true;
        };
        openings.iter().any(|m| {
            !m.unknown_calls.is_empty()
                || !m.conditional_definitions.is_empty()
                || m.methods.iter().any(|md| {
                    md.receiver == MethodReceiver::Class
                        && matches!(md.name.as_str(), "included" | "prepended" | "extended")
                })
        })
    };

    let class_preserves_attr = |cls_name: &str, attr: &Symbol| -> bool {
        let Some(openings) = openings_by_name.get(cls_name) else {
            return false;
        };
        for lc in openings {
            if !lc.unknown_calls.is_empty() || !lc.conditional_definitions.is_empty() {
                return false;
            }
            if lc
                .methods
                .iter()
                .any(|m| m.receiver == MethodReceiver::Class && m.name == *attr)
            {
                return false;
            }
            for inc in &lc.includes {
                let inc_name = inc.0.as_str().trim_start_matches("::");
                if module_has_class_hooks(inc_name) {
                    return false;
                }
            }
        }
        true
    };

    let mut seen_desc: HashSet<String> = HashSet::default();
    let mut out: Vec<BaseSubSpecialization> = Vec::new();
    for lc in library_classes {
        if lc.is_module {
            continue;
        }
        let desc_name = lc.name.0.as_str().trim_start_matches("::").to_string();
        if mat_by_name.contains_key(&desc_name) || !seen_desc.insert(desc_name.clone()) {
            continue;
        }
        let mut chain: Vec<String> = Vec::new();
        let mut visited: HashSet<String> = HashSet::default();
        let mut cur = desc_name.clone();
        let mut mat_ancestor: Option<&BaseSubSpecialization> = None;
        while visited.insert(cur.clone()) {
            chain.push(cur.clone());
            let Some(parent) = parent_by_name.get(&cur) else {
                break;
            };
            if let Some(site) = mat_by_name.get(parent) {
                mat_ancestor = Some(*site);
                break;
            }
            cur = parent.clone();
        }
        let Some(site) = mat_ancestor else {
            continue;
        };
        let mut inherited_attrs: HashMap<Symbol, SpecializedAttrValue> = HashMap::default();
        for (attr, val) in &site.attr_values {
            if chain.iter().all(|c| class_preserves_attr(c, attr)) {
                inherited_attrs.insert(attr.clone(), val.clone());
            } else {
                inherited_attrs.insert(
                    attr.clone(),
                    SpecializedAttrValue::ClassGetter {
                        class_path: rooted_const_path(&desc_name),
                        attr: attr.clone(),
                    },
                );
            }
        }
        if !inherited_attrs.is_empty() {
            out.push(BaseSubSpecialization {
                sub_id: ClassId(Symbol::from(desc_name.as_str())),
                attr_values: inherited_attrs,
            });
        }
    }
    out
}

/// Add base `def self.<attr>; nil; end` stubs only on AOT targets that need
/// concrete base class-method entries for `self.class.<attr>`.
pub(crate) fn install_aot_base_attrs(app: &mut App) {
    for (base, attr, base_span) in std::mem::take(&mut app.class_method_factory_aot_attrs) {
        if let Some(base_lc) = app
            .library_classes
            .iter_mut()
            .find(|lc| !lc.is_module && lc.name == base)
        {
            let already = base_lc
                .methods
                .iter()
                .any(|m| m.receiver == MethodReceiver::Class && m.name == attr);
            if !already {
                base_lc.methods.push(MethodDef {
                    name: attr,
                    receiver: MethodReceiver::Class,
                    visibility: MethodVisibility::Public,
                    params: Vec::new(),
                    unsupported_formals: None,
                    has_anonymous_block: false,
                    block_param: None,
                    name_span: base_span,
                    body: Expr::new(base_span, ExprNode::Lit { value: Literal::Nil }),
                    signature: None,
                    effects: EffectSet::pure(),
                    enclosing_class: None,
                    kind: AccessorKind::Method,
                    is_async: false,
                    mutates_self: false,
                });
            }
        }
    }
}

/// Restore original dynamic factory and base instance-method bodies for targets
/// that execute them natively (Ruby/JRuby). Restoring the whole factory body keeps
/// ordinary Ruby/JRuby `Base.factory(...)` calls returning fresh classes, while
/// materialized `Owner::Sub` constants remain real subclasses with static getters.
pub(crate) fn restore_runtime_fallbacks(app: &mut App, target: BuildTarget) {
    let fallbacks = std::mem::take(&mut app.class_method_factory_fallbacks);
    if !matches!(target, BuildTarget::Ruby | BuildTarget::Jruby) {
        return;
    }
    for fb in fallbacks {
        let mut restored = false;
        for base_lc in app
            .library_classes
            .iter_mut()
            .filter(|lc| !lc.is_module && lc.name == fb.base)
        {
            if let Some(m) = base_lc.methods.iter_mut().find(|m| {
                m.receiver == fb.receiver
                    && m.name == fb.method
                    && (fb.name_span.is_synthetic() || m.name_span == fb.name_span)
            }) {
                m.body = fb.original_body.clone();
                restored = true;
                break;
            }
        }
        if !restored && !fb.name_span.is_synthetic() {
            for base_lc in app
                .library_classes
                .iter_mut()
                .filter(|lc| !lc.is_module && lc.name == fb.base)
            {
                if let Some(m) = base_lc
                    .methods
                    .iter_mut()
                    .find(|m| m.receiver == fb.receiver && m.name == fb.method)
                {
                    m.body = fb.original_body.clone();
                    break;
                }
            }
        }
    }
}

fn unwrap_single_seq(mut e: &Expr) -> &Expr {
    while let ExprNode::Seq { exprs } = &*e.node {
        if exprs.len() == 1 {
            e = &exprs[0];
        } else {
            break;
        }
    }
    e
}

fn looks_like_factory_method_shape(m: &MethodDef) -> bool {
    if m.receiver != MethodReceiver::Class || m.params.len() != 1 {
        return false;
    }
    let call = unwrap_single_seq(&m.body);
    matches!(
        &*call.node,
        ExprNode::Send {
            recv: Some(_),
            method,
            args,
            block: Some(_),
            ..
        } if method.as_str() == "new" && args.len() == 1
    )
}

fn extract_factory_spec(
    lc: &LibraryClass,
    base_opening_idx: usize,
    m: &MethodDef,
    index: &ConstIndex,
    resolver: &crate::analyze::ConstResolver,
) -> Option<ClassMethodFactorySpec> {
    if m.receiver != MethodReceiver::Class
        || m.params.len() != 1
        || m.block_param.is_some()
        || m.has_anonymous_block
        || m.unsupported_formals.is_some()
    {
        return None;
    }
    let p = &m.params[0];
    if p.default.is_some() || p.keyword || p.rest || p.forwarding || p.name.as_str().is_empty() {
        return None;
    }
    let param_name = p.name.clone();

    let call = unwrap_single_seq(&m.body);
    let ExprNode::Send {
        recv: Some(recv),
        method,
        args,
        block: Some(block),
        ..
    } = &*call.node
    else {
        return None;
    };
    if method.as_str() != "new" || args.len() != 1 {
        return None;
    }
    let is_class_const = matches!(
        &*recv.node,
        ExprNode::Const { path }
            if path.iter().filter(|s| !s.as_str().is_empty()).map(|s| s.as_str()).eq(["Class"])
                && !index.app_redefines_class_factory
                && if !recv.span.is_synthetic() {
                    resolver.is_runtime_class(recv.span, path, "Class")
                } else {
                    resolve_const_name(lc.name.0.as_str(), path, index).is_none()
                }
    );
    if !is_class_const {
        return None;
    }
    let super_matches_self = match &*args[0].node {
        ExprNode::SelfRef => true,
        ExprNode::Const { path } => {
            if !args[0].span.is_synthetic() {
                resolver
                    .namespace(args[0].span, path)
                    .is_some_and(|id| id == &lc.name)
            } else {
                resolve_const_name(lc.name.0.as_str(), path, index)
                    .is_some_and(|resolved| resolved == lc.name.0.as_str())
            }
        }
        _ => false,
    };
    if !super_matches_self {
        return None;
    }

    let ExprNode::Lambda {
        params,
        extra_params,
        rest_param,
        block_param,
        body,
        ..
    } = &*block.node
    else {
        return None;
    };
    if !params.is_empty()
        || !extra_params.is_empty()
        || rest_param.is_some()
        || block_param.is_some()
    {
        return None;
    }

    let stmts: &[Expr] = match &*body.node {
        ExprNode::Seq { exprs } => exprs.as_slice(),
        _ => std::slice::from_ref(body),
    };
    if stmts.is_empty() {
        return None;
    }
    let mut attrs = Vec::new();
    for stmt in stmts {
        let stmt = unwrap_single_seq(stmt);
        let ExprNode::Send {
            recv,
            method,
            args,
            block: Some(getter_block),
            ..
        } = &*stmt.node
        else {
            return None;
        };
        if method.as_str() != "define_singleton_method" || args.len() != 1 {
            return None;
        }
        if let Some(r) = recv
            && !matches!(&*r.node, ExprNode::SelfRef)
        {
            return None;
        }
        let ExprNode::Lit {
            value: Literal::Sym { value: attr_name },
        } = &*args[0].node
        else {
            return None;
        };
        let ExprNode::Lambda {
            params: gp,
            extra_params: gep,
            rest_param: grp,
            block_param: gbp,
            body: gb,
            ..
        } = &*getter_block.node
        else {
            return None;
        };
        if !gp.is_empty() || !gep.is_empty() || grp.is_some() || gbp.is_some() {
            return None;
        }
        let ExprNode::Var { name, .. } = &*unwrap_single_seq(gb).node else {
            return None;
        };
        if *name != param_name {
            return None;
        }
        attrs.push(attr_name.clone());
    }

    Some(ClassMethodFactorySpec {
        base: lc.name.clone(),
        base_opening_idx,
        factory_method: m.name.clone(),
        method_name_span: m.name_span,
        param_name,
        attrs,
    })
}

fn lookup_member_in_ancestors(
    scope: &str,
    member: &str,
    index: &ConstIndex,
) -> Option<String> {
    let mut visited = HashSet::default();
    let mut queue = std::collections::VecDeque::new();
    queue.push_back(scope.to_string());
    while let Some(cur) = queue.pop_front() {
        if !visited.insert(cur.clone()) {
            continue;
        }
        let candidate = format!("{cur}::{member}");
        if index.known_bindings.contains(&candidate) {
            return Some(candidate);
        }
        if let Some(ancs) = index.ancestors.get(&cur) {
            for anc in ancs {
                if !visited.contains(anc) {
                    queue.push_back(anc.clone());
                }
            }
        }
    }
    None
}

fn resolve_const_name(owner: &str, path: &[Symbol], index: &ConstIndex) -> Option<String> {
    let rooted = path.first().is_some_and(|s| s.as_str().is_empty());
    let parts: Vec<&str> = path
        .iter()
        .map(|s| s.as_str())
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        return None;
    }

    let head = parts[0];
    let mut resolved = if rooted {
        index
            .known_bindings
            .contains(head)
            .then(|| head.to_string())?
    } else {
        // 1. Lexical enclosing scopes (innermost to outermost, excluding Object).
        let mut found = None;
        let mut scope = owner;
        while !scope.is_empty() {
            let candidate = format!("{scope}::{head}");
            if index.known_bindings.contains(&candidate) {
                found = Some(candidate);
                break;
            }
            scope = scope.rsplit_once("::").map_or("", |(outer, _)| outer);
        }
        // 2. Owner's ancestors (included modules / superclasses).
        if found.is_none() && !owner.is_empty() {
            found = lookup_member_in_ancestors(owner, head, index);
        }
        // 3. Top-level Object scope.
        if found.is_none() && index.known_bindings.contains(head) {
            found = Some(head.to_string());
        }
        found?
    };

    for seg in &parts[1..] {
        resolved = lookup_member_in_ancestors(&resolved, seg, index)?;
    }
    Some(resolved)
}

fn resolve_expr_class(
    owner: &str,
    expr: &Expr,
    index: &ConstIndex,
    resolver: &crate::analyze::ConstResolver,
) -> Option<String> {
    match &*expr.node {
        ExprNode::SelfRef => index.known_classes.contains(owner).then(|| owner.to_string()),
        ExprNode::Const { path } => {
            let resolved = if !expr.span.is_synthetic() {
                resolver
                    .namespace(expr.span, path)
                    .map(|id| id.0.as_str().to_string())
            } else {
                resolve_const_name(owner, path, index)
            }?;
            index.known_classes.contains(&resolved).then_some(resolved)
        }
        _ => None,
    }
}

fn rooted_const_path(qualified: &str) -> Vec<Symbol> {
    let mut out = vec![Symbol::from("")];
    out.extend(
        qualified
            .split("::")
            .filter(|s| !s.is_empty())
            .map(Symbol::from),
    );
    out
}

fn is_immutable_namespace_binding(qualified: &str, index: &ConstIndex) -> bool {
    let clean = qualified.trim_start_matches("::");
    if clean.is_empty() {
        return false;
    }
    // Check every namespace prefix (`Holder`, `Holder::Arg`, ...) and each
    // simple segment name so rebinding any enclosing namespace (e.g.
    // `Object.const_set(:Holder, replacement)`) disqualifies the site.
    let mut prefix = String::new();
    for seg in clean.split("::").filter(|s| !s.is_empty()) {
        if !prefix.is_empty() {
            prefix.push_str("::");
        }
        prefix.push_str(seg);
        if index.assigned_const_paths.contains(&prefix)
            || index.mutated_simple_consts.contains(seg)
        {
            return false;
        }
    }
    true
}

fn resolve_arg_const_path(
    owner: &str,
    arg: &Expr,
    index: &ConstIndex,
    resolver: &crate::analyze::ConstResolver,
) -> Option<Vec<Symbol>> {
    match &*arg.node {
        ExprNode::SelfRef => {
            let clean = owner.trim_start_matches("::");
            (index.known_classes.contains(clean) && is_immutable_namespace_binding(clean, index))
                .then(|| rooted_const_path(clean))
        }
        ExprNode::Const { path } => {
            // Decline if the written constant itself is an assigned value/alias constant
            // (e.g. `ARG = String` or `ARG = 42`), which can be rebound after boot.
            let written_clean: String = path
                .iter()
                .map(|s| s.as_str())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("::");
            if written_clean.is_empty() {
                return None;
            }
            if !is_immutable_namespace_binding(&written_clean, index) {
                return None;
            }
            if let Some(written_resolved) = resolve_const_name(owner, path, index)
                && !is_immutable_namespace_binding(&written_resolved, index)
            {
                return None;
            }

            let resolved: String = if !arg.span.is_synthetic() {
                if let Some(ns) = resolver.namespace(arg.span, path) {
                    ns.0.as_str().trim_start_matches("::").to_string()
                } else if path.first().is_some_and(|s| s.as_str().is_empty())
                    && crate::analyze::is_core_runtime_namespace(&written_clean)
                {
                    written_clean.clone()
                } else {
                    return None;
                }
            } else if path.first().is_some_and(|s| s.as_str().is_empty()) {
                if index.known_classes.contains(&written_clean)
                    || crate::analyze::is_core_runtime_namespace(&written_clean)
                {
                    written_clean.clone()
                } else {
                    return None;
                }
            } else {
                let candidate = resolve_const_name(owner, path, index)?;
                let clean = candidate.trim_start_matches("::").to_string();
                if index.known_classes.contains(&clean)
                    || crate::analyze::is_core_runtime_namespace(&clean)
                {
                    clean
                } else {
                    return None;
                }
            };
            is_immutable_namespace_binding(&resolved, index)
                .then(|| rooted_const_path(&resolved))
        }
        _ => None,
    }
}

fn generated_const(span: Span, path: Vec<Symbol>) -> Expr {
    let mut e = Expr::new(span, ExprNode::Const { path });
    e.decisions |= crate::expr::GENERATED_CONST_REF;
    e
}

fn const_path_expr(span: Span, qualified: &str) -> Expr {
    generated_const(span, rooted_const_path(qualified))
}

fn build_not_implemented_raise(span: Span, msg: String) -> Expr {
    Expr::new(
        span,
        ExprNode::Send {
            recv: None,
            method: Symbol::from("raise"),
            args: vec![
                generated_const(span, vec![Symbol::from(""), Symbol::from("NotImplementedError")]),
                Expr::new(span, ExprNode::Lit { value: Literal::Str { value: msg } }),
            ],
            block: None,
            parenthesized: false,
        },
    )
}

fn is_self_class_attr(e: &Expr, attrs: &[Symbol]) -> Option<Symbol> {
    let ExprNode::Send {
        recv: Some(recv),
        method,
        args,
        block: None,
        ..
    } = &*e.node
    else {
        return None;
    };
    if !args.is_empty() || !attrs.contains(method) {
        return None;
    }
    let ExprNode::Send {
        recv: class_recv,
        method: class_m,
        args: class_args,
        block: None,
        ..
    } = &*recv.node
    else {
        return None;
    };
    if class_m.as_str() != "class" || !class_args.is_empty() {
        return None;
    }
    if let Some(r) = class_recv
        && !matches!(&*r.node, ExprNode::SelfRef)
    {
        return None;
    }
    Some(method.clone())
}

fn specialized_attr_expr(span: Span, value: &SpecializedAttrValue) -> Expr {
    match value {
        SpecializedAttrValue::Const(path) => generated_const(span, path.clone()),
        SpecializedAttrValue::ClassGetter { class_path, attr } => Expr::new(
            span,
            ExprNode::Send {
                recv: Some(generated_const(span, class_path.clone())),
                method: attr.clone(),
                args: Vec::new(),
                block: None,
                parenthesized: false,
            },
        ),
    }
}

fn is_self_class_attr_in_map<'a>(
    e: &Expr,
    attr_map: &'a HashMap<Symbol, SpecializedAttrValue>,
) -> Option<&'a SpecializedAttrValue> {
    let ExprNode::Send {
        recv: Some(recv),
        method,
        args,
        block: None,
        ..
    } = &*e.node
    else {
        return None;
    };
    if !args.is_empty() {
        return None;
    }
    let replacement = attr_map.get(method)?;
    let ExprNode::Send {
        recv: class_recv,
        method: class_m,
        args: class_args,
        block: None,
        ..
    } = &*recv.node
    else {
        return None;
    };
    if class_m.as_str() != "class" || !class_args.is_empty() {
        return None;
    }
    if let Some(r) = class_recv
        && !matches!(&*r.node, ExprNode::SelfRef)
    {
        return None;
    }
    Some(replacement)
}

fn is_defined_expr(e: &Expr) -> bool {
    matches!(&*e.node, ExprNode::Defined { .. })
        || matches!(
            &*e.node,
            ExprNode::Send {
                recv: None,
                method,
                block: None,
                ..
            } if method.as_str() == "defined?"
        )
}

/// True only for block-taking calls whose block is proven to execute with the
/// enclosing method's `self` unchanged (not `Other.new.instance_eval { ... }`
/// or an arbitrary helper that may `instance_exec` the block on another receiver).
fn block_preserves_self(recv: Option<&Expr>, method: &Symbol) -> bool {
    match recv {
        None => matches!(
            method.as_str(),
            "instance_eval" | "instance_exec" | "tap" | "then" | "yield_self" | "loop"
        ),
        Some(r) if matches!(&*r.node, ExprNode::SelfRef) => matches!(
            method.as_str(),
            "instance_eval" | "instance_exec" | "tap" | "then" | "yield_self"
        ),
        Some(r)
            if matches!(
                &*r.node,
                ExprNode::Array { .. }
                    | ExprNode::Hash { .. }
                    | ExprNode::Range { .. }
                    | ExprNode::Lit {
                        value: Literal::Int { .. }
                    }
            ) =>
        {
            matches!(
                method.as_str(),
                "each"
                    | "each_with_index"
                    | "each_with_object"
                    | "map"
                    | "collect"
                    | "select"
                    | "filter"
                    | "reject"
                    | "find"
                    | "detect"
                    | "any?"
                    | "all?"
                    | "none?"
                    | "one?"
                    | "count"
                    | "inject"
                    | "reduce"
                    | "flat_map"
                    | "collect_concat"
                    | "sort_by"
                    | "group_by"
                    | "times"
                    | "upto"
                    | "downto"
                    | "step"
                    | "tap"
                    | "then"
                    | "yield_self"
            )
        }
        _ => false,
    }
}

fn collect_used_self_class_attrs(root: &Expr, attrs: &[Symbol]) -> Vec<Symbol> {
    fn walk(e: &Expr, attrs: &[Symbol], out: &mut Vec<Symbol>) {
        if is_defined_expr(e) {
            return;
        }
        if let Some(attr) = is_self_class_attr(e, attrs) {
            if !out.contains(&attr) {
                out.push(attr);
            }
            return;
        }
        match &*e.node {
            ExprNode::Send {
                recv,
                method,
                args,
                block: Some(block),
                ..
            } => {
                if let Some(r) = recv {
                    walk(r, attrs, out);
                }
                for a in args {
                    walk(a, attrs, out);
                }
                if block_preserves_self(recv.as_ref(), method) {
                    if let ExprNode::Lambda {
                        extra_params, body, ..
                    } = &*block.node
                    {
                        for p in extra_params {
                            if let Some(d) = &p.default {
                                walk(d, attrs, out);
                            }
                        }
                        walk(body, attrs, out);
                    } else {
                        walk(block, attrs, out);
                    }
                }
                return;
            }
            ExprNode::Lambda { .. } => {
                // Standalone proc/lambda values can be passed to `instance_exec`
                // on another receiver, where both defaults and body run with
                // that receiver as `self`.
                return;
            }
            _ => {}
        }
        e.node.for_each_child(&mut |c| walk(c, attrs, out));
    }
    let mut out = Vec::new();
    walk(root, attrs, &mut out);
    out
}

fn collect_pattern_writes(
    pattern: &Pattern,
    shadowed: &HashSet<Symbol>,
    writes: &mut HashMap<Symbol, usize>,
) {
    match pattern {
        Pattern::Bind { name } if !shadowed.contains(name) => {
            *writes.entry(name.clone()).or_insert(0) += 1;
        }
        Pattern::Array { elems, rest } => {
            for elem in elems {
                collect_pattern_writes(elem, shadowed, writes);
            }
            if let Some(name) = rest
                && !shadowed.contains(name)
            {
                *writes.entry(name.clone()).or_insert(0) += 1;
            }
        }
        Pattern::Record { fields, .. } => {
            for (_, p) in fields {
                collect_pattern_writes(p, shadowed, writes);
            }
        }
        _ => {}
    }
}

fn collect_match_pattern_writes(
    pattern: &MatchPattern,
    shadowed: &HashSet<Symbol>,
    writes: &mut HashMap<Symbol, usize>,
) {
    match pattern {
        MatchPattern::Bind { name } if !shadowed.contains(name) => {
            *writes.entry(name.clone()).or_insert(0) += 1;
        }
        MatchPattern::Capture { pattern, name } => {
            collect_match_pattern_writes(pattern, shadowed, writes);
            if !shadowed.contains(name) {
                *writes.entry(name.clone()).or_insert(0) += 1;
            }
        }
        MatchPattern::Alt { alternatives } => {
            for alt in alternatives {
                collect_match_pattern_writes(alt, shadowed, writes);
            }
        }
        MatchPattern::Array {
            pre, rest, post, ..
        } => {
            for p in pre {
                collect_match_pattern_writes(p, shadowed, writes);
            }
            if let Some(Some(name)) = rest
                && !shadowed.contains(name)
            {
                *writes.entry(name.clone()).or_insert(0) += 1;
            }
            for p in post {
                collect_match_pattern_writes(p, shadowed, writes);
            }
        }
        MatchPattern::Find {
            pre_rest,
            middle,
            post_rest,
            ..
        } => {
            if let Some(name) = pre_rest
                && !shadowed.contains(name)
            {
                *writes.entry(name.clone()).or_insert(0) += 1;
            }
            for p in middle {
                collect_match_pattern_writes(p, shadowed, writes);
            }
            if let Some(name) = post_rest
                && !shadowed.contains(name)
            {
                *writes.entry(name.clone()).or_insert(0) += 1;
            }
        }
        MatchPattern::Hash { pairs, rest, .. } => {
            for (k, v) in pairs {
                match v {
                    Some(p) => collect_match_pattern_writes(p, shadowed, writes),
                    None if !shadowed.contains(k) => {
                        *writes.entry(k.clone()).or_insert(0) += 1;
                    }
                    None => {}
                }
            }
            if let Some(HashRest::Collect { name }) = rest
                && !shadowed.contains(name)
            {
                *writes.entry(name.clone()).or_insert(0) += 1;
            }
        }
        _ => {}
    }
}

fn lambda_shadowed(
    base: &HashSet<Symbol>,
    params: &[Symbol],
    extra_params: &[crate::dialect::Param],
    rest_param: &Option<Symbol>,
    block_param: &Option<Symbol>,
    block_locals: &[Symbol],
) -> HashSet<Symbol> {
    let mut inner = base.clone();
    for p in params {
        inner.insert(p.clone());
    }
    for p in extra_params {
        inner.insert(p.name.clone());
    }
    if let Some(r) = rest_param {
        inner.insert(r.clone());
    }
    if let Some(b) = block_param {
        inner.insert(b.clone());
    }
    for l in block_locals {
        inner.insert(l.clone());
    }
    inner
}

fn count_reads_and_writes(
    e: &Expr,
    shadowed: &HashSet<Symbol>,
    reads: &mut HashMap<Symbol, usize>,
    writes: &mut HashMap<Symbol, usize>,
) {
    match &*e.node {
        ExprNode::Var { name, .. } => {
            if !shadowed.contains(name) {
                *reads.entry(name.clone()).or_insert(0) += 1;
            }
            return;
        }
        ExprNode::Assign { target, value } => {
            if let LValue::Var { name, .. } = target
                && !shadowed.contains(name)
            {
                *writes.entry(name.clone()).or_insert(0) += 1;
            }
            match target {
                LValue::Attr { recv, .. } => {
                    count_reads_and_writes(recv, shadowed, reads, writes);
                }
                LValue::Index { recv, index } => {
                    count_reads_and_writes(recv, shadowed, reads, writes);
                    count_reads_and_writes(index, shadowed, reads, writes);
                }
                _ => {}
            }
            count_reads_and_writes(value, shadowed, reads, writes);
            return;
        }
        ExprNode::OpAssign { target, value, .. } => {
            if let LValue::Var { name, .. } = target
                && !shadowed.contains(name)
            {
                *writes.entry(name.clone()).or_insert(0) += 1;
                *reads.entry(name.clone()).or_insert(0) += 1;
            }
            match target {
                LValue::Attr { recv, .. } => {
                    count_reads_and_writes(recv, shadowed, reads, writes);
                }
                LValue::Index { recv, index } => {
                    count_reads_and_writes(recv, shadowed, reads, writes);
                    count_reads_and_writes(index, shadowed, reads, writes);
                }
                _ => {}
            }
            count_reads_and_writes(value, shadowed, reads, writes);
            return;
        }
        ExprNode::MultiAssign { targets, value } => {
            for t in targets {
                if let LValue::Var { name, .. } = t
                    && !shadowed.contains(name)
                {
                    *writes.entry(name.clone()).or_insert(0) += 1;
                }
                match t {
                    LValue::Attr { recv, .. } => {
                        count_reads_and_writes(recv, shadowed, reads, writes);
                    }
                    LValue::Index { recv, index } => {
                        count_reads_and_writes(recv, shadowed, reads, writes);
                        count_reads_and_writes(index, shadowed, reads, writes);
                    }
                    _ => {}
                }
            }
            count_reads_and_writes(value, shadowed, reads, writes);
            return;
        }
        ExprNode::BeginRescue {
            body,
            rescues,
            else_branch,
            ensure,
            ..
        } => {
            count_reads_and_writes(body, shadowed, reads, writes);
            for r in rescues {
                for c in &r.classes {
                    count_reads_and_writes(c, shadowed, reads, writes);
                }
                if let Some(binding) = &r.binding
                    && !shadowed.contains(binding)
                {
                    *writes.entry(binding.clone()).or_insert(0) += 1;
                }
                count_reads_and_writes(&r.body, shadowed, reads, writes);
            }
            if let Some(el) = else_branch {
                count_reads_and_writes(el, shadowed, reads, writes);
            }
            if let Some(en) = ensure {
                count_reads_and_writes(en, shadowed, reads, writes);
            }
            return;
        }
        ExprNode::Case { scrutinee, arms } => {
            count_reads_and_writes(scrutinee, shadowed, reads, writes);
            for arm in arms {
                collect_pattern_writes(&arm.pattern, shadowed, writes);
                if let Pattern::Expr { expr } = &arm.pattern {
                    count_reads_and_writes(expr, shadowed, reads, writes);
                }
                if let Some(g) = &arm.guard {
                    count_reads_and_writes(g, shadowed, reads, writes);
                }
                count_reads_and_writes(&arm.body, shadowed, reads, writes);
            }
            return;
        }
        ExprNode::CaseMatch {
            scrutinee,
            arms,
            else_body,
        } => {
            count_reads_and_writes(scrutinee, shadowed, reads, writes);
            for arm in arms {
                collect_match_pattern_writes(&arm.pattern, shadowed, writes);
                arm.pattern
                    .for_each_expr(&mut |ex| count_reads_and_writes(ex, shadowed, reads, writes));
                if let Some((_, g)) = &arm.guard {
                    count_reads_and_writes(g, shadowed, reads, writes);
                }
                count_reads_and_writes(&arm.body, shadowed, reads, writes);
            }
            if let Some(el) = else_body {
                count_reads_and_writes(el, shadowed, reads, writes);
            }
            return;
        }
        ExprNode::MatchPredicate { value, pattern }
        | ExprNode::MatchRequired { value, pattern } => {
            count_reads_and_writes(value, shadowed, reads, writes);
            collect_match_pattern_writes(pattern, shadowed, writes);
            pattern.for_each_expr(&mut |ex| count_reads_and_writes(ex, shadowed, reads, writes));
            return;
        }
        ExprNode::Let { name, value, body, .. } => {
            count_reads_and_writes(value, shadowed, reads, writes);
            let mut inner = shadowed.clone();
            inner.insert(name.clone());
            count_reads_and_writes(body, &inner, reads, writes);
            return;
        }
        ExprNode::Lambda {
            params,
            extra_params,
            rest_param,
            block_param,
            block_locals,
            body,
            ..
        } => {
            for p in extra_params {
                if let Some(d) = &p.default {
                    count_reads_and_writes(d, shadowed, reads, writes);
                }
            }
            let inner = lambda_shadowed(
                shadowed,
                params,
                extra_params,
                rest_param,
                block_param,
                block_locals,
            );
            count_reads_and_writes(body, &inner, reads, writes);
            return;
        }
        _ => {}
    }
    e.node
        .for_each_child(&mut |c| count_reads_and_writes(c, shadowed, reads, writes));
}

/// Collect locals `x` whose sole write is a direct statement `x = self.class.<attr>`
/// inside a `Seq` (with unchanged `self`) and whose every read occurs in strictly
/// later statements of that same `Seq`, proving the assignment executes before every
/// replaced read. Locals queried by `defined?(x)` are excluded so `defined?(x)`
/// continues returning `"local-variable"` instead of `"constant"`.
fn collect_dominating_attr_locals(
    root: &Expr,
    method: &MethodDef,
    attr_map: &HashMap<Symbol, SpecializedAttrValue>,
) -> HashMap<Symbol, Vec<Symbol>> {
    let mut param_names = HashSet::default();
    for p in &method.params {
        param_names.insert(p.name.clone());
    }
    if let Some(bp) = &method.block_param {
        param_names.insert(bp.name.clone());
    }

    let empty = HashSet::default();
    let mut total_reads: HashMap<Symbol, usize> = Default::default();
    let mut total_writes: HashMap<Symbol, usize> = Default::default();
    count_reads_and_writes(root, &empty, &mut total_reads, &mut total_writes);

    let mut defined_locals: HashSet<Symbol> = HashSet::default();
    fn collect_defined_locals(
        e: &Expr,
        shadowed: &HashSet<Symbol>,
        out: &mut HashSet<Symbol>,
    ) {
        match &*e.node {
            ExprNode::Send {
                recv: None,
                method,
                args,
                block: None,
                ..
            } if method.as_str() == "defined?" => {
                for a in args {
                    if let ExprNode::Var { name, .. } = &*a.node
                        && !shadowed.contains(name)
                    {
                        out.insert(name.clone());
                    }
                }
                return;
            }
            ExprNode::Defined { operand } => {
                fn collect_vars_in_defined(
                    e: &Expr,
                    shadowed: &HashSet<Symbol>,
                    out: &mut HashSet<Symbol>,
                ) {
                    match &*e.node {
                        ExprNode::Var { name, .. } => {
                            if !shadowed.contains(name) {
                                out.insert(name.clone());
                            }
                            return;
                        }
                        ExprNode::Let { name, value, body, .. } => {
                            collect_vars_in_defined(value, shadowed, out);
                            let mut inner = shadowed.clone();
                            inner.insert(name.clone());
                            collect_vars_in_defined(body, &inner, out);
                            return;
                        }
                        ExprNode::Lambda {
                            params,
                            extra_params,
                            rest_param,
                            block_param,
                            block_locals,
                            body,
                            ..
                        } => {
                            for p in extra_params {
                                if let Some(d) = &p.default {
                                    collect_vars_in_defined(d, shadowed, out);
                                }
                            }
                            let inner = lambda_shadowed(
                                shadowed,
                                params,
                                extra_params,
                                rest_param,
                                block_param,
                                block_locals,
                            );
                            collect_vars_in_defined(body, &inner, out);
                            return;
                        }
                        ExprNode::Defined { operand } => {
                            collect_vars_in_defined(operand, shadowed, out);
                            return;
                        }
                        _ => {}
                    }
                    e.node
                        .for_each_child(&mut |c| collect_vars_in_defined(c, shadowed, out));
                }
                collect_vars_in_defined(operand, shadowed, out);
                return;
            }
            ExprNode::Let { name, value, body, .. } => {
                collect_defined_locals(value, shadowed, out);
                let mut inner = shadowed.clone();
                inner.insert(name.clone());
                collect_defined_locals(body, &inner, out);
                return;
            }
            ExprNode::Lambda {
                params,
                extra_params,
                rest_param,
                block_param,
                block_locals,
                body,
                ..
            } => {
                for p in extra_params {
                    if let Some(d) = &p.default {
                        collect_defined_locals(d, shadowed, out);
                    }
                }
                let inner = lambda_shadowed(
                    shadowed,
                    params,
                    extra_params,
                    rest_param,
                    block_param,
                    block_locals,
                );
                collect_defined_locals(body, &inner, out);
                return;
            }
            _ => {}
        }
        e.node
            .for_each_child(&mut |c| collect_defined_locals(c, shadowed, out));
    }
    collect_defined_locals(root, &empty, &mut defined_locals);

    fn walk_seqs(
        e: &Expr,
        shadowed: &HashSet<Symbol>,
        param_names: &HashSet<Symbol>,
        defined_locals: &HashSet<Symbol>,
        total_reads: &HashMap<Symbol, usize>,
        total_writes: &HashMap<Symbol, usize>,
        attr_map: &HashMap<Symbol, SpecializedAttrValue>,
        same_self: bool,
        out: &mut HashMap<Symbol, Vec<Symbol>>,
    ) {
        if is_defined_expr(e) {
            return;
        }
        match &*e.node {
            ExprNode::Seq { exprs } => {
                for (idx, stmt) in exprs.iter().enumerate() {
                    if same_self
                        && let ExprNode::Assign {
                            target: LValue::Var { name, .. },
                            value,
                        } = &*stmt.node
                        && !shadowed.contains(name)
                        && !param_names.contains(name)
                        && !defined_locals.contains(name)
                        && total_writes.get(name) == Some(&1)
                        && let Some(SpecializedAttrValue::Const(replacement)) =
                            is_self_class_attr_in_map(value, attr_map)
                    {
                        let mut tail_reads = HashMap::default();
                        let mut tail_writes = HashMap::default();
                        for later in &exprs[idx + 1..] {
                            count_reads_and_writes(
                                later,
                                shadowed,
                                &mut tail_reads,
                                &mut tail_writes,
                            );
                        }
                        let all_reads = total_reads.get(name).copied().unwrap_or(0);
                        let dominated_reads = tail_reads.get(name).copied().unwrap_or(0);
                        if dominated_reads == all_reads {
                            out.insert(name.clone(), replacement.clone());
                        }
                    }
                    walk_seqs(
                        stmt,
                        shadowed,
                        param_names,
                        defined_locals,
                        total_reads,
                        total_writes,
                        attr_map,
                        same_self,
                        out,
                    );
                }
            }
            ExprNode::Send {
                recv,
                method,
                args,
                block: Some(block),
                ..
            } => {
                if let Some(r) = recv {
                    walk_seqs(
                        r,
                        shadowed,
                        param_names,
                        defined_locals,
                        total_reads,
                        total_writes,
                        attr_map,
                        same_self,
                        out,
                    );
                }
                for a in args {
                    walk_seqs(
                        a,
                        shadowed,
                        param_names,
                        defined_locals,
                        total_reads,
                        total_writes,
                        attr_map,
                        same_self,
                        out,
                    );
                }
                let block_same_self = same_self && block_preserves_self(recv.as_ref(), method);
                if let ExprNode::Lambda {
                    params,
                    extra_params,
                    rest_param,
                    block_param,
                    block_locals,
                    body,
                    ..
                } = &*block.node
                {
                    for p in extra_params {
                        if let Some(d) = &p.default {
                            walk_seqs(
                                d,
                                shadowed,
                                param_names,
                                defined_locals,
                                total_reads,
                                total_writes,
                                attr_map,
                                block_same_self,
                                out,
                            );
                        }
                    }
                    let inner = lambda_shadowed(
                        shadowed,
                        params,
                        extra_params,
                        rest_param,
                        block_param,
                        block_locals,
                    );
                    walk_seqs(
                        body,
                        &inner,
                        param_names,
                        defined_locals,
                        total_reads,
                        total_writes,
                        attr_map,
                        block_same_self,
                        out,
                    );
                } else {
                    walk_seqs(
                        block,
                        shadowed,
                        param_names,
                        defined_locals,
                        total_reads,
                        total_writes,
                        attr_map,
                        block_same_self,
                        out,
                    );
                }
            }
            ExprNode::Let { name, value, body, .. } => {
                walk_seqs(
                    value,
                    shadowed,
                    param_names,
                    defined_locals,
                    total_reads,
                    total_writes,
                    attr_map,
                    same_self,
                    out,
                );
                let mut inner = shadowed.clone();
                inner.insert(name.clone());
                walk_seqs(
                    body,
                    &inner,
                    param_names,
                    defined_locals,
                    total_reads,
                    total_writes,
                    attr_map,
                    same_self,
                    out,
                );
            }
            ExprNode::Lambda {
                params,
                extra_params,
                rest_param,
                block_param,
                block_locals,
                body,
                ..
            } => {
                for p in extra_params {
                    if let Some(d) = &p.default {
                        walk_seqs(
                            d,
                            shadowed,
                            param_names,
                            defined_locals,
                            total_reads,
                            total_writes,
                            attr_map,
                            false,
                            out,
                        );
                    }
                }
                let inner = lambda_shadowed(
                    shadowed,
                    params,
                    extra_params,
                    rest_param,
                    block_param,
                    block_locals,
                );
                walk_seqs(
                    body,
                    &inner,
                    param_names,
                    defined_locals,
                    total_reads,
                    total_writes,
                    attr_map,
                    false,
                    out,
                );
            }
            _ => {
                e.node.for_each_child(&mut |c| {
                    walk_seqs(
                        c,
                        shadowed,
                        param_names,
                        defined_locals,
                        total_reads,
                        total_writes,
                        attr_map,
                        same_self,
                        out,
                    )
                });
            }
        }
    }

    let mut out = HashMap::default();
    walk_seqs(
        root,
        &empty,
        &param_names,
        &defined_locals,
        &total_reads,
        &total_writes,
        attr_map,
        true,
        &mut out,
    );
    out
}

fn substitute_attr_reads(
    e: &mut Expr,
    attr_locals: &HashMap<Symbol, Vec<Symbol>>,
    attr_map: &HashMap<Symbol, SpecializedAttrValue>,
    shadowed: &HashSet<Symbol>,
    same_self: bool,
) {
    if is_defined_expr(e) {
        return;
    }
    if same_self
        && let Some(replacement) = is_self_class_attr_in_map(e, attr_map)
    {
        let span = e.span;
        *e = specialized_attr_expr(span, replacement);
        return;
    }
    if let ExprNode::Var { name, .. } = &*e.node
        && let Some(replacement) = attr_locals.get(name)
        && !shadowed.contains(name)
    {
        let span = e.span;
        *e = generated_const(span, replacement.clone());
        return;
    }
    match &mut *e.node {
        ExprNode::Seq { exprs } => {
            let last_idx = exprs.len().saturating_sub(1);
            let mut updated = Vec::with_capacity(exprs.len());
            for (idx, mut stmt) in std::mem::take(exprs).into_iter().enumerate() {
                let hoisted_replacement = if same_self {
                    match &*stmt.node {
                        ExprNode::Assign {
                            target: LValue::Var { name, .. },
                            value,
                        } if attr_locals.contains_key(name) && !shadowed.contains(name) => {
                            match is_self_class_attr_in_map(value, attr_map) {
                                Some(SpecializedAttrValue::Const(path)) => Some(path.clone()),
                                _ => None,
                            }
                        }
                        _ => None,
                    }
                } else {
                    None
                };
                if let Some(replacement) = hoisted_replacement {
                    // Preserve value-position assignments by evaluating to the
                    // substituted constant; drop only non-tail assignments whose
                    // reads have all been replaced.
                    if idx == last_idx {
                        updated.push(generated_const(stmt.span, replacement));
                    }
                } else {
                    substitute_attr_reads(&mut stmt, attr_locals, attr_map, shadowed, same_self);
                    updated.push(stmt);
                }
            }
            *exprs = updated;
        }
        ExprNode::Send {
            recv,
            method,
            args,
            block: Some(block),
            ..
        } => {
            let block_same_self = same_self && block_preserves_self(recv.as_ref(), method);
            if let Some(r) = recv {
                substitute_attr_reads(r, attr_locals, attr_map, shadowed, same_self);
            }
            for a in args.iter_mut() {
                substitute_attr_reads(a, attr_locals, attr_map, shadowed, same_self);
            }
            if let ExprNode::Lambda {
                params,
                extra_params,
                rest_param,
                block_param,
                block_locals,
                body,
                ..
            } = &mut *block.node
            {
                for p in extra_params.iter_mut() {
                    if let Some(d) = &mut p.default {
                        substitute_attr_reads(d, attr_locals, attr_map, shadowed, block_same_self);
                    }
                }
                let inner = lambda_shadowed(
                    shadowed,
                    params,
                    extra_params,
                    rest_param,
                    block_param,
                    block_locals,
                );
                substitute_attr_reads(body, attr_locals, attr_map, &inner, block_same_self);
            } else {
                substitute_attr_reads(block, attr_locals, attr_map, shadowed, block_same_self);
            }
        }
        ExprNode::Let { name, value, body, .. } => {
            substitute_attr_reads(value, attr_locals, attr_map, shadowed, same_self);
            let mut inner = shadowed.clone();
            inner.insert(name.clone());
            substitute_attr_reads(body, attr_locals, attr_map, &inner, same_self);
        }
        ExprNode::Lambda {
            params,
            extra_params,
            rest_param,
            block_param,
            block_locals,
            body,
            ..
        } => {
            for p in extra_params.iter_mut() {
                if let Some(d) = &mut p.default {
                    substitute_attr_reads(d, attr_locals, attr_map, shadowed, false);
                }
            }
            let inner = lambda_shadowed(
                shadowed,
                params,
                extra_params,
                rest_param,
                block_param,
                block_locals,
            );
            substitute_attr_reads(body, attr_locals, attr_map, &inner, false);
        }
        _ => {
            e.node.for_each_child_mut(&mut |c| {
                substitute_attr_reads(c, attr_locals, attr_map, shadowed, same_self)
            });
        }
    }
}
