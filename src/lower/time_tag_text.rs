//! After types, not in `ingest::time_tag`: only a text that may be `nil` takes Rails' default, `I18n.l(t, format: :long)`.

use crate::app::App;
use crate::expr::{BoolOpKind, BoolOpSurface, Expr, ExprNode, LValue, Literal};
use crate::ident::{Symbol, VarId};
use crate::span::Span;
use crate::ty::Ty;

type Formats = crate::det::HashMap<Span, Option<Literal>>;

pub fn apply_time_tag_text_lowering(app: &mut App) {
    if app.time_tag_calls.is_empty() {
        return;
    }
    let formats: Formats = app.time_tag_calls.iter().cloned().collect();
    for view in &mut app.views {
        rewrite(&mut view.body, &formats);
    }
    for lc in &mut app.library_classes {
        for method in lc.methods_mut() {
            rewrite(&mut method.body, &formats);
        }
    }
}

fn rewrite(e: &mut Expr, formats: &Formats) {
    e.node.for_each_child_mut(&mut |child| rewrite(child, formats));
    let span = e.span;
    let Some(format) = formats.get(&span) else { return };
    let ExprNode::Send { recv: Some(tag), method, args, .. } = &mut *e.node else { return };
    let is_builder = matches!(&*tag.node, ExprNode::Send { recv: None, method, args, .. } if method.as_str() == "tag" && args.is_empty());
    if !is_builder || method.as_str() != "time" {
        return;
    }
    let [text, options] = args.as_mut_slice() else { return };
    if always_present(text.ty.as_ref()) {
        return;
    }
    let ExprNode::Hash { entries, .. } = &mut *options.node else { return };
    let Some(ExprNode::Send { recv: Some(time), .. }) = entries.first_mut().map(|(_, iso)| &mut *iso.node) else { return };
    let time = read_twice(time, span);
    let mut localized = Expr::new(
        span,
        ExprNode::Send {
            recv: Some(Expr::new(Span::synthetic(), ExprNode::Const { path: vec![Symbol::from("ActionView"), Symbol::from("ViewHelpers")] })),
            method: Symbol::from("localize"),
            args: vec![
                time,
                Expr::new(
                    span,
                    ExprNode::Hash { entries: vec![(sym(span, "format"), format.clone().map_or_else(|| sym(span, "long"), |f| lit(span, f)))], kwargs: true },
                ),
            ],
            block: None,
            parenthesized: true,
        },
    );
    localized.ty = Some(Ty::Str);
    let left = std::mem::replace(text, Expr::new(span, ExprNode::Seq { exprs: vec![] }));
    *text = Expr::new(span, ExprNode::BoolOp { op: BoolOpKind::Or, surface: BoolOpSurface::Symbol, left, right: localized });
}

/// Not a clone of a computed time: Rails evaluates the argument once.
fn read_twice(time: &mut Expr, span: Span) -> Expr {
    if matches!(&*time.node, ExprNode::Var { .. } | ExprNode::Ivar { .. }) {
        return time.clone();
    }
    let name = Symbol::from(format!("_time_tag_{}", span.start));
    let ty = time.ty.clone();
    let value = std::mem::replace(time, Expr::new(span, ExprNode::Seq { exprs: vec![] }));
    *time = Expr::new(span, ExprNode::Assign { target: LValue::Var { id: VarId(0), name: name.clone() }, value });
    time.ty = ty.clone();
    let mut read = Expr::new(span, ExprNode::Var { id: VarId(0), name });
    read.ty = ty;
    read
}

fn always_present(ty: Option<&Ty>) -> bool {
    fn may_be_false(ty: &Ty) -> bool {
        match ty {
            Ty::Bool => true,
            Ty::Union { variants } => variants.iter().any(may_be_false),
            _ => false,
        }
    }
    crate::ide::nil_verdict(ty) == Some(false) && !ty.is_some_and(may_be_false)
}

fn lit(span: Span, value: Literal) -> Expr {
    Expr::new(span, ExprNode::Lit { value })
}

fn sym(span: Span, name: &str) -> Expr {
    lit(span, Literal::Sym { value: Symbol::from(name) })
}
