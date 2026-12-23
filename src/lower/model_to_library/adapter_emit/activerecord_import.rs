//! What `runtime/gems/activerecord_import/activerecord_import.rb` asks an imported model for (`lower::activerecord_import`).

use super::*;
use crate::dialect::{Association, Param};
use crate::lower::typing::{lit_str, with_ty};

/// `_import_columns`, `_import_value_sql(column)` and, with a `belongs_to`, `_load_import_keys`.
pub(super) fn push_import_methods(methods: &mut Vec<MethodDef>, model: &Model, table: &Table) {
    let owner = &model.name;
    let columns: Vec<&crate::schema::Column> = table.columns.iter().filter(|c| c.generated.is_none()).collect();
    let strings = Ty::Array { elem: std::sync::Arc::new(Ty::Str) };
    let list = |names: Vec<&Symbol>| {
        let elements = names.iter().map(|c| lit_str(c.as_str().to_string())).collect();
        with_ty(Expr::new(Span::synthetic(), ExprNode::Array { elements, style: crate::expr::ArrayStyle::Brackets }), strings.clone())
    };
    let names = list(columns.iter().map(|c| &c.name).collect());
    methods.push(method(owner, "_import_columns", MethodReceiver::Class, vec![], names, strings.clone()));
    // What a cast does not store: a `serialize` with a coder of its own, an encrypted column.
    let coded: crate::det::HashSet<Symbol> = crate::lower::serialize::coded_serialize_decls(model)
        .into_iter()
        .map(|d| d.column)
        .chain(crate::lower::encrypts::encrypted_columns(model))
        .collect();
    if columns.iter().any(|c| coded.contains(&c.name)) {
        let names = list(columns.iter().map(|c| &c.name).filter(|c| coded.contains(*c)).collect());
        methods.push(method(owner, "_import_coded_columns", MethodReceiver::Class, vec![], names, strings.clone()));
    }
    if let Some(pairs) = crate::lower::default_scope::static_default_scope(model) {
        let names = list(pairs.iter().map(|(c, _)| c).collect());
        methods.push(method(owner, "_import_scope_columns", MethodReceiver::Class, vec![], names, strings.clone()));
        let any = Ty::Array { elem: std::sync::Arc::new(Ty::Untyped) };
        let values = pairs.into_iter().map(|(_, value)| Expr::new(Span::synthetic(), ExprNode::Lit { value })).collect();
        let values = with_ty(Expr::new(Span::synthetic(), ExprNode::Array { elements: values, style: crate::expr::ArrayStyle::Brackets }), any.clone());
        methods.push(method(owner, "_import_scope_values", MethodReceiver::Class, vec![], values, any));
    } else if crate::lower::default_scope::default_scope(model).is_some() {
        // Rows whose type the compile-time check (`lower::activerecord_import`) could not see: refused when they come.
        let message = format!("{}: importing rows of a model with a computed default_scope is not supported", owner.0.as_str());
        let raise = with_ty(Expr::new(Span::synthetic(), ExprNode::Raise { value: lit_str(message) }), Ty::Bottom);
        methods.push(method(owner, "_import_scope_columns", MethodReceiver::Class, vec![], raise, strings.clone()));
    }

    let column = Symbol::from("column");
    let db = ClassId(Symbol::from("Db"));
    // The escapes a save writes, so both store a value alike. An unset key and an unknown column are the runtime's to answer.
    let mut body = lit_str("NULL".to_string());
    for c in columns.iter().rev() {
        let mut written = crate::lower::arel::visitor::escape_value(&db, &Value::Runtime { expr: storage_value(c), ty: value_type_for_column(c) });
        if c.primary_key {
            let unset = with_ty(call(Some(ivar_ref(&super::super::schema::col_storage_name(c))), "nil?", vec![]), Ty::Bool);
            written = choose(unset, lit_str("NULL".to_string()), written);
        }
        let named = with_ty(call(Some(with_ty(var_ref(&column), Ty::Str)), "==", vec![lit_str(c.name.as_str().to_string())]), Ty::Bool);
        body = choose(named, written, body);
    }
    methods.push(method(owner, "_import_value_sql", MethodReceiver::Instance, vec![(column, Ty::Str)], body, Ty::Str));

    let loads: Vec<Expr> = model
        .associations()
        .filter_map(|a| match a {
            Association::BelongsTo { name, foreign_key, polymorphic: false, .. } => Some((name, foreign_key)),
            _ => None,
        })
        .map(|(name, key)| {
            let read = |m: &Symbol| call(Some(Expr::new(Span::synthetic(), ExprNode::SelfRef)), m.as_str(), vec![]);
            let assigned = Expr::new(
                Span::synthetic(),
                ExprNode::Assign {
                    target: crate::expr::LValue::Attr { recv: Expr::new(Span::synthetic(), ExprNode::SelfRef), name: name.clone() },
                    value: read(name),
                },
            );
            Expr::new(
                Span::synthetic(),
                ExprNode::If {
                    cond: with_ty(call(Some(read(key)), "nil?", vec![]), Ty::Bool),
                    then_branch: Expr::new(
                        Span::synthetic(),
                        ExprNode::If {
                            cond: with_ty(call(Some(read(name)), "nil?", vec![]), Ty::Bool),
                            then_branch: super::super::nil_lit(),
                            else_branch: assigned,
                        },
                    ),
                    else_branch: super::super::nil_lit(),
                },
            )
        })
        .collect();
    if !loads.is_empty() {
        let body = Expr::new(Span::synthetic(), ExprNode::Seq { exprs: loads });
        methods.push(method(owner, "_load_import_keys", MethodReceiver::Instance, vec![], body, Ty::Nil));
    }
}

fn call(recv: Option<Expr>, method: &str, args: Vec<Expr>) -> Expr {
    Expr::new(Span::synthetic(), ExprNode::Send { recv, method: Symbol::from(method), args, block: None, parenthesized: false })
}

fn choose(cond: Expr, then_branch: Expr, else_branch: Expr) -> Expr {
    with_ty(Expr::new(Span::synthetic(), ExprNode::If { cond, then_branch, else_branch }), Ty::Str)
}

fn method(owner: &ClassId, name: &str, receiver: MethodReceiver, params: Vec<(Symbol, Ty)>, body: Expr, ret: Ty) -> MethodDef {
    MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: Span::synthetic(),
        name: Symbol::from(name),
        receiver,
        params: params.iter().map(|(p, _)| Param::positional(p.clone())).collect(),
        body,
        signature: Some(fn_sig(params, ret)),
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: false,
        block_param: None,
    }
}
