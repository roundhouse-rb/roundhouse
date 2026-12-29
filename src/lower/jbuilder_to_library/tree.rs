//! A template whose JSON cannot be written from top to bottom, lowered to the runtime's `Jbuilder`
//! (runtime/spinel/jbuilder.rb) instead of appends to a String: `json.title x` becomes `json.pair!("title", x)`, and what
//! the object holds is known only once every statement has run.

use super::{
    const_path, extract_hash, hash_has_key, io_append_call, is_json_receiver, lit_str, literal_attribute_names, nil_lit, send, seq, stmts_of, var_ref, Ctx,
};
use crate::expr::{ArrayStyle, Expr, ExprNode, LValue, Literal};
use crate::ident::{Symbol, VarId};
use crate::span::Span;

/// Whether the String form would write other JSON than jbuilder: a setting taken for a key, or a key set twice.
pub(super) fn needed(body: &Expr, ctx: &Ctx) -> bool {
    let mut hashes = Vec::new();
    hash_locals(body, &mut hashes);
    needs(body, &hashes, ctx)
}

fn hash_locals(e: &Expr, out: &mut Vec<Symbol>) {
    if let ExprNode::Assign { target: LValue::Var { name, .. }, value } = &*e.node {
        if matches!(&*value.node, ExprNode::Hash { .. }) {
            out.push(name.clone());
        }
    }
    e.node.for_each_child(&mut |c| hash_locals(c, out));
}

/// The first statement the String form writes other JSON for, whatever it holds.
pub(super) fn set_wrong(body: &Expr, settings_only: bool) -> Option<Span> {
    // A builder the template makes itself: as text its block would be dropped.
    if is_setting(body) || matches!(&*body.node, ExprNode::Const { path } if path.len() == 1 && path[0].as_str() == "Jbuilder") {
        return Some(body.span);
    }
    let mut seen: Vec<(String, bool)> = Vec::new();
    for stmt in stmts_of(body).into_iter().filter(|_| !settings_only) {
        let mut keys = Vec::new();
        written_keys(stmt, &mut keys);
        let block = matches!(&*stmt.node, ExprNode::Send { block: Some(_), args, .. } if args.is_empty());
        if keys.iter().any(|k| seen.iter().any(|(key, was_block)| key == k && (block || *was_block))) {
            return Some(stmt.span);
        }
        seen.extend(keys.into_iter().map(|k| (k, block)));
    }
    let mut found = None;
    body.node.for_each_child(&mut |c| {
        if found.is_none() {
            found = set_wrong(c, settings_only);
        }
    });
    found
}

fn is_setting(e: &Expr) -> bool {
    matches!(&*e.node, ExprNode::Send { recv: Some(recv), method, .. } if is_json_receiver(recv)
        && matches!(method.as_str(), "key_format!" | "ignore_nil!" | "deep_format_keys!" | "child!" | "null!" | "nil!"))
}

fn needs(body: &Expr, hashes: &[Symbol], ctx: &Ctx) -> bool {
    if matches!(&*body.node, ExprNode::Const { path } if path.len() == 1 && path[0].as_str() == "Jbuilder") {
        return true;
    }
    if let ExprNode::Send { recv: Some(recv), method, args, block, .. } = &*body.node {
        let is_hash = |e: &Expr| {
            matches!(&*e.node, ExprNode::Hash { .. })
                || matches!(&*e.node, ExprNode::Var { name, .. } if hashes.contains(name))
                || matches!(ctx.span_types.get(&e.span), Some(crate::ty::Ty::Hash { .. }))
        };
        if is_json_receiver(recv)
            && block.is_none()
            && match method.as_str() {
                // Not by a method of the Hash: jbuilder fetches each name.
                "extract!" | "call" => args.first().is_some_and(is_hash),
                "merge!" => args.first().is_some_and(|a| matches!(&*a.node, ExprNode::Lit { .. } | ExprNode::Array { .. })),
                _ => false,
            }
        {
            return true;
        }
    }
    if is_setting(body) || sets_a_key_again(body) {
        return true;
    }
    let mut found = false;
    body.node.for_each_child(&mut |c| found = found || needs(c, hashes, ctx));
    found
}

fn sets_a_key_again(body: &Expr) -> bool {
    let mut seen: Vec<String> = Vec::new();
    for stmt in stmts_of(body) {
        let mut keys = Vec::new();
        written_keys(stmt, &mut keys);
        if keys.iter().any(|k| seen.contains(k)) {
            return true;
        }
        seen.extend(keys);
    }
    false
}

/// The keys `stmt` may set in the object it stands in.
fn written_keys(stmt: &Expr, out: &mut Vec<String>) {
    match &*stmt.node {
        ExprNode::If { then_branch, else_branch, .. } => {
            for branch in [then_branch, else_branch] {
                for s in stmts_of(branch) {
                    written_keys(s, out);
                }
            }
        }
        ExprNode::Send { recv: Some(recv), method, args, .. } if is_json_receiver(recv) => match method.as_str() {
            "set!" => out.extend(args.first().and_then(literal_key)),
            name if name.ends_with('!') || name == "call" => {}
            name => out.push(name.to_string()),
        },
        _ => {}
    }
}

fn literal_key(e: &Expr) -> Option<String> {
    match &*e.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.as_str().to_string()),
        ExprNode::Lit { value: Literal::Str { value } } => Some(value.to_string()),
        _ => None,
    }
}

/// The template through the builder, or `None` where one of its statements has no form there.
pub(super) fn walk(body: &Expr, ctx: &Ctx) -> Option<Vec<Expr>> {
    if sets_and_renders(body) {
        return None;
    }
    let mut body = body.clone();
    rewrite(&mut body, ctx)?;
    let builder = Symbol::from("json");
    let new = send(Some(const_path(&[Symbol::from("Jbuilder")])), "new", Vec::new(), None, false);
    let start = Expr::new(Span::synthetic(), ExprNode::Assign { target: LValue::Var { id: VarId(0), name: builder.clone() }, value: new });
    let mut out = vec![start];
    out.extend(stmts_of(&body).into_iter().cloned());
    out.push(io_append_call(&ctx.accumulator, send(Some(var_ref(builder)), "target!", Vec::new(), None, false)));
    Some(out)
}

fn rewrite(e: &mut Expr, ctx: &Ctx) -> Option<()> {
    // The builder a template makes itself: its block's `json` is that one.
    if let ExprNode::Send { recv: Some(recv), method, args, block: Some(block), .. } = &*e.node {
        if matches!(&*recv.node, ExprNode::Const { path } if path.len() == 1 && path[0].as_str() == "Jbuilder") {
            if method.as_str() != "new" || !args.is_empty() || !matches!(&*block.node, ExprNode::Lambda { params, .. } if matches!(params.as_slice(), [p] if p.as_str() == "json")) {
                return None;
            }
        }
    }
    if is_json_receiver_call(e) && renders_partial(e) {
        *e = by_text(e, ctx)?;
        return Some(());
    }
    let ours = matches!(&*e.node, ExprNode::Send { recv: Some(recv), .. } if is_builder(recv));
    if !ours {
        if is_json_receiver(e) {
            // Not passed on: what takes it would call the methods jbuilder has.
            return None;
        }
        // Not ours where another method's block names it: its calls go to whatever that method yields.
        if let ExprNode::Send { recv, block: Some(block), .. } = &*e.node
            && !recv.as_ref().is_some_and(|r| matches!(&*r.node, ExprNode::Const { path } if path.len() == 1 && path[0].as_str() == "Jbuilder"))
            && let ExprNode::Lambda { params, .. } = &*block.node
            && params.iter().any(|p| p.as_str() == "json")
        {
            return None;
        }
        if let ExprNode::Send { recv: Some(recv), method, block: Some(_), .. } = &mut *e.node {
            if matches!(&*recv.node, ExprNode::Const { path } if path.len() == 1 && path[0].as_str() == "Jbuilder") {
                *recv = send(Some(recv.clone()), "new", Vec::new(), None, false);
                *method = Symbol::from("build!");
            }
        }
        let mut ok = true;
        e.node.for_each_child_mut(&mut |c| ok = ok && rewrite(c, ctx).is_some());
        return ok.then_some(());
    }
    let span = e.span;
    let ExprNode::Send { method, args, block, .. } = &*e.node else { return None };
    let (name, mut args, mut block) = (method.as_str().to_string(), args.clone(), block.clone());
    for arg in &mut args {
        rewrite(arg, ctx)?;
    }
    if let Some(block) = &mut block {
        let ExprNode::Lambda { params, extra_params, rest_param: None, body, .. } = &mut *block.node else { return None };
        if !extra_params.is_empty() {
            return None;
        }
        // jbuilder yields itself to a block that takes no element: the same builder.
        if params.len() == 1 && params[0].as_str() == "json" {
            params.clear();
        }
        rewrite(body, ctx)?;
    }
    let mut out = statement(&name, args, block, ctx)?;
    out.inherit_span(span);
    *e = out;
    Some(())
}

fn is_json_receiver_call(e: &Expr) -> bool {
    matches!(&*e.node, ExprNode::Send { recv: Some(recv), block: None, .. } if is_json_receiver(recv))
}

fn renders_partial(e: &Expr) -> bool {
    matches!(&*e.node, ExprNode::Send { method, args, .. } if method.as_str() == "partial!" || renders_a_partial(args))
}

/// A partial answers its JSON as text: the statement's own text, read back into the object.
fn by_text(stmt: &Expr, ctx: &Ctx) -> Option<Expr> {
    let text = super::fresh_local("jb_text", ctx);
    let own = Ctx { accumulator: text.as_str().to_string(), ..ctx.clone() };
    let mut out = vec![super::assign_accumulator_string_new(text.as_str())];
    out.extend(super::emit_object(&[stmt], &own));
    if out.iter().any(super::refuses) {
        return None;
    }
    out.push(on("merge_json!", vec![var_ref(text)], None));
    let mut out = seq(out);
    out.inherit_span(stmt.span);
    Some(out)
}

/// A setting reaches into the partials a template renders, which are written without it.
fn sets_and_renders(body: &Expr) -> bool {
    fn any(e: &Expr, test: &dyn Fn(&Expr) -> bool) -> bool {
        let mut found = test(e);
        e.node.for_each_child(&mut |c| found = found || any(c, test));
        found
    }
    any(body, &|e| is_json_receiver_call(e) && renders_partial(e))
        && any(body, &|e| matches!(&*e.node, ExprNode::Send { recv: Some(recv), method, .. } if is_json_receiver(recv)
            && matches!(method.as_str(), "key_format!" | "ignore_nil!" | "deep_format_keys!")))
}

fn is_builder(e: &Expr) -> bool {
    is_json_receiver(e) || matches!(&*e.node, ExprNode::Var { name, .. } if name.as_str() == "json")
}

fn on(method: &str, args: Vec<Expr>, block: Option<Expr>) -> Expr {
    send(Some(var_ref(Symbol::from("json"))), method, args, block, true)
}

fn takes(block: &Expr, n: usize) -> bool {
    matches!(&*block.node, ExprNode::Lambda { params, .. } if params.len() == n)
}

fn renders_a_partial(args: &[Expr]) -> bool {
    args.iter().filter_map(extract_hash).any(|opts| hash_has_key(opts, "partial"))
}

fn statement(name: &str, mut args: Vec<Expr>, block: Option<Expr>, ctx: &Ctx) -> Option<Expr> {
    if renders_a_partial(&args) || args.iter().any(|a| matches!(&*a.node, ExprNode::Splat { .. } | ExprNode::ForwardArgs)) {
        return None;
    }
    match (name, args.len(), block) {
        ("key_format!", _, None) => Some(on("key_format!", vec![array(formats(&args, ctx)?)], None)),
        ("ignore_nil!" | "deep_format_keys!", 0 | 1, None) => Some(on(name, args, None)),
        ("null!" | "nil!", 0, None) => Some(on("null!", args, None)),
        ("target!" | "attributes!", 0, None) => Some(on(name, args, None)),
        // Not `record.attributes`: a column the model hides or casts is not in it as Rails has it.
        ("merge!", 1, None) if super::reads_attributes(&args[0]) => None,
        ("merge!", 1, None) => Some(on("merge!", args, None)),
        ("cache!" | "cache_if!", _, Some(block)) if takes(&block, 0) => {
            let ExprNode::Lambda { body, .. } = *block.node else { return None };
            // The arguments first, as Ruby evaluates them whether or not anything is cached.
            args.retain(|arg| !super::is_literal_value(arg));
            for arg in &mut args {
                // Not left as keywords, which stand only in a call.
                if let ExprNode::Hash { kwargs, .. } = &mut *arg.node {
                    *kwargs = false;
                }
            }
            args.push(body);
            Some(seq(args))
        }
        ("child!", 0, Some(block)) if takes(&block, 0) => Some(on("child!", args, Some(block))),
        ("array!", 0, None) => Some(on("concat!", vec![array(Vec::new())], None)),
        ("array!", 1, None) => Some(on("concat!", args, None)),
        ("array!", 1, Some(block)) if takes(&block, 1) => Some(on("array!", args, Some(block))),
        ("call", 1, Some(block)) if takes(&block, 1) => Some(on("array!", args, Some(block))),
        ("array!", _, None) => {
            literal_attribute_names(&args[1..])?;
            let keys = args[1..].to_vec();
            let item = super::fresh_local("jb_item", ctx);
            Some(on("array!", vec![args.swap_remove(0)], Some(lambda(vec![item.clone()], seq(pairs_of(&item, &keys))))))
        }
        ("extract!" | "call", 1.., None) => {
            literal_attribute_names(&args[1..])?;
            let keys = args[1..].to_vec();
            let from = super::fresh_local("jb_from", ctx);
            let mut out = vec![assign(&from, args.swap_remove(0))];
            out.extend(pairs_of(&from, &keys));
            Some(seq(out))
        }
        ("set!", 1.., block) => {
            let first = args.remove(0);
            let key = match literal_key(&first) {
                Some(key) => lit_str(key),
                None => send(Some(first), "to_s", Vec::new(), None, false),
            };
            keyed(key, args, block, ctx)
        }
        (name, _, _) if name.ends_with('!') => None,
        (name, _, block) => keyed(lit_str(name.to_string()), args, block, ctx),
    }
}

fn keyed(key: Expr, mut args: Vec<Expr>, block: Option<Expr>, ctx: &Ctx) -> Option<Expr> {
    match (args.len(), block) {
        // Nothing to set: jbuilder drops the key, whose value is its blank.
        (0, None) => Some(nil_lit()),
        (0, Some(block)) if takes(&block, 0) => Some(on("block!", vec![key], Some(block))),
        (1, None) => Some(on("pair!", vec![key, args.remove(0)], None)),
        (1, Some(block)) if takes(&block, 1) => Some(on("list!", vec![key, args.remove(0)], Some(block))),
        (2.., None) => {
            literal_attribute_names(&args[1..])?;
            let keys = args[1..].to_vec();
            let (from, item) = (super::fresh_local("jb_from", ctx), super::fresh_local("jb_item", ctx));
            let many = on("list!", vec![key.clone(), var_ref(from.clone())], Some(lambda(vec![item.clone()], seq(pairs_of(&item, &keys)))));
            let one = on("block!", vec![key], Some(lambda(Vec::new(), seq(pairs_of(&from, &keys)))));
            let cond = send(Some(const_path(&[Symbol::from("Jbuilder")])), "collection?", vec![var_ref(from.clone())], None, true);
            Some(seq(vec![
                assign(&from, args.swap_remove(0)),
                Expr::new(Span::synthetic(), ExprNode::If { cond, then_branch: many, else_branch: one }),
            ]))
        }
        _ => None,
    }
}

/// `extract!`: a Hash is asked for each key, anything else for each method.
fn pairs_of(from: &Symbol, keys: &[Expr]) -> Vec<Expr> {
    keys.iter()
        .filter_map(|key| Some((Symbol::from(literal_key(key)?.as_str()), key)))
        .map(|(attr, key)| {
            let read = || var_ref(from.clone());
            let is_hash = send(Some(read()), "is_a?", vec![const_path(&[Symbol::from("Hash")])], None, true);
            let value = Expr::new(
                Span::synthetic(),
                ExprNode::If {
                    cond: is_hash,
                    then_branch: send(Some(read()), "fetch", vec![key.clone()], None, true),
                    else_branch: send(Some(read()), attr.as_str(), Vec::new(), None, false),
                },
            );
            on("pair!", vec![lit_str(attr.as_str().to_string()), value], None)
        })
        .collect()
}

/// Each argument of `key_format!` as the proc it stands for: `:upcase`, `camelize: :lower`, `->(key) { … }`.
fn formats(args: &[Expr], ctx: &Ctx) -> Option<Vec<Expr>> {
    let mut out = Vec::new();
    for arg in args {
        match extract_hash(arg) {
            Some(entries) => {
                for (func, params) in entries {
                    let params = match &*params.node {
                        ExprNode::Array { elements, .. } => elements.clone(),
                        _ => vec![params.clone()],
                    };
                    out.push(format(func, params, ctx)?);
                }
            }
            None => out.push(format(arg, Vec::new(), ctx)?),
        }
    }
    Some(out)
}

fn format(func: &Expr, params: Vec<Expr>, ctx: &Ctx) -> Option<Expr> {
    let key = super::fresh_local("jb_key", ctx);
    match &*func.node {
        ExprNode::Lit { value: Literal::Sym { value } } => {
            let read = var_ref(key.clone());
            let on = |module: &[&str], args: Vec<Expr>| {
                let path: Vec<Symbol> = module.iter().map(|part| Symbol::from(*part)).collect();
                send(Some(const_path(&path)), value.as_str(), args, None, true)
            };
            // Not a call on the key for the inflections: Spinel's String has none of them.
            let body = match (value.as_str(), params.as_slice()) {
                ("upcase" | "downcase" | "capitalize" | "swapcase" | "to_s", []) => send(Some(read), value.as_str(), Vec::new(), None, false),
                ("camelize", []) => on(&["ActiveSupport", "Inflector"], vec![read]),
                ("camelize", [first]) => {
                    let upper = match &*first.node {
                        ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "lower" => false,
                        ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "upper" => true,
                        _ => return None,
                    };
                    on(&["ActiveSupport", "Inflector"], vec![read, Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Bool { value: upper } })])
                }
                ("underscore" | "dasherize" | "pluralize" | "singularize", []) => on(&["ActiveSupport", "Inflector"], vec![read]),
                ("humanize" | "titleize", []) => on(&["ActiveSupport"], vec![read]),
                _ => return None,
            };
            Some(lambda(vec![key], body))
        }
        ExprNode::Lambda { .. } if params.is_empty() => Some(func.clone()),
        _ => None,
    }
}

fn array(elements: Vec<Expr>) -> Expr {
    Expr::new(Span::synthetic(), ExprNode::Array { elements, style: ArrayStyle::default() })
}

fn assign(name: &Symbol, value: Expr) -> Expr {
    Expr::new(Span::synthetic(), ExprNode::Assign { target: LValue::Var { id: VarId(0), name: name.clone() }, value })
}

fn lambda(params: Vec<Symbol>, body: Expr) -> Expr {
    let node = ExprNode::Lambda {
        params,
        rest_param: None,
        extra_params: Vec::new(),
        block_param: None,
        block_locals: Vec::new(),
        body,
        block_style: crate::expr::BlockStyle::Do,
    };
    Expr::new(Span::synthetic(), node)
}
