//! `X = Class.new(Parent)` as the class a `class X < Parent` would make.
//!
//! At file level Ruby sets the constant on Object; in a class or module body
//! the constant is under the owner. A parameterless block of class-body
//! statements (`def`, `attr_*`, visibility, `include`/`extend` of a constant,
//! alias) is the class body — Ruby runs it with the new class as `self`. A
//! constant, class variable or nested `class`/`module` in the block belongs
//! to the enclosing scope, so those blocks stay constants.

use crate::effect::EffectSet;
use crate::app::App;
use crate::det::{HashMap, HashSet};
use crate::dialect::{AccessorKind, LibraryClass, MethodDef, MethodReceiver, MethodVisibility};
use crate::expr::{Expr, ExprNode, LValue, Literal};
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
            class_attributes: _, conditional_definitions,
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
                origin: None,
                constants,
                conditional_definitions,
                unknown_calls,
                class_ivar_initializers: class_initializers,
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
    factory_method: Symbol,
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

/// Expand constant assignments of the shape `Sub = Base.factory(ConstOrSelf)`
/// when `Base.factory(param)` builds a subclass via
/// `Class.new(self) { define_singleton_method(:attr) { param } }`.
///
/// Materializes each `Owner::Sub` as a real `LibraryClass` inheriting from
/// `Base` with `def self.<attr>; <ResolvedConst>; end`, rewrites `Base.factory`
/// to dispatch statically over the materialized subclasses, adds a base
/// `def self.<attr>; nil; end` if absent, and specializes `Base` instance
/// methods reading `self.class.<attr>` via `self.is_a?(Sub)` so AOT targets
/// such as Spinel neither see `Class.new(self)` nor dispatch dynamically on
/// runtime `Module` values.
pub(super) fn expand_class_method_factories(app: &mut App) {
    let specs: Vec<ClassMethodFactorySpec> = app
        .library_classes
        .iter()
        .filter(|lc| !lc.is_module)
        .flat_map(|lc| {
            lc.methods
                .iter()
                .filter_map(|m| extract_factory_spec(lc, m))
        })
        .collect();
    if specs.is_empty() {
        return;
    }

    let known_classes: HashSet<String> = app
        .library_classes
        .iter()
        .map(|lc| lc.name.0.to_string())
        .collect();

    let mut by_spec: Vec<Vec<FactorySpecialization>> = (0..specs.len()).map(|_| Vec::new()).collect();
    for owner_lc in &app.library_classes {
        let owner_str = owner_lc.name.0.as_str();
        for (const_name, const_expr) in &owner_lc.constants {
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
            let Some(resolved_recv) = resolve_expr_class(owner_str, recv, &known_classes) else {
                continue;
            };
            let Some((spec_idx, _spec)) = specs.iter().enumerate().find(|(_, s)| {
                s.base.0.as_str() == resolved_recv && s.factory_method == *method
            }) else {
                continue;
            };
            let Some(arg_path) = resolve_arg_const_path(owner_str, &args[0], &known_classes) else {
                continue;
            };
            let sub_name = format!("{owner_str}::{}", const_name.as_str());
            if known_classes.contains(&sub_name)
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

    let mut removed_consts: HashSet<(ClassId, Symbol)> = HashSet::default();
    let mut new_classes: Vec<LibraryClass> = Vec::new();

    for (spec, mut sites) in specs.into_iter().zip(by_spec.into_iter()) {
        if sites.is_empty() {
            continue;
        }
        sites.sort_by(|a, b| a.sub_id.0.as_str().cmp(b.sub_id.0.as_str()));

        for site in &sites {
            removed_consts.insert((site.owner.clone(), site.const_name.clone()));
            let methods: Vec<MethodDef> = spec
                .attrs
                .iter()
                .map(|attr| MethodDef {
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
                })
                .collect();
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
                origin: None,
                constants: Vec::new(),
                conditional_definitions: Vec::new(),
                unknown_calls: Vec::new(),
                class_ivar_initializers: Vec::new(),
            });
        }

        if let Some(base_lc) = app
            .library_classes
            .iter_mut()
            .find(|lc| !lc.is_module && lc.name == spec.base)
        {
            let base_span = base_lc
                .methods
                .iter()
                .find(|m| m.receiver == MethodReceiver::Class && m.name == spec.factory_method)
                .map_or(Span::synthetic(), |m| m.name_span);

            // Ensure base declares `def self.<attr>; nil; end` so `self.class.<attr>`
            // has a concrete base method entry in AOT dispatch tables.
            for attr in &spec.attrs {
                let already = base_lc
                    .methods
                    .iter()
                    .any(|m| m.receiver == MethodReceiver::Class && m.name == *attr);
                if !already {
                    base_lc.methods.push(MethodDef {
                        name: attr.clone(),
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

            // Rewrite `Base.factory(param)` to static dispatch over the materialized subclasses.
            if let Some(fm) = base_lc
                .methods
                .iter_mut()
                .find(|m| m.receiver == MethodReceiver::Class && m.name == spec.factory_method)
            {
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
                    let cond = Expr::new(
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
            }

            // Specialize Base instance methods that read `self.class.<attr>` via
            // `if self.is_a?(Sub1) ... elsif self.is_a?(Sub2) ...`.
            for im in &mut base_lc.methods {
                if im.receiver != MethodReceiver::Instance {
                    continue;
                }
                if !body_uses_self_class_attr(&im.body, &spec.attrs) {
                    continue;
                }
                let attr_locals = collect_single_attr_locals(&im.body, &spec.attrs);
                let span = im.body.span;
                let mut dispatch = build_not_implemented_raise(
                    span,
                    format!(
                        "{}#{} requires a subclass created by {}.{}",
                        spec.base.0.as_str(),
                        im.name.as_str(),
                        spec.base.0.as_str(),
                        spec.factory_method.as_str()
                    ),
                );
                for site in sites.iter().rev() {
                    let mut cloned = im.body.clone();
                    substitute_attr_reads(
                        &mut cloned,
                        &attr_locals,
                        &spec.attrs,
                        &site.arg_path,
                        &HashSet::default(),
                    );
                    let cond = Expr::new(
                        span,
                        ExprNode::Send {
                            recv: Some(Expr::new(span, ExprNode::SelfRef)),
                            method: Symbol::from("is_a?"),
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
    }

    if !removed_consts.is_empty() {
        for lc in &mut app.library_classes {
            let owner = lc.name.clone();
            lc.constants
                .retain(|(name, _)| !removed_consts.contains(&(owner.clone(), name.clone())));
        }
    }
    app.library_classes.extend(new_classes);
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

fn extract_factory_spec(lc: &LibraryClass, m: &MethodDef) -> Option<ClassMethodFactorySpec> {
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
        ExprNode::Const { path } if path.iter().filter(|s| !s.as_str().is_empty()).map(|s| s.as_str()).eq(["Class"])
    );
    if !is_class_const {
        return None;
    }
    let super_matches_self = match &*args[0].node {
        ExprNode::SelfRef => true,
        ExprNode::Const { path } => {
            let joined: Vec<&str> = path
                .iter()
                .map(|s| s.as_str())
                .filter(|s| !s.is_empty())
                .collect();
            let full = joined.join("::");
            full == lc.name.0.as_str()
                || lc.name.0.as_str().rsplit("::").next() == Some(full.as_str())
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
        factory_method: m.name.clone(),
        param_name,
        attrs,
    })
}

fn resolve_const_name(owner: &str, path: &[Symbol], known: &HashSet<String>) -> Option<String> {
    let rooted = path.first().is_some_and(|s| s.as_str().is_empty());
    let parts: Vec<&str> = path
        .iter()
        .map(|s| s.as_str())
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        return None;
    }
    let joined = parts.join("::");
    if rooted {
        return known.contains(&joined).then_some(joined);
    }
    let mut scope = owner;
    loop {
        let candidate = if scope.is_empty() {
            joined.clone()
        } else {
            format!("{scope}::{joined}")
        };
        if known.contains(&candidate) {
            return Some(candidate);
        }
        if scope.is_empty() {
            return None;
        }
        scope = scope.rsplit_once("::").map_or("", |(outer, _)| outer);
    }
}

fn resolve_expr_class(owner: &str, expr: &Expr, known: &HashSet<String>) -> Option<String> {
    match &*expr.node {
        ExprNode::SelfRef => known.contains(owner).then(|| owner.to_string()),
        ExprNode::Const { path } => resolve_const_name(owner, path, known),
        _ => None,
    }
}

fn resolve_arg_const_path(owner: &str, arg: &Expr, known: &HashSet<String>) -> Option<Vec<Symbol>> {
    match &*arg.node {
        ExprNode::SelfRef => Some(owner.split("::").map(Symbol::from).collect()),
        ExprNode::Const { path } => {
            if let Some(resolved) = resolve_const_name(owner, path, known) {
                Some(resolved.split("::").map(Symbol::from).collect())
            } else {
                let clean: Vec<Symbol> = path
                    .iter()
                    .filter(|s| !s.as_str().is_empty())
                    .cloned()
                    .collect();
                (!clean.is_empty()).then_some(clean)
            }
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
    generated_const(span, qualified.split("::").map(Symbol::from).collect())
}

fn build_not_implemented_raise(span: Span, msg: String) -> Expr {
    Expr::new(
        span,
        ExprNode::Send {
            recv: None,
            method: Symbol::from("raise"),
            args: vec![
                generated_const(span, vec![Symbol::from("NotImplementedError")]),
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

fn body_uses_self_class_attr(e: &Expr, attrs: &[Symbol]) -> bool {
    if is_self_class_attr(e, attrs).is_some() {
        return true;
    }
    let mut found = false;
    e.node.for_each_child(&mut |c| {
        if !found && body_uses_self_class_attr(c, attrs) {
            found = true;
        }
    });
    found
}

fn collect_single_attr_locals(root: &Expr, attrs: &[Symbol]) -> HashMap<Symbol, Symbol> {
    fn walk(
        e: &Expr,
        attrs: &[Symbol],
        writes: &mut HashMap<Symbol, usize>,
        attr_writes: &mut HashMap<Symbol, Symbol>,
    ) {
        match &*e.node {
            ExprNode::Assign { target, value } => {
                if let LValue::Var { name, .. } = target {
                    *writes.entry(name.clone()).or_insert(0) += 1;
                    if let Some(attr) = is_self_class_attr(value, attrs) {
                        attr_writes.insert(name.clone(), attr);
                    }
                }
                walk(value, attrs, writes, attr_writes);
                return;
            }
            ExprNode::OpAssign { target, value, .. } => {
                if let LValue::Var { name, .. } = target {
                    *writes.entry(name.clone()).or_insert(0) += 1;
                }
                walk(value, attrs, writes, attr_writes);
                return;
            }
            ExprNode::MultiAssign { targets, value } => {
                for t in targets {
                    if let LValue::Var { name, .. } = t {
                        *writes.entry(name.clone()).or_insert(0) += 1;
                    }
                }
                walk(value, attrs, writes, attr_writes);
                return;
            }
            _ => {}
        }
        e.node
            .for_each_child(&mut |c| walk(c, attrs, writes, attr_writes));
    }

    let mut writes: HashMap<Symbol, usize> = Default::default();
    let mut attr_writes: HashMap<Symbol, Symbol> = Default::default();
    walk(root, attrs, &mut writes, &mut attr_writes);
    attr_writes
        .into_iter()
        .filter(|(var, _)| writes.get(var) == Some(&1))
        .collect()
}

fn substitute_attr_reads(
    e: &mut Expr,
    attr_locals: &HashMap<Symbol, Symbol>,
    attrs: &[Symbol],
    replacement: &[Symbol],
    shadowed: &HashSet<Symbol>,
) {
    if is_self_class_attr(e, attrs).is_some() {
        let span = e.span;
        *e = generated_const(span, replacement.to_vec());
        return;
    }
    if let ExprNode::Var { name, .. } = &*e.node
        && attr_locals.contains_key(name)
        && !shadowed.contains(name)
    {
        let span = e.span;
        *e = generated_const(span, replacement.to_vec());
        return;
    }
    match &mut *e.node {
        ExprNode::Seq { exprs } => {
            exprs.retain(|stmt| {
                !matches!(
                    &*stmt.node,
                    ExprNode::Assign { target: LValue::Var { name, .. }, value }
                        if attr_locals.contains_key(name)
                            && !shadowed.contains(name)
                            && is_self_class_attr(value, attrs).is_some()
                )
            });
            for stmt in exprs {
                substitute_attr_reads(stmt, attr_locals, attrs, replacement, shadowed);
            }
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
            let mut inner = shadowed.clone();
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
            substitute_attr_reads(body, attr_locals, attrs, replacement, &inner);
        }
        _ => {
            e.node.for_each_child_mut(&mut |c| {
                substitute_attr_reads(c, attr_locals, attrs, replacement, shadowed)
            });
        }
    }
}
