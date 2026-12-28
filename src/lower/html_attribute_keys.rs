//! Not left String-keyed (`content_tag :p, "y", { title => "w" }`): Spinel raises on such a Hash in a helper's `Hash[Symbol, untyped]`.

use crate::App;
use crate::expr::{BlockStyle, Expr, ExprNode, Literal};
use crate::ident::{Symbol, VarId};
use crate::ty::Ty;

fn attributes_after(helper: &str) -> Option<usize> {
    Some(match helper {
        "image_tag" | "mail_to" | "javascript_include_tag" | "stylesheet_link_tag" | "favicon_link_tag" | "simple_format" => 1,
        "content_tag" | "link_to" | "button_to" => 2,
        "link_to_if" => 3,
        _ => return None,
    })
}

pub(crate) fn apply(app: &mut App) {
    let own: std::collections::BTreeSet<Symbol> = app.helper_method_index.keys().cloned().collect();
    let on_view = super::html_safe::calls_on_view(app, &|name| attributes_after(name).is_some());
    let own_calls = calls_of_the_class(app);
    super::for_each_emit_body(app, &mut |body| rewrite(body, &own, &on_view, &own_calls));
}

/// The bare calls that reach a method the class itself has, by its own body, a superclass or a mixin: not Action View's.
fn calls_of_the_class(app: &App) -> crate::det::HashSet<crate::span::Span> {
    let mut out = crate::det::HashSet::default();
    let defines: Vec<(&crate::ident::ClassId, crate::dialect::MethodReceiver, &Symbol)> = app
        .library_classes
        .iter()
        .flat_map(|lc| lc.methods().map(move |m| (&lc.name, m.receiver, &m.name)))
        .chain(app.models.iter().flat_map(|model| model.methods().map(move |m| (&model.name, m.receiver, &m.name))))
        .filter(|(_, _, name)| attributes_after(name.as_str()).is_some())
        .collect();
    if defines.is_empty() {
        return out;
    }
    let supers = |id: &crate::ident::ClassId| -> Vec<crate::ident::ClassId> {
        let classes = app.library_classes.iter().filter(|lc| lc.name == *id);
        let models = app.models.iter().filter(|m| m.name == *id);
        classes.flat_map(|lc| lc.parent.iter().chain(lc.includes()).cloned()).chain(models.filter_map(|m| m.parent.clone())).collect()
    };
    fn walk(e: &Expr, wanted: &dyn Fn(&Symbol) -> bool, out: &mut crate::det::HashSet<crate::span::Span>) {
        if let ExprNode::Send { recv: None, method, .. } = &*e.node
            && wanted(method)
        {
            out.insert(e.span);
        }
        e.node.for_each_child(&mut |c| walk(c, wanted, out));
    }
    super::for_each_sided_hook_body_ref(app, &mut |owner, side, body| {
        let Some(owner) = owner else { return };
        let mut chain = vec![owner.clone()];
        let mut at = 0;
        while at < chain.len() {
            let more: Vec<_> = supers(&chain[at]).into_iter().filter(|id| !chain.contains(id)).collect();
            chain.extend(more);
            at += 1;
        }
        let reached = |name: &Symbol| {
            defines.iter().any(|(id, at, defined)| *defined == name && side.is_none_or(|side| side == *at) && chain.contains(id))
        };
        walk(body, &reached, &mut out);
    });
    out
}

fn rewrite(
    e: &mut Expr,
    own: &std::collections::BTreeSet<Symbol>,
    on_view: &crate::det::HashSet<crate::span::Span>,
    own_calls: &crate::det::HashSet<crate::span::Span>,
) {
    e.node.for_each_child_mut(&mut |c| rewrite(c, own, on_view, own_calls));
    let view = on_view.contains(&e.span);
    if e.decisions & crate::expr::APP_HELPER_CALL != 0 {
        return;
    }
    let ExprNode::Send { recv, method, args, block, .. } = &mut *e.node else { return };
    // Not any receiver: `h.link_to` is Action View's where `h` is a view.
    if recv.is_some() && !view {
        return;
    }
    let Some(ahead) = attributes_after(method.as_str()) else { return };
    let ahead = if block.is_some() { ahead - 1 } else { ahead };
    if recv.is_none() && (own.contains(method) || own_calls.contains(&e.span)) {
        return;
    }
    if method.as_str() == "content_tag"
        && let Some(name) = args.first_mut()
    {
        as_symbol(name);
    }
    if args.len() <= ahead {
        return;
    }
    let opts = args.last_mut().unwrap();
    // Not a literal whose names are written out: the template lowering writes those into the markup.
    let written = |entries: &[(Expr, Expr)]| entries.iter().all(|(k, _)| matches!(&*k.node, ExprNode::Lit { .. } | ExprNode::KeywordSplat { .. }));
    if matches!(&*opts.node, ExprNode::Hash { entries, kwargs } if *kwargs || written(entries)) {
        symbol_names(opts);
        return;
    }
    let Some(Ty::Hash { key, value }) = opts.ty.clone() else { return };
    let string_keyed = match &*key {
        Ty::Str => true,
        Ty::Union { variants } => variants.contains(&Ty::Str) && variants.iter().all(|v| matches!(v, Ty::Str | Ty::Sym | Ty::Nil)),
        _ => false,
    };
    if string_keyed {
        *opts = symbol_keyed(opts.clone(), (*key).clone(), (*value).clone());
    }
}

/// A name written as a String, a tag's or an attribute's, is one Rails reads the same as a Symbol.
fn as_symbol(name: &mut Expr) {
    if let ExprNode::Lit { value } = &mut *name.node {
        if let Literal::Str { value: text } = value {
            *value = Literal::Sym { value: Symbol::from(text.as_str()) };
            name.ty = Some(Ty::Sym);
        }
    } else if name.ty == Some(Ty::Str) {
        let mut sym = Expr::new(
            name.span,
            ExprNode::Send { recv: Some(name.clone()), method: Symbol::from("to_sym"), args: Vec::new(), block: None, parenthesized: false },
        );
        sym.ty = Some(Ty::Sym);
        *name = sym;
    }
}

fn symbol_names(opts: &mut Expr) {
    let ExprNode::Hash { entries, .. } = &mut *opts.node else { return };
    let text = |k: &Expr| match &*k.node {
        ExprNode::Lit { value: Literal::Str { value } } => Some(value.to_string()),
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.as_str().to_string()),
        _ => None,
    };
    let names: Vec<_> = entries.iter().map(|(k, _)| text(k)).collect();
    // Not one written both ways: Rails writes each.
    if names.iter().enumerate().any(|(i, name)| name.is_some() && names[..i].contains(name)) {
        return;
    }
    let before = entries.iter().any(|(k, _)| matches!(&*k.node, ExprNode::Lit { value: Literal::Str { .. } }));
    entries.iter_mut().filter(|(k, _)| text(k).is_some()).for_each(|(k, _)| as_symbol(k));
    if before && let Some(Ty::Hash { value, .. }) = opts.ty.clone() {
        opts.ty = Some(Ty::Hash { key: Ty::Sym.into(), value });
    }
}

fn symbol_keyed(opts: Expr, key: Ty, value: Ty) -> Expr {
    let span = opts.span;
    let typed = |node: ExprNode, ty: Ty| {
        let mut e = Expr::new(span, node);
        e.ty = Some(ty);
        e
    };
    let send = |recv: Expr, method: &str, block: Option<Expr>, ty: Ty| {
        typed(ExprNode::Send { recv: Some(recv), method: Symbol::from(method), args: Vec::new(), block, parenthesized: false }, ty)
    };
    let (k, v) = (Symbol::from("__attr_name"), Symbol::from("__attr_value"));
    let read = |name: &Symbol, ty: Ty| typed(ExprNode::Var { id: VarId(0), name: name.clone() }, ty);
    // Not `k.to_sym`: a nil name is one Rails writes as no name.
    let name = send(send(read(&k, key), "to_s", None, Ty::Str), "to_sym", None, Ty::Sym);
    let pair = typed(
        ExprNode::Array { elements: vec![name, read(&v, value.clone())], style: Default::default() },
        Ty::Tuple { elems: vec![Ty::Sym, value.clone()].into() },
    );
    let block = Expr::new(
        span,
        ExprNode::Lambda {
            params: vec![k.clone(), v.clone()],
            rest_param: None,
            extra_params: Vec::new(),
            block_param: None,
            block_locals: Vec::new(),
            body: pair,
            block_style: BlockStyle::Brace,
        },
    );
    send(opts, "to_h", Some(block), Ty::Hash { key: Ty::Sym.into(), value: value.into() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_computed_name_is_converted() {
        let lit = |value: Literal| Expr::new(Default::default(), ExprNode::Lit { value });
        let call = |entries: Vec<(Expr, Expr)>| {
            let mut opts = Expr::new(Default::default(), ExprNode::Hash { entries, kwargs: false });
            opts.ty = Some(Ty::Hash { key: Ty::Str.into(), value: Ty::Str.into() });
            let args = vec![lit(Literal::Sym { value: Symbol::from("p") }), lit(Literal::Str { value: "x".into() }), opts];
            let mut e = Expr::new(Default::default(), ExprNode::Send { recv: None, method: Symbol::from("content_tag"), args, block: None, parenthesized: true });
            rewrite(&mut e, &Default::default(), &Default::default(), &Default::default());
            let ExprNode::Send { args, .. } = *e.node else { unreachable!() };
            matches!(&*args[2].node, ExprNode::Send { method, .. } if method.as_str() == "to_h")
        };
        let written = lit(Literal::Str { value: "title".into() });
        let computed = Expr::new(Default::default(), ExprNode::Var { id: VarId(0), name: Symbol::from("name") });
        assert!(!call(vec![(written.clone(), written.clone())]));
        let mut name = lit(Literal::Str { value: "em".into() });
        as_symbol(&mut name);
        assert!(matches!(&*name.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "em"));
        assert!(call(vec![(computed, written)]));
    }
}
