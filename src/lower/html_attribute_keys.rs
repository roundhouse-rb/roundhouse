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
    super::for_each_emit_body(app, &mut |body| rewrite(body, &own));
}

fn rewrite(e: &mut Expr, own: &std::collections::BTreeSet<Symbol>) {
    e.node.for_each_child_mut(&mut |c| rewrite(c, own));
    if e.decisions & crate::expr::APP_HELPER_CALL != 0 {
        return;
    }
    let ExprNode::Send { recv: None, method, args, block, .. } = &mut *e.node else { return };
    let Some(ahead) = attributes_after(method.as_str()) else { return };
    let ahead = if block.is_some() { ahead - 1 } else { ahead };
    if own.contains(method) || args.len() <= ahead {
        return;
    }
    let opts = args.last_mut().unwrap();
    // Not a literal whose names are written out: the template lowering writes those into the markup.
    let written = |entries: &[(Expr, Expr)]| entries.iter().all(|(k, _)| matches!(&*k.node, ExprNode::Lit { .. } | ExprNode::KeywordSplat { .. }));
    if matches!(&*opts.node, ExprNode::Hash { entries, kwargs } if *kwargs || written(entries)) {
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
            rewrite(&mut e, &Default::default());
            let ExprNode::Send { args, .. } = *e.node else { unreachable!() };
            matches!(&*args[2].node, ExprNode::Send { method, .. } if method.as_str() == "to_h")
        };
        let written = lit(Literal::Str { value: "title".into() });
        let computed = Expr::new(Default::default(), ExprNode::Var { id: VarId(0), name: Symbol::from("name") });
        assert!(!call(vec![(written.clone(), written.clone())]));
        assert!(call(vec![(computed, written)]));
    }
}
