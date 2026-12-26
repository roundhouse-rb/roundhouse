//! A decimal column on CRuby and JRuby holds a BigDecimal, or an Integer where its scale is 0, as Rails' does.

use crate::App;
use crate::det::HashMap;
use crate::dialect::LibraryClass;
use crate::expr::{Expr, ExprNode, LValue, Literal};
use crate::ident::Symbol;
use crate::schema::ColumnType;
use crate::span::Span;
use crate::ty::Ty;

/// Each decimal column with its scale: 0 for a precision alone, `None` for a bare `t.decimal`.
type Scales = HashMap<Symbol, Option<i64>>;

// Not in the shared lowering: Spinel's trees and the strict targets still read a decimal column as a Float.
pub(super) fn apply(lcs: &mut [LibraryClass], app: &App) {
    for model in &app.models {
        let Some(table) = app.schema.tables.get(&model.table.0) else { continue };
        let declared = crate::lower::model_to_library::markers::attribute_api_decls(&model.body);
        let mut scales: Scales = table
            .columns
            .iter()
            .filter(|c| !c.array && !c.primary_key && !model.enums.contains_key(&c.name))
            .filter_map(|c| match c.col_type {
                ColumnType::Decimal { precision: None, .. } => Some((c.name.clone(), None)),
                ColumnType::Decimal { scale, .. } => Some((c.name.clone(), Some(i64::from(scale.unwrap_or(0))))),
                _ => None,
            })
            .collect();
        if scales.is_empty() {
            continue;
        }
        // Not the column's scale where the model names the type itself (`attribute :price, :decimal`): that type has none.
        for (name, scale) in &mut scales {
            if declared.iter().any(|(attr, ty)| attr == name && ty.as_ref().is_some_and(|ty| ty.as_str() == "decimal")) {
                *scale = None;
            }
        }
        let Some(lc) = lcs.iter_mut().find(|lc| lc.name == model.name) else { continue };
        for method in &mut lc.methods {
            rewrite(&mut method.body, &scales);
        }
    }
}

fn rewrite(e: &mut Expr, scales: &Scales) {
    match &mut *e.node {
        ExprNode::Assign { target: LValue::Ivar { name } | LValue::Attr { name, .. }, value } => {
            if let Some(scale) = scales.get(name) {
                cast_value(value, *scale);
            }
        }
        ExprNode::Send { recv: Some(_), method, args, .. } if args.len() == 1 => {
            let column = method.as_str().strip_suffix('=').map(Symbol::from);
            if let Some(scale) = column.and_then(|c| scales.get(&c)) {
                cast_value(&mut args[0], *scale);
            } else if method.as_str() == "escape_float_opt" && held(&args[0], scales) {
                *method = Symbol::from("escape_decimal_opt");
            }
        }
        // A bound is held against the value at the column's scale: Rails calls 9.999 not less than 10 for a scale of 2.
        ExprNode::Send { recv: Some(r), method, args, .. }
            if method.as_str() == "numericality_number" && is_const(r, "ActiveSupport") && args.len() == 2 =>
        {
            if let ExprNode::Ivar { name } = &*args[1].node
                && let Some(Some(scale)) = scales.get(name)
                && *scale > 0
            {
                *method = Symbol::from("numericality_at_scale");
                args.push(Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Int { value: *scale } }));
            }
        }
        // `self[:price]` read its slot through the Float the shared lowering declares.
        ExprNode::Cast { value, .. } if held(value, scales) => {
            let slot = value.clone();
            *e = slot;
            return;
        }
        _ => {}
    }
    e.node.for_each_child_mut(&mut |c| rewrite(c, scales));
}

fn held(e: &Expr, scales: &Scales) -> bool {
    matches!(&*e.node, ExprNode::Ivar { name } if scales.contains_key(name))
}

/// The value written to a decimal's slot: each Float the shared lowering makes of it, as the decimal it stands for.
fn cast_value(e: &mut Expr, scale: Option<i64>) {
    let given = match &mut *e.node {
        ExprNode::Cast { value, target_ty } if is_float(target_ty) => value.clone(),
        ExprNode::Send { recv: Some(r), method, args, .. } if is_const(r, "ActiveSupport") && !args.is_empty() => match method.as_str() {
            "cast_float" | "cast_decimal" | "cast_decimal_to_scale" => args[0].clone(),
            _ => return,
        },
        ExprNode::Send { recv: Some(r), method, args, .. } if is_const(r, "Db") => {
            if method.as_str() == "column_decimal_opt" {
                args.truncate(2);
                args.extend(scale.map(|value| Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Int { value } })));
            }
            return;
        }
        // The column's default, which a constructor stores past the writer when the model has a writer of its own.
        ExprNode::Lit { value: Literal::Float { .. } } => e.clone(),
        node => {
            node.for_each_child_mut(&mut |c| cast_value(c, scale));
            return;
        }
    };
    let digits = scale.map_or(Literal::Nil, |value| Literal::Int { value });
    let synthetic = |node| Expr::new(Span::synthetic(), node);
    *e = synthetic(ExprNode::Send {
        recv: Some(synthetic(ExprNode::Const { path: vec![Symbol::from("ActiveSupport")] })),
        method: Symbol::from("cast_decimal_column"),
        args: vec![given, synthetic(ExprNode::Lit { value: digits })],
        block: None,
        parenthesized: true,
    });
}

fn is_float(ty: &Ty) -> bool {
    match ty {
        Ty::Float => true,
        Ty::Union { variants } => variants.iter().any(|v| matches!(v, Ty::Float)),
        _ => false,
    }
}

fn is_const(e: &Expr, name: &str) -> bool {
    matches!(&*e.node, ExprNode::Const { path } if path.len() == 1 && path[0].as_str() == name)
}
