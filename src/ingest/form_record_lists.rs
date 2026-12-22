//! A partial whose form takes its record list from a local, `form_with model: model`, rendered with literal lists
//! (`render "settings/form", model: [:admin, @company]`), becomes one copy per shape of list its renders pass:
//!
//! ```erb
//! <%# settings/_form__rlist0, from `model: [:admin, @company]` %>
//! <%= form_with model: [:admin, model__1] do |f| %> …
//! ```
//!
//! Rails reads the scope Symbols and the record from the list at request time (`polymorphic_path`); the form
//! lowering reads them from a literal list, so each copy writes the list's Symbols in place and receives its other
//! elements as locals (`model__1`), which each render now passes. Renders whose lists have the same Symbols at the
//! same positions share a copy.
//!
//! Left as written, and reported by `analyze::diagnostics` as a form record list: a partial some render passes the
//! local as anything but a literal list, or does not pass it.

use crate::App;
use crate::dialect::{Param, View};
use crate::expr::{Expr, ExprNode, Literal};
use crate::ident::Symbol;

/// One element of a list as a copy writes it: the Symbol itself, or a local the render passes, named as the
/// render's element is (`@company` → `company`), which is how the form lowering reads its model.
#[derive(Clone, PartialEq)]
enum Slot {
    Sym(Symbol),
    Named(Symbol),
    /// The render passed the record itself, not a list (`model: @leave_type`): the copy reads it as it is.
    Bare(Symbol),
}

impl Slot {
    fn name(&self) -> Option<&Symbol> {
        match self {
            Slot::Named(n) | Slot::Bare(n) => Some(n),
            Slot::Sym(_) => None,
        }
    }
}
type Shape = Vec<Slot>;

pub(super) fn specialize(app: &mut App) {
    // Every format of a partial (`_form.html.erb`, `_form.turbo_stream.erb`) under its one name.
    let mut partials: crate::det::HashMap<String, Vec<usize>> = crate::det::HashMap::default();
    for (i, v) in app.views.iter().enumerate() {
        if v.name
            .as_str()
            .rsplit('/')
            .next()
            .is_some_and(|leaf| leaf.starts_with('_'))
        {
            partials
                .entry(v.name.as_str().to_string())
                .or_default()
                .push(i);
        }
    }
    // (partial, local) → the shape of every render's list, or None once a render passes anything else.
    let mut targets: Vec<(String, Symbol)> = Vec::new();
    for (name, variants) in &partials {
        let mut locals = Vec::new();
        for &i in variants {
            form_list_locals(&app.views[i].body, &mut locals);
        }
        for local in locals {
            if !targets.iter().any(|(n, l)| n == name && *l == local) {
                targets.push((name.clone(), local));
            }
        }
    }
    targets.sort_by(|a, b| a.0.cmp(&b.0));
    let existing: crate::det::HashSet<String> = app
        .views
        .iter()
        .map(|v| v.name.as_str().to_string())
        .collect();
    let mut replaced: crate::det::HashSet<String> = crate::det::HashSet::default();
    for (partial, local) in targets {
        // One local per partial: the copies of a first local's specialization are not searched again for a second.
        if replaced.contains(&partial) {
            continue;
        }
        let mut shapes: Vec<Shape> = Vec::new();
        let mut ok = true;
        for view in &app.views {
            let dir = view
                .name
                .as_str()
                .rsplit_once('/')
                .map(|(d, _)| d.to_string())
                .unwrap_or_default();
            // A partial that renders itself would keep the original's path in its copies.
            let own = view.name.as_str() == partial;
            renders(
                &view.body,
                &dir,
                &partial,
                &local,
                &mut |list| match list.filter(|_| !own) {
                    Some(shape) => {
                        if !shapes.contains(&shape) {
                            shapes.push(shape);
                        }
                    }
                    None => ok = false,
                },
            );
        }
        let lists_passed = shapes
            .iter()
            .any(|shape| !matches!(shape.as_slice(), [Slot::Bare(_)]));
        if !lists_passed {
            continue;
        }
        if !ok {
            // A partial some render hands a literal list but that cannot be copied: its form would take the list for
            // the record, where the local's merged type need not read as a list to the diagnostics.
            for &i in partials.get(&partial).into_iter().flatten() {
                report_form_sites(&app.views[i].body, &local);
            }
            continue;
        }
        let Some(variants) = partials.get(&partial) else {
            continue;
        };
        // Not a partial that assigns the local itself, mutates the list, reads it through `local_assigns`, or binds a
        // name an element would be read by (`article = …`, `|article|`).
        let names: Vec<Symbol> = shapes
            .iter()
            .flatten()
            .filter_map(|s| s.name().cloned())
            .collect();
        let assigns = variants.iter().any(|&i| {
            let body = &app.views[i].body;
            assigns_local(body, &local)
                || mutates(body, &local)
                || reads_local_assigns(body, &local)
                || names
                    .iter()
                    .any(|n| assigns_local(body, n) || binds(body, n))
        });
        let declared = variants.iter().any(|&i| {
            app.views[i]
                .strict_locals
                .iter()
                .flatten()
                .any(|p| shapes.iter().flatten().any(|s| s.name() == Some(&p.name)))
        });
        if assigns || declared {
            continue;
        }
        // Not a name the app already has.
        if (0..shapes.len()).any(|k| existing.contains(&format!("{partial}__rlist{k}"))) {
            continue;
        }
        let mut copies = Vec::new();
        for (k, shape) in shapes.iter().enumerate() {
            for &original in variants {
                let mut copy: View = app.views[original].clone();
                copy.name = Symbol::from(format!("{partial}__rlist{k}"));
                substitute(&mut copy.body, &local, shape);
                if let Some(locals) = &mut copy.strict_locals
                    && let Some(at) = locals.iter().position(|p| p.name == local)
                {
                    locals.remove(at);
                    for slot in shape.iter().rev() {
                        if let Some(name) = slot.name()
                            && !locals.iter().any(|p| &p.name == name)
                        {
                            locals.insert(at, Param::keyword(name.clone(), None));
                        }
                    }
                }
                copies.push(copy);
            }
        }
        for view in &mut app.views {
            let dir = view
                .name
                .as_str()
                .rsplit_once('/')
                .map(|(d, _)| d.to_string())
                .unwrap_or_default();
            redirect(&mut view.body, &dir, &partial, &local, &shapes);
        }
        replaced.insert(partial);
        app.views.extend(copies);
    }
    // Not left behind: no render names an original now, and one kept would share its spans with the copies, so its
    // reported unreachability would take theirs with it.
    app.views.retain(|v| !replaced.contains(v.name.as_str()));
}

fn report_form_sites(e: &Expr, local: &Symbol) {
    if lambda_binds(e, local) {
        return;
    }
    if let ExprNode::Send {
        recv: None,
        method,
        args,
        ..
    } = &*e.node
        && matches!(method.as_str(), "form_with" | "form_for")
        && let Some(model) = form_model(args, method.as_str() == "form_with")
        && local_read(model).as_ref() == Some(local)
    {
        super::prism::push(crate::diagnostic::Diagnostic::unsupported(
            model.span,
            None,
            "form record list",
            "a form whose record is a list a render hands a partial, where some render of that partial passes it in a way the partial cannot be copied for (a computed name, `partial:`/`collection:`, a mutated or aliased list), cannot be lowered: the lowering reads the route scope and the record from a literal list's elements, and would take the list itself for the record",
        ));
    }
    e.node.for_each_child(&mut |c| report_form_sites(c, local));
}

/// The locals a `form_with model: x` / `form_for x` reads its record from.
fn form_list_locals(e: &Expr, out: &mut Vec<Symbol>) {
    if let ExprNode::Send {
        recv: None,
        method,
        args,
        ..
    } = &*e.node
        && matches!(method.as_str(), "form_with" | "form_for")
    {
        let model = if method.as_str() == "form_with" {
            args.iter().find_map(|a| match &*a.node {
                ExprNode::Hash { entries, .. } => entries
                    .iter()
                    .find_map(|(k, v)| matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "model").then_some(v)),
                _ => None,
            })
        } else {
            args.first()
        };
        if let Some(name) = model.and_then(local_read) {
            out.push(name);
        }
    }
    e.node.for_each_child(&mut |c| form_list_locals(c, out));
}

/// `model` read as a partial local: a bare call, or a variable.
fn local_read(e: &Expr) -> Option<Symbol> {
    match &*e.node {
        ExprNode::Var { name, .. } => Some(name.clone()),
        ExprNode::Send {
            recv: None,
            method,
            args,
            block: None,
            ..
        } if args.is_empty() => Some(method.clone()),
        _ => None,
    }
}

/// The partial a `render` names (`dir/_base`), and its locals Hash entries.
fn render_target<'a>(args: &'a [Expr], dir: &str) -> Option<(String, &'a [(Expr, Expr)])> {
    let str_lit = |e: &Expr| match &*e.node {
        ExprNode::Lit {
            value: Literal::Str { value },
        } => Some(value.clone()),
        _ => None,
    };
    let (name, entries) = match args {
        [first, locals] if str_lit(first).is_some() => match &*locals.node {
            ExprNode::Hash { entries, .. } => (str_lit(first)?, entries.as_slice()),
            _ => return None,
        },
        _ => return None,
    };
    let (pdir, base) = name
        .rsplit_once('/')
        .map(|(d, b)| (d.to_string(), b.to_string()))
        .unwrap_or((dir.to_string(), name.clone()));
    Some((format!("{pdir}/_{base}"), entries))
}

/// Whether a `render` names `partial` as its first argument or as `partial:`/`layout:`.
fn names_partial(args: &[Expr], dir: &str, partial: &str) -> bool {
    // The String pieces a target is built from: a literal, or the text and literals of a computed name.
    fn pieces(e: &Expr, out: &mut Vec<String>) {
        match &*e.node {
            ExprNode::Lit {
                value: Literal::Str { value },
            } => out.push(value.clone()),
            ExprNode::StringInterp { parts } => {
                for part in parts {
                    if let crate::expr::InterpPart::Text { value } = part {
                        out.push(value.clone());
                    }
                }
            }
            _ => {}
        }
        e.node.for_each_child(&mut |c| pieces(c, out));
    }
    let mut targets: Vec<&Expr> = Vec::new();
    if let Some(first) = args.first() {
        match &*first.node {
            ExprNode::Hash { entries, .. } => {
                for (k, v) in entries {
                    if matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if matches!(value.as_str(), "partial" | "layout"))
                    {
                        targets.push(v);
                    }
                }
            }
            _ => targets.push(first),
        }
    }
    let leaf = partial
        .rsplit('/')
        .next()
        .unwrap_or("")
        .trim_start_matches('_');
    // The partial as a render spells it (`articles/list_form`), for a computed name's fixed prefix to match.
    let spelled = match partial.rsplit_once("/_") {
        Some((d, b)) => format!("{d}/{b}"),
        None => partial.to_string(),
    };
    let prefix = |target: &Expr| match &*target.node {
        ExprNode::StringInterp { parts } => match parts.first() {
            Some(crate::expr::InterpPart::Text { value }) => value.clone(),
            _ => String::new(),
        },
        _ => String::new(),
    };
    targets.iter().any(|target| {
        let mut found = Vec::new();
        pieces(target, &mut found);
        let literal = matches!(&*target.node, ExprNode::Lit { .. });
        found.iter().any(|name| {
            let (pdir, base) = name
                .rsplit_once('/')
                .map(|(d, b)| (d.to_string(), b.to_string()))
                .unwrap_or((dir.to_string(), name.clone()));
            // A computed name that may spell it: any piece of it naming the partial's leaf.
            format!("{pdir}/_{base}") == partial
                || (!literal
                    && name.trim_matches('/').ends_with(leaf)
                    && spelled.starts_with(prefix(target).trim_start_matches('/')))
        })
    })
}

fn local_entry<'a>(entries: &'a [(Expr, Expr)], local: &Symbol) -> Option<&'a Expr> {
    entries.iter().find_map(|(k, v)| {
        matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value == local)
            .then_some(v)
    })
}

/// A literal list's shape, when each element is a Symbol or a named read (`@company`, `company`, `current_company`).
fn shape_of(list: &Expr) -> Option<Shape> {
    let ExprNode::Array { elements, .. } = &*list.node else {
        let name = match &*list.node {
            ExprNode::Ivar { name } => Symbol::from(name.as_str().trim_start_matches('@')),
            _ => local_read(list)?,
        };
        return Some(vec![Slot::Bare(name)]);
    };
    elements
        .iter()
        .map(|e| match &*e.node {
            ExprNode::Lit {
                value: Literal::Sym { value },
            } => Some(Slot::Sym(value.clone())),
            ExprNode::Ivar { name } => Some(Slot::Named(Symbol::from(
                name.as_str().trim_start_matches('@'),
            ))),
            _ => local_read(e).map(Slot::Named),
        })
        .collect::<Option<Shape>>()
        // Not one name for two elements: the copy would read the first for both.
        .filter(|shape| {
            let names: Vec<&Symbol> = shape.iter().filter_map(Slot::name).collect();
            names
                .iter()
                .enumerate()
                .all(|(i, n)| !names[..i].contains(n))
        })
}

/// A list's elements, or the record itself when the render passed it bare.
fn list_elements(list: &Expr) -> Vec<Expr> {
    match &*list.node {
        ExprNode::Array { elements, .. } => elements.clone(),
        _ => vec![list.clone()],
    }
}

/// Each render of `partial` reports the shape of the list it passes `local`, or None for anything else.
fn renders(
    e: &Expr,
    dir: &str,
    partial: &str,
    local: &Symbol,
    seen: &mut dyn FnMut(Option<Shape>),
) {
    // A render naming the partial another way (`partial:`, `collection:`) is one the redirect cannot rewrite.
    if let ExprNode::Send {
        recv: None,
        method,
        args,
        ..
    } = &*e.node
        && method.as_str() == "render"
        && render_target(args, dir).is_none()
        && names_partial(args, dir, partial)
    {
        seen(None);
    }
    if let ExprNode::Send {
        recv: None,
        method,
        args,
        ..
    } = &*e.node
        && method.as_str() == "render"
        && let Some((target, entries)) = render_target(args, dir)
        && target == partial
    {
        // Not when the render already passes a local of an element's name with another value.
        let list = local_entry(entries, local);
        let shape = list.and_then(shape_of).filter(|shape| {
            let elements = list_elements(list.expect("a list"));
            shape.iter().zip(&elements).all(|(slot, element)| {
                slot.name().is_none_or(|name| {
                    local_entry(entries, name).is_none_or(|v| v.node == element.node)
                })
            })
        });
        seen(shape);
    }
    e.node
        .for_each_child(&mut |c| renders(c, dir, partial, local, seen));
}

/// Each render of `partial` renders the copy for its list's shape, passing the list's other elements.
fn redirect(e: &mut Expr, dir: &str, partial: &str, local: &Symbol, shapes: &[Shape]) {
    e.node
        .for_each_child_mut(&mut |c| redirect(c, dir, partial, local, shapes));
    let ExprNode::Send {
        recv: None,
        method,
        args,
        ..
    } = &mut *e.node
    else {
        return;
    };
    if method.as_str() != "render" {
        return;
    }
    let Some((target, entries)) = render_target(args, dir) else {
        return;
    };
    if target != partial {
        return;
    }
    let Some(list) = local_entry(entries, local).cloned() else {
        return;
    };
    let Some(shape) = shape_of(&list) else {
        return;
    };
    let Some(k) = shapes.iter().position(|s| *s == shape) else {
        return;
    };
    let elements = list_elements(&list);
    let [path, locals] = args.as_mut_slice() else {
        return;
    };
    if let ExprNode::Lit {
        value: Literal::Str { value },
    } = &mut *path.node
    {
        *value = format!("{value}__rlist{k}");
    }
    let ExprNode::Hash { entries, .. } = &mut *locals.node else {
        return;
    };
    entries.retain(|(k, _)| !matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value == local));
    for (slot, element) in shape.iter().zip(elements) {
        if let Some(name) = slot.name()
            && local_entry(entries, name).is_none()
        {
            let key = Expr::new(
                element.span,
                ExprNode::Lit {
                    value: Literal::Sym {
                        value: name.clone(),
                    },
                },
            );
            entries.push((key, element));
        }
    }
}

/// A call that changes a list in place on `local` (`model.shift`, `model << x`).
fn mutates(e: &Expr, local: &Symbol) -> bool {
    // `model[0] ||= x` writes into the list.
    if let ExprNode::OpAssign {
        target: crate::expr::LValue::Index { recv, .. },
        ..
    } = &*e.node
        && local_read(recv).as_ref() == Some(local)
    {
        return true;
    }
    // `m = model` aliases the list, which a later `m.shift` changes in Rails and not in a copy's fresh literal.
    if let ExprNode::Assign { value, .. } = &*e.node
        && local_read(value).as_ref() == Some(local)
    {
        return true;
    }
    if let ExprNode::Send {
        recv: Some(r),
        method,
        ..
    } = &*e.node
        && local_read(r).as_ref() == Some(local)
        && (method.as_str().ends_with('!')
            || matches!(
                method.as_str(),
                "shift"
                    | "unshift"
                    | "push"
                    | "pop"
                    | "<<"
                    | "concat"
                    | "insert"
                    | "delete"
                    | "delete_at"
                    | "delete_if"
                    | "clear"
                    | "replace"
                    | "fill"
                    | "keep_if"
                    | "prepend"
                    | "append"
                    | "[]="
                    | "slice!"
                    | "rotate!"
            ))
    {
        return true;
    }
    let mut found = false;
    e.node
        .for_each_child(&mut |c| found = found || mutates(c, local));
    found
}

/// `local_assigns` read for `local` (`local_assigns[:model]`), or in a way that may reach it (`local_assigns` passed
/// on, or keyed by anything but a Symbol literal). `local_assigns[:other]` reads another local and is no concern.
fn reads_local_assigns(e: &Expr, local: &Symbol) -> bool {
    if let ExprNode::Send {
        recv: Some(r),
        method,
        args,
        ..
    } = &*e.node
        && local_read(r).is_some_and(|n| n.as_str() == "local_assigns")
        && matches!(
            method.as_str(),
            "[]" | "fetch" | "key?" | "has_key?" | "include?" | "dig"
        )
        && let Some(ExprNode::Lit {
            value: Literal::Sym { value },
        }) = args.first().map(|a| &*a.node)
    {
        if value == local {
            return true;
        }
        let mut found = false;
        for a in &args[1..] {
            found = found || reads_local_assigns(a, local);
        }
        return found;
    }
    if local_read(e).is_some_and(|n| n.as_str() == "local_assigns") {
        return true;
    }
    let mut found = false;
    e.node
        .for_each_child(&mut |c| found = found || reads_local_assigns(c, local));
    found
}

/// A block anywhere in `e` that binds `name` (a parameter of any kind, or a block local).
fn binds(e: &Expr, name: &Symbol) -> bool {
    if lambda_binds(e, name) {
        return true;
    }
    let mut found = false;
    e.node
        .for_each_child(&mut |c| found = found || binds(c, name));
    found
}

fn lambda_binds(e: &Expr, name: &Symbol) -> bool {
    matches!(&*e.node, ExprNode::Lambda { params, rest_param, extra_params, block_param, block_locals, .. }
        if params.contains(name)
            || rest_param.as_ref() == Some(name)
            || block_param.as_ref() == Some(name)
            || block_locals.contains(name)
            || extra_params.iter().any(|p| &p.name == name))
}

fn assigns_local(e: &Expr, local: &Symbol) -> bool {
    if let ExprNode::Assign {
        target: crate::expr::LValue::Var { name, .. },
        ..
    }
    | ExprNode::OpAssign {
        target: crate::expr::LValue::Var { name, .. },
        ..
    } = &*e.node
        && name == local
    {
        return true;
    }
    let mut found = false;
    e.node
        .for_each_child(&mut |c| found = found || assigns_local(c, local));
    found
}

fn slot_read(span: crate::span::Span, slot: &Slot) -> Expr {
    match slot {
        Slot::Sym(sym) => Expr::new(
            span,
            ExprNode::Lit {
                value: Literal::Sym { value: sym.clone() },
            },
        ),
        Slot::Named(name) | Slot::Bare(name) => Expr::new(
            span,
            ExprNode::Send {
                recv: None,
                method: name.clone(),
                args: vec![],
                block: None,
                parenthesized: false,
            },
        ),
    }
}

/// `local` read as a list becomes the literal list of its shape: the Symbols in place, the rest as locals.
fn substitute(e: &mut Expr, local: &Symbol, shape: &Shape) {
    // Not inside a block that binds the same name, by any of its parameters or block locals.
    if let ExprNode::Lambda {
        params,
        rest_param,
        extra_params,
        block_param,
        block_locals,
        ..
    } = &*e.node
        && (params.contains(local)
            || rest_param.as_ref() == Some(local)
            || block_param.as_ref() == Some(local)
            || block_locals.contains(local)
            || extra_params.iter().any(|p| &p.name == local))
    {
        return;
    }
    // Rails reads `model: [x]` as `model: x` at the form only; the local itself stays the list elsewhere.
    if let ExprNode::Send {
        recv: None,
        method,
        args,
        ..
    } = &mut *e.node
        && matches!(method.as_str(), "form_with" | "form_for")
    {
        let is_form = method.as_str() == "form_with";
        for arg in args.iter_mut() {
            let model = if is_form {
                match &mut *arg.node {
                    ExprNode::Hash { entries, .. } => entries
                        .iter_mut()
                        .find(|(k, _)| matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "model"))
                        .map(|(_, v)| v),
                    _ => None,
                }
            } else {
                Some(arg)
            };
            if let Some(model) = model
                && local_read(model).as_ref() == Some(local)
                && let [only @ (Slot::Named(_) | Slot::Bare(_))] = shape.as_slice()
            {
                *model = slot_read(model.span, only);
            }
            if !is_form {
                break;
            }
        }
    }
    if local_read(e).as_ref() == Some(local) {
        let span = e.span;
        if let [bare @ Slot::Bare(_)] = shape.as_slice() {
            *e = slot_read(span, bare);
            return;
        }
        *e = Expr::new(
            span,
            ExprNode::Array {
                elements: shape.iter().map(|slot| slot_read(span, slot)).collect(),
                style: crate::expr::ArrayStyle::Brackets,
            },
        );
        return;
    }
    e.node
        .for_each_child_mut(&mut |c| substitute(c, local, shape));
}

/// A view's own local holding a literal record list, `route = [:admin, @company]` (once, or reassigned under a
/// condition), read by a form, `form_with model: route`: each assignment records which list it made
/// (`__route_v = k`), and the form becomes one form per list, chosen by that record, each with its list written in
/// place, as Rails reads whichever list the local holds when the form runs.
pub(super) fn specialize_view_locals(app: &mut App) {
    for view in &mut app.views {
        let mut lists: crate::det::HashMap<Symbol, Option<Vec<Expr>>> =
            crate::det::HashMap::default();
        list_assignments(&view.body, false, &mut lists);
        let mut used = Vec::new();
        form_list_locals(&view.body, &mut used);
        let mut writes: crate::det::HashMap<String, usize> = crate::det::HashMap::default();
        count_writes(&view.body, &mut writes);
        for local in used {
            let Some(Some(variants)) = lists.get(&local) else {
                continue;
            };
            // Not a list the view changes in place (`route << x`, or through an alias): the form reads the live list.
            if mutates(&view.body, &local) {
                continue;
            }
            // Not when a value a list reads (`article`, `@article`) may be written again: the form reads it where it
            // runs, not where the list was made.
            let mut reads = Vec::new();
            for list in variants {
                value_reads(list, &mut reads);
            }
            if reads
                .iter()
                .any(|r| writes.get(r).copied().unwrap_or(0) > usize::from(!r.starts_with('@')))
            {
                continue;
            }
            let variants = variants.clone();
            let flag = Symbol::from(format!("__{}_v", local.as_str()));
            let mut k = 0usize;
            if variants.len() > 1 {
                mark_assignments(&mut view.body, &local, &flag, &mut k);
            }
            split_forms(&mut view.body, &local, &flag, &variants);
        }
    }
}

/// How often each local (`name`) and instance variable (`@name`) is written.
fn count_writes(e: &Expr, out: &mut crate::det::HashMap<String, usize>) {
    match &*e.node {
        ExprNode::Assign { target, .. } | ExprNode::OpAssign { target, .. } => match target {
            crate::expr::LValue::Var { name, .. } => {
                *out.entry(name.as_str().to_string()).or_default() += 1
            }
            crate::expr::LValue::Ivar { name } => {
                *out.entry(format!("@{}", name.as_str().trim_start_matches('@')))
                    .or_default() += 1
            }
            _ => {}
        },
        ExprNode::MultiAssign { targets, .. } => {
            for t in targets {
                match t {
                    crate::expr::LValue::Var { name, .. } => {
                        *out.entry(name.as_str().to_string()).or_default() += 2
                    }
                    crate::expr::LValue::Ivar { name } => {
                        *out.entry(format!("@{}", name.as_str().trim_start_matches('@')))
                            .or_default() += 1
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
    e.node.for_each_child(&mut |c| count_writes(c, out));
}

/// The locals and instance variables an expression reads.
fn value_reads(e: &Expr, out: &mut Vec<String>) {
    match &*e.node {
        ExprNode::Var { name, .. } => out.push(name.as_str().to_string()),
        ExprNode::Ivar { name } => out.push(format!("@{}", name.as_str().trim_start_matches('@'))),
        _ => {}
    }
    e.node.for_each_child(&mut |c| value_reads(c, out));
}

/// Every assignment of a local: its literal lists, or None once one is anything else or sits inside a block.
fn list_assignments(
    e: &Expr,
    in_block: bool,
    out: &mut crate::det::HashMap<Symbol, Option<Vec<Expr>>>,
) {
    match &*e.node {
        ExprNode::Assign {
            target: crate::expr::LValue::Var { name, .. },
            value,
        } => {
            let entry = out.entry(name.clone()).or_insert_with(|| Some(Vec::new()));
            match (&*value.node, in_block, entry.as_mut()) {
                (ExprNode::Array { .. }, false, Some(lists)) if shape_of(value).is_some() => {
                    lists.push(value.clone())
                }
                _ => *entry = None,
            }
        }
        ExprNode::OpAssign {
            target: crate::expr::LValue::Var { name, .. },
            ..
        } => {
            out.insert(name.clone(), None);
        }
        ExprNode::MultiAssign { targets, .. } => {
            for t in targets {
                if let crate::expr::LValue::Var { name, .. } = t {
                    out.insert(name.clone(), None);
                }
            }
        }
        _ => {}
    }
    let inner = in_block || matches!(&*e.node, ExprNode::Lambda { .. });
    e.node
        .for_each_child(&mut |c| list_assignments(c, inner, out));
}

/// `route = [...]` becomes `route = [...]; __route_v = k`, k counting the assignments in source order.
fn mark_assignments(e: &mut Expr, local: &Symbol, flag: &Symbol, k: &mut usize) {
    if let ExprNode::Assign {
        target: crate::expr::LValue::Var { name, .. },
        ..
    } = &*e.node
        && name == local
    {
        let span = e.span;
        let marker = Expr::new(
            span,
            ExprNode::Assign {
                target: crate::expr::LValue::Var {
                    id: crate::ident::VarId(0),
                    name: flag.clone(),
                },
                value: Expr::new(
                    span,
                    ExprNode::Lit {
                        value: Literal::Int { value: *k as i64 },
                    },
                ),
            },
        );
        *k += 1;
        // After the assignment (one that raises leaves both as they were), the list read last so it stays the
        // statement's value.
        let assign = std::mem::replace(e, Expr::new(span, ExprNode::Seq { exprs: vec![] }));
        let value = Expr::new(
            span,
            ExprNode::Var {
                id: crate::ident::VarId(0),
                name: local.clone(),
            },
        );
        *e = Expr::new(
            span,
            ExprNode::Seq {
                exprs: vec![assign, marker, value],
            },
        );
        return;
    }
    e.node
        .for_each_child_mut(&mut |c| mark_assignments(c, local, flag, k));
}

/// Each statement holding a form that reads `local` as its model becomes one copy per list, the last as the
/// fallback: the statement, not the form call, so the template's output around the form stays the form lowering's.
fn split_forms(e: &mut Expr, local: &Symbol, flag: &Symbol, variants: &[Expr]) {
    if let ExprNode::Seq { exprs } = &mut *e.node {
        for stmt in exprs.iter_mut() {
            // A statement that also assigns the local (an `if` reassigning it, a locale's `case`) is split inside,
            // after its assignment, not around it.
            if !reads_form_list(stmt, local) || assigns_local(stmt, local) {
                split_forms(stmt, local, flag, variants);
                continue;
            }
            let span = stmt.span;
            let with_list = |list: &Expr| {
                let mut copy = stmt.clone();
                write_form_list(&mut copy, local, list);
                copy
            };
            let mut chain = with_list(variants.last().expect("a list"));
            for (k, list) in variants.iter().enumerate().rev().skip(1) {
                let cond = Expr::new(
                    span,
                    ExprNode::Send {
                        recv: Some(Expr::new(
                            span,
                            ExprNode::Var {
                                id: crate::ident::VarId(0),
                                name: flag.clone(),
                            },
                        )),
                        method: Symbol::from("=="),
                        args: vec![Expr::new(
                            span,
                            ExprNode::Lit {
                                value: Literal::Int { value: k as i64 },
                            },
                        )],
                        block: None,
                        parenthesized: false,
                    },
                );
                chain = Expr::new(
                    span,
                    ExprNode::If {
                        cond,
                        then_branch: with_list(list),
                        else_branch: chain,
                    },
                );
            }
            *stmt = chain;
        }
        return;
    }
    e.node
        .for_each_child_mut(&mut |c| split_forms(c, local, flag, variants));
}

fn is_form_on(e: &Expr, local: &Symbol) -> bool {
    matches!(&*e.node, ExprNode::Send { recv: None, method, args, .. }
        if matches!(method.as_str(), "form_with" | "form_for")
            && form_model(args, method.as_str() == "form_with").and_then(local_read).as_ref() == Some(local))
}

fn reads_form_list(e: &Expr, local: &Symbol) -> bool {
    if lambda_binds(e, local) {
        return false;
    }
    if is_form_on(e, local) {
        return true;
    }
    let mut found = false;
    e.node
        .for_each_child(&mut |c| found = found || reads_form_list(c, local));
    found
}

fn write_form_list(e: &mut Expr, local: &Symbol, list: &Expr) {
    if lambda_binds(e, local) {
        return;
    }
    if is_form_on(e, local)
        && let ExprNode::Send { method, args, .. } = &mut *e.node
    {
        let form_with = method.as_str() == "form_with";
        if let Some(model) = form_model_mut(args, form_with) {
            // Rails' `model: [x]` is `model: x`.
            *model = match &*list.node {
                ExprNode::Array { elements, .. }
                    if elements.len() == 1
                        && !matches!(&*elements[0].node, ExprNode::Lit { .. }) =>
                {
                    elements[0].clone()
                }
                _ => list.clone(),
            };
        }
    }
    e.node
        .for_each_child_mut(&mut |c| write_form_list(c, local, list));
}

fn form_model(args: &[Expr], form_with: bool) -> Option<&Expr> {
    if !form_with {
        return args.first();
    }
    args.iter().find_map(|a| match &*a.node {
        ExprNode::Hash { entries, .. } => entries
            .iter()
            .find_map(|(k, v)| matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "model").then_some(v)),
        _ => None,
    })
}

fn form_model_mut(args: &mut [Expr], form_with: bool) -> Option<&mut Expr> {
    if !form_with {
        return args.first_mut();
    }
    args.iter_mut().find_map(|a| match &mut *a.node {
        ExprNode::Hash { entries, .. } => entries
            .iter_mut()
            .find(|(k, _)| matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "model"))
            .map(|(_, v)| v),
        _ => None,
    })
}
