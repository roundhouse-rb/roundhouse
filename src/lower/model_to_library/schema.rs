//! Schema-driven methods: attr accessors, table_name, schema_columns,
//! instantiate, initialize, attributes, [], []=, update.

use crate::dialect::{AccessorKind, Association, MethodDef, MethodReceiver, Model, Param};
use crate::effect::EffectSet;
use crate::expr::{ArrayStyle, BoolOpKind, BoolOpSurface, Expr, ExprNode, LValue, Literal};
use crate::ident::{ClassId, Symbol, VarId};
use crate::lower::column_slot::{self, ColumnSlot};
use crate::schema::{Column, Table};
use crate::span::Span;
use crate::ty::{FnTy, Ty};

use super::row::row_class_id;
use super::{
    class_const, fn_sig, is_id_column, lit_int, lit_str, lit_sym, nil_lit, self_ref, seq,
    ty_of_column, var_ref, with_ty,
};

/// Emit `def self.<name>; [<filtered column symbols>]; end`.
/// The names an `attribute` declaration adds beyond the table's columns, in declaration order.
pub(super) fn attribute_api_names(model: &Model, table: &Table) -> Vec<Symbol> {
    let mut out: Vec<Symbol> = Vec::new();
    for (name, _) in super::markers::attribute_api_decls(&model.body) {
        if !table.columns.iter().any(|c| c.name == name) && !out.contains(&name) {
            out.push(name);
        }
    }
    out
}

fn push_schema_symbol_list(
    methods: &mut Vec<MethodDef>,
    owner: &ClassId,
    name: &str,
    table: &Table,
    keep: impl Fn(&Column) -> bool,
) {
    let body = with_ty(
        Expr::new(
            Span::synthetic(),
            ExprNode::Array {
                elements: table
                    .columns
                    .iter()
                    .filter(|c| keep(c))
                    .map(|c| lit_sym(c.name.clone()))
                    .collect(),
                style: ArrayStyle::Brackets,
            },
        ),
        Ty::Array { elem: std::sync::Arc::new(Ty::Sym) },
    );
    methods.push(MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: Span::synthetic(),
        name: Symbol::from(name),
        receiver: MethodReceiver::Class,
        params: Vec::new(),
        body,
        signature: Some(fn_sig(vec![], Ty::Array { elem: std::sync::Arc::new(Ty::Sym) })),
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: false,
        block_param: None,
    });
}

/// `def self.decode_plucked(column, value)`: a plucked stored array
/// column's JSON text (or, when the runtime carries `RoundhouseJsonColumn`,
/// a `t.json`/`t.jsonb` column's JSON text), decoded as hydration decodes
/// it, and one under a declared `attribute` type cast to it; every other
/// value as read. Only a model with such a column overrides
/// `Base`'s identity, so only its tree names `ArrayColumn` /
/// `RoundhouseJsonColumn`.
fn push_decode_plucked(
    methods: &mut Vec<MethodDef>,
    model: &Model,
    table: &Table,
    runtime_relation: super::RuntimeRelation,
) {
    let owner = &model.name;
    let labels: Vec<(&Column, Expr)> = if runtime_relation == super::RuntimeRelation::Present {
        table.columns.iter().filter_map(|c| Some((c, enum_plucked_label(model, c)?))).collect()
    } else {
        Vec::new()
    };
    let array_cols: Vec<&Column> = table.columns.iter().filter(|c| c.array_stored).collect();
    let clock_cols: Vec<&Column> = table.columns.iter().filter(|c| c.col_type == crate::schema::ColumnType::Clock).collect();
    let json_attrs: crate::det::HashSet<Symbol> = crate::lower::serialize::json_attribute_decls(model)
        .into_iter()
        .map(|(_, col, _)| col)
        .collect();
    let encrypts_by_col: crate::det::HashMap<Symbol, crate::lower::encrypts::EncryptedOpts> =
        crate::lower::encrypts::encrypts_decls(model)
            .into_iter()
            .map(|d| (d.column, d.opts))
            .collect();
    let json_cols: Vec<&Column> = if runtime_relation == super::RuntimeRelation::Present {
        table
            .columns
            .iter()
            .filter(|c| {
                !c.array_stored
                    && (matches!(c.col_type, crate::schema::ColumnType::Json | crate::schema::ColumnType::Jsonb | crate::schema::ColumnType::Hstore)
                        || (matches!(c.col_type, crate::schema::ColumnType::String { .. } | crate::schema::ColumnType::Text)
                            && json_attrs.contains(&c.name)))
            })
            .collect()
    } else {
        Vec::new()
    };
    let declared: Vec<&Column> = table.columns.iter().filter(|c| c.in_database.is_some()).collect();
    if array_cols.is_empty() && clock_cols.is_empty() && json_cols.is_empty() && declared.is_empty() && labels.is_empty() {
        return;
    }
    let column = Symbol::from("column");
    let value = Symbol::from("value");
    let mut body = with_ty(var_ref(value.clone()), Ty::Untyped);
    let col_eq = |col: &Column| {
        let name = Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(var_ref(column.clone())),
                method: Symbol::from("to_s"),
                args: vec![],
                block: None,
                parenthesized: false,
            },
        );
        with_ty(
            Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: Some(with_ty(name, Ty::Str)),
                    method: Symbol::from("=="),
                    args: vec![lit_str(col.name.as_str().to_string())],
                    block: None,
                    parenthesized: false,
                },
            ),
            Ty::Bool,
        )
    };
    let str_or_nil = Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() };
    for col in json_cols.into_iter().rev() {
        let raw_value = if crate::lower::encrypts::is_encryptable_column(col)
            && let Some(&opts) = encrypts_by_col.get(&col.name)
        {
            column_slot::decrypt_column_call(
                Span::synthetic(),
                with_ty(var_ref(value.clone()), str_or_nil.clone()),
                opts,
                str_or_nil.clone(),
            )
        } else {
            with_ty(var_ref(value.clone()), str_or_nil.clone())
        };
        let load = Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(class_const(&ClassId(Symbol::from("RoundhouseJsonColumn")))),
                method: Symbol::from(if col.col_type == crate::schema::ColumnType::Hstore { "load_hstore" } else { "load" }),
                args: vec![raw_value],
                block: None,
                parenthesized: true,
            },
        );
        body = with_ty(
            Expr::new(Span::synthetic(), ExprNode::If { cond: col_eq(col), then_branch: load, else_branch: body }),
            Ty::Untyped,
        );
    }
    for col in clock_cols.into_iter().filter(|c| c.in_database.is_none()).rev() {
        let (ty, parser, _) = temporal_seam(col);
        let read = with_ty(
            Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: Some(class_const(&ClassId(Symbol::from("ActiveSupport")))),
                    method: Symbol::from(parser),
                    args: vec![with_ty(var_ref(value.clone()), Ty::Untyped)],
                    block: None,
                    parenthesized: true,
                },
            ),
            Ty::Union { variants: vec![ty, Ty::Nil].into() },
        );
        body = with_ty(
            Expr::new(Span::synthetic(), ExprNode::If { cond: col_eq(col), then_branch: read, else_branch: body }),
            Ty::Untyped,
        );
    }
    for (col, label) in labels.into_iter().rev() {
        body = with_ty(
            Expr::new(Span::synthetic(), ExprNode::If { cond: col_eq(col), then_branch: label, else_branch: body }),
            Ty::Untyped,
        );
    }
    for col in declared.into_iter().filter(|c| !crate::dialect::enum_reads_label(model, &c.name)).rev() {
        let cast = slot_cast(col, with_ty(var_ref(value.clone()), Ty::Untyped));
        body = with_ty(
            Expr::new(Span::synthetic(), ExprNode::If { cond: col_eq(col), then_branch: cast, else_branch: body }),
            Ty::Untyped,
        );
    }
    for col in array_cols.into_iter().rev() {
        let load = Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(class_const(&ClassId(Symbol::from("ArrayColumn")))),
                method: Symbol::from(array_load_method(col)),
                args: vec![with_ty(var_ref(value.clone()), super::ty_of_column_stored(col))],
                block: None,
                parenthesized: true,
            },
        );
        body = with_ty(
            Expr::new(Span::synthetic(), ExprNode::If { cond: col_eq(col), then_branch: load, else_branch: body }),
            Ty::Untyped,
        );
    }
    methods.push(MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: Span::synthetic(),
        name: Symbol::from("decode_plucked"),
        receiver: MethodReceiver::Class,
        params: vec![Param::positional(column.clone()), Param::positional(value.clone())],
        body,
        signature: Some(fn_sig(
            vec![
                (column, Ty::Union { variants: vec![Ty::Str, Ty::Sym].into() }),
                (value, Ty::Untyped),
            ],
            Ty::Untyped,
        )),
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: false,
        block_param: None,
    });
}

/// `def self.encode_written(column, value)`: an Array a bulk write
/// (`update_all`, `insert_all`, `upsert_all`) gives a stored array column,
/// encoded as a record's save encodes it (`ArrayColumn.dump`): JSON text
/// on SQLite, the array literal on PostgreSQL. A Hash into an hstore column
/// is its text (`RoundhouseJsonColumn.cast_hstore`), where the ruby family's
/// runtime has that codec. Every other column's value is written as given,
/// so an Array into a json column stays JSON.
fn push_encode_written(methods: &mut Vec<MethodDef>, owner: &ClassId, table: &Table, runtime_relation: super::RuntimeRelation) {
    let ruby = runtime_relation == super::RuntimeRelation::Present;
    push_column_switch(methods, owner, table, "encode_written", |col| {
        if col.array_stored {
            Some(("ArrayColumn", "dump", Ty::Untyped))
        } else if ruby && !col.array && col.col_type == crate::schema::ColumnType::Hstore {
            Some(("RoundhouseJsonColumn", "cast_hstore", Ty::Untyped))
        } else {
            None
        }
    });
}

/// `def self.<name>(column, value)`: `<module>.<call>(value)` for each
/// column `call` answers one for, `value` for every other one.
fn push_column_switch(
    methods: &mut Vec<MethodDef>,
    owner: &ClassId,
    table: &Table,
    name: &str,
    call: impl Fn(&Column) -> Option<(&'static str, &'static str, Ty)>,
) {
    let stored: Vec<_> = table.columns.iter().filter_map(|c| Some((c, call(c)?))).collect();
    if stored.is_empty() {
        return;
    }
    let column = Symbol::from("column");
    let value = Symbol::from("value");
    let mut body = with_ty(var_ref(value.clone()), Ty::Untyped);
    for (col, (codec, method, arg_ty)) in stored.into_iter().rev() {
        let name = Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(var_ref(column.clone())),
                method: Symbol::from("to_s"),
                args: vec![],
                block: None,
                parenthesized: false,
            },
        );
        let cond = with_ty(
            Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: Some(with_ty(name, Ty::Str)),
                    method: Symbol::from("=="),
                    args: vec![lit_str(col.name.as_str().to_string())],
                    block: None,
                    parenthesized: false,
                },
            ),
            Ty::Bool,
        );
        let load = Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(class_const(&ClassId(Symbol::from(codec)))),
                method: Symbol::from(method),
                args: vec![with_ty(var_ref(value.clone()), arg_ty)],
                block: None,
                parenthesized: true,
            },
        );
        body = with_ty(
            Expr::new(Span::synthetic(), ExprNode::If { cond, then_branch: load, else_branch: body }),
            Ty::Untyped,
        );
    }
    methods.push(MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: Span::synthetic(),
        name: Symbol::from(name),
        receiver: MethodReceiver::Class,
        params: vec![Param::positional(column.clone()), Param::positional(value.clone())],
        body,
        signature: Some(fn_sig(
            vec![
                (column, Ty::Union { variants: vec![Ty::Str, Ty::Sym].into() }),
                (value, Ty::Untyped),
            ],
            Ty::Untyped,
        )),
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: false,
        block_param: None,
    });
}

/// Rails' type name for a column (`type_for_attribute(name).type`).
fn rails_type_name(col: &crate::schema::ColumnType) -> &'static str {
    use crate::schema::ColumnType as C;
    match col {
        C::Integer | C::BigInt | C::Reference { .. } => "integer",
        C::Float => "float",
        C::Decimal { .. } => "decimal",
        C::String { .. } => "string",
        C::Text => "text",
        C::Boolean => "boolean",
        C::Date => "date",
        C::DateTime => "datetime",
        C::Time | C::Clock => "time",
        C::Binary => "binary",
        C::Json => "json",
        C::Jsonb => "jsonb",
        C::Hstore => "hstore",
        C::Uuid => "uuid",
        C::Interval => "interval",
    }
}

/// `def self.schema_column_types; { id: :integer, title: :string, ... }; end`
fn push_schema_column_types(methods: &mut Vec<MethodDef>, owner: &ClassId, table: &Table, source: crate::schema::generated::GeneratedExpressionDialect) {
    // Not String values: a per-model Hash of String literals is shared text Spinel's String analysis refuses `Arel.sql` over
    let ty = Ty::Hash { key: std::sync::Arc::new(Ty::Sym), value: std::sync::Arc::new(Ty::Sym) };
    let body = with_ty(
        Expr::new(
            Span::synthetic(),
            ExprNode::Hash {
                entries: table
                    .columns
                    .iter()
                    .map(|c| (lit_sym(c.name.clone()), lit_sym(Symbol::from(rails_type_name(&c.col_type)))))
                    .collect(),
                kwargs: false,
            },
        ),
        ty.clone(),
    );
    methods.push(MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: Span::synthetic(),
        name: Symbol::from("schema_column_types"),
        receiver: MethodReceiver::Class,
        params: Vec::new(),
        body,
        signature: Some(fn_sig(vec![], ty)),
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: false,
        block_param: None,
    });
}

/// The columns whose query values an `attribute` or `normalizes`
/// declaration in the model's body casts, by name. `None` when a
/// declaration's name is not a literal: it could be any column.
fn query_decorated_columns(model: &Model) -> Option<crate::det::HashSet<Symbol>> {
    fn name(expr: &Expr, out: &mut Option<crate::det::HashSet<Symbol>>) {
        let value = match &*expr.node {
            ExprNode::Lit { value: Literal::Sym { value } } => value.clone(),
            ExprNode::Lit { value: Literal::Str { value } } => Symbol::from(value.as_str()),
            _ => {
                *out = None;
                return;
            }
        };
        if let Some(out) = out {
            out.insert(value);
        }
    }
    fn visit(expr: &Expr, out: &mut Option<crate::det::HashSet<Symbol>>) {
        if out.is_none() {
            return;
        }
        if let ExprNode::Send { method, args, .. } = &*expr.node {
            match method.as_str() {
                "attribute" => match args.first() {
                    Some(arg) => name(arg, out),
                    None => *out = None,
                },
                "normalizes" => {
                    for arg in args.iter().take_while(|arg| !matches!(&*arg.node, ExprNode::Hash { .. } | ExprNode::KeywordSplat { .. })) {
                        name(arg, out);
                    }
                }
                _ => {}
            }
        }
        expr.node.for_each_child(&mut |child| visit(child, out));
    }
    let mut out = Some(crate::det::HashSet::default());
    for item in &model.body {
        if let crate::dialect::ModelBodyItem::Unknown { expr, .. } = item {
            visit(expr, &mut out);
        }
    }
    out
}

/// `def self.schema_integer_query_limits; { id: 8, number: 4 }; end`: the
/// byte width Rails' integer type range-checks a query value against
/// (ActiveModel::Type::Integer's `limit`), for each plain integer column
/// (Relation#integer_query_limit). On PostgreSQL that is the column's
/// own, `integer` 4 and `bigint` 8; Rails' SQLite integer is 8 bytes
/// (`SQLite3Integer#_limit`). An enum, `attribute` or `normalizes`
/// column casts through its declaration instead, so it is left out, and
/// a declaration that names its column at runtime leaves every one out.
/// So is a `t.references` column: ingest drops an explicit `type:`
/// (`:uuid`, `:string`) from its `<name>_id`, so its storage type is not
/// known. A dumped schema writes the key as `t.bigint "<name>_id"`,
/// which is listed.
fn push_schema_integer_query_limits(methods: &mut Vec<MethodDef>, model: &Model, table: &Table) {
    let postgres = crate::emit::shared::schema_sql::Dialect::current() == crate::emit::shared::schema_sql::Dialect::Postgres;
    let decorated = query_decorated_columns(model);
    let entries = table
        .columns
        .iter()
        .filter(|c| !c.array && !model.enums.contains_key(&c.name))
        .filter(|c| decorated.as_ref().is_some_and(|names| !names.contains(&c.name)))
        .filter_map(|c| c.integer_bytes(postgres).map(|bytes| (c, bytes)))
        .map(|(c, limit)| (lit_sym(c.name.clone()), lit_int(limit)))
        .collect();
    push_schema_integer_hash(methods, model, "schema_integer_query_limits", entries);
}

/// `def self._decimal_value(column, value)`: what an aggregate over this model's decimal column answers.
fn push_decimal_value(methods: &mut Vec<MethodDef>, model: &Model, table: &Table) {
    // Not on every model: the base class answers a Float for one without a decimal.
    if !reads_decimals() || !table.columns.iter().any(|c| matches!(c.col_type, crate::schema::ColumnType::Decimal { .. })) {
        return;
    }
    let src = "def self._decimal_value(column, value)\n  ActiveSupport.cast_decimal_column(value, schema_decimal_scales[column])\nend\n";
    let mut parsed = crate::runtime_src::parse_methods(src).expect("_decimal_value parses");
    for m in &mut parsed {
        m.receiver = MethodReceiver::Class;
        m.name_span = Span::synthetic();
        m.enclosing_class = Some(model.name.0.clone());
        m.signature = Some(fn_sig(vec![(Symbol::from("column"), Ty::Sym), (Symbol::from("value"), Ty::Untyped)], Ty::Untyped));
    }
    methods.extend(parsed);
}

fn push_schema_integer_hash(methods: &mut Vec<MethodDef>, model: &Model, name: &str, entries: Vec<(Expr, Expr)>) {
    let ty = Ty::Hash { key: std::sync::Arc::new(Ty::Sym), value: std::sync::Arc::new(Ty::Int) };
    methods.push(MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: Span::synthetic(),
        name: Symbol::from(name),
        receiver: MethodReceiver::Class,
        params: Vec::new(),
        body: with_ty(Expr::new(Span::synthetic(), ExprNode::Hash { entries, kwargs: false }), ty.clone()),
        signature: Some(fn_sig(vec![], ty)),
        effects: EffectSet::default(),
        enclosing_class: Some(model.name.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: false,
        block_param: None,
    });
}

/// The digits after the point of each decimal column that has a precision, 0 when it names no scale.
pub(crate) fn decimal_scales(table: &Table) -> Vec<(Symbol, i64)> {
    let scale = |c: &Column| match c.col_type {
        // Not a bare `t.decimal`: Rails rounds only to a scale the schema gives.
        crate::schema::ColumnType::Decimal { precision: Some(_), scale } if !c.array => Some((c.name.clone(), i64::from(scale.unwrap_or(0)))),
        _ => None,
    };
    table.columns.iter().filter_map(scale).collect()
}

/// `value` as Rails casts it for a decimal column of `scale` digits.
fn cast_to_decimal_scale(value: Expr, scale: i64) -> Expr {
    let cast = Expr::new(Span::synthetic(), ExprNode::Send {
        recv: Some(Expr::new(Span::synthetic(), ExprNode::Const { path: vec![Symbol::from("ActiveSupport")] })),
        method: Symbol::from("cast_decimal_to_scale"),
        args: vec![value, lit_int(scale)],
        block: None,
        parenthesized: true,
    });
    with_ty(cast, Ty::Union { variants: vec![Ty::Float, Ty::Nil].into() })
}

fn push_schema_decimal_scales(methods: &mut Vec<MethodDef>, model: &Model, table: &Table) {
    let Some(decorated) = query_decorated_columns(model) else { return };
    let entries: Vec<_> = decimal_scales(table)
        .into_iter()
        .filter(|(name, _)| !model.enums.contains_key(name) && !decorated.contains(name))
        .map(|(name, scale)| (lit_sym(name), lit_int(scale)))
        .collect();
    // Not an empty Hash: the base class answers that, and a model without such a column needs no method.
    if entries.is_empty() {
        return;
    }
    push_schema_integer_hash(methods, model, "schema_decimal_scales", entries);
}

/// `def self._condition_model(name)`: the model a condition under another
/// name (`where(comments: { … })`) is on, whose columns cast its values
/// (Relation#column_predicate). Rails takes the association of that name,
/// then the one it is the plural of, then the table that was joined.
fn push_condition_model(methods: &mut Vec<MethodDef>, model: &Model, models: &[Model]) {
    let associations: Vec<(&str, &Model)> = model
        .associations()
        .filter_map(|a| Some((a.name().as_str(), models.iter().find(|m| Some(&m.name) == a.target())?)))
        .collect();
    if associations.is_empty() {
        return;
    }
    let names = associations.iter().map(|(name, on)| (name.to_string(), *on));
    let plurals = associations.iter().map(|(name, on)| (crate::naming::pluralize(name), *on));
    // Never the model's own table: Rails reads a qualifier that names it as
    // the current model (`TableMetadata#associated_table` takes an
    // association of that NAME first and the own table next, an
    // association's target table never), and this relation casts its own
    // columns, even where another model shares the table.
    let own = model.table.0.as_str();
    let tables = associations
        .iter()
        .map(|(_, on)| (on.table.0.as_str().to_string(), *on))
        .filter(|(name, _)| name.as_str() != own);
    let mut on: indexmap::IndexMap<String, &Model> = indexmap::IndexMap::new();
    for (name, model) in names.chain(plurals).chain(tables) {
        on.entry(name).or_insert(model);
    }
    let name = Symbol::from("name");
    let class = |id: &ClassId| Ty::Class { id: id.clone(), args: vec![].into() };
    let ty = Ty::Union { variants: vec![class(&ClassId(Symbol::from("ActiveRecord::Base"))), Ty::Nil].into() };
    let named = || with_ty(var_ref(name.clone()), Ty::Str);
    let arm = |pattern, body| crate::expr::Arm { pattern, guard: None, body };
    let mut arms: Vec<crate::expr::Arm> = on
        .into_iter()
        .map(|(key, model)| {
            let path = std::iter::once("").chain(model.name.0.as_str().split("::")).map(Symbol::from).collect();
            let body = with_ty(Expr::new(Span::synthetic(), ExprNode::Const { path }), class(&model.name));
            arm(crate::expr::Pattern::Lit { value: Literal::Str { value: key } }, body)
        })
        .collect();
    let inherited = Expr::new(Span::synthetic(), ExprNode::Super { args: Some(vec![named()]), block: None });
    arms.push(arm(crate::expr::Pattern::Wildcard, with_ty(inherited, ty.clone())));
    let body = with_ty(Expr::new(Span::synthetic(), ExprNode::Case { scrutinee: named(), arms }), ty.clone());
    methods.push(MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: Span::synthetic(),
        name: Symbol::from("_condition_model"),
        receiver: MethodReceiver::Class,
        params: vec![Param::positional(name.clone())],
        body,
        signature: Some(fn_sig(vec![(name, Ty::Str)], ty)),
        effects: EffectSet::default(),
        enclosing_class: Some(model.name.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: false,
        block_param: None,
    });
}

/// `def self.schema_uuid_query_columns; [:id, :owner_id]; end`: on
/// PostgreSQL, the uuid columns whose query values Relation casts as
/// Rails' OID::Uuid does (Relation#uuid_query_column?), so a blank or
/// malformed value is `= NULL` rather than a literal the server rejects.
/// Left out where Rails does not cast through the uuid type: on SQLite,
/// whose uuid column is text, and for a `uuid[]`, enum, `attribute` or
/// `normalizes` column, as `schema_integer_query_limits` leaves them out.
/// A model with no such column still lists none of its own: a model
/// whose parent has a table (an abstract parent whose conventional table
/// exists) would otherwise inherit the parent's list and cast its own
/// keys as uuids.
fn push_schema_uuid_query_columns(methods: &mut Vec<MethodDef>, model: &Model, table: &Table) {
    use crate::emit::shared::schema_sql::Dialect;
    if Dialect::current() != Dialect::Postgres {
        return;
    }
    let decorated = query_decorated_columns(model);
    let keep = |c: &Column| {
        c.col_type == crate::schema::ColumnType::Uuid
            && !c.array
            && !model.enums.contains_key(&c.name)
            && decorated.as_ref().is_some_and(|names| !names.contains(&c.name))
    };
    push_schema_symbol_list(methods, &model.name, "schema_uuid_query_columns", table, keep);
}

/// `Model.model_name`, with each form of the name written in.
pub(super) fn model_name_method(model: &Model) -> MethodDef {
    let owner = &model.name;
    let args = crate::lower::active_model_name::runtime_name_args(owner.0.as_str(), model.i18n.model_human_name());
    let mut class = Expr::new(crate::span::Span::synthetic(), ExprNode::Const { path: vec![Symbol::from("ActiveModel"), Symbol::from("Name")] });
    class.decisions |= crate::expr::GENERATED_CONST_REF;
    let name_ty = Ty::Class { id: ClassId(Symbol::from("ActiveModel::Name")), args: vec![].into() };
    let mut body = Expr::new(crate::span::Span::synthetic(), ExprNode::Send { recv: Some(class), method: Symbol::from("new"), args, block: None, parenthesized: true });
    body.ty = Some(name_ty.clone());
    MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name: Symbol::from("model_name"),
        receiver: MethodReceiver::Class,
        params: Vec::new(),
        body,
        signature: Some(fn_sig(vec![], name_ty)),
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: false,
        block_param: None,
    }
}

pub(super) fn push_schema_methods(
    methods: &mut Vec<MethodDef>,
    model: &Model,
    models: &[Model],
    table: &Table,
    through_joins: &super::associations::ThroughJoins,
    runtime_relation: super::RuntimeRelation,
    source: crate::schema::generated::GeneratedExpressionDialect,
    keeps_defaults: bool,
    cruby_target: bool,
) {
    let owner = &model.name;

    // Per-column getter+setter for every column INCLUDING id.
    // Although ApplicationRecord declares `id`/`id=` in its baseline
    // (so the typer's dispatch resolved them either way), per-target
    // emitters need a concrete declaration on the subclass to emit a
    // typed field — TS won't infer `id: number` on Article from a
    // baseline registration alone. Tagging as AttributeReader/Writer
    // (via synth_attr_reader/writer) lets the walker emit `id: number`
    // as a field declaration. Spinel-blog's article.rb omits id from
    // attr_accessor because the runtime mixes it in via `class << self`,
    // but that's a Spinel-runtime convention; the universal IR
    // declares per-class.
    //
    // Temporal (Date/DateTime/Time) columns split storage from access
    // AT THE IR LEVEL: the stored ISO-8601 text lives in a `<col>_raw`
    // String accessor pair (an ordinary field on every target), and the
    // public `<col>` reader is a computed getter parsing that text into
    // a native Date or Time. Every synthesized internal reference (hydration,
    // predicate, attributes, `[]`/`[]=`, fill_timestamps, `_adapter_*`)
    // targets `<col>_raw` — so per-target emitters render what they see
    // instead of each re-deriving a storage/accessor redirect. The
    // public `<col>=` writer normalizes through the column's selected
    // format intrinsic; hydration writes stored text via `<col>_raw=`
    // directly. Date seams are native-Ruby-only for now.
    // `normalizes` — the class method the column writers below call.
    // JSON, serialized, store, has_json, and temporal columns store text/ints in
    // the DB slot while exposing their decoded Ruby value (Array/Hash/Date/Time/Duration)
    // to `normalizes`, so pass their logical type rather than the raw storage
    // slot type to avoid coercing non-String values to String before normalizing.
    crate::lower::normalizes::push_normalize_methods(
        methods,
        model,
        &table
            .columns
            .iter()
            .map(|c| {
                let slot = ColumnSlot::classify(c, model);
                let ty = if slot.is_json()
                    || slot.is_serialized()
                    || slot.is_store()
                    || crate::lower::has_json::declares(model, &c.name)
                {
                    Ty::Untyped
                } else if let Some((logical_ty, _, _)) = slot.temporal_seam() {
                    logical_ty
                } else {
                    super::ty_of_column_slot(c)
                };
                (c.name.clone(), ty)
            })
            .collect(),
        runtime_relation == super::RuntimeRelation::Present,
        &|attr, value, stored| {
            let col = table.columns.iter().find(|c| &c.name == attr)?;
            enum_normalizer_input(model, col, value, stored)
        },
    );
    if runtime_relation == super::RuntimeRelation::Present {
        push_enum_condition_methods(methods, model, table);
        push_enum_where_methods(methods, model, table);
        push_coded_where_methods(methods, model, table);
    }
    let mut demanded: Option<std::rc::Rc<crate::det::HashSet<Symbol>>> = None;
    for col in &table.columns {
        let slot = ColumnSlot::classify(col, model);
        // Always synthesize the column reader. A source `def` of the same
        // name renames this one to `_read_<col>_raw` in `push_user_methods`,
        // which is what `super` in that def calls. Skipping it here leaves
        // that call with no method.
        methods.push(synth_attr_reader(owner, col, model));
        if model.enums.contains_key(&col.name) {
            methods.push(synth_enum_storage_writer(owner, col));
        }
        if col.unset_until_assigned {
            // Stored nilable at `<col>_raw`, as a temporal column's text:
            // the raw pair (below, `synth_attr_writer`) is the slot, and
            // `<col>=` assigns the column's own type to it.
            methods.push(synth_raw_reader(owner, col));
            methods.push(synth_unset_writer(owner, col));
        }
        if col.array_stored {
            methods.push(synth_array_storage_writer(owner, col));
        }
        if slot.is_json() {
            // Hydration writes stored JSON text without dump; the public
            // `<col>=` writer always goes through RoundhouseJsonColumn.dump.
            methods.push(synth_json_storage_writer(owner, col));
        }
        if slot.is_encrypted() {
            // Hydration writes stored ciphertext without re-encrypting; the
            // public `<col>=` writer goes through ActiveRecord::Encryption.
            methods.push(synth_encrypted_storage_writer(owner, col));
        }
        if slot.is_temporal() {
            methods.push(synth_raw_reader(owner, col));
            // Rails-parity Time-accepting writer (lobsters' ban flow:
            // `self.banned_at = Time.now.utc`). A custom writer in the
            // model body must win, and `push_user_methods` runs after
            // this and drops collisions — so the synthesized writer
            // yields here (same dance as `synth_belongs_to_writer`),
            // to the name the custom one's `super` calls. The Ruby
            // family has it without a `super` too, as for any other
            // column: `attr_readonly` guards it, not the custom one.
            // Not where the app clones the model, whose `[]=` has no guards.
            let mut writer = synth_temporal_writer(owner, col, model);
            let by_app = app_writes_temporal(model, col);
            if by_app {
                answer_the_given_value(&mut writer);
            }
            let cloned = model.shares_attributes_with_clones;
            let public = writer.name.clone();
            let overridden = super::associations::model_defines_instance_method(model, &public);
            if overridden {
                writer.name = Symbol::from(format!("_write_{}_raw", col.name.as_str()));
            }
            // An enum's storage writer, or a method of the app's, has that name already.
            if !overridden
                || !model.enums.contains_key(&col.name)
                    && !super::associations::model_defines_instance_method(model, &writer.name)
                    && (by_app && !cloned
                        || model.methods().any(|m| (!cloned || m.name == public) && super::calls_bare(&m.body, &writer.name)))
            {
                methods.push(writer);
            }
        }
        methods.push(synth_attr_writer(
            owner,
            col,
            model,
            runtime_relation == super::RuntimeRelation::Present,
        ));
        // The model's own `<col>?` (a `def`, or an enum label sharing the
        // column's name) overrides the generic attribute query, as in
        // Rails, where attribute methods live in a module the class
        // includes; otherwise push_user_methods would keep the generated
        // predicate and discard the model's as a duplicate. A `def` that
        // calls `super` wants the generated one, which has no other name
        // to reach it by yet, so the generated predicate stays there.
        if !own_column_predicate(model, col) {
            // The model's own reader, where the predicate can ask it: a strict target types the call again from a
            // registry that doesn't know an unsigned reader's answer, and reads the stored value instead.
            let ruby = runtime_relation == super::RuntimeRelation::Present;
            let own = ruby.then(|| own_reader_ty(model, col)).flatten();
            let held = ruby && own.is_none() && ColumnSlot::classify(col, model).is_json();
            methods.push(synth_column_predicate(owner, col, own, held));
        }
        // `<col>_previously_changed?` and `saved_change_to_<col>?`
        // (ActiveModel::Dirty subset) — both read the runtime Base's
        // `saved_changes` diff of the last save, and Rails documents
        // them as the same question, so they share one body builder
        // rather than drifting apart. Both spellings are synthesized
        // because the name is per-column: nothing static can answer
        // `saved_change_to_title?` from a single method, and
        // method_missing is off the table
        // ([[feedback_runtime_must_be_statically_resolvable]]).
        // `id` is answered by Base's own flag (it never appears in the
        // attributes hash the diff is built from).
        if col.name.as_str() != "id" {
            methods.push(synth_column_dirty_pred(owner, col, prev_changed_name(col)));
            methods.push(synth_column_dirty_pred(owner, col, saved_change_name(col)));
            methods.push(synth_column_prev_was(owner, col));
            // The BEFORE-save half: `<col>_changed?`,
            // `will_save_change_to_<col>?` and `<col>_was`, read by
            // validations and before_* hooks. Each delegates to the
            // runtime Base's `changes_to_save` readers, the same split
            // the saved-change family above takes. A model's own `def`
            // of the name wins (a synthesized method would drop it).
            //
            // DEMAND-GATED, unlike the saved-change family: synthesized
            // only when some model body names it (see
            // `model_body_names`). Three methods per column on every
            // model is a surface each strict emitter would otherwise
            // have to learn (rust's hand-written model impl, go's
            // call-form list), for an answer that is the constant
            // false/nil on those lanes anyway.
            let demanded = demanded.get_or_insert_with(|| demanded_names(models));
            let is_enum = model.enums.contains_key(&col.name);
            let is_decimal = matches!(col.col_type, crate::schema::ColumnType::Decimal { .. });
            for (name, runtime, ret) in pending_change_methods(col) {
                if !cruby_target
                    && (name.as_str().ends_with("_came_from_user?")
                        || name.as_str().ends_with("_before_type_cast"))
                {
                    continue;
                }
                if name.as_str().ends_with("_before_type_cast") && (is_enum || is_decimal) {
                    continue;
                }
                // Not over a column of that name (`foo_change` beside `foo`): its reader answers it.
                if demanded.contains(&name)
                    && !table.columns.iter().any(|c| c.name == name)
                    && !super::associations::model_defines_instance_method(model, &name)
                {
                    methods.push(synth_column_delegate(owner, col, name, runtime, ret));
                }
            }
        }
    }

    // `<assoc>_previously_changed?` / `<assoc>_changed?` — Rails 7.1's
    // belongs_to dirty tracking, which asks the FOREIGN KEY's question
    // (lobsters' Comment: `hat_previously_changed?`). Same bodies as the
    // key column's predicates; demand-gated like the pending half.
    for item in &model.body {
        let crate::dialect::ModelBodyItem::Association {
            assoc: crate::dialect::Association::BelongsTo { name, foreign_key, .. },
            ..
        } = item
        else {
            continue;
        };
        let Some(col) = table.columns.iter().find(|c| c.name == *foreign_key) else { continue };
        let demanded = demanded.get_or_insert_with(|| demanded_names(models));
        let prev = Symbol::from(format!("{}_previously_changed?", name.as_str()));
        if demanded.contains(&prev) && !super::associations::model_defines_instance_method(model, &prev) {
            methods.push(synth_column_dirty_pred(owner, col, prev));
        }
        let pending = Symbol::from(format!("{}_changed?", name.as_str()));
        if demanded.contains(&pending)
            && !super::associations::model_defines_instance_method(model, &pending)
        {
            methods.push(synth_column_delegate(owner, col, pending, "attribute_changed?", Ty::Bool));
        }
    }

    // def self.table_name
    //
    // `model.table` — the name INGEST computed — not a second
    // derivation from the class name. The two disagree exactly where
    // Rails does: `pluralize_snake` keeps the namespace
    // (`push::subscriptions`) while Rails DEMODULIZES and prepends the
    // module parent's `table_name_prefix`, which is the entire reason
    // campfire's four-line `app/models/push.rb` exists. Ingest reads
    // both rules; this emitted the wrong name, so
    // `user.push_subscriptions.delete_all` issued `DELETE FROM
    // push::subscriptions` and SQLite answered "unrecognized token
    // ':'". Third copy of this rule found in one session
    // ([[feedback_port_dont_derive_inflections]]).
    // Public metadata stays raw; Relation consumes the SQL spelling so
    // dynamic chains use the same quoting authority as compiled Arel.
    for (name, value) in [
        ("table_name", model.table.0.as_str().to_string()),
        ("_table_sql", crate::naming::sql_ident(model.table.0.as_str())),
    ] {
        methods.push(MethodDef {
            visibility: crate::dialect::MethodVisibility::Public,
            unsupported_formals: None,
            has_anonymous_block: false,
            name_span: crate::span::Span::synthetic(),
            name: Symbol::from(name),
            receiver: MethodReceiver::Class,
            params: Vec::new(),
            body: lit_str(value),
            signature: Some(fn_sig(vec![], Ty::Str)),
            effects: EffectSet::default(),
            enclosing_class: Some(owner.0.clone()),
            kind: AccessorKind::Method,
            is_async: false,
            mutates_self: false,
            block_param: None,
        });
    }

    // `Model.model_name`, Rails' `ActiveModel::Name` of the class, each form written in: the runtime derives none, and a
    // strict target has no inflector to. The ruby family's only, whose runtime carries `ActiveModel::Name`.
    // Skip synthesis when the model or any ancestor model explicitly defines `def self.model_name`
    // (e.g. `ApplicationRecord` overriding `model_name` to demodulize namespaced models), so the
    // synthesized method does not shadow the inherited override.
    let defines_model_name_in_chain = {
        let mut cur = Some(model);
        let mut hops = 0usize;
        let mut found = false;
        while let Some(m) = cur {
            if m.methods().any(|md| md.receiver == MethodReceiver::Class && md.name.as_str() == "model_name") {
                found = true;
                break;
            }
            hops += 1;
            if hops > 32 {
                break;
            }
            cur = m.parent.as_ref().and_then(|p| models.iter().find(|cand| &cand.name == p));
        }
        found
    };
    if runtime_relation == super::RuntimeRelation::Present && !defines_model_name_in_chain {
        methods.push(model_name_method(model));
    }

    let composite = crate::lower::composite_key::columns(model, table);
    // Custom keys keep their existing declarations. Only a plain,
    // unchanged id:false table supplies evidence for a nil override.
    let primary_key = model.primary_key.as_ref().or_else(|| {
        table.columns.iter().find(|col| col.primary_key && col.name.as_str() != "id").map(|col| &col.name)
    });
    if primary_key.is_some() || (table.known_keyless && composite.is_none()) {
        methods.push(MethodDef {
            visibility: crate::dialect::MethodVisibility::Public,
            unsupported_formals: None,
            has_anonymous_block: false,
            name_span: crate::span::Span::synthetic(),
            name: Symbol::from("primary_key"),
            receiver: MethodReceiver::Class,
            params: Vec::new(),
            body: primary_key.map_or_else(nil_lit, |pk| lit_str(pk.as_str().to_string())),
            signature: Some(fn_sig(vec![], if primary_key.is_some() { Ty::Str } else { Ty::Nil })),
            effects: EffectSet::default(),
            enclosing_class: Some(owner.0.clone()),
            kind: AccessorKind::Method,
            is_async: false,
            mutates_self: false,
            block_param: None,
        });
    }

    // String/UUID keys must not use Base's Integer finder cast. Derive
    // this from the key column, not an example value or the caller's ID.
    let key_name = primary_key.map_or("id", |k| k.as_str());
    if table.columns.iter().any(|c| c.name.as_str() == key_name && ty_of_column(&c.col_type) == Ty::Str) {
        methods.push(MethodDef {
            visibility: crate::dialect::MethodVisibility::Public,
            unsupported_formals: None,
            has_anonymous_block: false,
            name_span: Span::synthetic(),
            name: Symbol::from("_string_primary_key"),
            receiver: MethodReceiver::Class,
            params: vec![],
            body: with_ty(Expr::new(Span::synthetic(), ExprNode::Lit {
                value: Literal::Bool { value: true },
            }), Ty::Bool),
            signature: Some(fn_sig(vec![], Ty::Bool)),
            effects: EffectSet::default(),
            enclosing_class: Some(owner.0.clone()),
            kind: AccessorKind::Method,
            is_async: false,
            mutates_self: false,
            block_param: None,
        });
    }

    // def self._conflict_predicate(columns) — the predicate of the
    // unique index `upsert_all(unique_by:)` names, else "". `columns` is
    // the target's column names, sorted and joined with ", ". Like
    // Rails' `InsertAll`, the target is the first unique index by name
    // with those columns, in any order, and a partial one adds its
    // `WHERE`, without which SQLite matches no partial index. Emitted
    // only when some target has a predicate; the runtime's default
    // answers "" for everyone else. The predicate is the one the DDL of
    // the emit's dialect renders (`Dialect::current`).
    let mut unique: Vec<&crate::schema::Index> = table.indexes.iter().filter(|i| i.unique && i.expression.is_none()).collect();
    unique.sort_by(|a, b| a.name.as_str().cmp(b.name.as_str()));
    let mut targets: Vec<(String, Option<String>)> = Vec::new();
    for i in unique {
        let mut cols: Vec<&str> = i.columns.iter().map(|c| c.as_str()).collect();
        cols.sort_unstable();
        let cols = cols.join(", ");
        if targets.iter().any(|(c, _)| *c == cols) {
            continue;
        }
        let predicate = crate::emit::shared::schema_sql::Dialect::current()
            .index_predicate(table, i, source)
            .map(str::to_string);
        targets.push((cols, predicate));
    }
    let partial: Vec<(String, String)> =
        targets.into_iter().filter_map(|(cols, p)| p.map(|p| (cols, p))).collect();
    if !partial.is_empty() {
        let columns = Symbol::from("columns");
        let mut body = lit_str(String::new());
        for (cols, predicate) in partial.into_iter().rev() {
            let cond = with_ty(
                Expr::new(
                    Span::synthetic(),
                    ExprNode::Send {
                        recv: Some(var_ref(columns.clone())),
                        method: Symbol::from("=="),
                        args: vec![lit_str(cols)],
                        block: None,
                        parenthesized: false,
                    },
                ),
                Ty::Bool,
            );
            body = with_ty(
                Expr::new(
                    Span::synthetic(),
                    ExprNode::If { cond, then_branch: lit_str(predicate), else_branch: body },
                ),
                Ty::Str,
            );
        }
        methods.push(MethodDef {
            unsupported_formals: None,
            has_anonymous_block: false,
            name_span: crate::span::Span::synthetic(),
            name: Symbol::from("_conflict_predicate"),
            receiver: MethodReceiver::Class,
            visibility: crate::dialect::MethodVisibility::Public,
            params: vec![Param::positional(columns.clone())],
            body,
            signature: Some(fn_sig(vec![(columns, Ty::Str)], Ty::Str)),
            effects: EffectSet::default(),
            enclosing_class: Some(owner.0.clone()),
            kind: AccessorKind::Method,
            is_async: false,
            mutates_self: false,
            block_param: None,
        });
    }

    // def self._unique_index_columns(name) — the columns, joined with
    // ", " in key order, of the unique index `name`, else "": a
    // `unique_by:` naming an index (`upsert_all(rows, unique_by:
    // "index_x_on_a_and_b")`) means its columns, as in Rails'
    // `InsertAll`. Emitted only for a table with a unique index; the
    // runtime's default answers "" for everyone else.
    let named: Vec<(String, Option<String>)> = {
        let mut unique: Vec<&crate::schema::Index> = table.indexes.iter().filter(|i| i.unique).collect();
        unique.sort_by(|a, b| a.name.as_str().cmp(b.name.as_str()));
        unique
            .into_iter()
            .filter(|i| !i.name.as_str().is_empty())
            .map(|i| (i.name.as_str().to_string(), i.expression.is_none().then(|| i.columns.iter().map(|c| c.as_str()).collect::<Vec<_>>().join(", "))))
            .collect()
    };
    if !named.is_empty() {
        let name = Symbol::from("name");
        let mut body = lit_str(String::new());
        for (index, cols) in named.into_iter().rev() {
            let target = cols.map(lit_str).unwrap_or_else(|| with_ty(Expr::new(
                Span::synthetic(), ExprNode::Raise { value: lit_str(format!("unique_by expression index `{index}` is not supported")) },
            ), Ty::Bottom));
            let cond = with_ty(
                Expr::new(
                    Span::synthetic(),
                    ExprNode::Send {
                        recv: Some(var_ref(name.clone())),
                        method: Symbol::from("=="),
                        args: vec![lit_str(index)],
                        block: None,
                        parenthesized: false,
                    },
                ),
                Ty::Bool,
            );
            body = with_ty(
                Expr::new(Span::synthetic(), ExprNode::If { cond, then_branch: target, else_branch: body }),
                Ty::Str,
            );
        }
        methods.push(MethodDef {
            unsupported_formals: None,
            has_anonymous_block: false,
            name_span: crate::span::Span::synthetic(),
            name: Symbol::from("_unique_index_columns"),
            receiver: MethodReceiver::Class,
            visibility: crate::dialect::MethodVisibility::Public,
            params: vec![Param::positional(name.clone())],
            body,
            signature: Some(fn_sig(vec![(name, Ty::Str)], Ty::Str)),
            effects: EffectSet::default(),
            enclosing_class: Some(owner.0.clone()),
            kind: AccessorKind::Method,
            is_async: false,
            mutates_self: false,
            block_param: None,
        });
    }

    // Schema column-name lists. Time vs date stay separate so JSON can
    // apply ISO8601-with-offset vs calendar-only without sniffing values.
    push_schema_symbol_list(methods, owner, "schema_columns", table, |_| true);
    push_schema_column_types(methods, owner, table, source);
    let aliases = crate::ingest::alias_attribute::aliases_over(model, &table.columns);
    if !aliases.is_empty() {
        let name = Symbol::from("name");
        let mut body = if runtime_relation == super::RuntimeRelation::Present {
            with_ty(
                Expr::new(Span::synthetic(), ExprNode::Super { args: Some(vec![with_ty(var_ref(name.clone()), Ty::Str)]), block: None }),
                Ty::Str,
            )
        } else {
            with_ty(var_ref(name.clone()), Ty::Str)
        };
        for (alias, column) in aliases.into_iter().rev() {
            let cond = with_ty(
                Expr::new(
                    Span::synthetic(),
                    ExprNode::Send {
                        recv: Some(with_ty(var_ref(name.clone()), Ty::Str)),
                        method: Symbol::from("=="),
                        args: vec![lit_str(alias.as_str().to_string())],
                        block: None,
                        parenthesized: false,
                    },
                ),
                Ty::Bool,
            );
            body = with_ty(
                Expr::new(
                    Span::synthetic(),
                    ExprNode::If {
                        cond,
                        then_branch: lit_str(column.as_str().to_string()),
                        else_branch: body,
                    },
                ),
                Ty::Str,
            );
        }
        methods.push(MethodDef {
            unsupported_formals: None,
            has_anonymous_block: false,
            name_span: Span::synthetic(),
            name: Symbol::from("_resolve_attribute_alias"),
            receiver: MethodReceiver::Class,
            visibility: crate::dialect::MethodVisibility::Public,
            params: vec![Param::positional(name.clone())],
            body,
            signature: Some(fn_sig(vec![(name, Ty::Str)], Ty::Str)),
            effects: EffectSet::default(),
            enclosing_class: Some(owner.0.clone()),
            kind: AccessorKind::Method,
            is_async: false,
            mutates_self: false,
            block_param: None,
        });
    }
    if runtime_relation == super::RuntimeRelation::Present {
        let api = attribute_api_names(model, table);
        if !api.is_empty() {
            let sym_array = Ty::Array { elem: std::sync::Arc::new(Ty::Sym) };
            let casting: Vec<Symbol> = api
                .iter()
                .filter(|a| {
                    !super::associations::model_defines_instance_method(
                        model,
                        &Symbol::from(format!("{}=", a.as_str())),
                    )
                })
                .cloned()
                .collect();
            let body = with_ty(
                Expr::new(Span::synthetic(), ExprNode::Array { elements: api.into_iter().map(lit_sym).collect(), style: ArrayStyle::Brackets }),
                sym_array.clone(),
            );
            methods.push(MethodDef {
                visibility: crate::dialect::MethodVisibility::Public,
                unsupported_formals: None,
                has_anonymous_block: false,
                name_span: Span::synthetic(),
                name: Symbol::from("schema_attribute_api_names"),
                receiver: MethodReceiver::Class,
                params: Vec::new(),
                body,
                signature: Some(fn_sig(vec![], sym_array.clone())),
                effects: EffectSet::default(),
                enclosing_class: Some(owner.0.clone()),
                kind: AccessorKind::Method,
                is_async: false,
                mutates_self: false,
                block_param: None,
            });
            let casting_body = with_ty(
                Expr::new(Span::synthetic(), ExprNode::Array { elements: casting.into_iter().map(lit_sym).collect(), style: ArrayStyle::Brackets }),
                sym_array.clone(),
            );
            methods.push(MethodDef {
                visibility: crate::dialect::MethodVisibility::Public,
                unsupported_formals: None,
                has_anonymous_block: false,
                name_span: Span::synthetic(),
                name: Symbol::from("schema_attribute_api_casting_names"),
                receiver: MethodReceiver::Class,
                params: Vec::new(),
                body: casting_body,
                signature: Some(fn_sig(vec![], sym_array)),
                effects: EffectSet::default(),
                enclosing_class: Some(owner.0.clone()),
                kind: AccessorKind::Method,
                is_async: false,
                mutates_self: false,
                block_param: None,
            });
            // Not `[]`: serialization reads the public reader (Rails' `read_attribute_for_serialization`), an override too.
            let name = Symbol::from("name");
            let arms: Vec<crate::expr::Arm> = attribute_api_names(model, table)
                .into_iter()
                .map(|attribute| crate::expr::Arm {
                    pattern: crate::expr::Pattern::Lit { value: Literal::Str { value: attribute.as_str().to_string() } },
                    guard: None,
                    body: self_read(&attribute),
                })
                .collect();
            let to_s = Expr::new(Span::synthetic(), ExprNode::Send {
                recv: Some(var_ref(name.clone())), method: Symbol::from("to_s"), args: Vec::new(), block: None, parenthesized: false,
            });
            methods.push(MethodDef {
                visibility: crate::dialect::MethodVisibility::Public,
                unsupported_formals: None,
                has_anonymous_block: false,
                name_span: Span::synthetic(),
                name: Symbol::from("_attribute_api_read"),
                receiver: MethodReceiver::Instance,
                params: vec![Param::positional(name.clone())],
                body: Expr::new(Span::synthetic(), ExprNode::Case { scrutinee: to_s, arms }),
                signature: Some(fn_sig(vec![(name, Ty::Sym)], Ty::Untyped)),
                effects: EffectSet::default(),
                enclosing_class: Some(owner.0.clone()),
                kind: AccessorKind::Method,
                is_async: false,
                mutates_self: false,
                block_param: None,
            });
        }
        push_schema_integer_query_limits(methods, model, table);
        let integer_enum = |c: &Column| ty_of_column(&c.col_type) == Ty::Int && model.enums.contains_key(&c.name) && enum_arrays(model, c).is_some();
        if table.columns.iter().any(integer_enum) {
            push_schema_symbol_list(methods, owner, "schema_integer_enum_columns", table, integer_enum);
        }
        push_schema_decimal_scales(methods, model, table);
        push_decimal_value(methods, model, table);
        push_schema_uuid_query_columns(methods, model, table);
        push_condition_model(methods, model, models);
    }
    let mut json_coder = crate::lower::serialize::json_serialize_columns(model);
    for (_, col, _) in crate::lower::serialize::json_attribute_decls(model) {
        if table.columns.iter().any(|c| {
            c.name == col && matches!(c.col_type, crate::schema::ColumnType::String { .. } | crate::schema::ColumnType::Text)
        }) {
            json_coder.insert(col);
        }
    }
    if table.columns.iter().any(|c| json_coder.contains(&c.name)) {
        push_schema_symbol_list(methods, owner, "schema_json_coder_columns", table, |c| json_coder.contains(&c.name));
    }
    push_decode_plucked(methods, model, table, runtime_relation);
    push_encode_written(methods, owner, table, runtime_relation);
    push_schema_symbol_list(methods, owner, "schema_time_columns", table, |c| {
        matches!(c.col_type, crate::schema::ColumnType::DateTime | crate::schema::ColumnType::Time)
    });
    if table.columns.iter().any(|c| c.col_type == crate::schema::ColumnType::Clock) {
        push_schema_symbol_list(methods, owner, "schema_clock_columns", table, |c| c.col_type == crate::schema::ColumnType::Clock);
    }
    push_schema_symbol_list(methods, owner, "schema_date_columns", table, |c| {
        matches!(c.col_type, crate::schema::ColumnType::Date)
    });
    push_schema_symbol_list(methods, owner, "schema_boolean_columns", table, |c| {
        matches!(c.col_type, crate::schema::ColumnType::Boolean)
    });
    push_schema_symbol_list(methods, owner, "schema_decimal_columns", table, |c| {
        matches!(c.col_type, crate::schema::ColumnType::Decimal { .. })
    });

    // def self.instantiate(row); instance = from_row(<Model>Row.from_raw(row)); instance.mark_persisted!; instance; end
    //
    // The adapter shim returns Hash[Symbol, untyped]; the framework Ruby
    // narrows it once via `<Model>Row.from_raw(row)` and then constructs
    // the model via `<Model>.from_row(typed_row)`. The Hash-shaped
    // boundary stops at `from_raw`; everything downstream is typed.
    methods.push(synth_instantiate(
        owner,
        model_declares_after_initialize(model),
        runtime_relation == super::RuntimeRelation::Present,
    ));

    // def attributes_before_type_cast; { "id" => @id, "created_at" => @created_at_raw, ... }; end
    //
    // Rails' raw column values, String-keyed: each column's STORAGE slot,
    // which is exactly what hydration wrote (`hydration_setter`) — the
    // DB text of a temporal column, an enum's stored integer, a JSON
    // column's text. So `instantiate` on the result rebuilds the record; campfire's `RecordCache` snapshots records
    // this way. Shaken when nothing calls it.
    methods.push(synth_attributes_before_type_cast(owner, table));

    // def self.from_row(row); instance = new; instance.<col> = row.<col>; ...; instance; end
    //
    // Per-target emitters get a typed factory: input is `<Model>Row`
    // (typed slots from the schema), output is the persisted model. No
    // Hash flowing through. Pattern (b) from the handoff: separate
    // class-method factories rather than overloaded initialize.
    let skips_defaults = hydration_skips_defaults(model, runtime_relation) && !keeps_defaults;
    let says_loading = skips_defaults || loads_without_its_scope(model, runtime_relation);
    methods.push(synth_from_row(owner, table, model, says_loading));

    // def self.from_stmt(stmt); instance = new; instance.<col> = Db.column_*(stmt, i); ...; mark_persisted!; instance; end
    //
    // Positional-path twin of `from_row`. Where `from_row` takes a
    // typed `<Model>Row` (the Hash/gem-adapter boundary), `from_stmt`
    // reads straight off a prepared-statement handle via the per-target
    // `Db.column_*` surface — no intermediate Row allocation on the hot
    // read path. Hydrates the full schema-column set in declaration
    // order at offset 0, so the SELECT feeding it MUST project every
    // column in that order (`ColumnSpec::All`). The Arel visitor only
    // routes `All`-projection hydrate sites here; a future `Named`
    // (partial/reordered) projection stays on its own inline path.
    methods.push(synth_from_stmt(owner, table, model, says_loading));

    // (No per-model `assign_from_row`: `Base#reload` dispatches to the
    // synthesized `_adapter_reload`, which re-reads the row off a
    // prepared statement and writes the column ivars directly. The
    // Hash-shaped `assign_from_row` contract survives only as Base's
    // no-op + the hand-written subclass in the framework base_test;
    // synthesizing it per model produced a dead method on every model
    // in every app — measured zero call sites in both the blog and
    // lobsters emits.)

    // def initialize(attrs = {}); super(); per-column self.col = attrs[:col] [|| 0 for id]; end
    methods.push(synth_initialize(owner, table, model, &inherited_belongs_to(model, models, table, runtime_relation), through_joins, runtime_relation, skips_defaults, cruby_target));

    // def id; @identifier; end / def id=(value); @identifier = value; end
    // — when the key column is not called `id` and the table has no
    // `id` column. That alias is `record.id` for a renamed key (#90).
    // An `id` column that sits beside the key keeps its own reader and
    // writer; `pluck(:id)` and `record.id` are that column.
    let has_id_column = table.columns.iter().any(|c| c.name.as_str() == "id");
    if !has_id_column
        && let Some(key) = table.columns.iter().find(|c| c.primary_key && c.name.as_str() != "id")
    {
        methods.push(synth_key_alias_reader(owner, key));
        methods.push(synth_key_alias_writer(owner, key));
    }
    // Loaded `ids` reads `_primary_key_value`, not `id`, so the key
    // and a coexisting `id` column stay distinct.
    if key_name != "id"
        && !super::associations::model_defines_instance_method(model, &Symbol::from("_primary_key_value"))
        && let Some(col) = table.columns.iter().find(|c| c.name.as_str() == key_name)
    {
        methods.push(synth_primary_key_value(owner, col));
    }

    // def attributes; { col: @col, ... } excluding id; end
    methods.push(synth_attributes(owner, table, model, runtime_relation));
    if let Some(snap) = synth_attributes_snapshot(owner, table, model, runtime_relation) {
        methods.push(snap);
    }
    // `def _settle_held_columns`: each JSON column's held value written to its stored text when changed in place, ahead
    // of the row write (the ruby-family `save_after_validation` calls it) and of `attributes`.
    methods.extend(synth_held_columns(owner, "_settle_held_columns", settled_columns(table, model, runtime_relation)));
    if !super::late_defaults::columns(model, table, runtime_relation).is_empty() {
        methods.push(synth_with_defaults(owner));
    }
    // `def _reread_held_columns`, once the row is written.
    let reread = table.columns.iter().filter_map(|c| ColumnSlot::classify(c, model).hstore_reread()).collect();
    methods.extend(synth_held_columns(owner, "_reread_held_columns", reread));
    methods.push(synth_serializable_hash(owner, table, model, runtime_relation));

    // def [](name): dispatch by public column name, then selected alias.
    methods.push(synth_index_read(owner, table, model, runtime_relation));
    if runtime_relation == super::RuntimeRelation::Present {
        methods.extend(synth_clear_for_dup(owner, table, model, models, runtime_relation));
    }

    // def []=(name, value); case name; when :col then @col = value; ...; end; end
    methods.push(synth_index_write(owner, table, model, runtime_relation));
    if runtime_relation == super::RuntimeRelation::Present {
        methods.push(synth_mass_attribute_writer(model, table, through_joins));
        methods.extend(synth_columns_written_by_app(owner, model, table));
    }

    // def update(attrs) / update!(attrs) — Rails-shaped: an attribute
    // Hash over the model's writable surface, saved.
    //
    // These used to be MONOMORPHIZED onto the canonical `<Resource>Params`
    // whenever any controller permitted this resource, which conflated two
    // different contracts. `<Resource>Params` is a MASS-ASSIGNMENT
    // BOUNDARY: deliberately narrower than the model's writers, and one
    // resource can carry several mutually-unrelated lists. `update` is not
    // that boundary — Rails guards at the params layer precisely so
    // `update` doesn't have to — and the model's own code calls it with
    // keys no permit list contains (campfire's `User#deactivate` writes
    // `status:`, which no controller permits, with a Symbol into an
    // integer enum). No `from_attrs` bridge can close that gap: the slots
    // don't exist, and the values are Strings, Symbols, Integers, nils,
    // Times and Hashes where a params slot is `Str`.
    //
    // So the typed assignment keeps its own name for every permit list
    // (`update_from_<class>` via `push_update_typed_variants`), the
    // controller call sites the lowerer already rewrites are retargeted
    // there (`rewrite_update_to_typed_variant`), and `update` stays
    // Rails-shaped for everyone else.
    for bang in [false, true] {
        methods.push(synth_update_hash(owner, model, table, bang, runtime_relation));
    }

    // def fill_timestamps(creating); now = ActiveSupport.db_now; @updated_at = now; @created_at = now if creating; end
    //
    // Residualizes `ActiveRecord::Base#fill_timestamps`, which probes the
    // schema at RUNTIME (`schema_columns.include?(:updated_at)`) on every
    // save. Column presence is a compile-time-constant fact, so the
    // per-model override drops the `include?` guards and emits only the
    // live assignments. Models with neither timestamp column get no
    // override and fall through to Base's (already-inert) generic version.
    if let Some(m) = synth_fill_timestamps(owner, table) {
        methods.push(m);
    }
}

/// Per-model `fill_timestamps(creating)` — the compile-time
/// residualization of `ActiveRecord::Base#fill_timestamps`. The Base
/// version reads `self.class.schema_columns` and tests
/// `.include?(:updated_at)` / `.include?(:created_at)` on every save;
/// those facts are statically known per model, so the override drops
/// the probes and emits only the live assignments:
///
///   def fill_timestamps(creating)
///     now = ActiveSupport.db_now
///     @updated_at_raw = now
///     @created_at_raw = now if creating
///   end
///
/// (Timestamps are temporal columns, so the stamps land on the
/// `<col>_raw` storage ivar — see `col_storage_name`.)
///
/// `ActiveSupport.db_now` is the write-side temporal intrinsic
/// (sibling of the read-side `parse_db_time`): current UTC time in
/// Rails' exact storage form, `YYYY-MM-DD HH:MM:SS.ffffff` — space
/// separator, zero-padded 6-digit fractional seconds, no zone marker.
/// Matching Rails byte-for-byte keeps a column's TEXT values
/// homogeneous when a roundhouse-emitted app writes into a
/// Rails-created database, which is what keeps lexicographic
/// (SQL TEXT) comparison and ORDER BY correct — the previous
/// `Time.now.utc.iso8601` form ("…T…Z", whole seconds) sorted after
/// every same-day Rails-form value and dropped sub-second precision.
///
/// Returns `None` for a model with neither timestamp column — it keeps
/// Base's generic version, whose two `include?` checks both return false
/// (already a no-op), so an empty override would be pure noise.
/// `updated_at` is stamped on every save, `created_at` only on insert
/// (`if creating`) — matching the Base semantics exactly. The `now`
/// local is used at up to two sites; that's the same shape Base's
/// hand-written body already presents to the rust `str_color`
/// ownership pass, so no new clone-insertion handling is needed.
/// Names of the optional synthesized per-model surface — methods this
/// module creates for every model that exist only in case app code
/// calls them, and that tree-shake may therefore drop when
/// unreachable: the per-column presence predicates (`<col>?`), the
/// per-column dirty predicates (`<col>_previously_changed?`), and the
/// `update!` bang variant. Everything else synthesized here is load-
/// bearing framework contract (adapter primitives, row hydration,
/// lifecycle hooks — called from runtime `Base` bodies via bare
/// sends) and must never appear in this list.
///
/// Derives names with the same format strings the synthesizers use,
/// against the same column set, so the list can't drift from the
/// synthesis. Measured (blog + lobsters emits): these families are
/// where every synthesized-but-dead model method lives.
pub fn shakeable_synthesized_names(table: &Table, model: &Model) -> Vec<Symbol> {
    let mut names: Vec<Symbol> = Vec::new();
    for col in &table.columns {
        // Mirror push_schema_methods: a model's own predicate was not
        // synthesized and must never be a shake candidate.
        if !own_column_predicate(model, col) {
            names.push(Symbol::from(format!("{}?", col.name.as_str())));
        }
        // Mirrors the two `synth_column_dirty_pred` spellings (both
        // skipped for `id`, which Base answers from its own flag).
        // Shares the synthesizers' own name helpers, so a rename can't
        // silently strand one of them here.
        if col.name.as_str() != "id" {
            names.push(prev_changed_name(col));
            names.push(saved_change_name(col));
            names.push(prev_was_name(col));
            let skip_btc = model.enums.contains_key(&col.name)
                || matches!(col.col_type, crate::schema::ColumnType::Decimal { .. });
            names.extend(pending_change_methods(col).into_iter().filter_map(|(n, _, _)| {
                (!(skip_btc && n.as_str().ends_with("_before_type_cast"))).then_some(n)
            }));
        }
    }
    // Read only by the runtime's bulk writes (`_conflict_target`).
    if table.indexes.iter().any(|i| i.unique) {
        names.push(Symbol::from("_unique_index_columns"));
    }
    // Mirrors `synth_update_typed(.., bang: true)`.
    names.push(Symbol::from("update!"));
    names.push(Symbol::from("attributes_before_type_cast"));
    names
}

fn synth_attributes_before_type_cast(owner: &ClassId, table: &Table) -> MethodDef {
    let entries = table
        .columns
        .iter()
        .map(|col| {
            let key = with_ty(lit_str(col.name.as_str().to_string()), Ty::Str);
            let value = with_ty(
                Expr::new(Span::synthetic(), ExprNode::Ivar { name: col_storage_name(col) }),
                super::ty_of_column_slot(col),
            );
            (key, value)
        })
        .collect();
    let ret = Ty::Hash { key: std::sync::Arc::new(Ty::Str), value: std::sync::Arc::new(Ty::Untyped) };
    let body = with_ty(Expr::new(Span::synthetic(), ExprNode::Hash { entries, kwargs: false }), ret.clone());
    MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name: Symbol::from("attributes_before_type_cast"),
        receiver: MethodReceiver::Instance,
        params: Vec::new(),
        body,
        signature: Some(fn_sig(Vec::new(), ret)),
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: false,
        block_param: None,
    }
}

fn synth_fill_timestamps(owner: &ClassId, table: &Table) -> Option<MethodDef> {
    let find_col = |n: &str| table.columns.iter().find(|c| c.name.as_str() == n);
    let updated_col = find_col("updated_at");
    let created_col = find_col("created_at");
    if updated_col.is_none() && created_col.is_none() {
        return None;
    }

    let creating = Symbol::from("creating");
    let now = Symbol::from("now");

    // now = ActiveSupport.db_now
    let db_now = with_ty(
        Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(Expr::new(
                    Span::synthetic(),
                    ExprNode::Const { path: vec![Symbol::from("ActiveSupport")] },
                )),
                method: Symbol::from("db_now"),
                args: Vec::new(),
                block: None,
                parenthesized: false,
            },
        ),
        Ty::Str,
    );
    let mut stmts = vec![with_ty(
        Expr::new(
            Span::synthetic(),
            ExprNode::Assign {
                target: LValue::Var { id: VarId(0), name: now.clone() },
                value: db_now,
            },
        ),
        Ty::Str,
    )];

    // `@<storage> = now` — an Assign returning the (String) timestamp
    // value. Timestamps are temporal columns, so this lands on the
    // `<col>_raw` storage ivar.
    let assign_now = |col: &Column| {
        with_ty(
            Expr::new(
                Span::synthetic(),
                ExprNode::Assign {
                    target: LValue::Ivar { name: col_storage_name(col) },
                    value: with_ty(var_ref(now.clone()), Ty::Str),
                },
            ),
            Ty::Str,
        )
    };

    // Rails' `_create_record` stamps a timestamp column only `unless
    // _read_attribute(column)` — a value the caller set survives the
    // insert. campfire's message fixtures set `created_at: 36.minutes
    // .ago` and page by it; stamping over them put every fixture in
    // the same millisecond and the "page after" test on the luck of
    // the microsecond. An UPDATE still restamps `updated_at`
    // unconditionally, as Rails does.
    let bool_op = |op: BoolOpKind, left: Expr, right: Expr| {
        with_ty(
            Expr::new(
                Span::synthetic(),
                ExprNode::BoolOp { op, surface: Default::default(), left, right },
            ),
            Ty::Bool,
        )
    };
    // "Unset" is nil OR the empty String: `initialize(attrs)` seeds a
    // temporal slot with `attrs[:col] || ""`, the non-nullable slot's
    // stand-in for nil.
    let col_unset = |col: &Column| {
        bool_op(
            BoolOpKind::Or,
            with_ty(no_arg_send(col_ivar(col, Ty::Str), "nil?"), Ty::Bool),
            with_ty(no_arg_send(col_ivar(col, Ty::Str), "empty?"), Ty::Bool),
        )
    };
    let is_creating = || with_ty(var_ref(creating.clone()), Ty::Bool);
    let not_creating = || with_ty(no_arg_send(is_creating(), "!"), Ty::Bool);

    // @updated_at_raw = now if !creating || @updated_at_raw.nil? || @updated_at_raw.empty?
    if let Some(col) = updated_col {
        stmts.push(Expr::new(
            Span::synthetic(),
            ExprNode::If {
                cond: bool_op(BoolOpKind::Or, not_creating(), col_unset(col)),
                then_branch: assign_now(col),
                else_branch: nil_lit(),
            },
        ));
    }

    // @created_at_raw = now if creating && (@created_at_raw.nil? || @created_at_raw.empty?)  (insert only)
    if let Some(col) = created_col {
        stmts.push(Expr::new(
            Span::synthetic(),
            ExprNode::If {
                cond: bool_op(BoolOpKind::And, is_creating(), col_unset(col)),
                then_branch: assign_now(col),
                else_branch: nil_lit(),
            },
        ));
    }

    Some(MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name: Symbol::from("fill_timestamps"),
        receiver: MethodReceiver::Instance,
        params: vec![Param::positional(creating.clone())],
        body: seq(stmts),
        signature: Some(fn_sig(vec![(creating, Ty::Bool)], Ty::Nil)),
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: false,
        block_param: None,
    })
}

/// Rails generates a `<column>?` predicate for every attribute. A boolean
/// column's predicate is the value's truthiness (`is_deleted?` →
/// `@is_deleted`); every other column's is a presence check (`deleted_at?`
/// → `!@deleted_at.nil?`). The `!nil?` form is exact for nil-vs-present and
/// correct for both nullable and NOT NULL columns (a non-null `@col` is
/// never nil, so the predicate is constant-true); the string-specific
/// empty-is-also-blank nuance of Rails' `present?` isn't modeled (rare, and
/// keeps the body trivially typed `Bool`).
///
/// Emitting `<col>?` for every column relies on each target's renderer
/// disambiguating the `?` suffix from the same-named reader (`deleted_at`
/// vs `deleted_at?`) — Ruby/Crystal/Elixir keep `?`, TS prepends `is_`,
/// Python suffixes `_p`, and the strip targets (Kotlin/Swift/C#/Go/Rust)
/// affix `Pred`/`_pred`. Before that was uniform this synthesizer fired for
/// boolean columns only (and no fixture has one, so it was never exercised
/// cross-target).
/// The model's own `<col>?` (a `def`, or an enum label sharing the
/// column's name) replaces the generated attribute predicate, which is
/// then neither synthesized nor a tree-shake candidate.
pub fn own_column_predicate(model: &Model, col: &Column) -> bool {
    let predicate = Symbol::from(format!("{}?", col.name.as_str()));
    super::associations::model_defines_instance_method(model, &predicate)
        && (model.enums.contains_key(&col.name) || !instance_method_calls_super(model, &predicate))
}

/// Some instance `def` of `name` in the model body calls `super`.
fn instance_method_calls_super(model: &Model, name: &Symbol) -> bool {
    use crate::dialect::ModelBodyItem;
    fn calls_super(e: &Expr) -> bool {
        let mut found = matches!(&*e.node, ExprNode::Super { .. });
        e.node.for_each_child(&mut |c| found = found || calls_super(c));
        found
    }
    model.body.iter().any(|item| {
        matches!(item, ModelBodyItem::Method { method, .. }
            if method.name == *name && method.receiver == MethodReceiver::Instance && calls_super(&method.body))
    })
}

/// The predicate asks what Rails' `query_attribute` asks, the reader (`public_send`): the model's own, whose answer
/// is `own`, read once into `value` and cast by that type (a zero number is false, blank text is false); otherwise
/// the stored value, cast by the column's. A `held` one (a JSON-held column's on the ruby family) is the reader's too,
/// a change made in place included: neither blank (`{}`, `[]`) nor the number zero.
fn synth_column_predicate(owner: &ClassId, col: &Column, own: Option<Ty>, held: bool) -> MethodDef {
    let reads_own = own.is_some();
    let col_ty = own.as_ref().map_or_else(|| ty_of_column(&col.col_type), |ty| ty.clone().strip_nil());
    // The value's real type: a nullable column's ivar holds nil, and the comparison below has to be against what a
    // strict target actually holds (comparing an `Option<String>` to `""` doesn't typecheck).
    let slot_ty = own.unwrap_or_else(|| super::ty_of_column_slot(col));
    let nilable = matches!(slot_ty, Ty::Union { .. });
    let value = Symbol::from("value");
    let read = |ty: Ty| if reads_own { with_ty(var_ref(value.clone()), ty) } else { col_ivar(col, ty) };
    let not = |test: Expr| with_ty(no_arg_send(with_ty(test, Ty::Bool), "!"), Ty::Bool);
    // `!value.nil?` — a typed presence test.
    let not_nil = || not(no_arg_send(read(slot_ty.clone()), "nil?"));
    // The nil-excluded value. `Cast` is the IR's narrowing bridge: the
    // ruby family unwraps it to the bare read, Crystal renders `.as(T)`,
    // rust unwraps the Option — all guarded by the `!nil?` conjunct
    // that precedes it, which short-circuits in every target. Sound only
    // because both read the same value: the ivar, or the one local.
    let scalar_read = |ty: Ty| {
        if nilable {
            with_ty(
                Expr::new(Span::synthetic(), ExprNode::Cast { value: read(slot_ty.clone()), target_ty: ty.clone() }),
                ty,
            )
        } else {
            read(ty)
        }
    };
    let body = match &col_ty {
        // Boolean: the value's truthiness (`when true then true; false/nil
        // then false`). A reader that may answer nil is asked first whether it does.
        Ty::Bool if nilable && reads_own => and_bool(not_nil(), scalar_read(Ty::Bool)),
        Ty::Bool => read(Ty::Bool),
        // Numeric: present AND non-zero (`!value.zero?`). `0` → false.
        Ty::Int | Ty::Float => and_bool(
            not_nil(),
            bool_send(scalar_read(col_ty.clone()), "!=", lit_int(0)),
        ),
        Ty::Class { id, .. } if id.0.as_str() == "BigDecimal" => and_bool(
            not_nil(),
            bool_send(scalar_read(col_ty.clone()), "!=", lit_int(0)),
        ),
        // String (and Date/DateTime/Time, which store as text →
        // `ty_of_column` Str): present AND non-empty (`!value.blank?`).
        // `""` → false — correct for a NULL datetime too, since
        // `column_text` hydrates SQL NULL as `""`, never `nil`. Without a
        // reader of the model's own, the `?` predicate reads the stored
        // text, not the `Time` reader. A reader's text, asked only on the
        // ruby family, is `blank?` as Rails reads it, whitespace alone
        // included; `to_s` as `allow_blank:` reads it, since a reader of the
        // column's ivar answers what the uncast writer stored there (`5`).
        // The stored text, on every target, only compares with `""`:
        // whitespace alone there still answers true, where Rails answers
        // false.
        Ty::Str if reads_own => {
            let text = with_ty(no_arg_send(scalar_read(Ty::Str), "to_s"), Ty::Str);
            and_bool(not_nil(), not(super::validations::whitespace(text)))
        }
        Ty::Str => and_bool(
            not_nil(),
            bool_send(scalar_read(Ty::Str), "!=", lit_str(String::new())),
        ),
        // Everything else (binary, json, references): present (`!nil?`).
        _ => not_nil(),
    };
    let body = if held {
        let read = |target: Symbol| with_ty(var_ref(target), Ty::Untyped);
        let reader = with_ty(no_arg_send(self_of(owner), col.name.as_str()), Ty::Untyped);
        let bind = Expr::new(Span::synthetic(), ExprNode::Assign { target: LValue::Var { id: VarId(0), name: value.clone() }, value: reader });
        let blank = Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(class_const(&ClassId(Symbol::from("ActiveSupport")))),
                method: Symbol::from("blank?"),
                args: vec![read(value.clone())],
                block: None,
                parenthesized: true,
            },
        );
        // (an hstore holds no number)
        let present = match col.col_type {
            crate::schema::ColumnType::Hstore => not(blank),
            _ => and_bool(not(blank), bool_send(read(value), "!=", lit_int(0))),
        };
        with_ty(seq(vec![with_ty(bind, Ty::Untyped), present]), Ty::Bool)
    } else if reads_own {
        let reader = with_ty(no_arg_send(self_of(owner), col.name.as_str()), slot_ty.clone());
        let bind = Expr::new(Span::synthetic(), ExprNode::Assign { target: LValue::Var { id: VarId(0), name: value }, value: reader });
        with_ty(seq(vec![with_ty(bind, slot_ty), body]), Ty::Bool)
    } else {
        body
    };
    MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name: Symbol::from(format!("{}?", col.name.as_str())),
        receiver: MethodReceiver::Instance,
        params: Vec::new(),
        body,
        signature: Some(fn_sig(vec![], Ty::Bool)),
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: false,
        block_param: None,
    }
}

/// What the model's own reader of `col` answers (its last `def`): its declared return, or the types the analyzer
/// gave each of its value tails ([`crate::analyze::value_tails`]; the body's own type isn't kept past analysis). None
/// where a `return` may answer something else, or where the answer, nil aside, isn't one type the predicate casts
/// (Boolean, Integer, Float or String): an untyped arm, or a union such as `String | false`, has no one cast.
fn own_reader_ty(model: &Model, col: &Column) -> Option<Ty> {
    let reader = model.methods().filter(|m| m.name == col.name && m.receiver == MethodReceiver::Instance).last()?;
    let ty = match &reader.signature {
        Some(Ty::Fn(f)) => (*f.ret).clone(),
        _ if super::contains_return(&reader.body) => return None,
        _ => crate::analyze::value_tails(&reader.body)?
            .into_iter()
            .try_fold(Ty::Bottom, |ty, tail| Some(crate::analyze::union_of(ty, tail.ty.clone()?)))?,
    };
    matches!(ty.clone().strip_nil(), Ty::Bool | Ty::Int | Ty::Float | Ty::Str).then_some(ty)
}

/// `self`, typed as the model's instance.
fn self_of(owner: &ClassId) -> Expr {
    with_ty(self_ref(), Ty::Class { id: owner.clone(), args: vec![].into() })
}

/// A typed storage-ivar read for a column (`@col`, or `@col_raw` for a
/// temporal column — see `col_storage_name`).
fn col_ivar(col: &Column, ty: Ty) -> Expr {
    with_ty(
        Expr::new(Span::synthetic(), ExprNode::Ivar { name: col_storage_name(col) }),
        ty,
    )
}

/// The ivar/field a column's value is STORED in. A temporal column
/// stores its ISO-8601 text under `<col>_raw` (the public `<col>` reader
/// is a computed getter parsing that text — see `synth_attr_reader`);
/// every other column stores under its own name. All synthesized
/// internal references go through this so the storage/accessor split is
/// explicit in the IR rather than re-derived per target at emit time.
pub fn col_storage_name(col: &Column) -> Symbol {
    column_slot::storage_name(col)
}

/// The setter-method name synthesized internal writes dispatch to
/// (`<col>=`, or `<col>_raw=` for a temporal column).
pub(super) fn col_storage_setter(col: &Column) -> Symbol {
    Symbol::from(format!("{}=", col_storage_name(col).as_str()))
}

/// Hydration is a storage write, not a user enum / JSON assignment.
/// Unknown stored enum values remain intact; JSON text skips dump so
/// already-serialized DB bytes are not double-encoded.
fn hydration_setter(model: &Model, col: &Column) -> Symbol {
    if col.unset_until_assigned {
        col_storage_setter(col)
    } else if col.array_stored {
        array_storage_writer(col)
    } else if model.enums.contains_key(&col.name) {
        enum_storage_writer(col)
    } else {
        // The model's own `<col>=` is what assignment runs, not what a row loads through.
        // Temporal and JSON decide that inside the slot: raw text, no public codec.
        ColumnSlot::classify(col, model)
            .hydration_method(super::model_defines_writer(model, &col.name))
    }
}

pub(crate) fn enum_storage_writer(col: &Column) -> Symbol {
    Symbol::from(format!("_write_{}_raw", col.name.as_str()))
}

/// `_write_<col>_array_raw`: a stored array column's hydration writer,
/// which decodes the row's JSON text (`ArrayColumn.load_*`).
fn array_storage_writer(col: &Column) -> Symbol {
    Symbol::from(format!("_write_{}_array_raw", col.name.as_str()))
}

fn json_storage_writer(col: &Column) -> Symbol {
    column_slot::json_hydration_method(col)
}

/// Fixture omissions are schema row data, not enum DSL defaults for `new`.
pub(crate) fn schema_storage_default(col: &Column) -> Expr {
    schema_default_literal(col)
        .unwrap_or_else(|| default_literal_for_ty(&super::ty_of_column_slot(col)))
}

/// Storage setter for a field known only by name (permit lists). Falls
/// back to `<field>=` when the name isn't a schema column (virtual
/// attribute — `attr_accessor` writers keep their own name).
fn field_storage_setter(table: &Table, field: &Symbol) -> Symbol {
    match table.columns.iter().find(|c| c.name == *field) {
        Some(col) => col_storage_setter(col),
        None => Symbol::from(format!("{}=", field.as_str())),
    }
}

/// Not one converted write: a nil the request sent has no text to convert, and is assigned as `attributes=` assigns it.
fn params_field_assign(
    model: &Model,
    table: Option<&Table>,
    spec: &crate::lower::controller_to_library::params::ParamsSpec,
    field: &Symbol,
    recv: Expr,
    p_field: Expr,
) -> Expr {
    use crate::lower::controller_to_library::params::{field_ty, written_scalar_ty};
    let send = |method: Symbol, value: Expr| {
        Expr::new(
            Span::synthetic(),
            ExprNode::Send { recv: Some(recv.clone()), method, args: vec![value], block: None, parenthesized: false },
        )
    };
    let (setter, value) = params_field_write(model, table, spec, field, p_field.clone());
    let nilable = matches!(field_ty(spec, field), Ty::Union { variants } if variants.contains(&Ty::Nil));
    let col = table.and_then(|table| table.columns.iter().find(|c| c.name == *field));
    let converts = match col {
        Some(col) => matches!(ty_of_column(&col.col_type), Ty::Int | Ty::Float | Ty::Bool),
        None => typed_store_attr_ty(model, field).is_some(),
    };
    if !nilable || !converts || written_scalar_ty(spec, field).is_some()
        || spec.nested_fields.contains_key(field) || spec.file_fields.contains(field)
    {
        return send(setter, value);
    }
    let nil = || with_ty(nil_lit(), Ty::Nil);
    let nil_setter = col
        .and_then(|col| mass_assigned_column(model, col, nil()))
        .map_or_else(|| setter.clone(), |(writer, _)| Symbol::from(writer));
    Expr::new(
        Span::synthetic(),
        ExprNode::If {
            cond: with_ty(no_arg_send(p_field, "nil?"), Ty::Bool),
            then_branch: send(nil_setter, nil()),
            else_branch: send(setter, value),
        },
    )
}

/// The writer one params field goes through and the value it is handed.
/// A column a merge or a `[]=` writes a non-String value (`written_scalar_ty`)
/// is assigned as `attributes=` assigns it; any other field keeps its
/// conversion from the request's text.
fn params_field_write(
    model: &Model,
    table: Option<&Table>,
    spec: &crate::lower::controller_to_library::params::ParamsSpec,
    field: &Symbol,
    value: Expr,
) -> (Symbol, Expr) {
    use crate::lower::controller_to_library::params::{merged_only_ty, written_scalar_ty};
    let col = table.and_then(|table| table.columns.iter().find(|c| c.name == *field));
    // A key only a merge writes has no parts from the request.
    let value = match col {
        Some(col) if merged_only_ty(spec, field).is_none() => multiparameter_temporal_value(col, field, value),
        _ => value,
    };
    if written_scalar_ty(spec, field).is_some()
        && let Some(col) = col
        && let Some((setter, value)) = mass_assigned_column(model, col, value.clone())
    {
        return (Symbol::from(setter), value);
    }
    match table {
        Some(table) if table.columns.iter().any(|c| c.name == *field && temporal_with_app_writer(model, c)) => {
            (Symbol::from(format!("{}=", field.as_str())), value)
        }
        Some(table) => (field_storage_setter(table, field), typed_param_value(model, table, field, value)),
        None => (Symbol::from(format!("{}=", field.as_str())), typed_store_param_value(model, field, value)),
    }
}

/// A date, time or datetime column's value when the request sent its multiparameter parts (`start_time(4i)`):
/// `Params.multiparameter_temporal`'s wall-clock text, which the writer casts as a form String, as Rails builds the
/// value from the parts in the app's zone. `value` is the params object's read (`p.<field>`).
fn multiparameter_temporal_value(col: &crate::schema::Column, field: &Symbol, value: Expr) -> Expr {
    let Some(kind) = multiparameter_temporal_kind(&col.col_type) else { return value };
    let ExprNode::Send { recv: Some(p), .. } = &*value.node else { return value };
    let p = p.clone();
    multiparameter_temporal_read(kind, field, p, value)
}

/// `Params.multiparameter_temporal`'s name for a date, time or datetime column.
pub(crate) fn multiparameter_temporal_kind(col_type: &crate::schema::ColumnType) -> Option<&'static str> {
    use crate::schema::ColumnType;
    match col_type {
        ColumnType::Date => Some("date"),
        ColumnType::DateTime => Some("datetime"),
        ColumnType::Time | ColumnType::Clock => Some("time"),
        _ => None,
    }
}

/// `value`, the `field` of the params object `p`, or what its parts make.
pub(crate) fn multiparameter_temporal_read(kind: &str, field: &Symbol, p: Expr, value: Expr) -> Expr {
    let strs = Ty::Array { elem: std::sync::Arc::new(Ty::Str) };
    let params = || Expr::new(Span::synthetic(), ExprNode::Const { path: vec![Symbol::from("Params")] });
    let fields = with_ty(
        Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(p),
                method: crate::lower::controller_to_library::params::multiparameter_fields_field(),
                args: Vec::new(),
                block: None,
                parenthesized: false,
            },
        ),
        strs.clone(),
    );
    let named = with_ty(
        Expr::new(
            Span::synthetic(),
            ExprNode::Array { elements: vec![with_ty(lit_str(field.as_str().to_string()), Ty::Str)], style: Default::default() },
        ),
        strs,
    );
    let given = with_ty(
        Expr::new(
            Span::synthetic(),
            ExprNode::Send { recv: Some(params()), method: Symbol::from("any_of"), args: vec![fields, named], block: None, parenthesized: true },
        ),
        Ty::Bool,
    );
    let built = with_ty(
        Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(params()),
                method: Symbol::from("multiparameter_temporal"),
                args: vec![with_ty(value.clone(), Ty::Str), with_ty(lit_str(kind.to_string()), Ty::Str)],
                block: None,
                parenthesized: true,
            },
        ),
        Ty::Str,
    );
    let ty = value.ty.clone();
    let mut out = Expr::new(Span::synthetic(), ExprNode::If { cond: given, then_branch: built, else_branch: value });
    out.ty = ty;
    out
}

/// A typed params DTO holds form Strings, while a schema writer takes
/// the column's scalar type. Convert in the shared model lowering: a
/// target's type cast is not necessarily a String parse (Spinel can
/// otherwise pass a String pointer into an Integer slot).
///
/// Presence stays in the caller's `<field>_provided` guard. A supplied
/// blank clears a nullable scalar; it is not the same as an omitted key.
/// Enums use their label mapping before numeric conversion, and virtual
/// typed-store fields retain their existing conversion path.
fn typed_param_value(model: &Model, table: &Table, field: &Symbol, value: Expr) -> Expr {
    let Some(col) = table.columns.iter().find(|c| c.name == *field) else {
        return typed_store_param_value(model, field, value);
    };
    let ty = ty_of_column(&col.col_type);
    if !matches!(ty, Ty::Int | Ty::Float | Ty::Bool) {
        return value;
    }
    let value = with_ty(value, Ty::Str);
    if let Some(mapped) = enum_label_cast(model, col, value.clone()) {
        return mapped;
    }
    let converted = match ty {
        Ty::Int => with_ty(no_arg_send(value.clone(), "to_i"), Ty::Int),
        Ty::Float => with_ty(no_arg_send(value.clone(), "to_f"), Ty::Float),
        Ty::Bool => {
            // Rails' Boolean false spellings. Comparisons rather than a
            // literal Array#include? keep this shared IR target-neutral.
            ["", "0", "f", "F", "false", "FALSE", "off", "OFF"]
                .into_iter()
                .map(|text| bool_send(value.clone(), "!=", lit_str(text.to_string())))
                .reduce(and_bool)
                .expect("Boolean false spellings")
        }
        _ => return value,
    };
    if !col.nullable || col.primary_key {
        return converted;
    }
    let blank = if ty == Ty::Bool {
        value
    } else {
        // Numeric types consider whitespace blank; Boolean treats it as
        // true and only the empty String as nil, as ActiveModel does.
        with_ty(no_arg_send(value, "strip"), Ty::Str)
    };
    with_ty(
        Expr::new(
            Span::synthetic(),
            ExprNode::If {
                cond: with_ty(no_arg_send(blank, "empty?"), Ty::Bool),
                then_branch: with_ty(nil_lit(), Ty::Nil),
                else_branch: converted,
            },
        ),
        super::ty_of_column_slot(col),
    )
}

/// A permitted param is a String; a `typed_store` scalar's writer takes
/// its DECLARED type (`s.integer :avatar_source` → `avatar_source=:
/// (Integer)`). The gem casts on write the way ActiveModel does, so the
/// typed factory casts here — handing the String through is what spinel
/// refused as a contradicted `--rbs` seed on upstream lobsters' User.
/// This remains the fallback for virtual fields absent from the schema.
fn typed_store_param_value(model: &crate::dialect::Model, field: &Symbol, value: Expr) -> Expr {
    match typed_store_attr_ty(model, field) {
        Some(Ty::Int) => no_arg_send(value, "to_i"),
        Some(Ty::Float) => no_arg_send(value, "to_f"),
        Some(Ty::Bool) => Expr::new(
            Span::synthetic(),
            ExprNode::Cast { value, target_ty: Ty::Bool },
        ),
        _ => value,
    }
}

fn typed_store_attr_ty(model: &crate::dialect::Model, field: &Symbol) -> Option<Ty> {
    crate::lower::typed_store::typed_store_decls(&model.body)
        .into_iter()
        .flat_map(|(_, attrs)| attrs)
        .find(|a| a.name == *field && !a.is_array)
        .and_then(|a| crate::analyze::typed_store_ty(a.decl_ty.as_str()))
}

/// `recv.<method>` with no arguments or block (e.g. `@col.nil?`, `cond.!`).
fn no_arg_send(recv: Expr, method: &str) -> Expr {
    Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: Some(recv),
            method: Symbol::from(method),
            args: Vec::new(),
            block: None,
            parenthesized: false,
        },
    )
}

/// `recv <op> arg` — a binary-operator Send typed `Bool` (used for `!=`).
fn bool_send(recv: Expr, op: &str, arg: Expr) -> Expr {
    with_ty(
        Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(recv),
                method: Symbol::from(op),
                args: vec![arg],
                block: None,
                parenthesized: false,
            },
        ),
        Ty::Bool,
    )
}

/// `left && right`, typed `Bool`.
fn and_bool(left: Expr, right: Expr) -> Expr {
    with_ty(
        Expr::new(
            Span::synthetic(),
            ExprNode::BoolOp {
                op: BoolOpKind::And,
                surface: BoolOpSurface::Symbol,
                left,
                right,
            },
        ),
        Ty::Bool,
    )
}

fn synth_attr_reader(owner: &ClassId, col: &Column, model: &Model) -> MethodDef {
    // Temporal columns store ISO-8601 TEXT (`ty_of_column` → Str) but
    // read back as Date or Time. This shared lowering selects the
    // native seam; the target boundary rejects unsupported Date seams
    // before an emitter can silently substitute a timestamp carrier.
    let (body, ret_ty) = if let Some(label) = enum_label_read(model, col) {
        (label, Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() })
    } else if let Some((body, ret_ty)) = ColumnSlot::classify(col, model).coerced_reader() {
        // Temporal and JSON: the slot's read coercion, not the storage ivar.
        (body, ret_ty)
    } else if col.unset_until_assigned {
        // Held nilable for its presence check: an unassigned value reads
        // `0` to match the non-nilable slot type.
        let slot_ty = super::ty_of_column_slot(col);
        let slot = with_ty(Expr::new(Span::synthetic(), ExprNode::Ivar { name: col_storage_name(col) }), slot_ty.clone());
        let col_ty = super::ty_of_column(&col.col_type);
        let zero = match col_ty {
            Ty::Float => Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Float { value: 0.0 } }),
            _ => Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Int { value: 0 } }),
        };
        (
            with_ty(
                Expr::new(
                    Span::synthetic(),
                    ExprNode::BoolOp { op: BoolOpKind::Or, surface: BoolOpSurface::default(), left: slot, right: with_ty(zero, col_ty.clone()) },
                ),
                col_ty.clone(),
            ),
            col_ty,
        )
    } else {
        // The slot type, not the bare column type: a nullable column
        // reads back nil until something sets it.
        let col_ty = super::ty_of_column_slot(col);
        (
            with_ty(
                Expr::new(Span::synthetic(), ExprNode::Ivar { name: col.name.clone() }),
                col_ty.clone(),
            ),
            col_ty,
        )
    };
    MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name: col.name.clone(),
        receiver: MethodReceiver::Instance,
        params: Vec::new(),
        body,
        signature: Some(fn_sig(vec![], ret_ty)),
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        // A column held unset reads through a body, not its slot: a
        // method, so no target folds it into a field of the slot's name.
        kind: if col.unset_until_assigned { AccessorKind::Method } else { AccessorKind::AttributeReader },
        is_async: false,
            mutates_self: false,
            block_param: None,
    }
}

/// One authority for the logical value, parser and formatter. Storage
/// stays String. The legacy hand-written Ruby accessor path uses this
/// too; it must not independently decide that a Date is a timestamp.
pub(crate) fn temporal_seam(col: &Column) -> (Ty, &'static str, &'static str) {
    column_slot::temporal_seam(col).expect("temporal column")
}

/// `<col>_raw` — the plain String reader over a temporal column's
/// storage ivar. Together with its writer (`synth_attr_writer` names
/// temporal writers `<col>_raw=`) this is an ordinary String accessor
/// pair, so every target declares the backing field through its normal
/// collapse path — no per-emitter storage redirect. It is also the
/// uniform stored-text escape hatch (a target without a native `Time`
/// seam can read/serialize the raw text honestly).
fn synth_raw_reader(owner: &ClassId, col: &Column) -> MethodDef {
    let name = col_storage_name(col);
    // Temporal text, or the nilable slot of a column held unset.
    let ty = if col.unset_until_assigned { super::ty_of_column_slot(col) } else { Ty::Str };
    let slot = with_ty(
        Expr::new(Span::synthetic(), ExprNode::Ivar { name: name.clone() }),
        ty.clone(),
    );
    // Not the slot as hydrated: a PostgreSQL `time` is `03:04:00`, where a form field and the JSON read a day too.
    let clock = col.col_type == crate::schema::ColumnType::Clock;
    let body = if clock {
        with_ty(
            Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: Some(class_const(&ClassId(Symbol::from("ActiveSupport")))),
                    method: Symbol::from("clock_text"),
                    args: vec![slot],
                    block: None,
                    parenthesized: true,
                },
            ),
            ty.clone(),
        )
    } else {
        slot
    };
    MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name,
        receiver: MethodReceiver::Instance,
        params: Vec::new(),
        body,
        signature: Some(fn_sig(vec![], ty)),
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: if clock { AccessorKind::Method } else { AccessorKind::AttributeReader },
        is_async: false,
        mutates_self: false,
        block_param: None,
    }
}

/// `def <col>=(value)` for a column held nilable for its presence check
/// (`Column::unset_until_assigned`): the column's own type, stored in
/// the `<col>_raw` slot. A method, as `synth_temporal_writer` is, so
/// per-target field collapsing keeps it apart from the slot.
fn synth_unset_writer(owner: &ClassId, col: &Column) -> MethodDef {
    let value_param = Symbol::from("value");
    let value_ty = super::ty_of_column(&col.col_type);
    let body = with_ty(
        Expr::new(
            Span::synthetic(),
            ExprNode::Assign {
                target: LValue::Ivar { name: col_storage_name(col) },
                value: with_ty(var_ref(value_param.clone()), value_ty.clone()),
            },
        ),
        value_ty.clone(),
    );
    MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name: Symbol::from(format!("{}=", col.name.as_str())),
        receiver: MethodReceiver::Instance,
        params: vec![Param::positional(value_param.clone())],
        body,
        signature: Some(fn_sig(vec![(value_param, value_ty)], Ty::Nil)),
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: true,
        block_param: None,
    }
}

/// `def <col>=(value)` — the Rails-parity PUBLIC writer for a temporal
/// column: normalize the value to canonical storage text and store it
/// through the raw field.
///
/// Date uses `format_db_date`: YYYY-MM-DD with no zone or clock.
/// The timestamp example and strict-target behavior below stay Time-only.
///
///   def banned_at=(value)
///     self.banned_at_raw = ActiveSupport.format_db_time(value)
///   end
///
/// `format_db_time` (the write-side sibling of `parse_db_time` and
/// `db_now`, native in every target runtime) maps a `Time` → Rails'
/// exact storage form ("YYYY-MM-DD HH:MM:SS.ffffff", UTC), so every
/// write lands on the same on-disk format the reader parses. The
/// param's optionality follows COLUMN NULLABILITY: a nullable column
/// takes `Time | Nil` (nil clears it — the corpus shape,
/// `self.banned_at = Time.now.utc`), while a `null: false` column
/// takes a plain `Time` — its storage field is non-optional on strict
/// targets (Rust `String`, Kotlin `String`), so a nil-accepting param
/// would assign `Option<String>` into `String` (CI compare-rust/
/// kotlin/swift caught exactly that on blog's `null: false`
/// timestamps). Assigning nil to a NOT NULL column is unrepresentable
/// in the strict storage model — an honest subset of the Rails
/// in-memory-nil-until-save behavior. Stored-text writes go through
/// `<col>_raw=`. Void return and `AccessorKind::Method`, mirroring
/// `synth_belongs_to_writer` (a kind of `AttributeWriter` would read
/// as a plain field pair to per-target collapse walkers — and to the
/// ruby emit datetime pass's hand-written-writer arm — re-pointing
/// storage at a nonexistent `@<col>`). On the Ruby tree the
/// `self.<col>_raw =` attr-assign dispatches the raw writer, which is
/// where the emit-time parse-memo invalidation hooks in.
///
/// Shared home of what used to be the ruby-family emit pass's
/// synthesized-writer arm (`emit::ruby::library::apply_datetime_
/// lowering`); strict targets previously had NO public temporal writer
/// at all.
fn synth_temporal_writer(owner: &ClassId, col: &Column, model: &Model) -> MethodDef {
    let value_param = Symbol::from("value");
    let slot = ColumnSlot::classify(col, model);
    let (value_ty, text_ty) = slot.temporal_writer_types().expect("temporal writer");
    let normalize = slot
        .format_temporal(with_ty(var_ref(value_param.clone()), value_ty.clone()), text_ty.clone())
        .expect("temporal format");
    let body = with_ty(
        Expr::new(
            Span::synthetic(),
            ExprNode::Assign {
                target: LValue::Attr {
                    recv: Expr::new(Span::synthetic(), ExprNode::SelfRef),
                    name: col_storage_name(col),
                },
                value: normalize,
            },
        ),
        text_ty,
    );
    MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name: Symbol::from(format!("{}=", col.name.as_str())),
        receiver: MethodReceiver::Instance,
        params: vec![Param::positional(value_param.clone())],
        body,
        signature: Some(fn_sig(vec![(value_param, value_ty)], Ty::Nil)),
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: true,
        block_param: None,
    }
}

/// What `super` answers in the app's own writer: the value it was given, not the text that is stored.
fn answer_the_given_value(writer: &mut MethodDef) {
    let Some(Ty::Fn(sig)) = &writer.signature else { return };
    let name = sig.params[0].name.clone();
    let write = std::mem::replace(&mut writer.body, nil_lit());
    writer.body = seq(vec![write, with_ty(var_ref(name.clone()), Ty::Untyped)]);
    writer.signature = Some(fn_sig(vec![(name, Ty::Untyped)], Ty::Untyped));
}

/// Whether `update` and a request's params call the app's writer of a temporal `col`, in place of storing its text: not
/// one the model keeps private, or one that takes not just the value, whose `super` is not rewritten.
fn temporal_with_app_writer(model: &Model, col: &Column) -> bool {
    use crate::dialect::{MethodReceiver, MethodVisibility};
    let writer = format!("{}=", col.name.as_str());
    app_writes_temporal(model, col)
        && !model.methods().any(|m| {
            m.receiver == MethodReceiver::Instance
                && m.name.as_str() == writer
                && (m.visibility != MethodVisibility::Public || m.params.len() != 1 || m.params[0].forwarding)
        })
}

/// Whether a `col` stored as a temporal's text, and no enum, has a writer of the app's (as [`app_writer_casts_below`]),
/// and no method of the app's the name of the generated one below it. On Ruby and JRuby alone.
fn app_writes_temporal(model: &Model, col: &Column) -> bool {
    reads_decimals()
        && !crate::emit::ruby::expr::spinel_app_emit_enabled()
        && ColumnSlot::classify(col, model).is_temporal()
        && !model.enums.contains_key(&col.name)
        && !super::associations::model_defines_instance_method(model, &Symbol::from(format!("_write_{}_raw", col.name.as_str())))
        && (app_defines_writer(model, &col.name) || super::has_writer_elsewhere(&model.name, Some(&col.name)))
}

/// `def id; @<key>; end` for a model whose key column is not `id`.
fn synth_key_alias_reader(owner: &ClassId, key: &Column) -> MethodDef {
    let key_ty = super::ty_of_column_slot(key);
    let body = with_ty(
        Expr::new(Span::synthetic(), ExprNode::Ivar { name: col_storage_name(key) }),
        key_ty.clone(),
    );
    MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name: Symbol::from("id"),
        receiver: MethodReceiver::Instance,
        params: vec![],
        body,
        signature: Some(fn_sig(vec![], key_ty)),
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: AccessorKind::AttributeReader,
        is_async: false,
        mutates_self: false,
        block_param: None,
    }
}

/// `def _primary_key_value; @<key>; end` — loaded `ids` reads this,
/// so a coexisting `id` column is not the key.
fn synth_primary_key_value(owner: &ClassId, key: &Column) -> MethodDef {
    let key_ty = super::ty_of_column_slot(key);
    let body = with_ty(
        Expr::new(Span::synthetic(), ExprNode::Ivar { name: col_storage_name(key) }),
        key_ty.clone(),
    );
    MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name: Symbol::from("_primary_key_value"),
        receiver: MethodReceiver::Instance,
        params: vec![],
        body,
        signature: Some(fn_sig(vec![], key_ty)),
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: false,
        block_param: None,
    }
}

/// `def id=(value); @<key> = value; end` — the writer half of the alias.
fn synth_key_alias_writer(owner: &ClassId, key: &Column) -> MethodDef {
    let value_param = Symbol::from("value");
    let key_ty = super::ty_of_column_slot(key);
    let rhs = with_ty(var_ref(value_param.clone()), key_ty.clone());
    let body = with_ty(
        Expr::new(
            Span::synthetic(),
            ExprNode::Assign { target: LValue::Ivar { name: col_storage_name(key) }, value: rhs },
        ),
        key_ty.clone(),
    );
    MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name: Symbol::from("id="),
        receiver: MethodReceiver::Instance,
        params: vec![Param::positional(value_param.clone())],
        body,
        signature: Some(fn_sig(vec![(value_param, key_ty.clone())], key_ty)),
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: AccessorKind::AttributeWriter,
        is_async: false,
        mutates_self: false,
        block_param: None,
    }
}

fn synth_attr_writer(owner: &ClassId, col: &Column, model: &Model, raw_inputs: bool) -> MethodDef {
    let value_param = Symbol::from("value");
    // Writers normally take the STORAGE type and write the storage ivar:
    // `<col>=` / `@<col>` in general, `<col>_raw=` / `@<col>_raw` (Str)
    // for a temporal column. JSON writers take decoded input and serialize
    // it into the String slot, including declared has_json key casts.
    // Hydration uses `_write_<col>_json_raw` so DB text never goes through dump.
    let col_ty = super::ty_of_column_slot(col);
    let slot = ColumnSlot::classify(col, model);
    let json_assignment = if raw_inputs {
        let raw_val = with_ty(var_ref(value_param.clone()), Ty::Untyped);
        let input = crate::lower::normalizes::normalized_write(model, &col.name, raw_val.clone())
            .unwrap_or(raw_val);
        crate::lower::has_json::column_assign(
            model,
            &col.name,
            input,
            col_ty.clone(),
        )
    } else {
        None
    };
    let value_ty = if slot.is_json()
        || slot.has_encrypted_cast()
        || json_assignment.is_some()
        || (raw_inputs && enum_setter_value(
            model,
            col,
            with_ty(var_ref(value_param.clone()), Ty::Untyped),
        )
        .is_some())
    {
        Ty::Untyped
    } else {
        col_ty.clone()
    };
    let value = with_ty(var_ref(value_param.clone()), value_ty.clone());
    let mut normalized_bind = None;
    let rhs = if let Some(assigned) = json_assignment {
        assigned
    } else if slot.is_json() {
        let value = crate::lower::normalizes::normalized_write(model, &col.name, value.clone()).unwrap_or(value);
        slot.json_dump(value.clone()).unwrap_or(value)
    } else {
        let normalized = crate::lower::normalizes::normalized_write(model, &col.name, value.clone());
        match normalized.as_ref().filter(|_| raw_inputs).and_then(|call| normalized_enum_store(model, col, call.clone())) {
            Some((bind, stored)) => {
                normalized_bind = Some(bind);
                stored
            }
            None => {
                let value = normalized.unwrap_or(value);
                let value = slot.encrypt_value(value.clone()).unwrap_or(value);
                enum_setter_value(model, col, value.clone()).unwrap_or(value)
            }
        }
    };
    // Assign expression evaluates to the RHS in Ruby; same in TS.
    let write = with_ty(
        Expr::new(
            Span::synthetic(),
            ExprNode::Assign {
                target: LValue::Ivar { name: col_storage_name(col) },
                value: rhs,
            },
        ),
        col_ty.clone(),
    );
    let body = match normalized_bind {
        Some(bind) => with_ty(Expr::new(Span::synthetic(), ExprNode::Seq { exprs: vec![bind, write] }), col_ty.clone()),
        None => write,
    };
    MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name: col_storage_setter(col),
        receiver: MethodReceiver::Instance,
        params: vec![Param::positional(value_param.clone())],
        body,
        signature: Some(fn_sig(vec![(value_param, value_ty)], col_ty)),
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: AccessorKind::AttributeWriter,
        is_async: false,
            mutates_self: false,
            block_param: None,
    }
}

/// Whether the column's writer stores what it is given, converting nothing.
fn stores_as_given(owner: &ClassId, col: &Column, model: &Model) -> bool {
    !ColumnSlot::classify(col, model).is_temporal()
        && matches!(&*synth_attr_writer(owner, col, model, true).body.node,
            ExprNode::Assign { value, .. } if matches!(&*value.node, ExprNode::Var { .. }))
}

/// Internal enum hydration accepts the typed DB slot without assignment
/// validation. This is a method, not an additional public attribute/field.
fn synth_enum_storage_writer(owner: &ClassId, col: &Column) -> MethodDef {
    synth_slot_writer(owner, col, enum_storage_writer(col))
}

/// A storage writer named `name`: the typed slot, assigned as given.
fn synth_slot_writer(owner: &ClassId, col: &Column, name: Symbol) -> MethodDef {
    let value = Symbol::from("value");
    let slot_ty = super::ty_of_column_slot(col);
    let assign = Expr::new(Span::synthetic(), ExprNode::Assign {
        target: LValue::Ivar { name: col_storage_name(col) },
        value: with_ty(var_ref(value.clone()), slot_ty.clone()),
    });
    MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: Span::synthetic(),
        name,
        receiver: MethodReceiver::Instance,
        params: vec![Param::positional(value.clone())],
        body: seq(vec![assign, nil_lit()]),
        signature: Some(fn_sig(vec![(value, slot_ty)], Ty::Nil)),
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: true,
        block_param: None,
    }
}

/// A stored array column's hydration writer: the row's JSON text,
/// decoded into the Array the record keeps (`ArrayColumn.load_ints` /
/// `load_strings`).
fn synth_array_storage_writer(owner: &ClassId, col: &Column) -> MethodDef {
    let value = Symbol::from("value");
    let text_ty = super::ty_of_column_stored(col);
    let load = Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: Some(class_const(&ClassId(Symbol::from("ArrayColumn")))),
            method: Symbol::from(array_load_method(col)),
            args: vec![with_ty(var_ref(value.clone()), text_ty.clone())],
            block: None,
            parenthesized: true,
        },
    );
    let assign = Expr::new(
        Span::synthetic(),
        ExprNode::Assign {
            target: LValue::Ivar { name: col_storage_name(col) },
            value: with_ty(load, super::ty_of_column_slot(col)),
        },
    );
    MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: Span::synthetic(),
        name: array_storage_writer(col),
        receiver: MethodReceiver::Instance,
        params: vec![Param::positional(value.clone())],
        body: seq(vec![assign, nil_lit()]),
        signature: Some(fn_sig(vec![(value, text_ty)], Ty::Nil)),
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: true,
        block_param: None,
    }
}

/// `ArrayColumn`'s loader for the column's element: integers or strings
/// (`lower::array_columns::stores_element`).
pub(crate) fn array_load_method(col: &Column) -> &'static str {
    match ty_of_column(&col.col_type) {
        Ty::Int => "load_ints",
        _ => "load_strings",
    }
}

/// Internal JSON hydration writes already-serialized DB text into the
/// String slot without `RoundhouseJsonColumn.dump` (which would double-encode).
fn synth_json_storage_writer(owner: &ClassId, col: &Column) -> MethodDef {
    let value = Symbol::from("value");
    let slot_ty = super::ty_of_column_slot(col);
    let assign = Expr::new(
        Span::synthetic(),
        ExprNode::Assign {
            target: LValue::Ivar { name: col_storage_name(col) },
            value: with_ty(var_ref(value.clone()), slot_ty.clone()),
        },
    );
    MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: Span::synthetic(),
        name: json_storage_writer(col),
        receiver: MethodReceiver::Instance,
        params: vec![Param::positional(value.clone())],
        body: seq(vec![assign, nil_lit()]),
        signature: Some(fn_sig(vec![(value, slot_ty)], Ty::Nil)),
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: true,
        block_param: None,
    }
}

/// Internal encrypted hydration writes already-encrypted DB ciphertext into the
/// String slot without `ActiveRecord::Encryption.encrypt_column`.
fn synth_encrypted_storage_writer(owner: &ClassId, col: &Column) -> MethodDef {
    let value = Symbol::from("value");
    let slot_ty = super::ty_of_column_slot(col);
    let assign = Expr::new(
        Span::synthetic(),
        ExprNode::Assign {
            target: LValue::Ivar { name: col_storage_name(col) },
            value: with_ty(var_ref(value.clone()), slot_ty.clone()),
        },
    );
    MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: Span::synthetic(),
        name: column_slot::encrypted_hydration_method(col),
        receiver: MethodReceiver::Instance,
        params: vec![Param::positional(value.clone())],
        body: seq(vec![assign, nil_lit()]),
        signature: Some(fn_sig(vec![(value, slot_ty)], Ty::Nil)),
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: true,
        block_param: None,
    }
}

fn synth_instantiate(owner: &ClassId, fire_after_initialize: bool, note_unloaded: bool) -> MethodDef {
    let row = Symbol::from("row");
    let instance = Symbol::from("instance");
    let row_class = row_class_id(owner);

    // <Model>Row.from_raw(row) — narrow the Hash[Symbol, untyped] to the
    // typed row holder once. Everything downstream sees typed slots.
    let from_raw_call = Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: Some(class_const(&row_class)),
            method: Symbol::from("from_raw"),
            args: vec![var_ref(row.clone())],
            block: None,
            parenthesized: true,
        },
    );

    // <Model>.from_row(<typed_row>) — typed factory.
    let from_row_call = Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: Some(class_const(owner)),
            method: Symbol::from("from_row"),
            args: vec![from_raw_call],
            block: None,
            parenthesized: true,
        },
    );

    let mut stmts = vec![
        Expr::new(
            Span::synthetic(),
            ExprNode::Assign {
                target: LValue::Var { id: VarId(0), name: instance.clone() },
                value: from_row_call,
            },
        ),
        Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(var_ref(instance.clone())),
                method: Symbol::from("mark_persisted!"),
                args: Vec::new(),
                block: None,
                parenthesized: false,
            },
        ),
    ];
    // The hook fires HERE for a row-hydrated record, not in `from_row`:
    // this is the one caller that holds the raw row, so it can first
    // note the columns the query did not select. Rails answers
    // `has_attribute?(col)` false for those, and lobsters' Token guard
    // (`if new_record? || has_attribute?(:token)`) is exactly that test
    // — a `User.select(*attrs)` that omits `token` must not mint one.
    // Persisted first, noted second, hook last: the order Rails' hook
    // observes. On the ruby family every row is noted, since a left-out
    // column's generated reader raises there (`lower::missing_attribute`);
    // elsewhere only models with a hook note anything (see
    // `Base#_note_unloaded`).
    if fire_after_initialize || note_unloaded {
        stmts.push(Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(var_ref(instance.clone())),
                method: Symbol::from("_note_unloaded"),
                args: vec![var_ref(row.clone())],
                block: None,
                parenthesized: true,
            },
        ));
    }
    if fire_after_initialize {
        stmts.push(Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(var_ref(instance.clone())),
                method: Symbol::from("after_initialize"),
                args: vec![],
                block: None,
                parenthesized: false,
            },
        ));
    }
    stmts.push(var_ref(instance));
    let body = seq(stmts);

    let owner_ty = Ty::Class { id: owner.clone(), args: vec![].into() };
    // Adapter rows are String-keyed across all targets (Crystal/TS can't
    // dynamically create Symbols at runtime; Spinel adapters skip the
    // historical `to_sym` step). Matches `synth_row_from_raw`. Internal
    // narrowing happens in the body.
    let row_ty = Ty::Hash { key: std::sync::Arc::new(Ty::Str), value: std::sync::Arc::new(Ty::Untyped) };
    MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name: Symbol::from("instantiate"),
        receiver: MethodReceiver::Class,
        params: vec![Param::positional(row.clone())],
        body,
        signature: Some(fn_sig(vec![(row, row_ty)], owner_ty)),
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
            mutates_self: false,
            block_param: None,
    }
}

/// `def self.from_params(p); instance = new; instance.<f> = p.<f>; ...; instance; end`
///
/// Typed counterpart to `from_row` for the controller-params boundary.
/// `fields` is the `permit(...)` list: only those columns are assigned
/// (id / timestamps / FKs aren't user-controllable). Other columns
/// stay at the defaults set by `initialize` from the empty Hash.
///
/// `defers` (see [`factory_defers_callbacks`]): that body is the factory
/// without the callbacks, and `name` calls it and then runs them, as
/// Rails' `new(attrs)` runs them once the attributes are assigned.
pub(super) fn push_from_params_method(
    methods: &mut Vec<MethodDef>,
    model: &crate::dialect::Model,
    fields: &[Symbol],
    table: Option<&Table>,
    spec: &crate::lower::controller_to_library::params::ParamsSpec,
    name: Symbol,
    defers: bool,
) {
    let owner = &model.name;
    let p = Symbol::from("p");
    let instance = Symbol::from("instance");

    let new_call = Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: Some(class_const(owner)),
            method: Symbol::from("new"),
            args: if defers {
                let attrs = Expr::new(Span::synthetic(), ExprNode::Hash { entries: Vec::new(), kwargs: false });
                let attrs_ty = Ty::Hash { key: std::sync::Arc::new(Ty::Sym), value: std::sync::Arc::new(Ty::Untyped) };
                vec![with_ty(attrs, attrs_ty), crate::lower::typing::lit_bool(true)]
            } else {
                Vec::new()
            },
            block: None,
            parenthesized: true,
        },
    );

    let mut stmts: Vec<Expr> = Vec::new();
    stmts.push(multiparameter_guard(model, table, fields, &p, "creating"));
    stmts.push(Expr::new(
        Span::synthetic(),
        ExprNode::Assign {
            target: LValue::Var { id: VarId(0), name: instance.clone() },
            value: new_call,
        },
    ));

    for field in fields {
        let p_field = Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(var_ref(p.clone())),
                method: field.clone(),
                args: Vec::new(),
                block: None,
                parenthesized: false,
            },
        );
        let assign = params_field_assign(model, table, spec, field, var_ref(instance.clone()), p_field);
        // The params class carries a `<field>_provided` flag. Rails'
        // `new(attrs)` never sees an absent key, so assigning one here
        // would write `""` over the column default.
        stmts.push({
            Expr::new(
                Span::synthetic(),
                ExprNode::If {
                    cond: Expr::new(
                        Span::synthetic(),
                        ExprNode::Send {
                            recv: Some(var_ref(p.clone())),
                            method:
                                crate::lower::controller_to_library::params::provided_field(field),
                            args: Vec::new(),
                            block: None,
                            parenthesized: false,
                        },
                    ),
                    then_branch: assign,
                    else_branch: nil_lit(),
                },
            )
        });
    }

    stmts.push(var_ref(instance.clone()));

    let owner_ty = Ty::Class { id: owner.clone(), args: vec![].into() };
    let params_ty = Ty::Class { id: spec.class_id.clone(), args: vec![].into() };
    let factory = |name: Symbol, stmts: Vec<Expr>| MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name,
        receiver: MethodReceiver::Class,
        params: vec![Param::positional(p.clone())],
        body: seq(stmts),
        signature: Some(fn_sig(vec![(p.clone(), params_ty.clone())], owner_ty.clone())),
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
            mutates_self: false,
            block_param: None,
    };
    if !defers {
        methods.push(factory(name, stmts));
        return;
    }
    let deferred = crate::lower::controller_to_library::params::model_from_params_deferred_name(spec);
    let call = |recv: Expr, method: Symbol, args: Vec<Expr>| {
        Expr::new(Span::synthetic(), ExprNode::Send { recv: Some(recv), method, args, block: None, parenthesized: true })
    };
    let assigned = Expr::new(
        Span::synthetic(),
        ExprNode::Assign {
            target: LValue::Var { id: VarId(0), name: instance.clone() },
            value: call(class_const(owner), deferred.clone(), vec![var_ref(p.clone())]),
        },
    );
    let hook = call(var_ref(instance.clone()), Symbol::from("after_initialize"), Vec::new());
    methods.push(factory(deferred, stmts));
    methods.push(factory(name, vec![assigned, hook, var_ref(instance)]));
}

/// The `update` / `update!` pair for a NON-canonical permit list —
/// same bodies as the plain pair, named for the params class they take
/// (`update_from_users_profiles_user_params`). Two permit lists for one
/// resource are unrelated types on every strict target, so they can't
/// share a method name; the call-site rewrite
/// (`rewrite_update_to_typed_variant`) retargets the controller.
pub(super) fn push_update_typed_variants(
    methods: &mut Vec<MethodDef>,
    model: &crate::dialect::Model,
    fields: &[Symbol],
    assocs: &[PermittedAssoc],
    table: &Table,
    spec: &crate::lower::controller_to_library::params::ParamsSpec,
) {
    use crate::lower::controller_to_library::params::{model_assign_name, model_update_name};
    for bang in [false, true] {
        methods.push(synth_update_typed(
            model,
            fields,
            assocs,
            table,
            spec,
            model_update_name(spec, bang),
            TypedWrite::Update { bang },
        ));
    }
    if spec.wants_assign {
        methods.push(synth_update_typed(
            model,
            fields,
            assocs,
            table,
            spec,
            model_assign_name(spec),
            TypedWrite::Assign,
        ));
    }
}

pub(super) struct PermittedAssoc {
    pub name: Symbol,
    pub target: ClassId,
    pub field_ty: Ty,
}

#[derive(Clone, Copy)]
enum TypedWrite {
    Update { bang: bool },
    Assign,
}

/// `def self.create_from_params(p); instance = <Model>.from_params(p);
/// instance.save; instance; end` — and the `!` variant with `save!`.
///
/// Rails' `create` is `new(attrs)` + save, and the runtime keeps that
/// shape over an attribute HASH. A call site handing it a typed params
/// object would reach `initialize(attrs)` and index a class with no
/// `[]`. This is the same call composed over the typed factory instead.
///
/// Why a method rather than rewriting the call site to
/// `<Model>.from_params(p).save!`: `save!` is declared on the runtime
/// Base and returns Base, so the chain's value types as the base class
/// and every downstream `@user.email_address` fails on a strict target.
/// The explicit `instance` tail keeps the concrete type — the same
/// reason `update!` ends in a `self` read rather than `save!`'s return.
pub(super) fn push_create_from_params_method(
    methods: &mut Vec<MethodDef>,
    owner: &ClassId,
    params_class_id: &ClassId,
    factory: Symbol,
    name: Symbol,
    bang: bool,
) {
    let p = Symbol::from("p");
    let instance = Symbol::from("instance");
    let owner_ty = Ty::Class { id: owner.clone(), args: vec![].into() };

    let from_params_call = Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: Some(class_const(owner)),
            method: factory,
            args: vec![var_ref(p.clone())],
            block: None,
            parenthesized: true,
        },
    );
    let stmts = vec![
        Expr::new(
            Span::synthetic(),
            ExprNode::Assign {
                target: LValue::Var { id: VarId(0), name: instance.clone() },
                value: from_params_call,
            },
        ),
        Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(var_ref(instance.clone())),
                method: Symbol::from(if bang { "save!" } else { "save" }),
                args: Vec::new(),
                block: None,
                parenthesized: false,
            },
        ),
        var_ref(instance),
    ];

    let params_ty = Ty::Class { id: params_class_id.clone(), args: vec![].into() };
    methods.push(MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name,
        receiver: MethodReceiver::Class,
        params: vec![Param::positional(p.clone())],
        body: seq(stmts),
        signature: Some(fn_sig(vec![(p, params_ty)], owner_ty)),
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: false,
        block_param: None,
    });
}

/// `def self.from_row(row); instance = new; instance.col = row.col; ...; instance; end`
///
/// The typed counterpart to the (still-existing) Hash-receiving
/// `initialize`. Takes a `<Model>Row` (typed slots) and produces a
/// fresh model instance with each column copied through. The model's
/// `initialize` runs as bare `new` here — field defaults from
/// `synth_initialize`'s empty-Hash branch (since attrs is `{}`).
/// `ActiveRecord::Base::HYDRATE_ATTRS` — the attrs a hydration factory
/// constructs with, so the synthesized `initialize` can tell a record
/// being loaded from one being built. Rails loads a record without
/// running `initialize` and fires `after_initialize` once, after the
/// columns are set; here every factory goes through `new`, so without
/// the sentinel the hook ran twice per loaded record, the first time on
/// the empty shell (`new_record?` true, every column blank). lobsters'
/// Token concern minted a TypeID per row that way, then threw it away.
fn hydrate_attrs_const() -> Expr {
    Expr::new(
        Span::synthetic(),
        ExprNode::Const {
            path: vec![Symbol::from("ActiveRecord"), Symbol::from("Base"), Symbol::from("HYDRATE_ATTRS")],
        },
    )
}

/// The hydration factories' `new` arguments: the sentinel when the
/// model has a hook for it to suppress or, on the ruby family, column
/// defaults or a scope's values for it to skip (`hydration_skips_defaults`,
/// `loads_without_its_scope`), else none — a strict target's hook-free
/// model keeps its bare `new()`.
fn hydrate_new_args(fire_after_initialize: bool) -> Vec<Expr> {
    if fire_after_initialize { vec![hydrate_attrs_const()] } else { Vec::new() }
}

/// Whether a record the hydration factories load skips the column
/// defaults the synthesized `initialize` writes: on the ruby family, for a
/// model whose `initialize` is the synthesized one (an app's own could
/// write into the frozen sentinel it would be handed), and, as its caller
/// adds, where no other app code runs in the construction
/// (`hydration_keeps_defaults`, mod.rs). The factories pass
/// `HYDRATE_ATTRS` and write every column right after, as Rails loads a
/// record without its constructor's defaults. A model with a dynamic
/// default scope keeps them too: the constructor seeds the scope's columns
/// on a loaded record as well (`seed_dynamic_scope`, under the same test as
/// here), through writers the app may define, which may read a column whose
/// default would be skipped.
fn hydration_skips_defaults(model: &Model, runtime_relation: super::RuntimeRelation) -> bool {
    runtime_relation == super::RuntimeRelation::Present
        && !super::associations::model_defines_instance_method(model, &Symbol::from("initialize"))
        && !matches!(
            crate::lower::default_scope::default_scope(model),
            Some(crate::lower::default_scope::DefaultScope::Dynamic(_))
        )
}

/// Whether the synthesized `initialize` asks if a row is loading before it
/// builds the model's default scope for its values: that scope may run
/// queries, and one on this model would load rows in turn. The factories
/// say so with `HYDRATE_ATTRS` also where the column defaults are kept.
fn loads_without_its_scope(model: &Model, runtime_relation: super::RuntimeRelation) -> bool {
    runtime_relation == super::RuntimeRelation::Present
        && !super::associations::model_defines_instance_method(model, &Symbol::from("initialize"))
        && matches!(
            crate::lower::default_scope::default_scope(model),
            Some(crate::lower::default_scope::DefaultScope::Relation(_))
        )
}

/// A column whose constructor default is a write through the same storage
/// setter the hydration factories call with the row's value: a plain or
/// temporal column. An enum, coded, JSON, `has_json`, array or app-written
/// column keeps its default on a loaded record too.
fn default_rewritten_on_load(model: &Model, col: &Column) -> bool {
    let slot = ColumnSlot::classify(col, model);
    !crate::dialect::enum_reads_label(model, &col.name)
        && !model.enums.contains_key(&col.name)
        && !slot.is_coded()
        && !slot.is_json()
        && !crate::lower::has_json::declares(model, &col.name)
        && !app_defines_writer(model, &col.name)
        && !col.array_stored
        && hydration_setter(model, col) == col_storage_setter(col)
}

fn synth_from_row(owner: &ClassId, table: &Table, model: &Model, says_loading: bool) -> MethodDef {
    let row = Symbol::from("row");
    let instance = Symbol::from("instance");
    let row_class = row_class_id(owner);

    let new_call = Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: Some(class_const(owner)),
            method: Symbol::from("new"),
            args: hydrate_new_args(model_declares_after_initialize(model) || says_loading),
            block: None,
            parenthesized: true,
        },
    );

    let mut stmts: Vec<Expr> = Vec::new();
    stmts.push(Expr::new(
        Span::synthetic(),
        ExprNode::Assign {
            target: LValue::Var { id: VarId(0), name: instance.clone() },
            value: new_call,
        },
    ));

    for col in &table.columns {
        // row.<col> — typed accessor on <Model>Row. ArticleRow's
        // attr_readers are nilable (`property id : Int64?`), but
        // ActiveRecord::Base subclasses' inherited `id` (and
        // timestamp columns set in initialize) are non-nilable.
        // Wrap the row accessor in Cast to bridge the wider Row
        // type into the narrower model property — Crystal renders
        // as `row.id.as(Int64)`; TS as `row.id as number`; Spinel
        // unwraps to bare `row.id`.
        // Slot type: for a nullable column both sides of this
        // assignment are nilable (the Row field and the model setter),
        // so casting to the bare type would unwrap on one side only.
        let col_ty = super::ty_of_column_stored(col);
        let row_field = Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(var_ref(row.clone())),
                method: col.name.clone(),
                args: Vec::new(),
                block: None,
                parenthesized: false,
            },
        );
        let cast_field = Expr::new(
            Span::synthetic(),
            ExprNode::Cast {
                value: row_field,
                target_ty: col_ty,
            },
        );
        stmts.push(Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(var_ref(instance.clone())),
                method: hydration_setter(model, col),
                args: vec![cast_field],
                block: None,
                parenthesized: false,
            },
        ));
    }

    // The ActiveModel::Dirty baseline. A record hydrated from the DB
    // has just been given every column, and none of that is a CHANGE —
    // but `__track_saved_changes` diffs against a snapshot that was
    // still nil, so the first update reported `[nil, value]` for every
    // column and `<col>_previously_was` answered nil for all of them.
    // connection.rb's own comment called this out and deferred it
    // ("baseline-at-hydration is future work"); campfire's
    // `involvement_previously_was.inquiry.invisible?` is the caller
    // that needs it, and it needs the value rather than the predicate,
    // which is why nil showed rather than a wrong bool.
    //
    // A hook rather than an assignment here: the snapshot ivar belongs
    // to the ruby-family reopen, and `from_row` is synthesized for
    // every target. Base's no-op is what the strict lanes compile,
    // where the whole Dirty surface is already the empty subset.
    stmts.push(Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: Some(var_ref(instance.clone())),
            method: Symbol::from("_note_hydrated"),
            args: vec![],
            block: None,
            // Parenthesized: go renders an unparenthesized zero-arg
            // Send as a method VALUE ("instance.NoteHydrated (value of
            // type func()) is not used"), not a call.
            parenthesized: true,
        },
    ));

    // No hook here: `instantiate`, the one caller, fires it once it has
    // noted the row's unselected columns (see there). `from_row` still
    // constructs with the HYDRATE_ATTRS sentinel so `initialize` does
    // not fire it on the empty shell.
    stmts.push(var_ref(instance));

    let owner_ty = Ty::Class { id: owner.clone(), args: vec![].into() };
    let row_ty = Ty::Class { id: row_class, args: vec![].into() };
    MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name: Symbol::from("from_row"),
        receiver: MethodReceiver::Class,
        params: vec![Param::positional(row.clone())],
        body: seq(stmts),
        signature: Some(fn_sig(vec![(row, row_ty)], owner_ty)),
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
            mutates_self: false,
            block_param: None,
    }
}

/// `def self.from_stmt(stmt); instance = new; instance.col = Db.column_*(stmt, i); ...; mark_persisted!; instance; end`
///
/// Reads each schema column positionally from a prepared-statement
/// handle (`stmt : Int`, the FFI int-as-ptr the `Db` surface uses) via
/// the type-appropriate `Db.column_int`/`column_bool`/`column_text`.
/// No `Cast` wrapping (unlike `from_row`): `column_*` returns the exact
/// non-nilable scalar each setter expects, so the types line up
/// directly. Marks the instance persisted before returning it.
fn synth_from_stmt(owner: &ClassId, table: &Table, model: &Model, says_loading: bool) -> MethodDef {
    let fire_after_initialize = model_declares_after_initialize(model);
    let stmt = Symbol::from("stmt");
    let instance = Symbol::from("instance");
    let db = ClassId(Symbol::from("Db"));

    let new_call = Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: Some(class_const(owner)),
            method: Symbol::from("new"),
            args: hydrate_new_args(fire_after_initialize || says_loading),
            block: None,
            parenthesized: true,
        },
    );

    let mut stmts: Vec<Expr> = Vec::new();
    stmts.push(Expr::new(
        Span::synthetic(),
        ExprNode::Assign {
            target: LValue::Var { id: VarId(0), name: instance.clone() },
            value: new_call,
        },
    ));

    for (i, col) in table.columns.iter().enumerate() {
        // Db.column_*(stmt, i) — read method picked from the column's
        // type, mirroring the Arel visitor's `read_method_for`.
        let read_call = column_read_call(col, var_ref(stmt.clone()), i as i64);
        // instance.<col>= = Db.column_*(stmt, i)  (storage setter — a
        // temporal column's stored text lands on `<col>_raw=`)
        stmts.push(Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(var_ref(instance.clone())),
                method: hydration_setter(model, col),
                args: vec![read_call],
                block: None,
                parenthesized: false,
            },
        ));
    }

    // instance.mark_persisted!
    stmts.push(Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: Some(var_ref(instance.clone())),
            method: Symbol::from("mark_persisted!"),
            args: Vec::new(),
            block: None,
            parenthesized: false,
        },
    ));
    // Same Dirty baseline as `from_row` — `from_stmt` is the other
    // hydration factory, and a record read through it is just as much
    // "already saved" as one read through a row.
    stmts.push(Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: Some(var_ref(instance.clone())),
            method: Symbol::from("_note_hydrated"),
            args: vec![],
            block: None,
            // Parenthesized: go renders an unparenthesized zero-arg
            // Send as a method VALUE ("instance.NoteHydrated (value of
            // type func()) is not used"), not a call.
            parenthesized: true,
        },
    ));

    // Rails fires after_initialize on find/hydration too; same gate
    // as the synthesized initialize tail.
    if fire_after_initialize {
        stmts.push(Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(var_ref(instance.clone())),
                method: Symbol::from("after_initialize"),
                args: vec![],
                block: None,
                parenthesized: false,
            },
        ));
    }
    stmts.push(var_ref(instance));

    let owner_ty = Ty::Class { id: owner.clone(), args: vec![].into() };
    MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name: Symbol::from("from_stmt"),
        receiver: MethodReceiver::Class,
        params: vec![Param::positional(stmt.clone())],
        body: seq(stmts),
        signature: Some(fn_sig(vec![(stmt, Ty::Int)], owner_ty)),
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: false,
        block_param: None,
    }
}

/// The scale a `column_decimal_opt` read is given: a row the writer did not store may have more digits, which Rails rounds.
pub(crate) fn decimal_read_scale(col: &Column) -> Option<Expr> {
    match col.col_type {
        crate::schema::ColumnType::Decimal { precision: Some(_), scale: Some(scale) }
            if scale > 0 && column_read_method_for(col) == "column_decimal_opt" => Some(lit_int(i64::from(scale))),
        _ => None,
    }
}

thread_local! {
    static DECIMAL_READS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(crate) fn reads_decimals() -> bool {
    DECIMAL_READS.with(std::cell::Cell::get)
}

/// Run `f` with a decimal column read as a decimal: only the Ruby family's `Db` has `column_decimal_opt`.
pub(crate) fn decimal_reads<R>(f: impl FnOnce() -> R) -> R {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            DECIMAL_READS.with(|reads| reads.set(self.0));
        }
    }
    let _restore = Restore(DECIMAL_READS.with(|reads| reads.replace(true)));
    f()
}

/// Schema-column `Ty` → the `Db.column_*` reader that yields it.
/// Mirrors `lower::arel::visitor::read_method_for`.
fn column_read_method(col_ty: &Ty) -> &'static str {
    match col_ty {
        Ty::Int => "column_int",
        Ty::Bool => "column_bool",
        Ty::Float => "column_float",
        _ => "column_text",
    }
}

/// The `Db.column_*` primitive that hydrates this column. A nullable
/// column reads through the `_opt` variant so NULL arrives as nil
/// rather than the type's zero — `""` in a nullable UNIQUE column
/// collides row-to-row, and 0 in a nullable fk makes `where(fk: nil)`
/// match nothing. The primary key is never nullable in practice and is
/// excluded by `ty_of_column_slot`.
pub(crate) fn column_read_method_for(col: &Column) -> &'static str {
    if col.array_stored {
        return "column_text_opt";
    }
    if let crate::schema::ColumnType::Decimal { precision, scale } = col.col_type
        && reads_decimals()
    {
        // Not a decimal without a scale to its name: Rails casts that column as an integer.
        return if precision.is_some() && scale.unwrap_or(0) == 0 { "column_int_opt" } else { "column_decimal_opt" };
    }
    // A `t.binary` column keeps its bytes (`Db.column_binary`).
    if col.col_type == crate::schema::ColumnType::Binary {
        return if matches!(super::ty_of_column_read(col), Ty::Union { .. }) { "column_binary_opt" } else { "column_binary" };
    }
    let base = ty_of_column(&col.col_type);
    if !matches!(super::ty_of_column_read(col), Ty::Union { .. }) {
        return column_read_method(&base);
    }
    match base {
        Ty::Int => "column_int_opt",
        Ty::Bool => "column_bool_opt",
        Ty::Float => "column_float_opt",
        _ => "column_text_opt",
    }
}

pub(crate) fn column_read_call(col: &Column, stmt: Expr, index: i64) -> Expr {
    let read = |method: &str| {
        Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(class_const(&ClassId(Symbol::from("Db")))),
                method: Symbol::from(method),
                args: vec![stmt.clone(), lit_int(index)],
                block: None,
                parenthesized: true,
            },
        )
    };
    match col.in_database {
        // The cell may hold anything the table's own type stores.
        Some(_) => slot_cast(col, with_ty(read("column_value"), Ty::Untyped)),
        None => {
            let mut call = read(column_read_method_for(col));
            if let ExprNode::Send { args, .. } = &mut *call.node {
                args.extend(decimal_read_scale(col));
            }
            call
        }
    }
}

/// Not a `Cast` under a declared `attribute` type: it reads "off" as true, and `true` as "true".
pub(crate) fn slot_cast(col: &Column, value: Expr) -> Expr {
    let slot_ty = super::ty_of_column_slot(col);
    if col.in_database.is_none() {
        return Expr::new(Span::synthetic(), ExprNode::Cast { value, target_ty: slot_ty });
    }
    let cast = match &col.col_type {
        crate::schema::ColumnType::Integer => "cast_integer",
        crate::schema::ColumnType::Float => "cast_float",
        crate::schema::ColumnType::Decimal { .. } => "cast_decimal",
        crate::schema::ColumnType::Boolean => "cast_boolean",
        _ => "cast_string",
    };
    let mut args = vec![value];
    let cast = if cast == "cast_decimal" && DECIMAL_READS.with(std::cell::Cell::get) {
        // Not the column's scale: the type the model names has none.
        args.push(nil_lit());
        "cast_decimal_column"
    } else {
        cast
    };
    with_ty(
        Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(class_const(&ClassId(Symbol::from("ActiveSupport")))),
                method: Symbol::from(cast),
                args,
                block: None,
                parenthesized: true,
            },
        ),
        slot_ty,
    )
}

/// `<col>_previously_changed?` — the ActiveModel::Dirty spelling that
/// reads as a property of the column (lobsters:
/// `merged_story_id_previously_changed?` in Story#log_moderations).
fn prev_changed_name(col: &Column) -> Symbol {
    Symbol::from(format!("{}_previously_changed?", col.name.as_str()))
}

/// `saved_change_to_<col>?` — the spelling that reads as a property of
/// the save (lobsters: `saved_change_to_selector?` in Domain). Rails
/// documents the two as the same question.
fn saved_change_name(col: &Column) -> Symbol {
    Symbol::from(format!("saved_change_to_{}?", col.name.as_str()))
}

/// `<col>_previously_was` — the VALUE half of the Dirty pair beside it.
/// The predicates answer WHETHER the last save changed the column;
/// this answers what it held BEFORE (campfire:
/// `@membership.involvement_previously_was.inquiry.invisible?`, which
/// decides whether a room appearing in a sidebar is a new grant or a
/// visibility change).
fn prev_was_name(col: &Column) -> Symbol {
    Symbol::from(format!("{}_previously_was", col.name.as_str()))
}

/// `def <col>_previously_was; saved_changes[:<col>] ... [0]; end` — the
/// previous value out of the last save's diff, whose entries are
/// `[prev, value]` pairs.
///
/// When the last save did not change the column, the diff has no
/// entry, and `attribute_previously_was` answers the value the column
/// held before that save (the baseline the save left), which is Rails.
/// A record with no save yet answers nil.
///
/// Same `saved_changes` seam as the predicates, so the ruby-family
/// trees get the real snapshot diff from the connection.rb reopen and
/// the strict lanes get the honest empty-Hash subset — where this
/// answers nil for every column, as every Dirty predicate there
/// already answers false.
fn synth_column_prev_was(owner: &ClassId, col: &Column) -> MethodDef {
    // `self.attribute_previously_was(:<col>)` — the reader DELEGATES
    // rather than indexing the diff itself. The diff's entries are
    // `[prev, value]` pairs in a heterogeneous Hash, and an index into
    // one renders as an index on `interface{}` in go ("cannot index
    // __prev"), `object?` in C#, and the equivalent in every other
    // strict lane. Base answers nil there and the ruby-family reopen
    // does the indexing, which is the same split `saved_changes`
    // already takes.
    let body = Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: Some(self_ref()),
            method: Symbol::from("attribute_previously_was"),
            // STRING key, because `saved_changes` is a diff over
            // `attributes`, and Rails keys that by column-name String.
            args: vec![super::lit_str(col.name.as_str().to_string())],
            block: None,
            parenthesized: true,
        },
    );
    MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name: prev_was_name(col),
        receiver: MethodReceiver::Instance,
        params: Vec::new(),
        body,
        signature: Some(fn_sig(vec![], Ty::Untyped)),
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: false,
        block_param: None,
    }
}

/// The pending-change (before-save) Dirty spellings for one column:
/// `(name, runtime Base method it delegates to, return type)`.
/// `<col>_changed?` and `will_save_change_to_<col>?` are the same
/// question in Rails, as the two saved-change predicates are. Shared
/// by the synthesis and `shakeable_synthesized_names`, so the two lists
/// cannot drift.
/// Whether `name` is spelled as one of [`pending_change_methods`]' names for some column.
pub(crate) fn is_pending_change_spelling(name: &str) -> bool {
    name.ends_with("_changed?")
        || name.starts_with("will_save_change_to_")
        || name.ends_with("_was")
        || (name.starts_with("clear_") && name.ends_with("_change"))
        || (name.starts_with("restore_") && name.ends_with('!'))
        || name.ends_with("_will_change!")
        || name.ends_with("_change")
        || name.ends_with("_change_to_be_saved")
        || name.ends_with("_previous_change")
        || name.ends_with("_in_database")
        || name.starts_with("saved_change_to_")
        || name.ends_with("_before_last_save")
        || name.ends_with("_came_from_user?")
        || name.ends_with("_before_type_cast")
}

fn pending_change_methods(col: &Column) -> Vec<(Symbol, &'static str, Ty)> {
    let n = col.name.as_str();
    vec![
        (Symbol::from(format!("{n}_changed?")), "attribute_changed?", Ty::Bool),
        (Symbol::from(format!("will_save_change_to_{n}?")), "attribute_changed?", Ty::Bool),
        (Symbol::from(format!("{n}_came_from_user?")), "attribute_came_from_user?", Ty::Bool),
        (Symbol::from(format!("{n}_before_type_cast")), "read_attribute_before_type_cast", Ty::Untyped),
        (Symbol::from(format!("{n}_was")), "attribute_was", Ty::Untyped),
        // `clear_<col>_change` and `restore_<col>!`: ActiveModel::Dirty's
        // other two affixes, forgetting the pending change and writing
        // the original value back.
        (Symbol::from(format!("clear_{n}_change")), "clear_attribute_change", Ty::Untyped),
        (Symbol::from(format!("restore_{n}!")), "restore_attribute!", Ty::Untyped),
        // `<col>_will_change!`: marks the column pending, so the next
        // save writes it even when its value is unchanged.
        (Symbol::from(format!("{n}_will_change!")), "attribute_will_change!", Ty::Untyped),
        // `<col>_change`, `<col>_in_database`, `saved_change_to_<col>` and `<col>_before_last_save`: the pair pending,
        // the stored value, the last save's pair and the value before it.
        (Symbol::from(format!("{n}_change")), "attribute_change", Ty::Untyped),
        (Symbol::from(format!("{n}_change_to_be_saved")), "attribute_change", Ty::Untyped),
        (Symbol::from(format!("{n}_previous_change")), "saved_change_to_attribute", Ty::Untyped),
        (Symbol::from(format!("{n}_in_database")), "attribute_in_database", Ty::Untyped),
        (Symbol::from(format!("saved_change_to_{n}")), "saved_change_to_attribute", Ty::Untyped),
        // ActiveModel::Dirty's name for that same pair.
        (Symbol::from(format!("{n}_previous_change")), "saved_change_to_attribute", Ty::Untyped),
        (Symbol::from(format!("{n}_before_last_save")), "attribute_before_last_save", Ty::Untyped),
    ]
}

#[cfg(test)]
pub(crate) mod lookup_test_support {
    use std::cell::Cell;
    thread_local! {
        pub(crate) static UNCACHED: Cell<bool> = const { Cell::new(false) };
        pub(crate) static BUILDS: Cell<usize> = const { Cell::new(0) };
        pub(crate) static MODEL_VISITS: Cell<usize> = const { Cell::new(0) };
    }
}

/// [`model_body_names`] of one models slice, shared by every
/// [`push_schema_methods`] over that slice while a
/// [`share_model_body_names`] guard lives. Computed per call, the names
/// walked every model body once per model with a column: quadratic in
/// the number of models.
#[derive(Default)]
pub(crate) struct ModelBodyNames(std::rc::Rc<std::cell::OnceCell<std::rc::Rc<crate::det::HashSet<Symbol>>>>);

type SharedBodyNames = (usize, usize, std::rc::Rc<std::cell::OnceCell<std::rc::Rc<crate::det::HashSet<Symbol>>>>);

thread_local! {
    static MODEL_BODY_NAMES: std::cell::RefCell<Option<SharedBodyNames>> = const { std::cell::RefCell::new(None) };
}

/// Restores the previously shared names when dropped. It borrows the
/// slice, so the slice cannot change while its names are shared.
pub(crate) struct ModelBodyNamesGuard<'a>(Option<SharedBodyNames>, std::marker::PhantomData<&'a [Model]>);

impl Drop for ModelBodyNamesGuard<'_> {
    fn drop(&mut self) {
        let previous = self.0.take();
        MODEL_BODY_NAMES.with(|slot| *slot.borrow_mut() = previous);
    }
}

/// Share `cache`'s [`model_body_names`] of `models` with every
/// [`push_schema_methods`] over `models` (the same slice) for the
/// guard's life.
pub(crate) fn share_model_body_names<'a>(models: &'a [Model], cache: &ModelBodyNames) -> ModelBodyNamesGuard<'a> {
    let shared = (models.as_ptr() as usize, models.len(), cache.0.clone());
    let previous = MODEL_BODY_NAMES.with(|slot| slot.borrow_mut().replace(shared));
    ModelBodyNamesGuard(previous, std::marker::PhantomData)
}

/// [`model_body_names`] of `models`: the shared names when `models` is
/// the shared slice.
fn demanded_names(models: &[Model]) -> std::rc::Rc<crate::det::HashSet<Symbol>> {
    #[cfg(test)]
    if lookup_test_support::UNCACHED.get() { return std::rc::Rc::new(model_body_names(models)); }
    let shared = MODEL_BODY_NAMES.with(|slot| {
        slot.borrow()
            .as_ref()
            .filter(|(ptr, len, _)| *ptr == models.as_ptr() as usize && *len == models.len())
            .map(|(_, _, cell)| cell.clone())
    });
    match shared {
        Some(cell) => cell.get_or_init(|| std::rc::Rc::new(model_body_names(models))).clone(),
        None => std::rc::Rc::new(model_body_names(models)),
    }
}

/// Every method name a model body SENDS or names as a Symbol (`if:
/// :will_save_change_to_email?`, `before_save :x, if: …`), across all
/// the models — the demand set for the pending-change synthesis. The
/// callers in practice are the models' own validations and callbacks
/// (lobsters' User `username_changed?`, campfire's Room `type_was`),
/// sometimes on another model's record. A library class's sends reach
/// it through `mixin_sends`, and so do a controller's and a view's.
fn model_body_names(models: &[Model]) -> crate::det::HashSet<Symbol> {
    #[cfg(test)]
    lookup_test_support::BUILDS.with(|n| n.set(n.get() + 1));
    use crate::dialect::ModelBodyItem;
    fn walk(e: &Expr, out: &mut crate::det::HashSet<Symbol>) {
        match &*e.node {
            ExprNode::Send { method, .. } => {
                out.insert(method.clone());
            }
            ExprNode::Lit { value: Literal::Sym { value } } => {
                out.insert(value.clone());
            }
            _ => {}
        }
        e.node.for_each_child(&mut |c| walk(c, out));
    }
    let mut out = crate::det::HashSet::default();
    for model in models {
        #[cfg(test)]
        lookup_test_support::MODEL_VISITS.with(|n| n.set(n.get() + 1));
        out.extend(model.mixin_sends.iter().cloned());
        for item in &model.body {
            match item {
                ModelBodyItem::Method { method, .. } => walk(&method.body, &mut out),
                ModelBodyItem::Scope { scope, .. } => walk(&scope.body, &mut out),
                ModelBodyItem::Unknown { expr, .. } => walk(expr, &mut out),
                ModelBodyItem::Callback { callback, .. } => {
                    out.extend(callback.targets.iter().cloned());
                    if let Some(c) = &callback.condition {
                        walk(c, &mut out);
                    }
                }
                ModelBodyItem::Alias { new, old, .. } => {
                    out.insert(new.clone());
                    out.insert(old.clone());
                }
                ModelBodyItem::Validation { validation, .. } => {
                    if let Some(c) = &validation.if_cond {
                        walk(c, &mut out);
                    }
                    for c in validation.unless_cond.iter().chain(&validation.message_proc) {
                        walk(c, &mut out);
                    }
                    // `validate :m, if: :will_save_change_to_<col>?` —
                    // the Symbol guards ride on the rule itself.
                    for rule in &validation.rules {
                        if let crate::dialect::ValidationRule::Custom { if_method, unless_method, .. } = rule {
                            out.extend(if_method.iter().chain(unless_method).cloned());
                        }
                    }
                }
                ModelBodyItem::Association { .. } => {}
            }
        }
    }
    out
}

/// `def <name>; self.<runtime>("<col>"); end` — a per-column Dirty
/// reader that delegates to a name-taking runtime Base method, as
/// `synth_column_prev_was` does. STRING key: the diffs are over
/// `attributes`, keyed by column-name String.
fn synth_column_delegate(
    owner: &ClassId,
    col: &Column,
    name: Symbol,
    runtime: &str,
    ret: Ty,
) -> MethodDef {
    let body = Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: Some(self_ref()),
            method: Symbol::from(runtime),
            args: vec![super::lit_str(col.name.as_str().to_string())],
            block: None,
            parenthesized: true,
        },
    );
    MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name,
        receiver: MethodReceiver::Instance,
        params: Vec::new(),
        body,
        signature: Some(fn_sig(vec![], ret)),
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: false,
        block_param: None,
    }
}

/// `def <name>; !saved_changes[:<col>].nil?; end` — the per-attribute
/// ActiveModel::Dirty predicate, answered from the runtime Base's
/// last-save diff. `name` selects which of the two equivalent spellings
/// above this instance carries; the body is identical either way.
fn synth_column_dirty_pred(owner: &ClassId, col: &Column, name: Symbol) -> MethodDef {
    // `!saved_changes[:<col>].nil?` rather than `.key?` — the diff's
    // values are always [prev, value] pairs so nil-of-missing-key IS
    // key absence, and the indexed read + nil-check renders natively
    // on every target (go's comma-ok `key?` idiom needs a Hash-typed
    // receiver, which models' class-info can't see through the
    // runtime-Base inheritance). Explicit self receiver: strict
    // emitters resolve receiverless Sends against the model's own
    // surface only.
    let saved_changes = Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: Some(self_ref()),
            method: Symbol::from("saved_changes"),
            args: vec![],
            block: None,
            parenthesized: false,
        },
    );
    let entry = Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: Some(saved_changes),
            method: Symbol::from("[]"),
            // STRING key — `saved_changes` diffs `attributes`, whose
            // keys are column-name Strings (Rails' own shape). A Symbol
            // here read a key that is never present, so every Dirty
            // predicate answered false: campfire's `Rooms::Open`
            // callback is guarded on `type_previously_changed?` and
            // stopped granting membership to anyone.
            args: vec![super::lit_str(col.name.as_str().to_string())],
            block: None,
            parenthesized: false,
        },
    );
    let is_nil = Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: Some(entry),
            method: Symbol::from("nil?"),
            args: vec![],
            block: None,
            parenthesized: false,
        },
    );
    let body = Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: Some(is_nil),
            method: Symbol::from("!"),
            args: vec![],
            block: None,
            parenthesized: false,
        },
    );
    MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name,
        receiver: MethodReceiver::Instance,
        params: Vec::new(),
        body,
        signature: Some(fn_sig(vec![], Ty::Bool)),
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: false,
        block_param: None,
    }
}

/// The synthesized `initialize`'s second parameter, true when the caller runs the initialization callbacks itself.
pub(crate) const DEFER_INITIALIZE_CALLBACKS: &str = "defer_initialize_callbacks";

/// Whether the model's params factories run its initialization callbacks themselves, after the fields are assigned.
/// Not where it or an ancestor may have a `new` or `initialize` that does not take the parameter: a `def self.new`, or
/// any module it extends or prepends. One that an `included` hook extends it with is not seen.
pub(crate) fn factory_defers_callbacks(models: &[Model], model: &Model) -> bool {
    use crate::dialect::ModelBodyItem;
    crate::lower::first_or_create::defers_initialize_callbacks(models, model)
        && !std::iter::successors(Some(model), |m| m.parent.as_ref().and_then(|parent| models.iter().find(|m| &m.name == parent)))
            .take(models.len())
            .flat_map(|m| &m.body)
            .any(|item| match item {
                ModelBodyItem::Method { method, .. } => method.receiver == MethodReceiver::Class && method.name.as_str() == "new",
                ModelBodyItem::Unknown { expr, .. } => {
                    matches!(&*expr.node, ExprNode::Send { method, .. } if matches!(method.as_str(), "extend" | "prepend"))
                }
                _ => false,
            })
}

/// The models and classes whose `new` may run app code ahead of the synthesized `initialize`, or in its place: it need
/// not take `HYDRATE_ATTRS` or a second argument.
pub(crate) fn constructed_by_the_app(app: &crate::app::App) -> crate::det::HashSet<ClassId> {
    let aliased = app.models.iter().filter(|m| m.body.iter().any(|item| {
        matches!(item, crate::dialect::ModelBodyItem::Alias { new, .. } if new.as_str() == "initialize")
    })).map(|m| m.name.clone());
    // An initializer's `include` or `prepend` of a module that constructs, or may: one with modules of its own, or that
    // the app does not define.
    let constructs = |module: &Symbol| {
        app.library_classes.iter().find(|lc| &lc.name.0 == module)
            .is_none_or(|lc| lc.includes().next().is_some() || lc.methods().any(|m| matches!(m.name.as_str(), "initialize" | "new")))
    };
    let mixed_in = app.module_mixins.iter()
        .filter(|mixin| constructs(&mixin.module))
        .map(|mixin| ClassId(mixin.target.clone()));
    crate::analyze::forwarding::constructor_contracts(app).into_keys().chain(aliased).chain(mixed_in).collect()
}

/// The models above `model`, the nearest first.
pub(crate) fn ancestors<'a>(models: &'a [Model], model: &'a Model) -> impl Iterator<Item = &'a Model> {
    std::iter::successors(Some(model), move |m| m.parent.as_ref().and_then(|parent| models.iter().find(|a| &a.name == parent)))
        .skip(1)
        .take(models.len())
}

/// True when the model runs an `after_initialize` hook: one of its own
/// (`declares_own_after_initialize`) or one it is marked for
/// (`mark_after_initialize`). Gates
/// the hook-call tails in `synth_initialize` and the hydration
/// factories, so hook-free models (the whole blog fixture) emit
/// nothing new on any target.
pub(crate) fn model_declares_after_initialize(model: &Model) -> bool {
    model.runs_after_initialize || declares_own_after_initialize(model)
}

/// Whether the model's own body declares one as a symbol or a block
/// (possibly concern-spliced; lobsters' Token concern) or as a method.
pub(crate) fn declares_own_after_initialize(model: &Model) -> bool {
    use crate::dialect::ModelBodyItem;
    model.body.iter().any(|item| match item {
        ModelBodyItem::Method { method, .. } => {
            method.name.as_str() == "after_initialize"
                && method.receiver == MethodReceiver::Instance
        }
        ModelBodyItem::Unknown { expr, .. } => matches!(
            &*expr.node,
            ExprNode::Send { recv: None, method, block: Some(_), .. }
                if method.as_str() == "after_initialize"
        ),
        ModelBodyItem::Callback { callback, .. } => {
            callback.hook == crate::dialect::CallbackHook::AfterInitialize
        }
        _ => false,
    })
}

fn is_the_hook(m: &MethodDef) -> bool {
    m.receiver == MethodReceiver::Instance && m.name.as_str() == "after_initialize"
}

/// Whether the module, or one it includes, defines a method `after_initialize`.
fn brings_the_hook(app: &crate::app::App, module: &ClassId, depth: usize) -> bool {
    depth > 0 && app.library_classes.iter().filter(|lc| &lc.name == module).any(|lc| {
        lc.methods().any(is_the_hook) || lc.includes().any(|id| brings_the_hook(app, id, depth - 1))
    })
}

/// Mark the models that run an `after_initialize` callback beside the forms `declares_own_after_initialize` names: a
/// lambda of their own, and one an abstract class above them registers. On the Ruby family alone: a Rust struct or an
/// Elixir module has no method of its parent's, and the constructor of a strict target cannot run the hook. Not below
/// a class with a table whose own constructor runs it, nor an abstract class itself, which no record is built from. Not
/// a record of Active Storage's or Action Text's, which are not the app's `ApplicationRecord`, whatever parent ingest
/// gave them. Not one whose `new` is the app's (`constructed_by_the_app`), nor the base of a class whose constructor or
/// `def after_initialize` is: a loaded record would go through them. The callback stays unrun there. Not one way: one
/// `App` may be lowered for several targets.
pub(crate) fn mark_after_initialize(app: &mut crate::app::App, ruby_family: bool) {
    use super::markers::{block_callback_shape, is_abstract_class};
    use crate::dialect::ModelBodyItem;
    let registers = |m: &Model| m.body.iter().any(|item| match item {
        ModelBodyItem::Unknown { expr, .. } => block_callback_shape(expr).is_some_and(|shape| shape.hook_name == "after_initialize"),
        ModelBodyItem::Callback { callback, .. } => callback.hook == crate::dialect::CallbackHook::AfterInitialize,
        _ => false,
    });
    let given_a_lambda = |m: &Model| registers(m) && !declares_own_after_initialize(m);
    let above = |m: &Model| ancestors(&app.models, m).any(registers);
    let named_it = |item: &ModelBodyItem| match item {
        ModelBodyItem::Method { method, .. } => is_the_hook(method),
        ModelBodyItem::Alias { new, .. } => new.as_str() == "after_initialize",
        _ => false,
    };
    // An initializer's mixin of a module that defines a method of the hook's name.
    let mixed_in = |name: &ClassId| app.module_mixins.iter()
        .any(|mixin| mixin.target == name.0 && brings_the_hook(app, &ClassId(mixin.module.clone()), 8));
    // A method of the hook's name, in the model, a class above it or a module of theirs, would be taken for it. And a
    // symbol registered again replaces the one above in Rails, with its conditions, where the chain would run both.
    let muddled = |m: &Model| {
        let chain = || std::iter::once(m).chain(ancestors(&app.models, m));
        let mut targets: crate::det::HashSet<&Symbol> = Default::default();
        let modules = |m: &Model| [crate::analyze::model_includes(m), crate::analyze::model_prepends(m)].concat();
        chain().any(|m| m.body.iter().any(named_it) || mixed_in(&m.name))
            || chain().flat_map(modules).any(|id| brings_the_hook(app, &id, 8))
            || !chain().flat_map(|m| m.callbacks())
                .filter(|c| c.hook == crate::dialect::CallbackHook::AfterInitialize)
                .flat_map(|c| &c.targets)
                .all(|target| targets.insert(target))
    };
    let runs_it = |m: &Model| {
        app.schema.tables.contains_key(&m.table.0)
            && (declares_own_after_initialize(m) || (!is_abstract_class(m) && (given_a_lambda(m) || above(m))))
    };
    let of_rails = |m: &Model| m.parent_span.is_synthetic() || m.name.0.as_str().starts_with("ActionText::");
    let mut marks: Vec<bool> = app.models.iter().map(|model| {
        ruby_family
            && !is_abstract_class(model)
            && (given_a_lambda(model) || (!of_rails(model) && above(model)))
            && !muddled(model)
            && !ancestors(&app.models, model).any(runs_it)
    }).collect();
    if marks.contains(&true) {
        let by_the_app = constructed_by_the_app(app);
        let parent_of = |name: &ClassId| app.library_classes.iter().find(|c| &c.name == name).and_then(|c| c.parent.as_ref());
        // A plain subclass's own `prepend` of such a module, or its `define_method`.
        let called_in = |lc: &crate::dialect::LibraryClass| lc.calls().any(|call| match &*call.node {
            ExprNode::Send { recv: None, method, args, .. } if method.as_str() == "prepend" => args.iter().any(|arg| {
                matches!(&*arg.node, ExprNode::Const { path }
                    if brings_the_hook(app, &ClassId(Symbol::from(path.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::"))), 8))
            }),
            ExprNode::Send { recv: None, method, args, .. } if method.as_str() == "define_method" => args.first().is_some_and(|arg| match &*arg.node {
                ExprNode::Lit { value: Literal::Sym { value } } => value.as_str() == "after_initialize",
                ExprNode::Lit { value: Literal::Str { value } } => value.as_str() == "after_initialize",
                _ => false,
            }),
            _ => false,
        });
        let above_one: crate::det::HashSet<&ClassId> = app.library_classes.iter()
            .filter(|lc| by_the_app.contains(&lc.name) || mixed_in(&lc.name) || called_in(lc) || lc.methods().any(is_the_hook) || lc.includes().any(|id| brings_the_hook(app, id, 8)))
            .flat_map(|lc| std::iter::successors(lc.parent.as_ref(), |name| parent_of(name)).take(app.library_classes.len()))
            .collect();
        for (model, mark) in app.models.iter().zip(&mut marks) {
            *mark &= !by_the_app.contains(&model.name) && !above_one.contains(&model.name);
        }
    }
    for (model, mark) in app.models.iter_mut().zip(marks) {
        model.runs_after_initialize = mark;
    }
}

/// `self.<writer>(<lookup>) unless <lookup>.nil?` — the guarded
/// public-writer route `synth_initialize` uses for values that need
/// normalization (temporal columns) or foreign-key extraction
/// (belongs_to association objects). The nil guard keeps the writer's
/// typed parameter honest on strict targets: a missing attrs key never
/// reaches it.
fn assign_via_writer_unless_nil(writer: Symbol, lookup: Expr) -> Expr {
    let assign = Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: Some(self_ref()),
            method: writer,
            args: vec![lookup.clone()],
            block: None,
            parenthesized: false,
        },
    );
    guard_unless_nil(lookup, assign)
}

/// `<action> unless <lookup>.nil?` as IR (If with negated nil check,
/// Nil else-branch).
fn guard_unless_nil(lookup: Expr, action: Expr) -> Expr {
    let nil_check = Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: Some(lookup),
            method: Symbol::from("nil?"),
            args: vec![],
            block: None,
            parenthesized: false,
        },
    );
    let not_nil = Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: Some(nil_check),
            method: Symbol::from("!"),
            args: vec![],
            block: None,
            parenthesized: false,
        },
    );
    Expr::new(
        Span::synthetic(),
        ExprNode::If {
            cond: not_nil,
            then_branch: action,
            else_branch: Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil }),
        },
    )
}

/// Not only the model's own: Rails routes `new(job: record)` through an ancestor's `belongs_to` writer too.
fn inherited_belongs_to(model: &Model, models: &[Model], table: &Table, runtime_relation: super::RuntimeRelation) -> Vec<Association> {
    let mut seen: crate::det::HashSet<Symbol> = model.associations().map(|a| a.name().clone()).collect();
    let mut visited: crate::det::HashSet<ClassId> = crate::det::HashSet::default();
    let mut out = Vec::new();
    let mut parent = model.parent.clone();
    while let Some(id) = parent {
        if !visited.insert(id.clone()) {
            break;
        }
        let Some(ancestor) = models.iter().find(|m| m.name == id) else { break };
        for assoc in ancestor.associations() {
            let Association::BelongsTo { foreign_key, polymorphic, .. } = assoc else { continue };
            // A polymorphic one only where the constructor assigns it.
            if *polymorphic && runtime_relation != super::RuntimeRelation::Present {
                continue;
            }
            if table.columns.iter().any(|c| &c.name == foreign_key) && seen.insert(assoc.name().clone()) {
                out.push(assoc.clone());
            }
        }
        parent = ancestor.parent.clone();
    }
    out
}

fn synth_initialize(
    owner: &ClassId,
    table: &Table,
    model: &Model,
    inherited: &[Association],
    through_joins: &super::associations::ThroughJoins,
    runtime_relation: super::RuntimeRelation,
    skips_defaults: bool,
    cruby_target: bool,
) -> MethodDef {
    let attrs = Symbol::from("attrs");

    let scope = crate::lower::default_scope::static_default_scope(model).unwrap_or_default();
    let mut stmts: Vec<Expr> = Vec::new();
    // Do not forward explicit attrs to a parent's possibly different enum mapping.
    stmts.push(Expr::new(
        Span::synthetic(),
        ExprNode::Super { args: Some(Vec::new()), block: None },
    ));

    // The defaults of the columns a hydration factory writes again
    // (`default_rewritten_on_load`) are skipped by a loaded record
    // (`hydration_skips_defaults`): each run of such columns, in table
    // order, goes into an `unless hydrating` block where it stands, so a
    // built record takes every statement in the order it always did.
    let hydrating = Symbol::from("hydrating");
    let mut wrapped = false;
    let mut run: Option<usize> = None;
    // Rails sets every default first and then assigns what it was given, in the order given. Where that order shows, the
    // statements below read an empty Hash, and `given` is assigned after them.
    let in_turn = assigns_in_turn(model, table, runtime_relation);
    let given = Symbol::from("__rh_given");
    // Not run here: at the first read (`late_defaults`).
    let late = super::late_defaults::columns(model, table, runtime_relation);
    let without_late = (!late.is_empty()).then(|| super::late_defaults::without_late(model, &late));
    let model = without_late.as_ref().unwrap_or(model);
    // Not computed for an attribute that was given, as Rails computes none.
    let mut computed_default: Option<(usize, Symbol)> = None;
    let mut late_defaults: Vec<(Symbol, Vec<Expr>)> = Vec::new();
    let mut only_where_not_given = |stmts: &mut Vec<Expr>, (start, name): (usize, Symbol)| {
        let body: Vec<Expr> = stmts.drain(start..).collect();
        let was_given = with_ty(bool_send(var_ref(given.clone()), "key?", lit_sym(name.clone())), Ty::Bool);
        if in_turn {
            late_defaults.push((name, body.clone()));
        }
        stmts.push(Expr::new(
            Span::synthetic(),
            ExprNode::If {
                cond: with_ty(no_arg_send(was_given, "!"), Ty::Bool),
                then_branch: Expr::new(Span::synthetic(), ExprNode::Seq { exprs: body }),
                else_branch: nil_lit(),
            },
        ));
    };
    let close_run = |stmts: &mut Vec<Expr>, start: usize| {
        let body: Vec<Expr> = stmts.drain(start..).collect();
        if !body.is_empty() {
            stmts.push(Expr::new(
                Span::synthetic(),
                ExprNode::If {
                    cond: with_ty(no_arg_send(with_ty(var_ref(hydrating.clone()), Ty::Bool), "!"), Ty::Bool),
                    then_branch: Expr::new(Span::synthetic(), ExprNode::Seq { exprs: body }),
                    else_branch: nil_lit(),
                },
            ));
        }
    };
    // The columns that start at a value of their own.
    let mut defaulted: Vec<Symbol> = Vec::new();
    for col in &table.columns {
        // Before the run it may stand in is closed.
        if let Some(start) = computed_default.take() {
            only_where_not_given(&mut stmts, start);
        }
        let rewritten = skips_defaults && default_rewritten_on_load(model, col);
        match (rewritten, run) {
            (false, Some(start)) => {
                close_run(&mut stmts, start);
                run = None;
            }
            (true, None) => {
                run = Some(stmts.len());
                wrapped = true;
            }
            _ => {}
        }
        if in_turn && model.attribute_defaults.get(&col.name).is_some_and(|d| !matches!(&*d.node, ExprNode::Lit { .. })) {
            computed_default = Some((stmts.len(), col.name.clone()));
        }
        let lookup = Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(var_ref(attrs.clone())),
                method: Symbol::from("[]"),
                args: vec![lit_sym(col.name.clone())],
                block: None,
                parenthesized: false,
            },
        );
        // Every column gets a `|| <type-default>` fallback. Ruby's
        // `Hash#[]` returns nil for missing keys, and `self.<col> =
        // nil` is fine in dynamic-typed targets — but strict-typed
        // targets (Rust) can't assign nil to a non-nullable column. By
        // surfacing the default at the IR level, all targets see the
        // same shape: `attrs[:col] || ""` for strings, `|| 0` for
        // ints/refs, etc. Ruby semantics survive unchanged
        // (`attrs[:col]` evaluates to the user-supplied value when
        // present and to the default otherwise — equivalent to the
        // pre-default lowering for present keys); strict targets get
        // the literal they need. The original id-specific path
        // (`|| 0` for id / `article_id`) was the precursor; this
        // generalizes the pattern to the whole column list.
        // …except where the schema says the column is NULLABLE. Rails'
        // unset value there is NULL, and the type's zero is a different
        // value with different behaviour: `""` in a nullable UNIQUE
        // column collides on the second row (lobsters'
        // `users.password_reset_token`), and `0` in a nullable fk makes
        // `where(merged_story_id: nil)` — `scope :unmerged` — match
        // nothing. Those columns keep the bare lookup; the slot they
        // assign into is `Ty::Union{[T, Nil]}` (`ty_of_column_slot`),
        // so strict targets have somewhere to put the nil.
        // …and where the SCHEMA names a default, that is the value
        // Rails gives an unset attribute — `Membership.new.involvement`
        // is `"mentions"`, not nil, because `t.string "involvement",
        // default: "mentions"` says so. A nullable column with a
        // default therefore also takes the `||` form: its unset value
        // is the default, and only the type-zero case (no default
        // declared) leaves it NULL.
        // A stored array column starts as an Array (`lower::array_columns`).
        let col_ty = if col.array_stored {
            Ty::Array { elem: ty_of_column(&col.col_type).into() }
        } else {
            ty_of_column(&col.col_type)
        };
        let column = ColumnSlot::classify(col, model);
        // A `default_scope { where(col: literal) }` column starts at the
        // scope's literal, as Rails' scope attributes seed `new` (given
        // attributes still win). A `nil` literal is the unset value.
        let scoped = scope.iter().find(|(c, _)| *c == col.name).map(|(_, l)| l);
        let schema_default = match scoped {
            Some(crate::expr::Literal::Nil) => None,
            Some(l) => Some(with_ty(
                Expr::new(Span::synthetic(), ExprNode::Lit { value: l.clone() }),
                ty_of_column(&col.col_type),
            )),
            // Not the column's default: `attribute :col, default:` replaces it for a new record (`Model::attribute_defaults`).
            // A temporal column's is a Time the raw slot can't take: the temporal branch below formats it instead.
            None => match model.attribute_defaults.get(&col.name).filter(|_| !ColumnSlot::classify(col, model).is_temporal()) {
                Some(default) if matches!(&*default.node, ExprNode::Lit { value: Literal::Nil }) => None,
                Some(default) => Some(with_ty(default.clone(), ty_of_column(&col.col_type))),
                None => column_default_literal(model, col),
            },
        };
        let has_default = schema_default.is_some();
        if has_default {
            defaulted.push(col.name.clone());
        }
        let nullable = matches!(super::ty_of_column_slot(col), Ty::Union { .. })
            && (schema_default.is_none() || matches!(scoped, Some(crate::expr::Literal::Nil)));
        let default = schema_default.clone().unwrap_or_else(|| default_literal_for_ty(&col_ty));
        // Defaults are stored database values, not assignments through
        // the enum type. In particular, a base constructor must not
        // dispatch its default through a child's different enum writer.
        // Only explicit input goes through the public writer.
        if crate::dialect::enum_reads_label(model, &col.name) {
            let slot_ty = super::ty_of_column_slot(col);
            let raw_default = if nullable { nil_lit() } else { default };
            stmts.push(with_ty(Expr::new(Span::synthetic(), ExprNode::Assign {
                target: LValue::Ivar { name: col_storage_name(col) },
                value: with_ty(raw_default, slot_ty.clone()),
            }), slot_ty));
            stmts.push(given_value_assign(col, &attrs, enum_writer_input(model, col, lookup.clone(), runtime_relation).unwrap_or_else(|| Expr::new(Span::synthetic(), ExprNode::Cast { value: lookup, target_ty: super::ty_of_column_slot(col) }))));
            continue;
        }
        // is_id_column reference retained as a feature flag for
        // future per-column override hooks; today every column flows
        // through the same default-lookup shape.
        let _ = is_id_column(&col.name);

        if model.enums.contains_key(&col.name) {
            let slot_ty = super::ty_of_column_slot(col);
            let default = if nullable { nil_lit() } else { default };
            let provided = bool_send(var_ref(attrs.clone()), "key?", lit_sym(col.name.clone()));
            let value = with_ty(Expr::new(Span::synthetic(), ExprNode::If {
                cond: provided,
                then_branch: enum_label_cast(model, col, lookup.clone()).unwrap_or_else(|| {
                    Expr::new(Span::synthetic(), ExprNode::Cast {
                        value: lookup, target_ty: slot_ty.clone(),
                    })
                }),
                else_branch: default,
            }), slot_ty.clone());
            // Flat ivar initialization survives strict constructor extraction
            // and cannot virtually dispatch a parent's default to a child writer.
            stmts.push(Expr::new(Span::synthetic(), ExprNode::Assign {
                target: LValue::Ivar { name: col_storage_name(col) }, value,
            }));
            // Only explicitly supplied values reach the public writer. Keep
            // its existing normalized-input dispatch, never validate defaults.
            stmts.push(given_value_assign(col, &attrs,
                with_ty(Expr::new(Span::synthetic(), ExprNode::Ivar {
                    name: col_storage_name(col),
                }), slot_ty)));
            continue;
        }

        // A coded `serialize` column: only a supplied value reaches its writer, which notes it assigned; one not
        // given keeps the NULL its reads and save answer with the declaration's `default:`.
        if column.is_coded() {
            // (the schema's default text, which the coder reads, where the declaration gives none)
            // (not a `default_scope` value: that is the attribute's value, which only the writer's dump stores)
            if !column.coded_default() && scoped.is_none() && let Some(text) = schema_default.clone().filter(|d| matches!(&*d.node, ExprNode::Lit { value: Literal::Str { .. } })) {
                let slot_ty = super::ty_of_column_slot(col);
                stmts.push(with_ty(Expr::new(Span::synthetic(), ExprNode::Assign {
                    target: LValue::Ivar { name: col_storage_name(col) },
                    value: with_ty(text, slot_ty.clone()),
                }), slot_ty));
            }
            // A `default_scope` value is the attribute's, so it goes through the writer (the coder's dump) when the
            // constructor is not given one, as Rails' scope attributes assign it.
            if let Some(seed) = schema_default.clone().filter(|_| scoped.is_some()) {
                let provided = bool_send(var_ref(attrs.clone()), "key?", lit_sym(col.name.clone()));
                let value = Expr::new(Span::synthetic(), ExprNode::If { cond: provided, then_branch: lookup.clone(), else_branch: seed });
                stmts.push(Expr::new(Span::synthetic(), ExprNode::Send {
                    recv: Some(self_ref()), method: col_storage_setter(col), args: vec![value], block: None, parenthesized: false,
                }));
                continue;
            }
            stmts.push(given_value_assign(col, &attrs, lookup.clone()));
            continue;
        }

        if column.is_temporal() {
            // The Ruby-family runtime calls the typed raw writer before
            // normalizing a supplied Date/Time below. Seed only its stored
            // default, so a native value never transiently enters String.
            // Strict constructors drop the guarded normalization and still
            // need their flat attrs lookup until they can express that route.
            let standard = if runtime_relation == super::RuntimeRelation::Present {
                let seed = if nullable { nil_lit() } else { default };
                // Keep the old fallback's shared frozen String: a bare
                // constructor must not allocate one String per timestamp.
                if matches!(&*seed.node, ExprNode::Lit { value: Literal::Str { .. } }) {
                    with_ty(Expr::new(Span::synthetic(), ExprNode::Send {
                        recv: Some(seed), method: Symbol::from("freeze"), args: vec![],
                        block: None, parenthesized: false,
                    }), Ty::Str)
                } else {
                    seed
                }
            } else if nullable {
                lookup.clone()
            } else {
                Expr::new(
                    Span::synthetic(),
                    ExprNode::BoolOp {
                        op: crate::expr::BoolOpKind::Or,
                        surface: crate::expr::BoolOpSurface::Symbol,
                        left: lookup.clone(),
                        right: default,
                    },
                )
            };
            stmts.push(Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: Some(self_ref()),
                    method: col_storage_setter(col),
                    args: vec![standard],
                    block: None,
                    parenthesized: false,
                },
            ));
            // Cast bridges the untyped attrs-hash value into the
            // intrinsic's Time parameter on strict targets (same seam
            // as `from_raw`'s adapter-row Cast); ruby-family emit
            // unwraps it to the inner value.
            let normalized = column.format_cast(lookup.clone()).expect("temporal format");
            let raw_assign = Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: Some(self_ref()),
                    method: col_storage_setter(col),
                    args: vec![normalized],
                    block: None,
                    parenthesized: false,
                },
            );
            // Not left to the guard below, which keeps the column's default over a nil `new` was given.
            if runtime_relation == super::RuntimeRelation::Present
                && schema_default.is_some()
                && matches!(super::ty_of_column_slot(col), Ty::Union { .. })
            {
                stmts.push(Expr::new(Span::synthetic(), ExprNode::If {
                    cond: bool_send(var_ref(attrs.clone()), "key?", lit_sym(col.name.clone())),
                    then_branch: Expr::new(Span::synthetic(), ExprNode::Send {
                        recv: Some(self_ref()),
                        method: col_storage_setter(col),
                        args: vec![nil_lit()],
                        block: None,
                        parenthesized: false,
                    }),
                    else_branch: nil_lit(),
                }));
            }
            stmts.push(guard_unless_nil(lookup, raw_assign));
        } else {
            // A has_json column: `new(settings: { … })` is Rails'
            // `settings=`, the per-key cast-and-merge — through the
            // seam, over the `|| <default>` a NOT NULL column keeps.
            let given = lookup.clone();
            // Seed raw serialized JSON defaults directly through the storage writer
            // instead of the public `<col>=` setter (which would JSON-encode the
            // serialized text a second time, turning `"[]"` into `"\"[]\""`), then
            // apply any explicitly supplied attribute so `false` and `nil` win.
            if column.is_json() && scoped.is_none() && schema_default.is_some() {
                stmts.push(Expr::new(Span::synthetic(), ExprNode::Send { recv: Some(self_ref()), method: json_storage_writer(col), args: vec![default], block: None, parenthesized: false }));
                stmts.push(given_value_assign(col, &attrs, given));
                continue;
            }
            if column.is_encrypted() {
                let slot_ty = super::ty_of_column_slot(col);
                stmts.push(with_ty(Expr::new(Span::synthetic(), ExprNode::Assign {
                    target: LValue::Ivar { name: col_storage_name(col) },
                    value: with_ty(nil_lit(), slot_ty.clone()),
                }), slot_ty.clone()));
                if let Some(seed) = schema_default.clone() {
                    let provided = bool_send(var_ref(attrs.clone()), "key?", lit_sym(col.name.clone()));
                    let value = with_ty(
                        Expr::new(Span::synthetic(), ExprNode::If {
                            cond: provided,
                            then_branch: Expr::new(Span::synthetic(), ExprNode::Cast {
                                value: given,
                                target_ty: slot_ty.clone(),
                            }),
                            else_branch: seed,
                        }),
                        slot_ty,
                    );
                    stmts.push(Expr::new(Span::synthetic(), ExprNode::Send {
                        recv: Some(self_ref()),
                        method: col_storage_setter(col),
                        args: vec![value],
                        block: None,
                        parenthesized: false,
                    }));
                } else {
                    stmts.push(given_value_assign(col, &attrs, Expr::new(Span::synthetic(), ExprNode::Cast {
                        value: given, target_ty: slot_ty,
                    })));
                }
                continue;
            }
            // Not a call with nil where a subclass, a prepended module or an alias may define the writer: Rails makes none.
            let may_reach_app_writer = !skips_defaults && col.nil_until_saved && !col.primary_key;
            // A `store` or `serialize` column's writer is called with nil still: it stores the text of an empty value.
            let json_app_writer = runtime_relation == super::RuntimeRelation::Present
                && nullable
                && column.is_json()
                && !column.is_store()
                && !column.is_serialized()
                && app_defines_writer(model, &col.name);
            // The default alone, by no writer: a subclass may have its own, which Rails does not call with one.
            // Not for a value the column's own writer makes of nil: a `store`'s empty one, `has_json`'s defaults.
            let made_by_writer = column.is_store() || column.is_serialized() || crate::lower::has_json::declares(model, &col.name);
            // The text of an empty value, which only the column's own writer makes: the app's takes what `new` was given.
            if in_turn
                && column.is_json()
                && (app_defines_writer(model, &col.name) || super::has_writer_elsewhere(&model.name, Some(&col.name)))
                && !crate::lower::has_json::declares(model, &col.name)
                && let Some(empty) = if nullable { column.json_dump(nil_lit()) } else { Some(default.clone()) }
            {
                let slot_ty = super::ty_of_column_slot(col);
                stmts.push(with_ty(Expr::new(Span::synthetic(), ExprNode::Assign {
                    target: LValue::Ivar { name: col_storage_name(col) },
                    value: with_ty(empty, slot_ty.clone()),
                }), slot_ty));
                continue;
            }
            if in_turn && !col.primary_key && !made_by_writer && (!column.is_json() || nullable) {
                let slot_ty = super::ty_of_column_slot(col);
                let default = match model.attribute_defaults.get(&col.name) {
                    _ if nullable => nil_lit(),
                    Some(computed) if !matches!(&*computed.node, ExprNode::Lit { .. }) => slot_cast(col, default),
                    _ => default,
                };
                // Rails casts these by the attribute's type, which normalizes; not the schema's.
                let default = if scoped.is_some() || model.attribute_defaults.contains_key(&col.name) {
                    crate::lower::normalizes::normalized_write(model, &col.name, default.clone()).unwrap_or(default)
                } else {
                    default
                };
                stmts.push(with_ty(Expr::new(Span::synthetic(), ExprNode::Assign {
                    target: LValue::Ivar { name: col_storage_name(col) },
                    value: with_ty(default, slot_ty.clone()),
                }), slot_ty));
                continue;
            }
            if json_app_writer || (!column.is_json() && (app_defines_writer(model, &col.name) || may_reach_app_writer)) {
                let slot_ty = super::ty_of_column_slot(col);
                let raw_default = if nullable { nil_lit() } else { default };
                stmts.push(with_ty(Expr::new(Span::synthetic(), ExprNode::Assign {
                    target: LValue::Ivar { name: col_storage_name(col) },
                    value: with_ty(raw_default, slot_ty.clone()),
                }), slot_ty));
                // Not cast here for another writer: a `numericality:` check reads what its writer was given.
                // A mounted uploader takes the file it is given, not its name.
                let value = if !model.mounted_uploaders.contains(&col.name) && !json_app_writer && (app_defines_writer(model, &col.name) || matches!(col_ty, Ty::Str)) { slot_cast(col, given) } else { given };
                stmts.push(given_value_assign(col, &attrs, value));
                continue;
            }
            let has_json_normalized = runtime_relation == super::RuntimeRelation::Present
                && crate::lower::has_json::declares(model, &col.name)
                && crate::lower::normalizes::normalizations(model).contains_key(&col.name);
            let json_assign = if has_json_normalized {
                None
            } else {
                crate::lower::has_json::column_assign(
                    model,
                    &col.name,
                    if nullable {
                        lookup.clone()
                    } else {
                        Expr::new(
                            Span::synthetic(),
                            ExprNode::BoolOp {
                                op: crate::expr::BoolOpKind::Or,
                                surface: crate::expr::BoolOpSurface::Symbol,
                                left: lookup.clone(),
                                right: default.clone(),
                            },
                        )
                    },
                    super::ty_of_column_slot(col),
                )
            };
            let json_assign_is_none = json_assign.is_none() && !has_json_normalized;
            let value = if let Some(assign) = json_assign {
                assign
            } else if column.is_json() || has_json_normalized {
                if nullable {
                    lookup
                } else {
                    Expr::new(
                        Span::synthetic(),
                        ExprNode::BoolOp {
                            op: crate::expr::BoolOpKind::Or,
                            surface: crate::expr::BoolOpSurface::Symbol,
                            left: lookup,
                            right: default,
                        },
                    )
                }
            } else if nullable {
                // A nullable string column casts as its non-nullable
                // sibling below does (Rails' String type), and the
                // Cast to a `String | nil` slot keeps nil nil. So does a
                // key nil until saved: a poly `attrs[:id]` left uncast
                // widens the key's slot (see the pinned branch below).
                if matches!(col_ty, Ty::Str) || (col.nil_until_saved && col.primary_key) {
                    slot_cast(col, lookup)
                } else {
                    lookup
                }
            } else {
                let defaulted = Expr::new(
                    Span::synthetic(),
                    ExprNode::BoolOp {
                        op: crate::expr::BoolOpKind::Or,
                        surface: crate::expr::BoolOpSurface::Symbol,
                        left: lookup,
                        right: default,
                    },
                );
                // `New(role: "administrator")` — the label reaches the
                // slot whole otherwise. Wrapped OUTSIDE the `||` so the
                // default still decides the absent case; the helper
                // passes an integer through untouched.
                let cast = enum_label_cast(model, col, defaulted.clone()).unwrap_or(defaulted);
                // The PRIMARY KEY is pinned to its column type here, and
                // it is the one column where that matters beyond this
                // model: `@id` lives on the shared `ActiveRecord::Base`,
                // so its slot is the UNION of every model's writes. A
                // poly reaching it widens the same field on all of them
                // at once, and spinel then drops the `@id: Integer`
                // pin on each ("ancestor holds it as poly") — every id
                // read becomes a boxed dispatch. `attrs` is an untyped
                // bag, so `attrs[:id]` is poly and `poly || 0` stays
                // poly; a per-model column like `creator_id` escapes
                // only because it has no ancestor to union through.
                //
                // A `Cast`, NOT a `.to_i` Send — the same seam the
                // temporal branch above uses to bridge this exact bag.
                // `.to_i` compiled on the ruby family and took
                // `rust_toolchain` from green to two E0599s: rust's
                // untyped value is `serde_json::Value`, which answers
                // no such method. Cast is what every target lowers.
                //
                // A STRING column casts too, the way Rails' String
                // type casts every assigned value (`999` is stored as
                // "999"). campfire's sidebar test writes
                // `create! client_message_id: 999`; without the cast
                // the Integer's payload landed in the String slot on
                // spinel and the next `strip` read it as a pointer —
                // a SEGV under `before_create`, no message at all.
                // The `[]=` writer beside this already casts; this is
                // the constructor catching up. Nullable stays nullable:
                // the Cast to a `String | nil` slot is nil-safe.
                if col.primary_key || matches!(col_ty, Ty::Str) {
                    slot_cast(col, cast)
                } else {
                    cast
                }
            };
            stmts.push(Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: Some(self_ref()),
                    method: col_storage_setter(col),
                    args: vec![value],
                    block: None,
                    parenthesized: false,
                },
            ));
            if overrides_default(model, col, has_default, cruby_target) && json_assign_is_none {
                let given_expr = if cruby_target
                    && !col.primary_key
                    && col.in_database.is_none()
                    && !matches!(col.col_type, crate::schema::ColumnType::Boolean)
                    // A String column's writer stores what it is given: `Tag.new(name: 999)` holds "999" on Rails.
                    && !matches!(col_ty, Ty::Str)
                {
                    given
                } else {
                    slot_cast(col, given)
                };
                stmts.push(given_value_assign(col, &attrs, given_expr));
            }
        }
    }
    if let Some(start) = computed_default.take() {
        only_where_not_given(&mut stmts, start);
    }
    if let Some(start) = run.take() {
        close_run(&mut stmts, start);
    }
    // After the columns' own statements, which may write one not given, and before what `in_turn` assigns.
    for col in late {
        let loaded = with_ty(bool_send(var_ref(attrs.clone()), "equal?", hydrate_attrs_const()), Ty::Bool);
        let given = with_ty(bool_send(var_ref(attrs.clone()), "key?", lit_sym(col.name.clone())), Ty::Bool);
        let or = |left: Expr, right: Expr| {
            with_ty(Expr::new(Span::synthetic(), ExprNode::BoolOp { op: BoolOpKind::Or, surface: BoolOpSurface::Symbol, left, right }), Ty::Bool)
        };
        // `new(room: nil)` gives the key too, which the statement for the association below skips.
        // Not an inherited polymorphic one, whose writer takes the flag down.
        let given = model.associations().chain(inherited.iter().filter(|assoc| !matches!(assoc, Association::BelongsTo { polymorphic: true, .. })))
            .filter(|assoc| belongs_to_writes(assoc, &col.name))
            .map(|assoc| with_ty(bool_send(var_ref(attrs.clone()), "key?", lit_sym(assoc.name().clone())), Ty::Bool))
            .fold(or(loaded, given), or);
        stmts.push(super::late_defaults::raise_flag(col, given));
    }
    // `hydrating = attrs.equal?(ActiveRecord::Base::HYDRATE_ATTRS)`, right
    // after `super`, for the blocks above: a built record takes every
    // default, a loaded one the row's values from its factory instead.
    if wrapped {
        let test = with_ty(bool_send(var_ref(attrs.clone()), "equal?", hydrate_attrs_const()), Ty::Bool);
        stmts.insert(
            1,
            Expr::new(
                Span::synthetic(),
                ExprNode::Assign { target: LValue::Var { id: VarId(0), name: hydrating.clone() }, value: test },
            ),
        );
    }

    // An association given as nil takes the key's default away; the statements below skip a nil.
    if runtime_relation == super::RuntimeRelation::Present && !in_turn {
        for (assoc, own) in model.associations().map(|a| (a, true)).chain(inherited.iter().map(|a| (a, false))) {
            let Association::BelongsTo { name, foreign_key, polymorphic, polymorphic_targets, .. } = assoc else { continue };
            let writer = Symbol::from(format!("{}=", name.as_str()));
            let written: Vec<&Column> = table.columns.iter().filter(|c| belongs_to_writes(assoc, &c.name)).collect();
            if (*polymorphic && (!own || polymorphic_targets.is_empty()))
                || super::associations::model_defines_instance_method(model, &writer)
                || !written.iter().any(|c| defaulted.contains(&c.name))
            {
                continue;
            }
            let given = |name: &Symbol| with_ty(bool_send(var_ref(attrs.clone()), "key?", lit_sym(name.clone())), Ty::Bool);
            let and = |left: Expr, right: Expr| {
                with_ty(Expr::new(Span::synthetic(), ExprNode::BoolOp { op: BoolOpKind::And, surface: BoolOpSurface::Symbol, left, right }), Ty::Bool)
            };
            let value = Expr::new(
                Span::synthetic(),
                ExprNode::Send { recv: Some(var_ref(attrs.clone())), method: Symbol::from("[]"), args: vec![lit_sym(name.clone())], block: None, parenthesized: false },
            );
            let as_nil = and(given(name), with_ty(no_arg_send(value, "nil?"), Ty::Bool));
            let cond = written.iter().fold(as_nil, |cond, c| and(cond, with_ty(no_arg_send(given(&c.name), "!"), Ty::Bool)));
            // One a class above declares by its key, as below: that class's writer does not know how this one stores it.
            let method = if own { writer } else { Symbol::from(format!("{}=", foreign_key.as_str())) };
            let clear = Expr::new(
                Span::synthetic(),
                ExprNode::Send { recv: Some(self_ref()), method, args: vec![nil_lit()], block: None, parenthesized: false },
            );
            stmts.push(Expr::new(Span::synthetic(), ExprNode::If { cond, then_branch: clear, else_branch: nil_lit() }));
        }
    }

    // Association-object keys: `Username.new(user: some_user)` — Rails
    // routes any attrs key through its public writer; the belongs_to
    // writer's whole body is "store the object's id in the fk", so
    // assign the fk column directly (`self.user_id = attrs[:user].id`)
    // — the writer-named Send form broke go, whose writer peephole
    // rewrites `self.user = …` to a field assignment no such field
    // backs. Cast bridges the untyped attrs value to the target class
    // for the `.id` read on strict targets. The fk column above
    // already defaulted (`attrs[:user_id] || 0`), so the object key
    // wins when provided; nil-guarded so a plain `new(user_id: 3)`
    // does nothing extra at runtime.
    //
    // POLYMORPHIC belongs_to goes through its public writer instead,
    // because the fk alone is half the pair: `<name>=` stores the id AND
    // the `<name>_type` string (a per-target `when` over the resolved
    // implementors, see `synth_polymorphic_writer`). Skipping the key
    // dropped it silently: lobsters' `ModActivity.create_for!` does
    // `create! item: item, …`, and every moderation, category and domain
    // change then failed `item_type` presence — 42 of its model specs.
    // Only where a writer exists (resolved implementors, or the model's
    // own `def`); an unresolved polymorphic has no writer to call.
    // Where `attrs` is empty (`in_turn`), what only reads it is left out from here on.
    for assoc in model.associations().filter(|_| !in_turn) {
        if let Association::BelongsTo { name, polymorphic: true, polymorphic_targets, .. } = assoc {
            let writer = Symbol::from(format!("{}=", name.as_str()));
            if !polymorphic_targets.is_empty()
                || super::associations::model_defines_instance_method(model, &writer)
            {
                let lookup = Expr::new(
                    Span::synthetic(),
                    ExprNode::Send {
                        recv: Some(var_ref(attrs.clone())),
                        method: Symbol::from("[]"),
                        args: vec![lit_sym(name.clone())],
                        block: None,
                        parenthesized: false,
                    },
                );
                stmts.push(assign_via_writer_unless_nil(writer, lookup));
            }
        }
    }
    let source = if in_turn { given.clone() } else { attrs.clone() };
    // A parent's, which `_assign_mass_attribute` does not know where the model has no writer of its own for it.
    let mut apart: Vec<(Symbol, Expr)> = Vec::new();
    // A polymorphic one, and one with a writer of the app's, through the writer that class has for it, as the model's own
    // above; a nil too, which takes the key and the type off. `by_app` is the latter, but not for a key which its own writer
    // converts: the association's stores the record's as it is.
    let by_app = |name: &Symbol, key: &Symbol| {
        in_turn
            && super::has_writer_elsewhere(&model.name, Some(name))
            && table.columns.iter().any(|c| c.name == *key && stores_as_given(owner, c, model))
    };
    for assoc in inherited {
        let Association::BelongsTo { name, foreign_key, polymorphic, polymorphic_targets, .. } = assoc else { continue };
        let writer = Symbol::from(format!("{}=", name.as_str()));
        let by_writer = if *polymorphic { !polymorphic_targets.is_empty() } else { by_app(name, foreign_key) };
        if !by_writer || (in_turn && super::associations::model_defines_instance_method(model, &writer)) {
            continue;
        }
        let value = Expr::new(
            Span::synthetic(),
            ExprNode::Send { recv: Some(var_ref(source.clone())), method: Symbol::from("[]"), args: vec![lit_sym(name.clone())], block: None, parenthesized: false },
        );
        let assign = Expr::new(
            Span::synthetic(),
            ExprNode::Send { recv: Some(self_ref()), method: writer, args: vec![value], block: None, parenthesized: false },
        );
        if in_turn {
            apart.push((name.clone(), assign));
        } else {
            let given = with_ty(bool_send(var_ref(source.clone()), "key?", lit_sym(name.clone())), Ty::Bool);
            stmts.push(Expr::new(Span::synthetic(), ExprNode::If { cond: given, then_branch: assign, else_branch: nil_lit() }));
        }
    }
    for assoc in model.associations().filter(|_| !in_turn).chain(inherited.iter()) {
        if let Association::BelongsTo { name, target, foreign_key, polymorphic: false, .. } = assoc
        {
            let lookup = Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: Some(var_ref(source.clone())),
                    method: Symbol::from("[]"),
                    args: vec![lit_sym(name.clone())],
                    block: None,
                    parenthesized: false,
                },
            );
            let target_obj = Expr::new(
                Span::synthetic(),
                ExprNode::Cast {
                    value: lookup.clone(),
                    target_ty: Ty::Class { id: target.clone(), args: vec![].into() },
                },
            );
            let id_read = with_ty(
                Expr::new(
                    Span::synthetic(),
                    ExprNode::Send {
                        recv: Some(target_obj),
                        method: Symbol::from("id"),
                        args: vec![],
                        block: None,
                        parenthesized: false,
                    },
                ),
                Ty::Int,
            );
            let fk_assign = Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: Some(self_ref()),
                    method: Symbol::from(format!("{}=", foreign_key.as_str())),
                    args: vec![id_read],
                    block: None,
                    parenthesized: false,
                },
            );
            if !in_turn {
                stmts.push(guard_unless_nil(lookup, fk_assign));
            } else if !by_app(name, foreign_key) && !super::associations::model_defines_instance_method(model, &Symbol::from(format!("{}=", name.as_str()))) {
                // Rails takes the association off for a nil. Not through a writer of the app's for a key that may not be nil:
                // Rails does not call it, and it may not take a nil.
                let takes_nil = !(app_defines_writer(model, foreign_key) || super::has_writer_elsewhere(&model.name, Some(foreign_key)))
                    || table.columns.iter().any(|c| c.name == *foreign_key && matches!(super::ty_of_column_slot(c), Ty::Union { .. }));
                let cleared = Expr::new(
                    Span::synthetic(),
                    ExprNode::Send {
                        recv: Some(self_ref()),
                        method: Symbol::from(format!("{}=", foreign_key.as_str())),
                        args: vec![nil_lit()],
                        block: None,
                        parenthesized: false,
                    },
                );
                let is_nil = with_ty(no_arg_send(lookup, "nil?"), Ty::Bool);
                let cond = with_ty(no_arg_send(is_nil, "!"), Ty::Bool);
                let else_branch = if takes_nil { cleared } else { nil_lit() };
                apart.push((name.clone(), Expr::new(Span::synthetic(), ExprNode::If { cond, then_branch: fk_assign, else_branch })));
            }
        }
    }

    let belongs_to: Vec<&Association> = model.associations().chain(inherited.iter()).collect();
    // Only where the runtime Relation ships: `scope_attributes` lives there.
    if let (Some(crate::lower::default_scope::DefaultScope::Dynamic(scope)), super::RuntimeRelation::Present) =
        (crate::lower::default_scope::default_scope(model), runtime_relation)
    {
        stmts.push(seed_dynamic_scope(owner, table, model, &scope.columns, &attrs, &belongs_to));
    }

    // A scope whose columns are not known here seeds whichever its relation
    // holds an equality value for. A row being loaded takes none, and does
    // not build the scope to ask (`loads_without_its_scope`): it is the
    // scope that is being read.
    if let (Some(crate::lower::default_scope::DefaultScope::Relation(_)), super::RuntimeRelation::Present) =
        (crate::lower::default_scope::default_scope(model), runtime_relation)
    {
        let columns: Vec<Symbol> = table.columns.iter().map(|c| c.name.clone()).collect();
        let loading = bool_send(var_ref(attrs.clone()), "equal?", hydrate_attrs_const());
        stmts.push(Expr::new(
            Span::synthetic(),
            ExprNode::If { cond: loading, then_branch: nil_lit(), else_branch: seed_dynamic_scope(owner, table, model, &columns, &attrs, &belongs_to) },
        ));
    }

    // has_secure_password virtual attrs: `User.new(password: "...",
    // password_confirmation: "...")` is the factory/signup shape —
    // Rails routes them through the macro's plaintext writers (where
    // digest computation lives), and `<attr>_challenge` — the current
    // password a profile form asks for — through its accessor, which
    // the model's validation reads. A supplied nil also reaches the
    // writer; only an omitted key is skipped. The digest COLUMN was
    // already covered by the column loop above.
    if let Some(attr) = crate::lower::secure_password::secure_password_attr(&model.body).filter(|_| !in_turn) {
        for key in [
            attr.as_str().to_string(),
            format!("{}_confirmation", attr.as_str()),
            format!("{}_challenge", attr.as_str()),
        ] {
            let lookup = Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: Some(var_ref(attrs.clone())),
                    method: Symbol::from("[]"),
                    args: vec![lit_sym(Symbol::from(key.clone()))],
                    block: None,
                    parenthesized: false,
                },
            );
            let assign = Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: Some(self_ref()),
                    method: Symbol::from(format!("{key}=")),
                    args: vec![lookup],
                    block: None,
                    parenthesized: false,
                },
            );
            stmts.push(Expr::new(
                Span::synthetic(),
                ExprNode::If {
                    cond: bool_send(var_ref(attrs.clone()), "key?", lit_sym(Symbol::from(key))),
                    then_branch: assign,
                    else_branch: nil_lit(),
                },
            ));
        }
    }

    // `has_rich_text` virtual attrs: `Message.create!(body: "<div>hi
    // </div>")` is the canonical Rails spelling and the one a
    // controller reaches through, but `body` is not a column on THIS
    // table — the markup lives in `action_text_rich_texts` — so the
    // column loop above never saw it and mass assignment dropped it
    // silently. campfire posts a message that way and the message
    // persisted with no content at all.
    //
    // Routed through the synthesized `<attr>=` writer (which builds the
    // rich-text record and stages it for the after-save), exactly as
    // the secure-password block above routes through its plaintext
    // writers. `Cast` to `Str` bridges the untyped attrs value for the
    // strict targets, whose writer signature takes a String.
    for (_span, attr) in crate::lower::rich_text::rich_text_attrs(model)
        .into_iter()
        .chain(crate::lower::plain_text_attr::plain_text_attrs(model))
        .filter(|_| !in_turn)
    {
        let lookup = Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(var_ref(attrs.clone())),
                method: Symbol::from("[]"),
                args: vec![lit_sym(attr.clone())],
                block: None,
                parenthesized: false,
            },
        );
        let value = Expr::new(
            Span::synthetic(),
            ExprNode::Cast { value: lookup.clone(), target_ty: Ty::Str },
        );
        let assign = Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(self_ref()),
                method: Symbol::from(format!("{}=", attr.as_str())),
                args: vec![value],
                block: None,
                parenthesized: false,
            },
        );
        stmts.push(guard_unless_nil(lookup, assign));
    }

    // `has_one_attached` attrs — `Message.create_with_attachment!
    // (attachment: file)` — through the synthesized `<attr>=` writer,
    // which stages the attachable for the after-save. UNCAST: the
    // writer takes `untyped` (an uploaded file, a blob, a signed id),
    // and it is the runtime's `Blob.from_attachable` that narrows.
    for (_span, attr) in crate::lower::attached::attached_attrs(model).into_iter().filter(|_| !in_turn) {
        let lookup = Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(var_ref(attrs.clone())),
                method: Symbol::from("[]"),
                args: vec![lit_sym(attr.clone())],
                block: None,
                parenthesized: false,
            },
        );
        let assign = Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(self_ref()),
                method: Symbol::from(format!("{}=", attr.as_str())),
                args: vec![lookup.clone()],
                block: None,
                parenthesized: false,
            },
        );
        stmts.push(guard_unless_nil(lookup, assign));
    }

    // has_many / has_one eager-load cache fields (issue #27): initialize
    // each `@<assoc>_cache` + `@<assoc>_loaded = false` so the
    // cache-aware reader's `@cache` reads are assigned on every
    // initialize path (Crystal). has_many gets `[] of <Target>`;
    // has_one gets `nil` (single record or absent). Harmless on dynamic
    // targets. Names from `associations::{cache_ivar,loaded_ivar}`.
    for assoc in model.associations() {
        // belongs_to's `<name>_loaded?` (`push_singular_loaded_reader`)
        // reads the flag the ruby family's load-once reader sets. The
        // strict targets' reader queries every time and never sets it,
        // so it has to exist there as `false` or the read names a field
        // the class never declared (TS `article_loaded`, Go
        // `ArticleLoaded`). On those targets `loaded?` stays false.
        if let Association::BelongsTo { name, polymorphic: false, .. } = assoc {
            stmts.push(Expr::new(
                Span::synthetic(),
                ExprNode::Assign {
                    target: LValue::Ivar { name: super::associations::loaded_ivar(name) },
                    value: with_ty(
                        Expr::new(
                            Span::synthetic(),
                            ExprNode::Lit { value: Literal::Bool { value: false } },
                        ),
                        Ty::Bool,
                    ),
                },
            ));
            continue;
        }
        if let Association::HasOne { name, .. } = assoc {
            stmts.push(Expr::new(
                Span::synthetic(),
                ExprNode::Assign {
                    target: LValue::Ivar { name: super::associations::cache_ivar(name) },
                    value: with_ty(nil_lit(), Ty::Nil),
                },
            ));
            stmts.push(Expr::new(
                Span::synthetic(),
                ExprNode::Assign {
                    target: LValue::Ivar { name: super::associations::loaded_ivar(name) },
                    value: with_ty(
                        Expr::new(
                            Span::synthetic(),
                            ExprNode::Lit { value: Literal::Bool { value: false } },
                        ),
                        Ty::Bool,
                    ),
                },
            ));
            continue;
        }
        if let Association::HasMany { name, target, .. } = assoc {
            // `has_many :through` collection writers stage into the
            // cache and flag the join rows stale — init the flag on
            // every construction path (mirrors cache/loaded below).
            // The flag exists only when `through_joins` already decided
            // a writer. This block does not resolve the join again.
            if through_joins.writer(name) && !super::associations::keeps_rows(model, name) {
                let false_lit = with_ty(
                    Expr::new(
                        Span::synthetic(),
                        ExprNode::Lit { value: Literal::Bool { value: false } },
                    ),
                    Ty::Bool,
                );
                stmts.push(Expr::new(
                    Span::synthetic(),
                    ExprNode::Assign {
                        target: LValue::Ivar {
                            name: Symbol::from(format!("{}_stale", name.as_str())),
                        },
                        value: false_lit,
                    },
                ));
            }
            let elem = Ty::Class { id: target.clone(), args: vec![].into() };
            let empty = with_ty(
                Expr::new(
                    Span::synthetic(),
                    ExprNode::Array { elements: vec![], style: ArrayStyle::Brackets },
                ),
                Ty::Array { elem: std::sync::Arc::new(elem) },
            );
            stmts.push(Expr::new(
                Span::synthetic(),
                ExprNode::Assign {
                    target: LValue::Ivar { name: Symbol::from(format!("{}_cache", name.as_str())) },
                    value: empty,
                },
            ));
            let false_lit = {
                let mut e = Expr::new(
                    Span::synthetic(),
                    ExprNode::Lit { value: Literal::Bool { value: false } },
                );
                e.ty = Some(Ty::Bool);
                e
            };
            stmts.push(Expr::new(
                Span::synthetic(),
                ExprNode::Assign {
                    target: LValue::Ivar { name: Symbol::from(format!("{}_loaded", name.as_str())) },
                    value: false_lit,
                },
            ));
        }
    }

    // The other virtual writers `update` routes through (`attr_accessor` /
    // `attr_writer`, `typed_store`, the Attributes API, a hand-written
    // `def <field>=`): `Member.new(nickname: "n")` assigns `nickname` in
    // Rails (`assign_attributes` sends each key's writer). The constructor
    // covered only the columns and the keys above, so a virtual given to
    // `new`/`create` was dropped. The same nil guard `update` uses; the
    // keys the blocks above route (belongs_to, password, rich text,
    // attachments) are skipped here.
    {
        let handled: std::collections::BTreeSet<Symbol> = model
            .associations()
            .into_iter()
            .filter_map(|a| match a {
                crate::dialect::Association::BelongsTo { name, .. } => Some(name.clone()),
                _ => None,
            })
            .chain(crate::lower::rich_text::rich_text_attrs(model).into_iter().map(|(_s, a)| a))
            .chain(crate::lower::plain_text_attr::plain_text_attrs(model).into_iter().map(|(_s, a)| a))
            .chain(crate::lower::attached::attached_attrs(model).into_iter().map(|(_s, a)| a))
            .chain(crate::lower::secure_password::secure_password_attr(&model.body).into_iter().flat_map(|attr| {
                [
                    Symbol::from(format!("{}_confirmation", attr.as_str())),
                    Symbol::from(format!("{}_challenge", attr.as_str())),
                    attr,
                ]
            }))
            .collect();
        for field in virtual_writer_fields(model, table).into_iter().filter(|_| !in_turn) {
            // Not a has_many with a writer: it is assigned below, once, after the association state is set up.
            if handled.contains(&field) || associations_assigned_by_writer(model, through_joins, runtime_relation).contains(&field) {
                continue;
            }
            let lookup = Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: Some(var_ref(attrs.clone())),
                    method: Symbol::from("[]"),
                    args: vec![lit_sym(field.clone())],
                    block: None,
                    parenthesized: false,
                },
            );
            let assign = Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: Some(self_ref()),
                    method: Symbol::from(format!("{}=", field.as_str())),
                    args: vec![lookup],
                    block: None,
                    parenthesized: false,
                },
            );
            // `attrs.key?`, not the nil guard: Rails' `new(x: nil)`
            // calls `x=(nil)`, and an omitted key calls nothing.
            let cond = Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: Some(var_ref(attrs.clone())),
                    method: Symbol::from("key?"),
                    args: vec![lit_sym(field.clone())],
                    block: None,
                    parenthesized: true,
                },
            );
            stmts.push(Expr::new(
                Span::synthetic(),
                ExprNode::If { cond, then_branch: assign, else_branch: nil_lit() },
            ));
        }
    }

    // `after_initialize` tail — Rails fires the hook after construction
    // (and after find; the hydration factories append their own call,
    // after the columns are set). Runs LAST so the hook observes the
    // assigned attrs (Token's generator checks
    // `attributes.include?(:token)`). Skipped when a factory constructs
    // with `HYDRATE_ATTRS` (see `hydrate_attrs_const`): that record is
    // an empty shell until its columns land, and the factory fires the
    // hook itself once they have.
    let mut assoc_writes: Vec<Expr> = Vec::new();
    // A has_many's or has_one's writer, as Rails' `new(tags: [...])` assigns through it: a through association's collection writer,
    // or one the model has, after the association state is set up and before `after_initialize`. Not skipped as an unknown key: the records were dropped silently (lobsters' /cabinet builds
    // `Story.new(tags: [Tag.last])` and rendered no tag).
    let assigned = associations_assigned_by_writer(model, through_joins, runtime_relation);
    for assoc in model.associations() {
        let (name, target, many) = match assoc {
            Association::HasMany { name, target, .. } => (name, target, true),
            Association::HasOne { name, target, .. } => (name, target, false),
            _ => continue,
        };
        let writer = Symbol::from(format!("{}=", name.as_str()));
        if !assigned.contains(name) {
            continue;
        }
        let lookup = Expr::new(
            Span::synthetic(),
            ExprNode::Send { recv: Some(var_ref(source.clone())), method: Symbol::from("[]"), args: vec![lit_sym(name.clone())], block: None, parenthesized: false },
        );
        let records = Expr::new(
            Span::synthetic(),
            ExprNode::Cast {
                value: lookup,
                target_ty: {
                    let record = Ty::Class { id: target.clone(), args: vec![].into() };
                    if many { Ty::Array { elem: std::sync::Arc::new(record) } } else { record }
                },
            },
        );
        let assign = Expr::new(
            Span::synthetic(),
            ExprNode::Send { recv: Some(self_ref()), method: writer, args: vec![records], block: None, parenthesized: false },
        );
        // Not `attrs.key?`: a controller's typed params object (campfire's `RoomParams`) answers `[]` but not `key?`.
        let present = Expr::new(
            Span::synthetic(),
            ExprNode::Send { recv: Some(var_ref(source.clone())), method: Symbol::from("[]"), args: vec![lit_sym(name.clone())], block: None, parenthesized: false },
        );
        // Rails assigns a nil has_one too, which leaves the association loaded.
        assoc_writes.push(if many {
            guard_unless_nil(present, assign)
        } else {
            let given = bool_send(var_ref(source.clone()), "key?", lit_sym(name.clone()));
            Expr::new(Span::synthetic(), ExprNode::If { cond: given, then_branch: assign, else_branch: nil_lit() })
        });
    }

    if in_turn {
        let unless_loading = |body: Expr| {
            let loading = with_ty(bool_send(var_ref(attrs.clone()), "equal?", hydrate_attrs_const()), Ty::Bool);
            let cond = with_ty(no_arg_send(loading, "!"), Ty::Bool);
            Expr::new(Span::synthetic(), ExprNode::If { cond, then_branch: body, else_branch: nil_lit() })
        };
        // Not here: these are assigned below, once.
        apart.extend(assigned.iter().map(|name| (name.clone(), nil_lit())));
        let set = |name: &Symbol, value: Expr| Expr::new(Span::synthetic(), ExprNode::Assign { target: LValue::Var { id: VarId(0), name: name.clone() }, value });
        let empty = Expr::new(
            Span::synthetic(),
            ExprNode::Const { path: vec![Symbol::from("ActiveRecord"), Symbol::from("Base"), Symbol::from("EMPTY_ATTRS")] },
        );
        stmts.splice(1..1, [set(&given, var_ref(attrs.clone())), unless_loading(set(&attrs, empty))]);
        // Computed for a writer that may read it before it is assigned, as Rails computes it at that read, and before one
        // that may assign it: computed later, it would take the place of what that one assigned.
        let mut before = Vec::new();
        for (name, default) in late_defaults {
            let late = Symbol::from(format!("__rh_late_{}", name.as_str()));
            let set_late = |value: Expr| set(&late, with_ty(value, Ty::Bool));
            stmts.push(set_late(bool_send(var_ref(given.clone()), "key?", lit_sym(name.clone()))));
            // Not before a name whose writer has nothing to do with the attribute. Another may be a subclass's.
            let plain = table.columns.iter().map(|c| c.name.clone())
                .chain(virtual_writer_fields(model, table))
                .filter(|field| *field == name || !own_writer_may_use(model, field, &name))
                .map(lit_sym)
                .collect();
            let plain = Expr::new(Span::synthetic(), ExprNode::Array { elements: plain, style: Default::default() });
            let key = Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name: Symbol::from("__rh_name") });
            let by_a_writer = with_ty(no_arg_send(with_ty(bool_send(plain, "include?", key), Ty::Bool), "!"), Ty::Bool);
            let cond = with_ty(Expr::new(Span::synthetic(), ExprNode::BoolOp {
                op: BoolOpKind::And,
                surface: BoolOpSurface::Symbol,
                left: with_ty(var_ref(late.clone()), Ty::Bool),
                right: by_a_writer,
            }), Ty::Bool);
            let mut body = vec![set_late(crate::lower::typing::lit_bool(false))];
            body.extend(default);
            before.push(Expr::new(Span::synthetic(), ExprNode::If { cond, then_branch: seq(body), else_branch: nil_lit() }));
            let value = Expr::new(Span::synthetic(), ExprNode::Send { recv: Some(var_ref(given.clone())), method: Symbol::from("[]"), args: vec![lit_sym(name.clone())], block: None, parenthesized: false });
            let text = with_ty(Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Str { value: name.as_str().to_string() } }), Ty::Str);
            let assign = Expr::new(Span::synthetic(), ExprNode::Send { recv: Some(self_ref()), method: Symbol::from("_assign_mass_attribute"), args: vec![text, value], block: None, parenthesized: true });
            apart.push((name, seq(vec![set_late(crate::lower::typing::lit_bool(false)), assign])));
        }
        stmts.push(unless_loading(assign_given_in_turn(&given, before, apart)));
    }
    stmts.extend(assoc_writes);
    let defers = model_declares_after_initialize(model);
    if runtime_relation == super::RuntimeRelation::Present && !in_turn {
        stmts.push(assign_unlisted_attributes(&stmts, &attrs));
    }
    if defers {
        let hook = Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: None,
                method: Symbol::from("after_initialize"),
                args: vec![],
                block: None,
                parenthesized: false,
            },
        );
        let hydrating = bool_send(var_ref(Symbol::from("attrs")), "equal?", hydrate_attrs_const());
        // Not run here for a creation block: Rails yields the record to it before its initialization callbacks, and the
        // block cannot be passed to `new` on every target, so `lower::first_or_create` runs it and then the hook.
        let deferred = var_ref(Symbol::from(DEFER_INITIALIZE_CALLBACKS));
        let cond = Expr::new(
            Span::synthetic(),
            ExprNode::BoolOp {
                op: crate::expr::BoolOpKind::Or,
                surface: crate::expr::BoolOpSurface::Symbol,
                left: hydrating,
                right: with_ty(deferred, Ty::Bool),
            },
        );
        stmts.push(Expr::new(
            Span::synthetic(),
            ExprNode::If {
                cond: with_ty(no_arg_send(with_ty(cond, Ty::Bool), "!"), Ty::Bool),
                then_branch: hook,
                else_branch: Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil }),
            },
        ));
    }

    // Spinel-blog's `def initialize(attrs = {})` — empty hash default
    // lets `Article.new` (no args) succeed, which the controller's
    // `new_action` relies on AND the synthesized `from_params` /
    // `from_row` factories rely on. Mark the signature param as
    // Optional so per-target emitters (TS specifically) emit
    // `attrs?: ...` and zero-arg `new Article()` from the factories
    // type-checks.
    let attrs_default = Expr::new(
        Span::synthetic(),
        ExprNode::Hash { entries: Vec::new(), kwargs: false },
    );
    let attrs_ty = Ty::Hash { key: std::sync::Arc::new(Ty::Sym), value: std::sync::Arc::new(Ty::Untyped) };
    let mut sig_params = vec![crate::ty::Param {
        name: attrs.clone(), ty: attrs_ty.into(), kind: crate::ty::ParamKind::Optional,
    }];
    let mut params = vec![Param::with_default(attrs.clone(), attrs_default)];
    if defers {
        let name = Symbol::from(DEFER_INITIALIZE_CALLBACKS);
        sig_params.push(crate::ty::Param { name: name.clone(), ty: Ty::Bool.into(), kind: crate::ty::ParamKind::Optional });
        params.push(Param::with_default(name, Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Bool { value: false } })));
    }
    let signature = Ty::Fn(Box::new(FnTy {
        params: sig_params.into(),
        block: None,
        ret: std::sync::Arc::new(Ty::Nil),
        effects: EffectSet::default(),
    }));
    MethodDef {
        visibility: crate::dialect::MethodVisibility::Private,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name: Symbol::from("initialize"),
        receiver: MethodReceiver::Instance,
        params,
        body: seq(stmts),
        signature: Some(signature),
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
            mutates_self: false,
            block_param: None,
    }
}

fn synth_attributes(owner: &ClassId, table: &Table, model: &Model, runtime_relation: super::RuntimeRelation) -> MethodDef {
    // Keys are the PUBLIC column names as STRINGS, which is what Rails'
    // `record.attributes` answers — unambiguously, in every version.
    // Symbols here made the Rails idiom silently empty:
    // `attributes.slice("endpoint", …)` (campfire's
    // `users/push_subscriptions_controller_test`) sliced a Symbol-keyed
    // hash with String keys and got `{}`, and `assert_equal` said only
    // that it failed.
    //
    // The `[]` / `[]=` indexers stay monomorphic on Symbol: those are a
    // different API, deliberately narrowed
    // ([[feedback_monomorphize_polymorphic_apis]]), and a String call
    // site coerces at the lowering.
    //
    // Values normally read the storage ivar (`@col_raw` for temporal
    // columns). JSON/JSONB reads through its decode boundary because Rails'
    // public `attributes` hash contains the decoded value.
    let entries: Vec<(Expr, Expr)> = table
        .columns
        .iter()
        .map(|c| {
            let col_ty = super::ty_of_column_slot(c);
            let value = enum_label_read(model, c).unwrap_or_else(|| {
                let slot = ColumnSlot::classify(c, model);
                slot.attributes_read().unwrap_or_else(|| col_ivar(c, col_ty))
            });
            (super::lit_str(c.name.as_str().to_string()), value)
        })
        .chain(attribute_api_reads(model, table, runtime_relation, true))
        .collect();

    // Hash<Str, ?> — value type is a union of column types; collapsing to
    // Untyped is the conservative approximation. Refining to a Record
    // (row-polymorphic) is a follow-up if downstream wants per-key types.
    let hash_ty = Ty::Hash { key: std::sync::Arc::new(Ty::Str), value: std::sync::Arc::new(Ty::Untyped) };
    let hash = with_ty(
        Expr::new(
            Span::synthetic(),
            ExprNode::Hash { entries, kwargs: false },
        ),
        hash_ty.clone(),
    );
    // A change made in place on a JSON column's held value is in the hash Dirty diffs, as Rails' `changed_in_place?` finds it.
    let body = if settled_columns(table, model, runtime_relation).is_empty() {
        hash
    } else {
        let settle = with_ty(
            Expr::new(
                Span::synthetic(),
                ExprNode::Send { recv: None, method: Symbol::from("_settle_held_columns"), args: Vec::new(), block: None, parenthesized: false },
            ),
            Ty::Nil,
        );
        with_ty(seq(vec![settle, hash]), hash_ty.clone())
    };

    MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name: Symbol::from("attributes"),
        receiver: MethodReceiver::Instance,
        params: Vec::new(),
        body,
        signature: Some(fn_sig(vec![], hash_ty)),
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
            mutates_self: false,
            block_param: None,
    }
}

/// On Ruby-family models with `encrypts`, override `_attributes_snapshot` so
/// Dirty baseline capture during hydration rescues `ActiveRecord::Encryption::Errors::Base`
/// and falls back to the stored ciphertext instead of crashing SQL loading before
/// the caller ever reads the encrypted attribute.
fn synth_attributes_snapshot(
    owner: &ClassId,
    table: &Table,
    model: &Model,
    runtime_relation: super::RuntimeRelation,
) -> Option<MethodDef> {
    if runtime_relation != super::RuntimeRelation::Present {
        return None;
    }
    let encrypted = crate::lower::encrypts::encrypted_columns(model);
    if encrypted.is_empty() {
        return None;
    }
    let enc_error = Expr::new(
        Span::synthetic(),
        ExprNode::Const {
            path: vec![
                Symbol::from("ActiveRecord"),
                Symbol::from("Encryption"),
                Symbol::from("Errors"),
                Symbol::from("Base"),
            ],
        },
    );
    let dup_if_array = |value: Expr| -> Expr {
        // Match `ActiveRecord::Base#_attributes_snapshot`: dup every Array value
        // (schema arrays, JSON/serialized columns, and attribute API values) so
        // in-place array mutations still register as dirty changes.
        let v_sym = Symbol::from("__rh_snap_v");
        let v_read = Expr::new(
            Span::synthetic(),
            ExprNode::Var { id: crate::ident::VarId(0), name: v_sym.clone() },
        );
        let is_arr = Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(v_read.clone()),
                method: Symbol::from("is_a?"),
                args: vec![Expr::new(
                    Span::synthetic(),
                    ExprNode::Const { path: vec![Symbol::from("Array")] },
                )],
                block: None,
                parenthesized: true,
            },
        );
        let duped = Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(v_read.clone()),
                method: Symbol::from("dup"),
                args: Vec::new(),
                block: None,
                parenthesized: false,
            },
        );
        Expr::new(
            Span::synthetic(),
            ExprNode::Let {
                id: crate::ident::VarId(0),
                name: v_sym,
                value,
                body: Expr::new(
                    Span::synthetic(),
                    ExprNode::If { cond: is_arr, then_branch: duped, else_branch: v_read },
                ),
            },
        )
    };
    let entries: Vec<(Expr, Expr)> = table
        .columns
        .iter()
        .map(|c| {
            let col_ty = super::ty_of_column_slot(c);
            let raw = col_ivar(c, col_ty.clone());
            let mut value = enum_label_read(model, c).unwrap_or_else(|| {
                let slot = ColumnSlot::classify(c, model);
                slot.attributes_read().unwrap_or_else(|| raw.clone())
            });
            if encrypted.contains(&c.name) {
                value = Expr::new(
                    Span::synthetic(),
                    ExprNode::BeginRescue {
                        body: value,
                        rescues: vec![crate::expr::RescueClause {
                            classes: vec![enc_error.clone()],
                            binding: None,
                            body: raw,
                        }],
                        else_branch: None,
                        ensure: None,
                        implicit: false,
                    },
                );
            }
            (super::lit_str(c.name.as_str().to_string()), dup_if_array(value))
        })
        .chain(
            attribute_api_reads(model, table, runtime_relation, true)
                .into_iter()
                .map(|(k, v)| (k, dup_if_array(v))),
        )
        .collect();

    let hash_ty = Ty::Hash { key: std::sync::Arc::new(Ty::Str), value: std::sync::Arc::new(Ty::Untyped) };
    let hash = with_ty(
        Expr::new(Span::synthetic(), ExprNode::Hash { entries, kwargs: false }),
        hash_ty.clone(),
    );
    let body = if settled_columns(table, model, runtime_relation).is_empty() {
        hash
    } else {
        let settle = with_ty(
            Expr::new(
                Span::synthetic(),
                ExprNode::Send { recv: None, method: Symbol::from("_settle_held_columns"), args: Vec::new(), block: None, parenthesized: false },
            ),
            Ty::Nil,
        );
        with_ty(seq(vec![settle, hash]), hash_ty.clone())
    };
    Some(MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name: Symbol::from("_attributes_snapshot"),
        receiver: MethodReceiver::Instance,
        params: Vec::new(),
        body,
        signature: Some(fn_sig(vec![], hash_ty)),
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: false,
        block_param: None,
    })
}

fn settled_columns(table: &Table, model: &Model, runtime_relation: super::RuntimeRelation) -> Vec<Expr> {
    let mut stmts = super::late_defaults::settle(model, table, runtime_relation);
    stmts.extend(table.columns.iter().filter_map(|c| ColumnSlot::classify(c, model).json_settle()));
    stmts.extend(crate::lower::typed_store::settle_statements(model));
    stmts
}

/// `def <name>; <stmts>; nil; end` over the columns whose decoded value a record holds. `None` without one.
fn synth_held_columns(owner: &ClassId, name: &str, mut stmts: Vec<Expr>) -> Option<MethodDef> {
    if stmts.is_empty() {
        return None;
    }
    stmts.push(with_ty(Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil }), Ty::Nil));
    Some(MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name: Symbol::from(name),
        receiver: MethodReceiver::Instance,
        params: Vec::new(),
        body: with_ty(seq(stmts), Ty::Nil),
        signature: Some(fn_sig(vec![], Ty::Nil)),
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: false,
        block_param: None,
    })
}

/// `def _with_defaults; _take_late_defaults; self; end` (`lower::association_built`).
fn synth_with_defaults(owner: &ClassId) -> MethodDef {
    let take = Expr::new(
        Span::synthetic(),
        ExprNode::Send { recv: None, method: Symbol::from("_take_late_defaults"), args: Vec::new(), block: None, parenthesized: false },
    );
    let own = Ty::Class { id: owner.clone(), args: vec![].into() };
    let mut method = synth_held_columns(owner, crate::lower::association_built::WITH_DEFAULTS, vec![with_ty(take, Ty::Nil)]).expect("a statement");
    method.body = match *method.body.node {
        ExprNode::Seq { mut exprs } => {
            exprs.pop();
            exprs.push(with_ty(Expr::new(Span::synthetic(), ExprNode::SelfRef), own.clone()));
            with_ty(seq(exprs), own.clone())
        }
        _ => unreachable!("two statements"),
    };
    method.signature = Some(fn_sig(vec![], own));
    method
}

// Not `attributes`: Rails serializes every attribute, `id` among them, through its reader (a Time, an enum's label), not the stored value.
fn synth_serializable_hash(owner: &ClassId, table: &Table, model: &Model, runtime_relation: super::RuntimeRelation) -> MethodDef {
    let unserialized = crate::ingest::lockbox::unserialized(model);
    let entries: Vec<(Expr, Expr)> = table
        .columns
        .iter()
        .filter(|c| !unserialized.contains(&c.name))
        .map(|c| {
            let read = Expr::new(
                Span::synthetic(),
                ExprNode::Send { recv: None, method: c.name.clone(), args: Vec::new(), block: None, parenthesized: false },
            );
            (super::lit_str(c.name.as_str().to_string()), read)
        })
        .chain(attribute_api_reads(model, table, runtime_relation, false))
        .collect();
    let hash_ty = Ty::Hash { key: std::sync::Arc::new(Ty::Str), value: std::sync::Arc::new(Ty::Untyped) };
    let body = with_ty(Expr::new(Span::synthetic(), ExprNode::Hash { entries, kwargs: false }), hash_ty.clone());
    MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        // Not under Rails' name on the Ruby family: an app's own, or its module's, would be the one hidden.
        name: Symbol::from(if runtime_relation == super::RuntimeRelation::Present {
            crate::ingest::own_serializable_hash::COLUMNS
        } else {
            "serializable_hash"
        }),
        receiver: MethodReceiver::Instance,
        params: Vec::new(),
        body,
        signature: Some(fn_sig(vec![], hash_ty)),
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: false,
        block_param: None,
    }
}

/// `def _clear_key_for_dup` and `def _clear_for_dup`: what Rails' `dup` leaves off the copy, in its order
/// (`Associations#initialize_dup` empties the association cache and `Core#initialize_dup` resets the key before
/// `after_initialize` runs; `Timestamp#initialize_dup` clears the timestamps after it). `initialize_dup`
/// (connection.rb) calls them around the callback. The first drops every association the record had loaded, held or
/// marked stale, its parent models' too, for an inherited one, and gives the copy each JSON column's held value as its
/// own. Not through `super`: Spinel's per-receiver copy of the method finds no superclass method by the copy's name.
fn synth_clear_for_dup(owner: &ClassId, table: &Table, model: &Model, models: &[Model], runtime_relation: super::RuntimeRelation) -> [MethodDef; 2] {
    let assign = |name: Symbol, value: Expr| {
        Expr::new(Span::synthetic(), ExprNode::Assign { target: LValue::Ivar { name }, value })
    };
    let bool_lit = |value: bool| Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Bool { value } });
    let clear = |cols: &dyn Fn(&Column) -> bool| -> Vec<Expr> {
        table.columns.iter().filter(|c| cols(c)).map(|c| assign(col_storage_name(c), nil_lit())).collect()
    };
    let composite = crate::lower::composite_key::columns(model, table);
    // Not `id` beside a declared `self.primary_key`: Rails resets the declared key alone, and `id` keeps its value.
    let mut key = clear(&|c: &Column| match &model.primary_key {
        Some(declared) => c.name == *declared,
        None => c.primary_key || c.name.as_str() == "id" || composite.as_ref().is_some_and(|key| key.iter().any(|k| k.name == c.name)),
    });
    // Rails' `@attributes.deep_dup`: an attribute's value is the copy's own.
    key.extend(table.columns.iter().filter_map(|c| ColumnSlot::classify(c, model).json_held_dup()));
    // Rails reads the copy's values there, which runs its defaults; the original runs its own at its first read.
    key.extend(super::late_defaults::settle(model, table, runtime_relation));
    let rest = clear(&|c: &Column| matches!(c.name.as_str(), "created_at" | "created_on" | "updated_at" | "updated_on"));
    let mut lineage: Vec<&Model> = vec![model];
    while let Some(parent) = lineage.last().and_then(|m| m.parent.as_ref()) {
        match models.iter().find(|m| &m.name == parent) {
            Some(p) if !lineage.iter().any(|seen| seen.name == p.name) => lineage.push(p),
            _ => break,
        }
    }
    // A mounted uploader's copy first, while the record still has the key its `store_dir` may name.
    let copies = model.mounted_uploaders.iter().map(|attr| {
        Expr::new(Span::synthetic(), ExprNode::Send {
            recv: Some(self_ref()),
            method: Symbol::from(format!("_dup_{}", attr.as_str())),
            args: vec![],
            block: None,
            parenthesized: false,
        })
    });
    key.splice(0..0, copies);
    let mut seen: Vec<Symbol> = Vec::new();
    for m in &lineage {
        let through_joins = super::associations::ThroughJoins::decide(m, models);
        for assoc in m.associations() {
            if seen.contains(assoc.name()) {
                continue;
            }
            seen.push(assoc.name().clone());
            let n = assoc.name().as_str();
            key.push(assign(Symbol::from(format!("{n}_cache")), nil_lit()));
            if super::associations::keeps_rows(m, assoc.name()) {
                key.extend(super::associations::clear_kept_list(assoc.name()));
                continue;
            }
            key.push(assign(Symbol::from(format!("{n}_loaded")), bool_lit(false)));
            if let crate::dialect::Association::HasMany { .. } = assoc {
                key.push(assign(Symbol::from(format!("__held_{n}")), nil_lit()));
                // Not every `:through`: a nested one is read-only in Rails and has no writer, so no flag to reset.
                if through_joins.writer(assoc.name()) {
                    key.push(assign(Symbol::from(format!("{n}_stale")), bool_lit(false)));
                }
            }
        }
    }
    let method = |name: &str, mut stmts: Vec<Expr>| {
        stmts.push(with_ty(nil_lit(), Ty::Nil));
        MethodDef {
            visibility: crate::dialect::MethodVisibility::Public,
            unsupported_formals: None,
            has_anonymous_block: false,
            name_span: Span::synthetic(),
            name: Symbol::from(name),
            receiver: MethodReceiver::Instance,
            params: Vec::new(),
            body: with_ty(seq(stmts), Ty::Nil),
            signature: Some(fn_sig(vec![], Ty::Nil)),
            effects: EffectSet::default(),
            enclosing_class: Some(owner.0.clone()),
            kind: AccessorKind::Method,
            is_async: false,
            mutates_self: true,
            block_param: None,
        }
    };
    [method("_clear_key_for_dup", std::mem::take(&mut key)), method("_clear_for_dup", rest)]
}

/// Each `attribute` name beyond the columns: Rails' `attributes` and `serializable_hash` hold them. `storage` reads what
/// the attribute holds (`attributes`, `[]`), the public reader otherwise (`serializable_hash`).
fn attribute_api_reads(model: &Model, table: &Table, runtime_relation: super::RuntimeRelation, storage: bool) -> Vec<(Expr, Expr)> {
    if runtime_relation != super::RuntimeRelation::Present {
        return Vec::new();
    }
    attribute_api_names(model, table)
        .into_iter()
        .map(|name| {
            let read = if storage { attribute_storage_read(model, &name) } else { self_read(&name) };
            (super::lit_str(name.as_str().to_string()), read)
        })
        .collect()
}

fn self_read(name: &Symbol) -> Expr {
    Expr::new(Span::synthetic(), ExprNode::Send { recv: None, method: name.clone(), args: Vec::new(), block: None, parenthesized: false })
}

/// Not the model's own reader: Rails reads the attribute's storage, and an override that reads `self[:name]` would loop.
/// The generated reader is that storage read (applying a declared default); beside the model's own, the ivar, or its
/// default-applying read when the attribute declares a default.
fn attribute_storage_read(model: &Model, name: &Symbol) -> Expr {
    if super::markers::reads_through_stored_reader(model, name) {
        self_read(&super::markers::stored_reader_name(model, name))
    } else if super::markers::source_defines_reader(model, name) {
        Expr::new(Span::synthetic(), ExprNode::Ivar { name: name.clone() })
    } else {
        self_read(name)
    }
}


/// Arms for each `alias_attribute :new, :column` of the model: the column's own arm under the alias's name, so a
/// record's `[]`/`[]=` resolves an alias as Rails' `attribute_aliases` does, whatever the caller knew of its type.
fn alias_arms(model: &Model, table: &Table, arms: &[crate::expr::Arm]) -> Vec<crate::expr::Arm> {
    let mut out = Vec::new();
    for (new, old) in crate::ingest::alias_attribute::aliases_over(model, &table.columns) {
        let found = arms.iter().find(|a| matches!(&a.pattern, crate::expr::Pattern::Lit { value: Literal::Str { value } } if value == old.as_str())
            || matches!(&a.pattern, crate::expr::Pattern::Lit { value: Literal::Sym { value } } if *value == old));
        let Some(arm) = found else { continue };
        let mut arm = arm.clone();
        arm.pattern = match &arm.pattern {
            crate::expr::Pattern::Lit { value: Literal::Str { .. } } => crate::expr::Pattern::Lit { value: Literal::Str { value: new.as_str().to_string() } },
            _ => crate::expr::Pattern::Lit { value: Literal::Sym { value: new.clone() } },
        };
        out.push(arm);
    }
    out
}

/// What `record[…]` takes. Not a Symbol alone on the ruby family: Spinel trusts the declaration, and reads a String as one.
fn index_name_ty(ruby_family: bool) -> Ty {
    if ruby_family { Ty::Union { variants: vec![Ty::Sym, Ty::Str].into() } } else { Ty::Sym }
}

fn synth_index_read(owner: &ClassId, table: &Table, model: &Model, runtime_relation: super::RuntimeRelation) -> MethodDef {
    let name = Symbol::from("name");
    let ruby_family = runtime_relation == super::RuntimeRelation::Present;
    let send = |recv, method, args| Expr::new(Span::synthetic(), ExprNode::Send {
        recv: Some(recv), method: Symbol::from(method), args, block: None, parenthesized: true,
    });

    // Ruby-family entry paths can still carry String keys (reflection and
    // nilable read_attribute receivers). Canonicalize at this boundary so
    // a column always reads current storage, never the selected-row snapshot.
    // Strict targets keep their Symbol dispatch and the same storage reads.
    // Patterns match the PUBLIC column name; bodies read the storage
    // ivar (`@col_raw` for a strict target's timestamps). A date, and the
    // Ruby family's timestamps, use the native reader, matching
    // literal-key analysis and Rails' []/read_attribute.
    // `attributes` and the raw readers still expose stored text.
    // JSON columns are another exception: a
    // `has_json` declaration builds its typed Hash from the flat readers; a
    // schema-less column decodes through `RoundhouseJsonColumn.load`.
    let mut arms: Vec<crate::expr::Arm> = table
        .columns
        .iter()
        .map(|c| crate::expr::Arm {
            pattern: crate::expr::Pattern::Lit {
                value: if ruby_family {
                    Literal::Str { value: c.name.as_str().to_string() }
                } else {
                    Literal::Sym { value: c.name.clone() }
                },
            },
            guard: None,
            // NULLABLE columns only: wrap in `Cast` carrying the slot
            // type so a target that represents them as a reference
            // (Go's `*string`) can unbox — `record[:col]` yields the
            // value or nil, never a pointer. Every other column keeps
            // the bare read it always had; wrapping those too cost
            // them the ivar-read `.clone()` rust adds, moving out of
            // `&self`.
            body: crate::lower::has_json::column_hash_read(model, &c.name)
                .or_else(|| enum_label_read(model, c))
                .or_else(|| {
                    let slot = ColumnSlot::classify(c, model);
                    if ruby_family { slot.ruby_index_read() } else { slot.index_read() }
                })
                .unwrap_or_else(|| {
                let read = Expr::new(
                    Span::synthetic(),
                    ExprNode::Ivar { name: col_storage_name(c) },
                );
                match super::ty_of_column_slot(c) {
                    // Not a column nil until assigned: the CRuby index of `[]` needs its bare ivar (`record_reads`).
                    slot @ Ty::Union { .. } if c.primary_key || !c.nil_until_saved => Expr::new(
                        Span::synthetic(),
                        ExprNode::Cast { value: read, target_ty: slot },
                    ),
                    _ => read,
                }
            }),
        })
        .collect();
    let aliased = alias_arms(model, table, &arms);
    arms.extend(aliased);

    if ruby_family {
        // #1556 hydrates these declared aliases through their casting
        // writers. Read the generated slot directly: a source reader must
        // not intercept [] and the raw SQL value may have a different type.
        let hydrated = super::select_aliases::hydrated_attributes(model);
        for attribute in &hydrated {
            arms.push(crate::expr::Arm {
                pattern: crate::expr::Pattern::Lit {
                    value: Literal::Str { value: attribute.as_str().to_string() },
                },
                guard: None,
                body: Expr::new(Span::synthetic(), ExprNode::Ivar { name: attribute.clone() }),
            });
        }
        for attribute in attribute_api_names(model, table).into_iter().filter(|a| !hydrated.contains(a)) {
            arms.push(crate::expr::Arm {
                pattern: crate::expr::Pattern::Lit { value: Literal::Str { value: attribute.as_str().to_string() } },
                guard: None,
                body: attribute_storage_read(model, &attribute),
            });
        }
    }

    // An armless `case` (no columns at all) is a Ruby syntax error.
    // `table.columns` is empty for a degenerate `create_table ..., id:
    // false do |t| end` — the column-list twin of the controller-side
    // `synth_index_read`'s bug when its permit list has no scalar keys
    // (`tests/params_all_non_scalar_keys.rs`). Same `Ty::Untyped`
    // signature either way.
    // #1556 retains selected aliases during instantiate (and the CRuby overlay
    // retains any dynamically selected alias beyond schema columns). Read that
    // same row for a non-column key; calling the named reader here would let
    // an application method shadow the selected attribute, unlike Rails.
    if ruby_family && !arms.is_empty() {
        let selected = || Expr::new(Span::synthetic(), ExprNode::Ivar { name: Symbol::from("__selected_aliases") });
        arms.push(crate::expr::Arm {
            pattern: crate::expr::Pattern::Wildcard,
            guard: None,
            body: Expr::new(Span::synthetic(), ExprNode::If {
                cond: send(selected(), "nil?", vec![]),
                then_branch: nil_lit(),
                else_branch: send(selected(), "[]", vec![send(var_ref(name.clone()), "to_s", vec![])]),
            }),
        });
    }
    let body = if arms.is_empty() {
        nil_lit()
    } else {
        Expr::new(
            Span::synthetic(),
            ExprNode::Case {
                scrutinee: if ruby_family { send(var_ref(name.clone()), "to_s", vec![]) } else { var_ref(name.clone()) },
                arms,
            },
        )
    };

    MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name: Symbol::from("[]"),
        receiver: MethodReceiver::Instance,
        params: vec![Param::positional(name.clone())],
        body,
        // Heterogeneous return (per-column type union); approximate as Untyped.
        signature: Some(fn_sig(vec![(name, index_name_ty(ruby_family))], Ty::Untyped)),
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
            mutates_self: false,
            block_param: None,
    }
}

/// A Rails ENUM column assigned by LABEL: `user.role = "administrator"`
/// on `enum :role, %i[member administrator bot]` has to store `1`.
///
/// `lower::enum_symbols` already translates a literal `role:
/// :administrator` at the call site, which covers everything an app
/// writes down. It cannot cover a value that only exists at runtime —
/// campfire's `Accounts::UsersController` reads the label off the
/// REQUEST (`params.require(:user)[:role].presence_in(%w[ member
/// administrator ])`), and the per-column `Cast` to `Int` turned it
/// into `"administrator".to_i` — **zero**, which is `member`. A role
/// change silently demoted the user instead of failing.
///
/// So the label→integer step moves to the one place that sees the
/// runtime value, and it stays a shared-runtime call rather than an
/// inlined table so all thirteen targets get one body.
///
/// `None` — leaving today's `Cast` — for a column that is not an enum,
/// and for a mapping whose stored values are not all integers (nothing
/// in the corpus writes one, and a guess would write the wrong cell). A
/// NULLABLE column keeps its nil through `nil_guarded`.
///
/// The label reaches the runtime through an explicit `to_s` send, as the
/// setter's does, not a `Cast`: the ruby family emits a `Cast` as a
/// narrowing hint, a no-op on a value with no stamped type, and a Symbol
/// label (`new(status: :archived)`) then reached the runtime unconverted.
fn enum_label_cast(model: &Model, col: &Column, raw: Expr) -> Option<Expr> {
    enum_setter_value(model, col, raw)
}

/// What the constructor and `update` hand an enum column's public
/// writer, which casts what it is given (`enum_setter_value`). A String
/// mapping's value goes in as assigned, so it is cast once, as Rails
/// casts an assigned value once: cast here as well, a stored value that
/// is also a label (`{ queued: "sent", sent: "done" }`) was read again
/// as that label. So does an Integer mapping's where the writer casts the
/// input itself (`casts_enum_input`); elsewhere it keeps the cast ahead of
/// the writer, whose own cast passes a stored Integer through.
///
/// The Ruby-family writer takes the value untyped (`synth_attr_writer`'s
/// `raw_inputs`) and keeps it for `<col>_before_type_cast`, so it is
/// handed over as is; elsewhere the writer takes the column's type, so a
/// `Cast` bridges the untyped attrs value.
fn enum_writer_input(model: &Model, col: &Column, raw: Expr, runtime_relation: super::RuntimeRelation) -> Option<Expr> {
    match enum_arrays(model, col) {
        Some((_, _, Ty::Int)) if casts_enum_input(model, col) => Some(raw),
        Some((_, _, Ty::Str)) if runtime_relation == super::RuntimeRelation::Present => Some(raw),
        Some((_, _, Ty::Str)) => Some(Expr::new(
            Span::synthetic(),
            ExprNode::Cast { value: raw, target_ty: super::ty_of_column_slot(col) },
        )),
        _ => enum_label_cast(model, col, raw),
    }
}

/// The setter's twin of [`enum_label_cast`]: `record.status = "archived"` reaches the column through `status=`.
fn enum_setter_value(model: &Model, col: &Column, value: Expr) -> Option<Expr> {
    if casts_enum_input(model, col) {
        return enum_input_cast(model, col, value);
    }
    let text = Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: Some(value.clone()),
            method: Symbol::from("to_s"),
            args: vec![],
            block: None,
            parenthesized: false,
        },
    );
    let call = enum_int_call(model, col, with_ty(text, Ty::Str))?;
    Some(nil_guarded(col, value, call))
}

/// Whether an Integer enum's write keeps the input's own type, as Rails' enum type compares it (`1` is a stored value,
/// `"1"` a label): where `Column::enum_input_kept`, whose slot has room for the nil a blank is.
fn casts_enum_input(model: &Model, col: &Column) -> bool {
    col.enum_input_kept && matches!(enum_arrays(model, col), Some((_, _, Ty::Int)))
}

/// `ActiveRecord.enum_cast_int(value, LABELS, VALUES, "status")`, or, under `validate: true`, the cast that answers nil
/// for a value no entry names, which the enum's inclusion validation rejects.
fn enum_input_cast(model: &Model, col: &Column, value: Expr) -> Option<Expr> {
    let (labels, values, _) = enum_array_refs(model, col, &Ty::Int);
    let kept = model.enum_validated.contains(&col.name);
    let mut args = vec![value.clone(), labels, values];
    if !kept {
        args.push(with_ty(lit_str(col.name.as_str().to_string()), Ty::Str));
    }
    let ty = Ty::Union { variants: vec![Ty::Int, Ty::Nil].into() };
    let call = with_ty(
        Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(Expr::new(Span::synthetic(), ExprNode::Const { path: vec![Symbol::from("ActiveRecord")] })),
                method: Symbol::from(if kept { "enum_stored_int" } else { "enum_cast_int" }),
                args,
                block: None,
                parenthesized: true,
            },
        ),
        ty.clone(),
    );
    let Some(label) = enum_nil_label(model, col) else { return Some(call) };
    let number = value.clone();
    let text = with_ty(
        Expr::new(Span::synthetic(), ExprNode::Send { recv: Some(value), method: Symbol::from("to_s"), args: vec![], block: None, parenthesized: false }),
        Ty::Str,
    );
    let is_label = bool_send(text, "==", lit_str(label));
    // Not an Integer spelled like the label: it names a stored value.
    let integer = Expr::new(Span::synthetic(), ExprNode::Const { path: vec![Symbol::from("Integer")] });
    let is_integer = bool_send(number, "is_a?", integer);
    let labelled = Expr::new(Span::synthetic(), ExprNode::If { cond: is_label, then_branch: with_ty(nil_lit(), Ty::Nil), else_branch: call.clone() });
    Some(with_ty(Expr::new(Span::synthetic(), ExprNode::If { cond: is_integer, then_branch: call, else_branch: with_ty(labelled, ty.clone()) }), ty))
}

/// The stored value of a normalized enum write, and the local binding it
/// reads. The write reads its input more than once (the nil check, the
/// cast, a `nil` label), and that input must be one call's answer.
fn normalized_enum_store(model: &Model, col: &Column, normalizer_call: Expr) -> Option<(Expr, Expr)> {
    let local = Symbol::from(crate::lower::normalizes::NORMALIZED_LOCAL);
    let read = with_ty(Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name: local.clone() }), Ty::Untyped);
    let stored = enum_setter_value(model, col, read)?;
    let bind = Expr::new(
        Span::synthetic(),
        ExprNode::Assign { target: LValue::Var { id: VarId(0), name: local }, value: normalizer_call },
    );
    Some((bind, stored))
}

/// `Model._normalize_<enum>_condition(value)`, the method a finder keyword
/// on a normalized enum calls: what the condition compares with the
/// column, the stored value of what the lambda answers. A nil condition
/// stays nil on a NOT NULL column too.
fn push_enum_condition_methods(methods: &mut Vec<MethodDef>, model: &Model, table: &Table) {
    let attrs = crate::lower::normalizes::normalizations(model);
    for col in &table.columns {
        if !model.enums.contains_key(&col.name) || !attrs.contains_key(&col.name) {
            continue;
        }
        let value = Symbol::from("value");
        let call = crate::lower::normalizes::call_normalizer(&model.name, &col.name, with_ty(var_ref(value.clone()), Ty::Untyped));
        let Some((bind, mut stored)) = normalized_enum_store(model, col, call) else { continue };
        if casts_enum_input(model, col) {
            // Not the writer's cast: a condition raises on no value.
            let read = with_ty(var_ref(Symbol::from(crate::lower::normalizes::NORMALIZED_LOCAL)), Ty::Untyped);
            stored = enum_where_int_call(model, col, read);
        }
        let guarded = if matches!(super::ty_of_column_slot(col), Ty::Union { .. }) {
            stored
        } else {
            let read = with_ty(
                Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name: Symbol::from(crate::lower::normalizes::NORMALIZED_LOCAL) }),
                Ty::Untyped,
            );
            let is_nil = with_ty(
                Expr::new(Span::synthetic(), ExprNode::Send { recv: Some(read), method: Symbol::from("nil?"), args: vec![], block: None, parenthesized: false }),
                Ty::Bool,
            );
            let nil = with_ty(Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil }), Ty::Nil);
            Expr::new(Span::synthetic(), ExprNode::If { cond: is_nil, then_branch: nil, else_branch: stored })
        };
        let body = Expr::new(Span::synthetic(), ExprNode::Seq { exprs: vec![bind, guarded] });
        methods.push(MethodDef {
            visibility: crate::dialect::MethodVisibility::Public,
            unsupported_formals: None,
            has_anonymous_block: false,
            name_span: Span::synthetic(),
            name: crate::lower::normalizes::condition_name(&col.name),
            receiver: MethodReceiver::Class,
            params: vec![Param::positional(value.clone())],
            body,
            signature: Some(fn_sig(vec![(value, Ty::Untyped)], Ty::Untyped)),
            effects: EffectSet::default(),
            enclosing_class: Some(model.name.0.clone()),
            kind: AccessorKind::Method,
            is_async: false,
            mutates_self: false,
            block_param: None,
        });
    }
}

/// The runtime relation's cast of a `where` value on an enum column
/// (#2078): `def self.schema_enum_columns; [:status]; end`, and
/// `def self._enum_where_value(col, value)` answering
/// `ActiveRecord.enum_where_int(value, STATUS_ENUM_LABELS,
/// STATUS_ENUM_VALUES, "")` for `col == "status"` and nil for any
/// other column, which `schema_enum_columns` keeps from calling it.
/// `lower::enum_symbols` casts a literal label when the app is lowered;
/// this is the half for a label known only at runtime (a method
/// argument, a `params` value), which Rails casts through the enum type
/// as well. Nothing for a model without an enum, so the base
/// class's defaults (no enum column) answer.
fn push_enum_where_methods(methods: &mut Vec<MethodDef>, model: &Model, table: &Table) {
    // A column under a declared `attribute` type casts here too: the relation then asks no other question of any column.
    let castable = |c: &Column| c.in_database.is_some() || (model.enums.contains_key(&c.name) && enum_arrays(model, c).is_some());
    if !table.columns.iter().any(castable) {
        return;
    }
    push_declared_text_writer(methods, &model.name, table);
    push_schema_symbol_list(methods, &model.name, "schema_enum_columns", table, castable);
    let col_param = Symbol::from("col");
    let value = Symbol::from("value");
    // The value types `ActiveRecord.enum_where_int` / `enum_where_str`
    // take, and the stored value either answers.
    let value_ty = Ty::Union { variants: vec![Ty::Int, Ty::Float, Ty::Bool, Ty::Sym, Ty::Str, Ty::Nil].into() };
    let stored_ty = Ty::Union { variants: vec![Ty::Int, Ty::Str, Ty::Nil].into() };
    let mut body = nil_lit();
    for col in table.columns.iter().rev().filter(|c| castable(c)) {
        let cast = if col.in_database.is_some() {
            declared_stored_value(col, with_ty(var_ref(value.clone()), value_ty.clone()))
        } else {
            let Some((_, _, col_value_ty)) = enum_arrays(model, col) else { continue };
            let (labels, values, _) = enum_array_refs(model, col, &col_value_ty);
            let nil_label = enum_nil_label(model, col).unwrap_or_default();
            with_ty(
                Expr::new(
                    Span::synthetic(),
                    ExprNode::Send {
                        recv: Some(Expr::new(Span::synthetic(), ExprNode::Const { path: vec![Symbol::from("ActiveRecord")] })),
                        method: Symbol::from(if col_value_ty == Ty::Int { "enum_where_int" } else { "enum_where_str" }),
                        args: vec![with_ty(var_ref(value.clone()), value_ty.clone()), labels, values, with_ty(lit_str(nil_label), Ty::Str)],
                        block: None,
                        parenthesized: true,
                    },
                ),
                Ty::Union { variants: vec![if col_value_ty == Ty::Int { Ty::Int } else { Ty::Str }, Ty::Nil].into() },
            )
        };
        let is_col = with_ty(
            Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: Some(with_ty(var_ref(col_param.clone()), Ty::Str)),
                    method: Symbol::from("=="),
                    args: vec![with_ty(lit_str(col.name.as_str().to_string()), Ty::Str)],
                    block: None,
                    parenthesized: false,
                },
            ),
            Ty::Bool,
        );
        body = with_ty(Expr::new(Span::synthetic(), ExprNode::If { cond: is_col, then_branch: cast, else_branch: body }), stored_ty.clone());
    }
    // `stored = <the column's cast>; stored`: the method ends in a read
    // of its typed result, not in the chain's trailing `nil`.
    let stored = Symbol::from("stored");
    let body = seq(vec![
        with_ty(
            Expr::new(
                Span::synthetic(),
                ExprNode::Assign { target: LValue::Var { id: VarId(0), name: stored.clone() }, value: body },
            ),
            stored_ty.clone(),
        ),
        with_ty(var_ref(stored), stored_ty.clone()),
    ]);
    methods.push(MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: Span::synthetic(),
        name: Symbol::from("_enum_where_value"),
        receiver: MethodReceiver::Class,
        params: vec![Param::positional(col_param.clone()), Param::positional(value.clone())],
        body,
        signature: Some(fn_sig(vec![(col_param, Ty::Str), (value, value_ty)], stored_ty)),
        effects: EffectSet::default(),
        enclosing_class: Some(model.name.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: false,
        block_param: None,
    });
}

/// Not left to the shared `_written_sql` for a String attribute over another column: it writes `true` as 1, not "t".
fn push_declared_text_writer(methods: &mut Vec<MethodDef>, owner: &ClassId, table: &Table) {
    let names: Vec<String> = table
        .columns
        .iter()
        .filter(|c| c.in_database.is_some() && ty_of_column(&c.col_type) == Ty::Str)
        .map(|c| format!("{:?}", c.name.as_str()))
        .collect();
    if names.is_empty() {
        return;
    }
    let source = format!(
        "def self._written_sql(column, value)\n  text = value\n  text = ActiveSupport.cast_string(value) if (value == true || value == false) && [{}].include?(column.to_s)\n  super(column, text)\nend\n",
        names.join(", ")
    );
    let mut method = crate::runtime_src::parse_methods(&source).expect("the declared text writer parses").remove(0);
    let column_ty = Ty::Union { variants: vec![Ty::Str, Ty::Sym].into() };
    method.signature = Some(fn_sig(vec![(Symbol::from("column"), column_ty), (Symbol::from("value"), Ty::Untyped)], Ty::Str));
    method.enclosing_class = Some(owner.0.clone());
    method.name_span = Span::synthetic();
    methods.push(method);
}

/// `value` as SQLite stores it under the column's declared type: an Integer or a String, all `_enum_where_value` answers.
fn declared_stored_value(col: &Column, value: Expr) -> Expr {
    let cast = slot_cast(col, value);
    let stored = match ty_of_column(&col.col_type) {
        Ty::Bool => with_ty(
            Expr::new(Span::synthetic(), ExprNode::If { cond: cast.clone(), then_branch: lit_int(1), else_branch: lit_int(0) }),
            Ty::Int,
        ),
        Ty::Float => with_ty(no_arg_send(cast.clone(), "to_s"), Ty::Str),
        _ => return cast,
    };
    let is_nil = with_ty(no_arg_send(cast, "nil?"), Ty::Bool);
    let ty = Ty::Union { variants: vec![stored.ty.clone().expect("typed above"), Ty::Nil].into() };
    with_ty(Expr::new(Span::synthetic(), ExprNode::If { cond: is_nil, then_branch: nil_lit(), else_branch: stored }), ty)
}

/// The runtime relation's candidate DB values for a `where` value on a coded
/// `serialize` or deterministic `encrypts` column:
/// `def self.schema_coded_columns; [:arguments]; end`, and
/// `def self._coded_where_values(col, value)` answering `[dumped]` (or `[]` on
/// nil) for coded `serialize` columns and `ActiveRecord::Encryption
/// .encrypt_query_values(...)` (ciphertext, plus plaintext when `extend_queries`
/// and `support_unencrypted_data` are enabled) for deterministic encrypted
/// columns. With them `def self._coded_forces_equality(col, value)`: Rails'
/// `Type::Serialized#force_equality?`, whether `value` is the coder's
/// `object_class` and so one serialized value rather than an `IN` list or
/// another table's conditions. Nothing for a model without one, so the base
/// class's defaults answer.
fn push_coded_where_methods(methods: &mut Vec<MethodDef>, model: &Model, table: &Table) {
    let mut decls = crate::lower::serialize::coded_serialize_decls(model);
    let det_encrypts = crate::lower::encrypts::deterministic_encrypts_decls(model);
    let json_serialized = crate::lower::serialize::json_serialize_columns(model);
    let json_stored = crate::lower::serialize::json_store_columns(model);
    for (span, column, default) in crate::lower::serialize::json_attribute_decls(model) {
        if default.is_some() || decls.iter().any(|d| d.column == column) {
            continue;
        }
        if !table.columns.iter().any(|c| {
            c.name == column
                && matches!(c.col_type, crate::schema::ColumnType::String { .. } | crate::schema::ColumnType::Text)
        }) {
            continue;
        }
        decls.push(crate::lower::serialize::CodedSerializeDecl {
            span,
            column,
            coder: vec![Symbol::from("RoundhouseJsonColumn")],
            default: None,
            object_class: None,
        });
    }
    let coded = |c: &Column| {
        decls.iter().any(|d| d.column == c.name) || det_encrypts.iter().any(|d| d.column == c.name)
    };
    if !table.columns.iter().any(coded) {
        return;
    }
    push_schema_symbol_list(methods, &model.name, "schema_coded_columns", table, coded);
    let decls: Vec<_> = decls.iter().filter(|d| table.columns.iter().any(|c| c.name == d.column)).collect();
    let det_encrypts: Vec<_> = det_encrypts.iter().filter(|d| table.columns.iter().any(|c| c.name == d.column)).collect();
    let col_param = Symbol::from("col");
    let value = Symbol::from("value");
    let dumped_ty = Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() };
    let values_ty = Ty::Array { elem: Ty::Str.into() };
    let empty_values = || {
        with_ty(
            Expr::new(Span::synthetic(), ExprNode::Array { elements: Vec::new(), style: ArrayStyle::Brackets }),
            values_ty.clone(),
        )
    };
    let mut body = empty_values();
    for decl in det_encrypts.iter().rev() {
        let encrypted = if json_serialized.contains(&decl.column) || json_stored.contains(&decl.column) {
            let dump_method = if json_stored.contains(&decl.column) { "dump_store" } else { "dump" };
            let d_var = Symbol::from("d");
            let dump = with_ty(
                Expr::new(
                    Span::synthetic(),
                    ExprNode::Send {
                        recv: Some(Expr::new(Span::synthetic(), ExprNode::Const { path: vec![Symbol::from("RoundhouseJsonColumn")] })),
                        method: Symbol::from(dump_method),
                        args: vec![with_ty(var_ref(value.clone()), Ty::Untyped)],
                        block: None,
                        parenthesized: true,
                    },
                ),
                dumped_ty.clone(),
            );
            let assign_d = with_ty(
                Expr::new(Span::synthetic(), ExprNode::Assign { target: LValue::Var { id: VarId(0), name: d_var.clone() }, value: dump }),
                dumped_ty.clone(),
            );
            let is_nil = with_ty(
                Expr::new(
                    Span::synthetic(),
                    ExprNode::Send {
                        recv: Some(with_ty(var_ref(d_var.clone()), dumped_ty.clone())),
                        method: Symbol::from("nil?"),
                        args: Vec::new(),
                        block: None,
                        parenthesized: false,
                    },
                ),
                Ty::Bool,
            );
            let enc_call = column_slot::encrypt_query_values_call(
                Span::synthetic(),
                with_ty(var_ref(d_var), Ty::Str),
                decl.opts,
            );
            with_ty(
                seq(vec![
                    assign_d,
                    with_ty(Expr::new(Span::synthetic(), ExprNode::If { cond: is_nil, then_branch: empty_values(), else_branch: enc_call }), values_ty.clone()),
                ]),
                values_ty.clone(),
            )
        } else {
            let query_val = match column_slot::EncryptedCast::of_column(model, &decl.column) {
                Some(cast) => cast.serialize_for_encrypt(Span::synthetic(), with_ty(var_ref(value.clone()), Ty::Untyped)),
                None => with_ty(var_ref(value.clone()), Ty::Untyped),
            };
            column_slot::encrypt_query_values_call(
                Span::synthetic(),
                query_val,
                decl.opts,
            )
        };
        let is_col = with_ty(
            Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: Some(with_ty(var_ref(col_param.clone()), Ty::Str)),
                    method: Symbol::from("=="),
                    args: vec![with_ty(lit_str(decl.column.as_str().to_string()), Ty::Str)],
                    block: None,
                    parenthesized: false,
                },
            ),
            Ty::Bool,
        );
        body = with_ty(Expr::new(Span::synthetic(), ExprNode::If { cond: is_col, then_branch: encrypted, else_branch: body }), values_ty.clone());
    }
    for decl in decls.iter().rev() {
        let d_var = Symbol::from("d");
        let dump = with_ty(
            Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: Some(Expr::new(Span::synthetic(), ExprNode::Const { path: vec![Symbol::from("RoundhouseJsonColumn")] })),
                    method: Symbol::from("dump_coded"),
                    args: vec![column_slot::coder_ref(decl), with_ty(var_ref(value.clone()), Ty::Untyped)],
                    block: None,
                    parenthesized: true,
                },
            ),
            dumped_ty.clone(),
        );
        let assign_d = with_ty(
            Expr::new(Span::synthetic(), ExprNode::Assign { target: LValue::Var { id: VarId(0), name: d_var.clone() }, value: dump }),
            dumped_ty.clone(),
        );
        let is_nil = with_ty(
            Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: Some(with_ty(var_ref(d_var.clone()), dumped_ty.clone())),
                    method: Symbol::from("nil?"),
                    args: Vec::new(),
                    block: None,
                    parenthesized: false,
                },
            ),
            Ty::Bool,
        );
        let encoded = if let Some(enc) = det_encrypts.iter().find(|e| e.column == decl.column) {
            column_slot::encrypt_query_values_call(
                Span::synthetic(),
                with_ty(var_ref(d_var), Ty::Str),
                enc.opts,
            )
        } else {
            with_ty(
                Expr::new(Span::synthetic(), ExprNode::Array { elements: vec![with_ty(var_ref(d_var), Ty::Str)], style: ArrayStyle::Brackets }),
                values_ty.clone(),
            )
        };
        let wrapped = with_ty(
            seq(vec![
                assign_d,
                with_ty(Expr::new(Span::synthetic(), ExprNode::If { cond: is_nil, then_branch: empty_values(), else_branch: encoded }), values_ty.clone()),
            ]),
            values_ty.clone(),
        );
        let is_col = with_ty(
            Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: Some(with_ty(var_ref(col_param.clone()), Ty::Str)),
                    method: Symbol::from("=="),
                    args: vec![with_ty(lit_str(decl.column.as_str().to_string()), Ty::Str)],
                    block: None,
                    parenthesized: false,
                },
            ),
            Ty::Bool,
        );
        body = with_ty(Expr::new(Span::synthetic(), ExprNode::If { cond: is_col, then_branch: wrapped, else_branch: body }), values_ty.clone());
    }
    let dumped = Symbol::from("dumped");
    let values_body = seq(vec![
        with_ty(
            Expr::new(Span::synthetic(), ExprNode::Assign { target: LValue::Var { id: VarId(0), name: dumped.clone() }, value: body }),
            values_ty.clone(),
        ),
        with_ty(var_ref(dumped), values_ty.clone()),
    ]);
    methods.push(MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: Span::synthetic(),
        name: Symbol::from("_coded_where_values"),
        receiver: MethodReceiver::Class,
        params: vec![Param::positional(col_param.clone()), Param::positional(value.clone())],
        body: values_body,
        signature: Some(fn_sig(vec![(col_param, Ty::Str), (value.clone(), Ty::Untyped)], values_ty)),
        effects: EffectSet::default(),
        enclosing_class: Some(model.name.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: false,
        block_param: None,
    });
    let forces = |decl: &crate::lower::serialize::CodedSerializeDecl| {
        if !(decl.coder.len() > 1 && decl.coder.first().is_some_and(|s| s.as_str() == "RoundhouseJsonColumn"))
            && decl.object_class.is_none()
        {
            return lit_bool(false);
        }
        with_ty(
            Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: Some(column_slot::coder_ref(decl)),
                    method: Symbol::from("forces_equality?"),
                    args: vec![with_ty(var_ref(value.clone()), Ty::Untyped)],
                    block: None,
                    parenthesized: true,
                },
            ),
            Ty::Bool,
        )
    };
    methods.push(coded_column_dispatch(model, &decls, "_coded_forces_equality", "forced", lit_bool(false), Ty::Bool, forces));
}

/// `def self.<name>(col, value)`: for each coded column, `arm(decl)` when `col` is its name, else `otherwise`, read
/// back through a local `result` (a non-void body ends in a read).
fn coded_column_dispatch(
    model: &Model,
    decls: &[&crate::lower::serialize::CodedSerializeDecl],
    name: &str,
    result: &str,
    otherwise: Expr,
    ty: Ty,
    arm: impl Fn(&crate::lower::serialize::CodedSerializeDecl) -> Expr,
) -> MethodDef {
    let col_param = Symbol::from("col");
    let value = Symbol::from("value");
    let mut body = otherwise;
    for decl in decls.iter().rev() {
        let is_col = with_ty(
            Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: Some(with_ty(var_ref(col_param.clone()), Ty::Str)),
                    method: Symbol::from("=="),
                    args: vec![with_ty(lit_str(decl.column.as_str().to_string()), Ty::Str)],
                    block: None,
                    parenthesized: false,
                },
            ),
            Ty::Bool,
        );
        body = with_ty(Expr::new(Span::synthetic(), ExprNode::If { cond: is_col, then_branch: arm(decl), else_branch: body }), ty.clone());
    }
    let result = Symbol::from(result);
    let body = seq(vec![
        with_ty(Expr::new(Span::synthetic(), ExprNode::Assign { target: LValue::Var { id: VarId(0), name: result.clone() }, value: body }), ty.clone()),
        with_ty(var_ref(result), ty.clone()),
    ]);
    MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: Span::synthetic(),
        name: Symbol::from(name),
        receiver: MethodReceiver::Class,
        params: vec![Param::positional(col_param.clone()), Param::positional(value.clone())],
        body,
        signature: Some(fn_sig(vec![(col_param, Ty::Str), (value, Ty::Untyped)], ty)),
        effects: EffectSet::default(),
        enclosing_class: Some(model.name.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: false,
        block_param: None,
    }
}

fn lit_bool(value: bool) -> Expr {
    with_ty(Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Bool { value } }), Ty::Bool)
}

/// The cast `_enum_where_value` applies to a String-valued enum
/// column, around `value`: `ActiveRecord.enum_where_str(value,
/// STATUS_ENUM_LABELS, STATUS_ENUM_VALUES, "<nil label>")`, a label's
/// stored value (nil for the `nil` entry's) and anything else as given.
/// A `where` folded to SQL on the Ruby-family targets
/// (`arel::ruby_values`) casts a value known only at runtime with it,
/// since no runtime relation sees that value. `None` for any other
/// mapping.
pub(crate) fn enum_where_str_cast(model: &Model, col: &Column, value: Expr) -> Option<Expr> {
    let (_, _, value_ty) = enum_arrays(model, col)?;
    if value_ty != Ty::Str {
        return None;
    }
    let (labels, values, _) = enum_array_refs(model, col, &value_ty);
    let nil_label = enum_nil_label(model, col).unwrap_or_default();
    Some(with_ty(
        Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(Expr::new(Span::synthetic(), ExprNode::Const { path: vec![Symbol::from("ActiveRecord")] })),
                method: Symbol::from("enum_where_str"),
                args: vec![value, labels, values, with_ty(lit_str(nil_label), Ty::Str)],
                block: None,
                parenthesized: true,
            },
        ),
        Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() },
    ))
}

/// What `normalizes` on an enum hands its lambda: the label, as Rails'
/// enum type casts before the normalizer runs (activerecord 8.1.4). A
/// blank or nil is nil, and a value no mapping names raises, before the
/// lambda sees it. The stored value the write names, bound to `stored`,
/// and the label read back from it, through the runtime's enum helpers.
fn enum_normalizer_input(model: &Model, col: &Column, value: Expr, stored: &Symbol) -> Option<(Expr, Expr)> {
    let (_, _, value_ty) = enum_arrays(model, col)?;
    let (labels, values, _) = enum_array_refs(model, col, &value_ty);
    let text = with_ty(
        Expr::new(
            Span::synthetic(),
            ExprNode::Send { recv: Some(value.clone()), method: Symbol::from("to_s"), args: vec![], block: None, parenthesized: false },
        ),
        Ty::Str,
    );
    // The `_or_nil` cast on a NOT NULL column too: a blank is nil here, not the zero `enum_int` answers.
    let cast = if casts_enum_input(model, col) {
        enum_input_cast(model, col, value)?
    } else {
        enum_int_call_as(model, col, text.clone(), true)?
    };
    let read_stored = || with_ty(Expr::new(Span::synthetic(), ExprNode::Var { id: VarId(0), name: stored.clone() }), value_ty.clone());
    let is_nil = with_ty(
        Expr::new(Span::synthetic(), ExprNode::Send { recv: Some(read_stored()), method: Symbol::from("nil?"), args: vec![], block: None, parenthesized: false }),
        Ty::Bool,
    );
    let label_ty = Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() };
    let read_label = with_ty(
        Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(Expr::new(Span::synthetic(), ExprNode::Const { path: vec![Symbol::from("ActiveRecord")] })),
                method: Symbol::from(if value_ty == Ty::Int { "enum_label" } else { "enum_label_str" }),
                args: vec![read_stored(), labels, values],
                block: None,
                parenthesized: true,
            },
        ),
        label_ty.clone(),
    );
    let nil = with_ty(Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil }), Ty::Nil);
    let label = with_ty(Expr::new(Span::synthetic(), ExprNode::If { cond: is_nil, then_branch: nil, else_branch: read_label }), label_ty.clone());
    // The mapping's `nil` label is a label too: the cast answers nil for it, and the arrays leave it out.
    let Some(nil_label) = enum_nil_label(model, col) else {
        return Some((cast, label));
    };
    let is_label = with_ty(
        Expr::new(
            Span::synthetic(),
            ExprNode::Send { recv: Some(text), method: Symbol::from("=="), args: vec![with_ty(lit_str(nil_label.clone()), Ty::Str)], block: None, parenthesized: false },
        ),
        Ty::Bool,
    );
    Some((
        cast,
        with_ty(Expr::new(Span::synthetic(), ExprNode::If { cond: is_label, then_branch: with_ty(lit_str(nil_label), Ty::Str), else_branch: label }), label_ty),
    ))
}

// Not a helper answering nil itself: a nullable column's nil has to stay nil, and `enum_int` answers an Integer.
fn nil_guarded(col: &Column, raw: Expr, call: Expr) -> Expr {
    let nil = with_ty(Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil }), Ty::Nil);
    nil_guarded_as(col, raw, call, nil)
}

/// [`nil_guarded`], answering `when_nil` for a nil `raw`.
fn nil_guarded_as(col: &Column, raw: Expr, call: Expr, when_nil: Expr) -> Expr {
    if !matches!(super::ty_of_column_slot(col), Ty::Union { .. }) {
        return call;
    }
    let is_nil = with_ty(
        Expr::new(
            Span::synthetic(),
            ExprNode::Send { recv: Some(raw), method: Symbol::from("nil?"), args: vec![], block: None, parenthesized: false },
        ),
        Ty::Bool,
    );
    let ty = if matches!(*when_nil.node, ExprNode::Lit { value: Literal::Nil }) {
        super::ty_of_column_slot(col)
    } else {
        call.ty.clone().unwrap_or_else(|| super::ty_of_column_slot(col))
    };
    with_ty(
        Expr::new(Span::synthetic(), ExprNode::If { cond: is_nil, then_branch: when_nil, else_branch: call }),
        ty,
    )
}

/// `value`, an enum column's stored value as a query answers it, by its label: Rails casts what `pluck` and a grouped
/// calculation read with the attribute's type.
fn enum_plucked_label(model: &Model, col: &Column) -> Option<Expr> {
    if !crate::dialect::enum_reads_label(model, &col.name) {
        return None;
    }
    let value = || with_ty(var_ref(Symbol::from("value")), Ty::Untyped);
    let cast_value = if col.in_database.is_some() {
        slot_cast(col, value())
    } else {
        value()
    };
    let (_, _, value_ty) = enum_arrays(model, col)?;
    let (labels, values, _) = enum_array_refs(model, col, &value_ty);
    let str_or_nil = Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() };
    let call = with_ty(
        Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(Expr::new(Span::synthetic(), ExprNode::Const { path: vec![Symbol::from("ActiveRecord")] })),
                method: Symbol::from(if value_ty == Ty::Int { "enum_label" } else { "enum_label_str" }),
                args: vec![cast_value, labels, values],
                block: None,
                parenthesized: true,
            },
        ),
        str_or_nil.clone(),
    );
    let when_nil = match enum_nil_label(model, col) {
        Some(label) => with_ty(lit_str(label), Ty::Str),
        None => with_ty(Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil }), Ty::Nil),
    };
    let is_nil = with_ty(
        Expr::new(Span::synthetic(), ExprNode::Send { recv: Some(value()), method: Symbol::from("nil?"), args: vec![], block: None, parenthesized: false }),
        Ty::Bool,
    );
    Some(with_ty(Expr::new(Span::synthetic(), ExprNode::If { cond: is_nil, then_branch: when_nil, else_branch: call }), str_or_nil))
}

/// `@status`'s label, the reader Rails generates for an enum: `"archived"` where the column stores 2 (or `"a"`).
fn enum_label_read(model: &Model, col: &Column) -> Option<Expr> {
    if !crate::dialect::enum_reads_label(model, &col.name) {
        return None;
    }
    let stored = with_ty(
        Expr::new(Span::synthetic(), ExprNode::Ivar { name: col_storage_name(col) }),
        super::ty_of_column_slot(col),
    );
    let (_, _, value_ty) = enum_arrays(model, col)?;
    let (labels, values, _) = enum_array_refs(model, col, &value_ty);
    let nil_label = enum_nil_label(model, col);
    let method = if value_ty == Ty::Int { "enum_label" } else { "enum_label_str" };
    let non_nil = with_ty(stored.clone(), value_ty);
    let call = with_ty(
        Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(Expr::new(Span::synthetic(), ExprNode::Const { path: vec![Symbol::from("ActiveRecord")] })),
                method: Symbol::from(method),
                args: vec![non_nil, labels, values],
                block: None,
                parenthesized: true,
            },
        ),
        Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() },
    );
    // A NULL column reads as the mapping's `nil` label when it has one.
    let read = match nil_label {
        Some(label) => nil_guarded_as(col, stored, call, with_ty(lit_str(label), Ty::Str)),
        None => nil_guarded(col, stored, call),
    };
    Some(with_ty(read, Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() }))
}

/// The mapping's `nil` entry's label (`unknown: nil`), if any.
fn enum_nil_label(model: &Model, col: &Column) -> Option<String> {
    crate::dialect::enum_nil_label(model.enums.get(&col.name)?).map(str::to_string)
}

/// The mapping as two parallel literal Arrays, and the stored values' type — `None` for a mapping that mixes kinds.
fn enum_arrays(model: &Model, col: &Column) -> Option<(Expr, Expr, Ty)> {
    let mapping = model.enums.get(&col.name)?;
    // The `nil` entry is not a stored value: the reader and the writer
    // answer it on their own (see `enum_nil_label`).
    let mapping: Vec<&(String, Literal)> =
        mapping.iter().filter(|(_, v)| !matches!(v, Literal::Nil)).collect();
    let value_ty = match mapping.first().map(|(_, v)| v) {
        Some(Literal::Int { .. }) => Ty::Int,
        Some(Literal::Str { .. }) => Ty::Str,
        // The `nil` entry alone (`{ unknown: nil }`): no stored value has a
        // label, so the arrays are empty and typed by the column. The reader
        // answers nil for any stored value and the writer refuses it, as
        // Rails does (`'1' is not a valid kind`).
        None if enum_nil_label(model, col).is_some() => match ty_of_column(&col.col_type) {
            ty @ (Ty::Int | Ty::Str) => ty,
            _ => return None,
        },
        _ => return None,
    };
    let mut labels = Vec::new();
    let mut values = Vec::new();
    for (label, stored) in mapping {
        let lit = match (stored, &value_ty) {
            (Literal::Int { .. }, Ty::Int) | (Literal::Str { .. }, Ty::Str) => stored.clone(),
            _ => return None,
        };
        labels.push(with_ty(
            Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Str { value: label.clone() } }),
            Ty::Str,
        ));
        values.push(with_ty(Expr::new(Span::synthetic(), ExprNode::Lit { value: lit }), value_ty.clone()));
    }
    let array = |elems: Vec<Expr>, of: Ty| {
        with_ty(
            Expr::new(Span::synthetic(), ExprNode::Array { elements: elems, style: Default::default() }),
            Ty::Array { elem: std::sync::Arc::new(of) },
        )
    };
    Some((array(labels, Ty::Str), array(values, value_ty.clone()), value_ty))
}

/// An Integer mapping's stored values as their text (`"0"`, `"1"`), the
/// third array `enum_int` matches a String it is handed against.
fn enum_texts(values: &Expr) -> Option<Expr> {
    let ExprNode::Array { elements, .. } = &*values.node else { return None };
    let texts = elements
        .iter()
        .map(|e| match &*e.node {
            ExprNode::Lit { value: Literal::Int { value } } => Some(lit_str(value.to_string())),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    Some(with_ty(
        Expr::new(Span::synthetic(), ExprNode::Array { elements: texts, style: Default::default() }),
        Ty::Array { elem: std::sync::Arc::new(Ty::Str) },
    ))
}

/// The names the mapping's arrays are defined under on the model:
/// `STATUS_ENUM_LABELS`, `STATUS_ENUM_VALUES` and, for an Integer
/// mapping, `STATUS_ENUM_TEXTS`.
fn enum_const_name(col: &Column, part: &str) -> Symbol {
    Symbol::from(format!("{}_ENUM_{part}", col.name.as_str().to_uppercase()))
}

/// The mapping's arrays as references to the model's constants
/// (`enum_constants` defines them). Literal arrays at each read built
/// fresh Arrays, and on CRuby fresh label Strings, on every call: three
/// to eight objects per enum per `attributes`, which hydration takes once
/// per row (campfire's room page: 815 of its 8,819).
fn enum_array_refs(model: &Model, col: &Column, value_ty: &Ty) -> (Expr, Expr, Option<Expr>) {
    let path = |part: &str| {
        let mut path: Vec<Symbol> = model.name.0.as_str().split("::").map(Symbol::from).collect();
        path.push(enum_const_name(col, part));
        path
    };
    let reference = |part: &str, elem: Ty| {
        with_ty(
            Expr::new(Span::synthetic(), ExprNode::Const { path: path(part) }),
            Ty::Array { elem: std::sync::Arc::new(elem) },
        )
    };
    let texts = (*value_ty == Ty::Int).then(|| reference("TEXTS", Ty::Str));
    (reference("LABELS", Ty::Str), reference("VALUES", value_ty.clone()), texts)
}

/// Each enum column's mapping as model constants, for the reads and
/// writes `enum_array_refs` points at them. A mapping `enum_arrays`
/// cannot express defines nothing, and nothing refers to it.
pub(super) fn enum_constants(model: &Model, table: &Table) -> Vec<(Symbol, Expr)> {
    let mut out = Vec::new();
    for col in &table.columns {
        if !model.enums.contains_key(&col.name) {
            continue;
        }
        let Some((labels, values, value_ty)) = enum_arrays(model, col) else { continue };
        // Only the text cast reads them (`enum_int`).
        let texts = if value_ty == Ty::Int && !casts_enum_input(model, col) {
            match enum_texts(&values) {
                Some(texts) => Some(texts),
                None => continue,
            }
        } else {
            None
        };
        out.push((enum_const_name(col, "LABELS"), labels));
        out.push((enum_const_name(col, "VALUES"), values));
        if let Some(texts) = texts {
            out.push((enum_const_name(col, "TEXTS"), texts));
        }
    }
    out
}

fn enum_where_int_call(model: &Model, col: &Column, value: Expr) -> Expr {
    let (labels, values, _) = enum_array_refs(model, col, &Ty::Int);
    with_ty(
        Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(Expr::new(Span::synthetic(), ExprNode::Const { path: vec![Symbol::from("ActiveRecord")] })),
                method: Symbol::from("enum_where_int"),
                args: vec![value, labels, values, with_ty(lit_str(enum_nil_label(model, col).unwrap_or_default()), Ty::Str)],
                block: None,
                parenthesized: true,
            },
        ),
        Ty::Union { variants: vec![Ty::Int, Ty::Nil].into() },
    )
}

fn enum_int_call(model: &Model, col: &Column, text: Expr) -> Option<Expr> {
    enum_int_call_as(model, col, text, matches!(super::ty_of_column_slot(col), Ty::Union { .. }))
}

/// The enum cast of `text`; `nullable` picks the form that answers nil for a blank.
fn enum_int_call_as(model: &Model, col: &Column, text: Expr, nullable: bool) -> Option<Expr> {
    let (_, values, value_ty) = enum_arrays(model, col)?;
    let text_for_nil = text.clone();
    // `validate: true`: an unknown value is kept for the enum's inclusion
    // validation to reject: the String itself, or nil on an Integer mapping.
    let kept = model.enum_validated.contains(&col.name);
    let method = match (&value_ty, nullable) {
        (Ty::Int, _) if kept => "enum_int_kept",
        (Ty::Int, false) => "enum_int",
        (Ty::Int, true) => "enum_int_or_nil",
        (_, false) if kept => "enum_str_kept",
        (_, true) if kept => "enum_str_kept_or_nil",
        (_, false) => "enum_str",
        (_, true) => "enum_str_or_nil",
    };
    let attr = with_ty(
        Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Str { value: col.name.as_str().to_string() } }),
        Ty::Str,
    );
    // Derived here only to refuse a mapping `enum_texts` cannot spell.
    if value_ty == Ty::Int && enum_texts(&values).is_none() {
        return None;
    }
    let (labels, values, texts) = enum_array_refs(model, col, &value_ty);
    let mut args = vec![text, labels, values];
    if let Some(texts) = texts {
        args.push(texts);
    }
    args.push(attr);
    let ret = if nullable || (kept && value_ty == Ty::Int) { Ty::Union { variants: vec![value_ty, Ty::Nil].into() } } else { value_ty };
    let call = with_ty(
        Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(Expr::new(Span::synthetic(), ExprNode::Const { path: vec![Symbol::from("ActiveRecord")] })),
                method: Symbol::from(method),
                args,
                block: None,
                parenthesized: true,
            },
        ),
        ret.clone(),
    );
    // The `nil` entry's label writes NULL (`kind = "unknown"`), which
    // only a nullable column can hold.
    let Some(label) = enum_nil_label(model, col).filter(|_| nullable) else {
        return Some(call);
    };
    let is_label = with_ty(
        Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(text_for_nil),
                method: Symbol::from("=="),
                args: vec![with_ty(lit_str(label), Ty::Str)],
                block: None,
                parenthesized: false,
            },
        ),
        Ty::Bool,
    );
    let nil = with_ty(Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Nil }), Ty::Nil);
    Some(with_ty(
        Expr::new(Span::synthetic(), ExprNode::If { cond: is_label, then_branch: nil, else_branch: call }),
        ret,
    ))
}

fn synth_index_write(owner: &ClassId, table: &Table, model: &Model, runtime_relation: super::RuntimeRelation) -> MethodDef {
    let name = Symbol::from("name");
    let value = Symbol::from("value");
    let ruby_family = runtime_relation == super::RuntimeRelation::Present;
    let scales = if ruby_family { decimal_scales(table) } else { Vec::new() };
    let send = |recv, method, args| Expr::new(Span::synthetic(), ExprNode::Send {
        recv: Some(recv), method: Symbol::from(method), args, block: None, parenthesized: true,
    });

    // Each branch assigns the untyped `value` param to a typed @ivar.
    // Wrap the RHS in a Cast IR node carrying the column's declared
    // type so strict-typed targets (Crystal `.as(T)`, future Rust
    // `try_into`) bridge the dispatch. Ruby/Spinel emit unwraps Cast
    // as the inner value (no cast operator); TS no-ops or emits
    // `(value as T)` depending on width.
    let mut arms: Vec<crate::expr::Arm> = table
        .columns
        .iter()
        .map(|c| {
            let col_ty = super::ty_of_column_slot(c);
            let slot = ColumnSlot::classify(c, model);
            // `self[:role] = "administrator"` — same label problem the
            // attrs-hash writers have, same answer. `self[:settings] =
            // { … }` likewise routes through the has_json seam. Normalized
            // attributes run their `normalizes` callback before storage /
            // enum cast / encryption, matching Rails' `write_attribute`.
            let scale = scales.iter().find(|(name, _)| *name == c.name).map(|(_, scale)| *scale);
            let cast_arg = match scale {
                Some(scale) => cast_to_decimal_scale(var_ref(value.clone()), scale),
                // Handed on by the app's writer as it was given.
                None if app_writer_casts_below(model, c) => active_support_cast(c, var_ref(value.clone())),
                None => slot_cast(c, var_ref(value.clone())),
            };
            let mut pre_stmts: Vec<Expr> = Vec::new();
            let casted_value = crate::lower::has_json::column_assign(
                model,
                &c.name,
                var_ref(value.clone()),
                col_ty.clone(),
            )
            .map(|assigned| {
                crate::lower::normalizes::normalized_write(model, &c.name, assigned.clone())
                    .unwrap_or(assigned)
            })
            .or_else(|| {
                if let Some(norm_expr) = crate::lower::normalizes::normalized_write(
                    model,
                    &c.name,
                    var_ref(value.clone()),
                ) {
                    let norm_var = Symbol::from("__rh_norm_val");
                    let cast = enum_label_cast(model, c, var_ref(norm_var.clone()))?;
                    pre_stmts.push(Expr::new(
                        Span::synthetic(),
                        ExprNode::Assign {
                            target: LValue::Var {
                                id: VarId(0),
                                name: norm_var,
                            },
                            value: norm_expr,
                        },
                    ));
                    Some(cast)
                } else {
                    enum_label_cast(model, c, var_ref(value.clone()))
                }
            })
            .or_else(|| slot.json_dump(var_ref(value.clone())))
            .or_else(|| {
                let enc_input = crate::lower::normalizes::normalized_write(
                    model,
                    &c.name,
                    cast_arg.clone(),
                )
                .unwrap_or_else(|| var_ref(value.clone()));
                slot.encrypt_value(enc_input)
            })
            .unwrap_or_else(|| {
                crate::lower::normalizes::normalized_write(model, &c.name, cast_arg.clone())
                    .unwrap_or(cast_arg)
            });
            // A temporal column is written through its raw setter, as the
            // attrs-hash `update` writes it, with the value normalized to
            // storage text. Assigning the ivar directly left the parse memo
            // (`@__t_<col>`) of an already-read column serving the OLD
            // value, so `update_attribute(:discarded_at, nil)` on a record
            // that had been read came back still discarded; and a `Time`
            // was stored as its `to_s`, not the canonical storage form.
            // Note: `<col>_raw=` itself applies any declared normalizer, so
            // do not run `normalized_write` a second time here.
            let body = if slot.is_temporal() {
                let normalized = slot.format_cast(var_ref(value.clone())).expect("temporal format");
                // An attribute assignment, as `synth_temporal_writer` writes
                // it: every target lowers it, where a bare `x_raw=` Send in
                // value position renders as `return self.x_raw=(…)` in Python.
                Expr::new(
                    Span::synthetic(),
                    ExprNode::Assign {
                        target: LValue::Attr {
                            recv: Expr::new(Span::synthetic(), ExprNode::SelfRef),
                            name: col_storage_name(c),
                        },
                        value: normalized,
                    },
                )
            } else {
                let assign = Expr::new(
                    Span::synthetic(),
                    ExprNode::Assign {
                        target: LValue::Ivar { name: col_storage_name(c) },
                        value: casted_value,
                    },
                );
                if pre_stmts.is_empty() {
                    assign
                } else {
                    pre_stmts.push(assign);
                    Expr::new(Span::synthetic(), ExprNode::Seq { exprs: pre_stmts })
                }
            };
            crate::expr::Arm {
                pattern: crate::expr::Pattern::Lit {
                    value: if ruby_family {
                        Literal::Str { value: c.name.as_str().to_string() }
                    } else {
                        Literal::Sym { value: c.name.clone() }
                    },
                },
                guard: None,
                body,
            }
        })
        .collect();
    let aliased = alias_arms(model, table, &arms);
    arms.extend(aliased);

    // Same armless-`case` gap as the reader right above (empty
    // `table.columns`): nothing to assign, so the natural no-op body is
    // a bare `nil`, discarding both `name` and `value` — Ruby doesn't
    // require a method to use its params, so this stays a legal `[]=`
    // that always and harmlessly declines the write (the actual
    // behavior Rails' own `[]=` has on an unknown attribute: raise, not
    // silently no-op, but THIS method is unreachable in practice — a
    // column-free table has no model code that could call `[]=` with a
    // real column name — so the choice here is simply "parses, does
    // nothing", not an attempt to match Rails' semantics).
    // Same armless-`case` gap as the reader right above (empty
    // `table.columns`): nothing to assign, so the natural no-op body is
    // a bare `nil`, discarding both `name` and `value` — Ruby doesn't
    // require a method to use its params, so this stays a legal `[]=`
    // that always and harmlessly declines the write (the actual
    // behavior Rails' own `[]=` has on an unknown attribute: raise, not
    // silently no-op, but THIS method is unreachable in practice — a
    // column-free table has no model code that could call `[]=` with a
    // real column name — so the choice here is simply "parses, does
    // nothing", not an attempt to match Rails' semantics).
    // An attribute-API name is storage too: `self[:nick] = v` / `write_attribute` store it as Rails' `write_attribute`
    // does, through the attribute's own synthesized writer (its cast, its default marked applied) or, beside a writer
    // the model (or its parent) defines, straight to the storage, which Rails' write does not route through that
    // writer either.
    let mut arms = arms;
    let parents = super::markers::parent_accessor_attributes(&model.body);
    // Not on a strict target: its `[]=` value is the columns' union, which an attribute's type is not part of.
    let attributes = if runtime_relation == super::RuntimeRelation::Present { attribute_api_names(model, table) } else { Vec::new() };
    for attribute in attributes {
        let setter = Symbol::from(format!("{}=", attribute.as_str()));
        let own_writer = super::model_defines_instance_method(model, &setter)
            || super::markers::attr_declared(model, false).contains(&attribute)
            || parents.iter().any(|(n, _, writer)| *n == attribute && *writer);
        let body = if own_writer {
            let store = Expr::new(Span::synthetic(), ExprNode::Assign { target: LValue::Ivar { name: attribute.clone() }, value: var_ref(value.clone()) });
            // A defaulted attribute's default is spent by the write, as its synthesized writer marks it.
            if super::markers::attribute_api_defaults(&model.body).iter().any(|(n, _)| *n == attribute) {
                let applied = Expr::new(
                    Span::synthetic(),
                    ExprNode::Assign {
                        target: LValue::Ivar { name: super::markers::default_applied_ivar(&attribute) },
                        value: Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Bool { value: true } }),
                    },
                );
                Expr::new(Span::synthetic(), ExprNode::Seq { exprs: vec![store, applied] })
            } else {
                store
            }
        } else {
            Expr::new(
                Span::synthetic(),
                ExprNode::Assign {
                    target: LValue::Attr { recv: Expr::new(Span::synthetic(), ExprNode::SelfRef), name: attribute.clone() },
                    value: var_ref(value.clone()),
                },
            )
        };
        arms.push(crate::expr::Arm {
            pattern: crate::expr::Pattern::Lit {
                value: if ruby_family {
                    Literal::Str { value: attribute.as_str().to_string() }
                } else {
                    Literal::Sym { value: attribute }
                },
            },
            guard: None,
            body,
        });
    }
    let body = if arms.is_empty() {
        nil_lit()
    } else {
        Expr::new(
            Span::synthetic(),
            ExprNode::Case {
                scrutinee: if ruby_family {
                    send(var_ref(name.clone()), "to_s", vec![])
                } else {
                    var_ref(name.clone())
                },
                arms,
            },
        )
    };

    // Value/return types are a union of every column's type. Crystal
    // needs the value param annotated with this union so the per-arm
    // `.as(ColTy)` cast is provably reachable from the static type —
    // without it, Crystal narrows `value` to whatever single type
    // call sites pass and refuses casts to other column types. Return
    // is the same union (the case expression yields the assigned
    // value's per-arm type). Other targets either ignore the
    // annotation (Spinel/Ruby) or render the union equivalently.
    let value_ty = column_union_ty(table);
    // The case expression has no `else` arm, so Crystal infers the
    // return as the value-union plus Nil (unmatched name → Nil). Add
    // Nil to the declared return so the annotation matches.
    let return_ty = match &value_ty {
        Ty::Union { variants } => {
            let mut vs = variants.clone();
            vs.push(Ty::Nil);
            Ty::Union { variants: vs }
        }
        single => Ty::Union {
            variants: vec![single.clone(), Ty::Nil].into(),
        },
    };

    MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name: Symbol::from("[]="),
        receiver: MethodReceiver::Instance,
        params: vec![Param::positional(name.clone()), Param::positional(value.clone())],
        body,
        signature: Some(fn_sig(
            vec![(name, index_name_ty(ruby_family)), (value, value_ty)],
            return_ty,
        )),
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
            mutates_self: false,
            block_param: None,
    }
}

/// The literal a column's SCHEMA default names, typed by the COLUMN
/// rather than by how the default was spelled — lobsters declares a
/// decimal column `default: "0.0"`, and the slot wants a float, not
/// that string.
///
/// LIMIT, and it is at ingest rather than here: `parse_column_opts`
/// reads `default:` with `string_value`, so only a STRING literal is
/// captured at all. `default: 0` / `default: true` / `default: -> {
/// … }` arrive as `None` and fall through to the type-zero below,
/// which is the same value for every `default: 0` in the corpus and a
/// DIVERGENCE for lobsters' `default: true` and `default: 1`.
/// Widening the ingest is its own change with its own measurement —
/// it moves those columns' emitted constructors in a second app.
// Not the `||` alone: `new(flag: false)` under `default: true` and `new(n: nil)` under `default: 7` would read back the default.
// `has_default` is the column's starting value, a `default_scope` literal included: `new(active: false)` under `where(active: true)` keeps `false`.
fn overrides_default(model: &Model, col: &Column, has_default: bool, cruby_target: bool) -> bool {
    has_default
        && !ColumnSlot::classify(col, model).is_temporal()
        && (cruby_target
            || matches!(col.col_type, crate::schema::ColumnType::Boolean)
            || matches!(super::ty_of_column_slot(col), Ty::Union { .. }))
}

/// Whether giving `new` this `belongs_to` writes the column: its foreign
/// key, or a polymorphic one's type.
pub(crate) fn belongs_to_writes(assoc: &Association, column: &Symbol) -> bool {
    let Association::BelongsTo { name, foreign_key, polymorphic, foreign_type, .. } = assoc else { return false };
    foreign_key == column
        || (*polymorphic
            && match foreign_type {
                Some(written) => written == column,
                None => column.as_str().strip_suffix("_type") == Some(name.as_str()),
            })
}

/// A default scope read when the relation is built seeds `new` the same
/// way, as Rails' scope attributes do (`all.scope_for_create`): the
/// scope's values now, and a given attribute (nil included) still wins,
/// a foreign key given as its association too.
/// Reading them off a fresh relation reuses the runtime Relation's own
/// rules: inside `unscoped { }` it carries no scope, and only equality
/// values seed (`merge_seedable_scope`), so an array, range or nested
/// hash filters the query and leaves the column unset (Rails 8.1.4).
///
/// ```ruby
/// __rh_scope = Project.all.scope_attributes
/// self.account_id = __rh_scope[:account_id] if __rh_scope.key?(:account_id) && !attrs.key?(:account_id) && !attrs.key?(:account)
/// ```
fn seed_dynamic_scope(
    owner: &ClassId,
    table: &Table,
    model: &Model,
    columns: &[Symbol],
    attrs: &Symbol,
    belongs_to: &[&Association],
) -> Expr {
    let scope_var = Symbol::from("__rh_scope");
    let send = |recv: Expr, method: &str, args: Vec<Expr>| {
        Expr::new(
            Span::synthetic(),
            ExprNode::Send { recv: Some(recv), method: Symbol::from(method), args, block: None, parenthesized: true },
        )
    };
    let mut stmts = vec![Expr::new(
        Span::synthetic(),
        ExprNode::Assign {
            target: LValue::Var { id: VarId(0), name: scope_var.clone() },
            value: send(send(class_const(owner), "all", Vec::new()), "scope_attributes", Vec::new()),
        },
    )];
    for col in &table.columns {
        if !columns.contains(&col.name) {
            continue;
        }
        let has = send(var_ref(scope_var.clone()), "key?", vec![lit_sym(col.name.clone())]);
        let through = belongs_to.iter().filter(|a| belongs_to_writes(a, &col.name)).map(|a| a.name());
        let cond = std::iter::once(&col.name).chain(through).fold(has, |cond, key| {
            let given = send(var_ref(attrs.clone()), "key?", vec![lit_sym(key.clone())]);
            let not_given = with_ty(
                Expr::new(
                    Span::synthetic(),
                    ExprNode::Send { recv: Some(given), method: Symbol::from("!"), args: vec![], block: None, parenthesized: false },
                ),
                Ty::Bool,
            );
            with_ty(
                Expr::new(
                    Span::synthetic(),
                    ExprNode::BoolOp { op: BoolOpKind::And, surface: BoolOpSurface::default(), left: cond, right: not_given },
                ),
                Ty::Bool,
            )
        });
        let value = Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(var_ref(scope_var.clone())),
                method: Symbol::from("[]"),
                args: vec![lit_sym(col.name.clone())],
                block: None,
                parenthesized: false,
            },
        );
        // A temporal column's storage slot holds the DB text, and the
        // scope's value is a Time, so it goes through the public writer,
        // which formats it — as Rails' own `scope_for_create` assignment
        // does. Written raw, the reader parsed a Time as text.
        let setter = if ColumnSlot::classify(col, model).is_temporal() {
            Symbol::from(format!("{}=", col.name.as_str()))
        } else {
            col_storage_setter(col)
        };
        let assign = Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(self_ref()),
                method: setter,
                args: vec![value],
                block: None,
                parenthesized: false,
            },
        );
        stmts.push(Expr::new(Span::synthetic(), ExprNode::If { cond, then_branch: assign, else_branch: nil_lit() }));
    }
    seq(stmts)
}

// Not a new shape: the same `attrs.key?` guarded write `synth_update_hash` emits, which every target already compiles.
fn app_defines_writer(model: &Model, column: &Symbol) -> bool {
    let writer = format!("{}=", column.as_str());
    model.methods().any(|m| {
        m.receiver == crate::dialect::MethodReceiver::Instance
            && matches!(m.kind, crate::dialect::AccessorKind::Method)
            && !m.name_span.is_synthetic()
            && m.name.as_str() == writer
    })
}

fn given_value_assign(col: &Column, attrs: &Symbol, value: Expr) -> Expr {
    let assign = Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: Some(self_ref()),
            method: col_storage_setter(col),
            args: vec![value],
            block: None,
            parenthesized: false,
        },
    );
    let cond = Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: Some(var_ref(attrs.clone())),
            method: Symbol::from("key?"),
            args: vec![lit_sym(col.name.clone())],
            block: None,
            parenthesized: true,
        },
    );
    Expr::new(Span::synthetic(), ExprNode::If { cond, then_branch: assign, else_branch: nil_lit() })
}

// Not the schema's alone: `enum :status, …, default: :active` is the value Rails gives an unset attribute, over the column default.
fn column_default_literal(model: &Model, col: &Column) -> Option<Expr> {
    match model.enum_defaults.get(&col.name) {
        Some(Literal::Int { value }) => Some(lit_int(*value)),
        Some(Literal::Str { value }) => Some(lit_str(value.clone())),
        _ => schema_default_literal(col),
    }
}

fn schema_default_literal(col: &Column) -> Option<Expr> {
    use crate::schema::ColumnType;
    // Rails extracts quoted SQL literals before classifying default functions.
    if let Some(sql) = col.default_expression.as_deref().filter(|_| col.computed_default().is_none()) {
        if let Some(inner) = sql.strip_prefix('\'').and_then(|rest| rest.strip_suffix('\'')) {
            return Some(lit_str(inner.replace("''", "'")));
        }
    }
    let raw = col.stored_default()?;
    if col.array_stored {
        // The array default ingest keeps (`[]`, `[0]`, `["a"]`, as JSON):
        // a fresh Array of the column's element type, with its elements.
        let elements = match serde_json::from_str::<serde_json::Value>(raw).ok()? {
            serde_json::Value::Array(elements) => elements,
            _ => return None,
        };
        let elements = elements
            .iter()
            .map(|e| match e {
                serde_json::Value::String(s) => Some(lit_str(s.clone())),
                _ => e.as_i64().map(lit_int),
            })
            .collect::<Option<Vec<_>>>()?;
        return Some(with_ty(
            Expr::new(Span::synthetic(), ExprNode::Array { elements, style: ArrayStyle::Brackets }),
            super::ty_of_column_slot(col),
        ));
    }
    let raw = &raw.to_string();
    match &col.col_type {
        ColumnType::String { .. } | ColumnType::Text | ColumnType::Hstore => Some(lit_str(raw.clone())),
        ColumnType::Integer | ColumnType::BigInt => raw.parse::<i64>().ok().map(lit_int),
        ColumnType::Float | ColumnType::Decimal { .. } => {
            raw.parse::<f64>().ok().map(|value| {
                with_ty(
                    Expr::new(Span::synthetic(), ExprNode::Lit { value: Literal::Float { value } }),
                    Ty::Float,
                )
            })
        }
        ColumnType::Boolean => match raw.as_str() {
            "true" | "t" | "1" => Some(with_ty(
                Expr::new(
                    Span::synthetic(),
                    ExprNode::Lit { value: Literal::Bool { value: true } },
                ),
                Ty::Bool,
            )),
            "false" | "f" | "0" => Some(with_ty(
                Expr::new(
                    Span::synthetic(),
                    ExprNode::Lit { value: Literal::Bool { value: false } },
                ),
                Ty::Bool,
            )),
            _ => None,
        },
        ColumnType::Json | ColumnType::Jsonb => serde_json::from_str::<serde_json::Value>(raw)
            .ok()
            .map(|_| lit_str(raw.clone())),
        ColumnType::Date | ColumnType::DateTime | ColumnType::Time | ColumnType::Clock => col.temporal_default().map(lit_str),
        // Binary and reference defaults are SQL expressions as often as they are literals.
        _ => None,
    }
}

/// Synth a type-appropriate default literal — used by
/// `synth_initialize` to back `attrs[:col] || <default>`. The result
/// is the value the column ivar receives when the constructor is
/// called without that key (Ruby `Article.new`, no args). Matches the
/// Rails ApplicationRecord convention (empty string for Str-shaped
/// columns including Time/DateTime stored as ISO strings, 0 for
/// Int/Float, false for Bool); Union-typed columns fall back to the
/// first variant's default.
fn default_literal_for_ty(ty: &Ty) -> Expr {
    use crate::expr::Literal;
    match ty {
        Ty::Str | Ty::Sym => lit_str(String::new()),
        Ty::Int => lit_int(0),
        Ty::Float => with_ty(
            Expr::new(
                Span::synthetic(),
                ExprNode::Lit { value: Literal::Float { value: 0.0 } },
            ),
            Ty::Float,
        ),
        Ty::Bool => with_ty(
            Expr::new(
                Span::synthetic(),
                ExprNode::Lit { value: Literal::Bool { value: false } },
            ),
            Ty::Bool,
        ),
        Ty::Hash { .. } => with_ty(
            Expr::new(Span::synthetic(), ExprNode::Hash { entries: Vec::new(), kwargs: false }),
            ty.clone(),
        ),
        Ty::Array { .. } => with_ty(
            Expr::new(
                Span::synthetic(),
                ExprNode::Array {
                    elements: Vec::new(),
                    style: crate::expr::ArrayStyle::default(),
                },
            ),
            ty.clone(),
        ),
        // Union / other: fall back to nil; strict targets handle the
        // residual but no current column type lands here.
        _ => nil_lit(),
    }
}

fn column_union_ty(table: &Table) -> Ty {
    use std::collections::BTreeSet;
    let mut variants: Vec<Ty> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for col in &table.columns {
        let ty = ty_of_column(&col.col_type);
        let key = format!("{ty:?}");
        if seen.insert(key) {
            variants.push(ty);
        }
    }
    if variants.len() == 1 {
        variants.into_iter().next().unwrap()
    } else {
        Ty::Union { variants: variants.into() }
    }
}

/// Typed-Params update: takes the per-resource `<Resource>Params`
/// (typed slots for each permitted field) and assigns through the
/// model's `attr_writer` per field, **skipping fields whose value is
/// nil on the params object** (PATCH-style partial-update semantics).
///
/// The skip-nil pattern lets two construction shapes coexist:
///   - Controller path: `<Resource>Params.from_raw(@params)` populates
///     every field (defaults to `""` via `params.fetch(:k, "")`), so
///     `update` writes them all.
///   - Programmatic/test path: `<Resource>Params.new` followed by
///     selective setter calls leaves unset fields nil, and `update`
///     skips them — preserving Rails' partial-update idiom
///     (`record.update(title: "Renamed")` doesn't clobber body).
///
/// Save, return Bool.
/// `raise … if p.rh_multiparameter_unsupported ||
/// Params.any_of(p.rh_multiparameter_fields, [<uncastable fields>])`,
/// first, before anything is assigned.
///
/// On a schema-backed model, a multiparameter key (`name(1)`) reaches
/// the params object as Rails' own value for a String or Text attribute —
/// the text of its parts Hash, `runtime/ruby/params.rb` — so validations
/// and saves receive the same value as Rails. Other attributes cast that
/// Hash their own way (a date column builds a Date), and some shapes are
/// not reproduced at all; those records are refused before they change.
/// A tableless ActiveModel form has no multiparameter assignment path to
/// reproduce.
fn multiparameter_guard(
    model: &crate::dialect::Model,
    table: Option<&Table>,
    fields: &[Symbol],
    p: &Symbol,
    doing: &str,
) -> Expr {
    use crate::lower::controller_to_library::params::{
        multiparameter_fields_field, multiparameter_unsupported_field,
    };
    let secure = crate::lower::secure_password::secure_password_attr(&model.body);
    let castable = |field: &Symbol| {
        let Some(table) = table else { return false };
        if let Some(attr) = &secure {
            let a = attr.as_str();
            let f = field.as_str();
            if f == a || f == format!("{a}_confirmation") || f == format!("{a}_challenge") {
                return true;
            }
        }
        table.columns.iter().any(|c| {
            c.name == *field
                && matches!(
                    c.col_type,
                    crate::schema::ColumnType::String { .. }
                        | crate::schema::ColumnType::Text
                        | crate::schema::ColumnType::Date
                        | crate::schema::ColumnType::DateTime
                        | crate::schema::ColumnType::Time
                        | crate::schema::ColumnType::Clock
                )
        })
    };
    let read = |field: Symbol, ty: Ty| {
        with_ty(
            Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: Some(var_ref(p.clone())),
                    method: field,
                    args: Vec::new(),
                    block: None,
                    parenthesized: false,
                },
            ),
            ty,
        )
    };
    let mut cond = read(multiparameter_unsupported_field(), Ty::Bool);
    let temporal: Vec<Expr> = fields
        .iter()
        .filter(|f| {
            use crate::schema::ColumnType;
            table.is_some_and(|t| t.columns.iter().any(|c| c.name == **f && matches!(c.col_type, ColumnType::Date | ColumnType::DateTime | ColumnType::Time | ColumnType::Clock)))
        })
        .map(|f| with_ty(lit_str(f.as_str().to_string()), Ty::Str))
        .collect();
    if !temporal.is_empty() {
        let strs = Ty::Array { elem: std::sync::Arc::new(Ty::Str) };
        let named = with_ty(Expr::new(Span::synthetic(), ExprNode::Array { elements: temporal, style: Default::default() }), strs.clone());
        cond = with_ty(
            Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: Some(Expr::new(Span::synthetic(), ExprNode::Const { path: vec![Symbol::from("Params")] })),
                    method: Symbol::from("multiparameter_refused"),
                    args: vec![read(multiparameter_fields_field(), strs), cond, named],
                    block: None,
                    parenthesized: true,
                },
            ),
            Ty::Bool,
        );
    }
    let uncastable: Vec<Expr> = fields
        .iter()
        .filter(|f| !castable(f))
        .map(|f| with_ty(lit_str(f.as_str().to_string()), Ty::Str))
        .collect();
    if !uncastable.is_empty() {
        let strs = Ty::Array { elem: std::sync::Arc::new(Ty::Str) };
        let any = with_ty(
            Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: Some(Expr::new(Span::synthetic(), ExprNode::Const { path: vec![Symbol::from("Params")] })),
                    method: Symbol::from("any_of"),
                    args: vec![
                        read(multiparameter_fields_field(), strs.clone()),
                        with_ty(
                            Expr::new(Span::synthetic(), ExprNode::Array { elements: uncastable, style: Default::default() }),
                            strs,
                        ),
                    ],
                    block: None,
                    parenthesized: true,
                },
            ),
            Ty::Bool,
        );
        cond = with_ty(
            Expr::new(
                Span::synthetic(),
                ExprNode::BoolOp { op: crate::expr::BoolOpKind::Or, surface: Default::default(), left: cond, right: any },
            ),
            Ty::Bool,
        );
    }
    // A date, time or datetime field's parts are checked before anything is assigned, as the String fields' are.
    for field in fields {
        let Some(col) = table.and_then(|t| t.columns.iter().find(|c| c.name == *field)) else { continue };
        let kind = match col.col_type {
            crate::schema::ColumnType::Date => "date",
            crate::schema::ColumnType::DateTime => "datetime",
            crate::schema::ColumnType::Time | crate::schema::ColumnType::Clock => "time",
            _ => continue,
        };
        let params = || Expr::new(Span::synthetic(), ExprNode::Const { path: vec![Symbol::from("Params")] });
        let strs = Ty::Array { elem: std::sync::Arc::new(Ty::Str) };
        let given = with_ty(
            Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: Some(params()),
                    method: Symbol::from("any_of"),
                    args: vec![
                        read(multiparameter_fields_field(), strs.clone()),
                        with_ty(
                            Expr::new(
                                Span::synthetic(),
                                ExprNode::Array { elements: vec![with_ty(lit_str(field.as_str().to_string()), Ty::Str)], style: Default::default() },
                            ),
                            strs,
                        ),
                    ],
                    block: None,
                    parenthesized: true,
                },
            ),
            Ty::Bool,
        );
        let refusal = with_ty(
            Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: Some(params()),
                    method: Symbol::from("multiparameter_temporal_refusal"),
                    args: vec![read(field.clone(), Ty::Str), with_ty(lit_str(kind.to_string()), Ty::Str)],
                    block: None,
                    parenthesized: true,
                },
            ),
            Ty::Str,
        );
        let refused = with_ty(
            Expr::new(
                Span::synthetic(),
                ExprNode::Send { recv: Some(refusal), method: Symbol::from("!="), args: vec![with_ty(lit_str(String::new()), Ty::Str)], block: None, parenthesized: false },
            ),
            Ty::Bool,
        );
        let this = with_ty(
            Expr::new(Span::synthetic(), ExprNode::BoolOp { op: crate::expr::BoolOpKind::And, surface: Default::default(), left: given, right: refused }),
            Ty::Bool,
        );
        cond = with_ty(
            Expr::new(Span::synthetic(), ExprNode::BoolOp { op: crate::expr::BoolOpKind::Or, surface: Default::default(), left: cond, right: this }),
            Ty::Bool,
        );
    }
    Expr::new(
        Span::synthetic(),
        ExprNode::If { cond, then_branch: multiparameter_refusal(&model.name, doing), else_branch: nil_lit() },
    )
}

/// `raise("…")` for a record built from a multiparameter key whose
/// Rails value is not reproduced. A message raise (`RuntimeError`), the
/// one form every target's emitter renders.
fn multiparameter_refusal(owner: &ClassId, doing: &str) -> Expr {
    let text = format!(
        "{} {doing} from a multiparameter key (`attr(N)`) is not modeled for this attribute or value: roundhouse reproduces Rails' value only for a String, Text, date, time or datetime attribute whose parts are plain text or integers",
        owner.0.as_str()
    );
    Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: None,
            method: Symbol::from("raise"),
            args: vec![with_ty(lit_str(text), Ty::Str)],
            block: None,
            parenthesized: true,
        },
    )
}

fn synth_update_typed(
    model: &crate::dialect::Model,
    fields: &[Symbol],
    assocs: &[PermittedAssoc],
    table: &Table,
    spec: &crate::lower::controller_to_library::params::ParamsSpec,
    name: Symbol,
    write: TypedWrite,
) -> MethodDef {
    let owner = &model.name;
    let p = Symbol::from("p");

    let mut stmts: Vec<Expr> = Vec::new();
    for field in fields {
        let p_field = Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(var_ref(p.clone())),
                method: field.clone(),
                args: Vec::new(),
                block: None,
                parenthesized: false,
            },
        );
        // "Did the request provide this?" is the params class's own
        // flag — a value slot can't answer it, because a blank `""` and
        // an absent key are different facts Rails keeps apart.
        let nil_check = {
            Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: Some(Expr::new(
                        Span::synthetic(),
                        ExprNode::Send {
                            recv: Some(var_ref(p.clone())),
                            method:
                                crate::lower::controller_to_library::params::provided_field(field),
                            args: Vec::new(),
                            block: None,
                            parenthesized: false,
                        },
                    )),
                    method: Symbol::from("!"),
                    args: Vec::new(),
                    block: None,
                    parenthesized: false,
                },
            )
        };
        let assign_call = params_field_assign(model, Some(table), spec, field, self_ref(), p_field);
        // `if p.<field>.nil? then nil else self.<field>= p.<field> end`
        // — equivalent to `self.<field> = p.<field> unless p.<field>.nil?`.
        stmts.push(Expr::new(
            Span::synthetic(),
            ExprNode::If {
                cond: nil_check,
                then_branch: nil_lit(),
                else_branch: assign_call,
            },
        ));
    }

    for assoc in assocs {
        stmts.push(assoc_write(owner, assoc, &p));
    }

    let doing = if matches!(write, TypedWrite::Assign) { "assigning" } else { "updating" };
    stmts.insert(0, multiparameter_guard(model, Some(table), fields, &p, doing));

    let params_ty = Ty::Class { id: spec.class_id.clone(), args: vec![].into() };
    let ret_ty = match write {
        TypedWrite::Update { bang } => {
            stmts.push(Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: None,
                    method: Symbol::from(if bang { "save!" } else { "save" }),
                    args: Vec::new(),
                    block: None,
                    parenthesized: false,
                },
            ));
            if bang {
                // update! returns the record — an explicit self read, not
                // save!'s Base-typed return (strict targets type the
                // difference).
                stmts.push(Expr::new(Span::synthetic(), ExprNode::SelfRef));
                Ty::Class { id: owner.clone(), args: vec![].into() }
            } else {
                Ty::Bool
            }
        }
        // Answers `p`, not the record: `record.attributes = x` evaluates to `x`.
        TypedWrite::Assign => {
            stmts.push(var_ref(p.clone()));
            params_ty.clone()
        }
    };
    MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name,
        receiver: MethodReceiver::Instance,
        params: vec![Param::positional(p.clone())],
        body: seq(stmts),
        signature: Some(fn_sig(vec![(p, params_ty)], ret_ty)),
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
            mutates_self: false,
            block_param: None,
    }
}

fn assoc_write(owner: &ClassId, assoc: &PermittedAssoc, p: &Symbol) -> Expr {
    let send = |recv: Option<Expr>, method: &str, args: Vec<Expr>| {
        Expr::new(
            Span::synthetic(),
            ExprNode::Send { recv, method: Symbol::from(method), args, block: None, parenthesized: false },
        )
    };
    let read = || send(Some(var_ref(p.clone())), assoc.name.as_str(), Vec::new());
    let assign = send(
        Some(self_ref()),
        &format!("{}=", assoc.name.as_str()),
        vec![send(Some(read()), "to_a", Vec::new())],
    );
    let holds_strings = match &assoc.field_ty {
        Ty::Union { variants } => variants.iter().any(|v| !is_records_of(v, &assoc.target)),
        other => !is_records_of(other, &assoc.target),
    };
    // Raised rather than skipped: Rails' writer raises AssociationTypeMismatch on the request's Strings.
    let write = if holds_strings {
        let relation = Expr::new(
            Span::synthetic(),
            ExprNode::Const { path: vec![Symbol::from("ActiveRecord"), Symbol::from("Relation")] },
        );
        let mismatch = format!(
            "{}#{}= takes {} records (ActiveRecord::AssociationTypeMismatch): the permitted `{}` still holds the request's values",
            owner.0.as_str(),
            assoc.name.as_str(),
            assoc.target.0.as_str(),
            assoc.name.as_str(),
        );
        Expr::new(
            Span::synthetic(),
            ExprNode::If {
                cond: send(Some(read()), "is_a?", vec![relation]),
                then_branch: assign,
                else_branch: Expr::new(
                    Span::synthetic(),
                    ExprNode::Send {
                        recv: None,
                        method: Symbol::from("raise"),
                        args: vec![with_ty(lit_str(mismatch), Ty::Str)],
                        block: None,
                        parenthesized: true,
                    },
                ),
            },
        )
    } else {
        assign
    };
    let provided = send(
        Some(var_ref(p.clone())),
        crate::lower::controller_to_library::params::provided_field(&assoc.name).as_str(),
        Vec::new(),
    );
    Expr::new(
        Span::synthetic(),
        ExprNode::If { cond: send(Some(provided), "!", Vec::new()), then_branch: nil_lit(), else_branch: write },
    )
}

fn is_records_of(ty: &Ty, target: &ClassId) -> bool {
    match ty {
        Ty::Relation { of } => of == target,
        Ty::Array { elem } => matches!(&**elem, Ty::Class { id, .. } if id == target),
        _ => false,
    }
}

// A field that can hold only the request's Strings is left out: Rails would raise on every value it could carry.
pub(super) fn permitted_assocs(
    model: &Model,
    through_joins: &super::associations::ThroughJoins,
    spec: &crate::lower::controller_to_library::params::ParamsSpec,
) -> Vec<PermittedAssoc> {
    use crate::lower::controller_to_library::params::field_ty;
    let mut out = Vec::new();
    for assoc in model.associations() {
        let Association::HasMany { name, target, through: Some(_), .. } = assoc else { continue };
        if !spec.fields.contains(name)
            || !through_joins.writer(name)
            || super::model_defines_writer(model, name)
        {
            continue;
        }
        let field_ty = field_ty(spec, name);
        let variants: Vec<Ty> = match &field_ty {
            Ty::Union { variants } => variants.iter().cloned().collect(),
            other => vec![other.clone()],
        };
        let relation = variants.iter().any(|v| matches!(v, Ty::Relation { of } if of == target));
        let record_array = variants.iter().any(|v| is_records_of(v, target) && matches!(v, Ty::Array { .. }));
        let only_records = variants.iter().all(|v| is_records_of(v, target));
        if only_records || (relation && !record_array) {
            out.push(PermittedAssoc { name: name.clone(), target: target.clone(), field_ty });
        }
    }
    out
}

/// Rails-shaped `update(attrs)` / `update!(attrs)` — an attribute Hash
/// over the model's WRITABLE surface, saved.
///
/// The field list is [`writable_field_set`], not `table.columns`: Rails'
/// `update` assigns through public writers, and a model's writers are
/// wider than its schema. campfire's `users(:david).update(password:
/// "…")` writes a `has_secure_password` virtual with no column behind
/// it; `Message.update(body: …)` writes a `has_rich_text` attr whose
/// markup lives in another table. Iterating columns alone did not fail
/// on those — it silently DROPPED them, so `assert users(:david).valid?`
/// passed having tested nothing. A hollow green is worse than the red,
/// which is why an unwritable key is now a diagnostic (see
/// `report_unwritable_update_keys`) rather than a quiet no-op.
///
/// Every statement shape here is lifted verbatim from
/// [`synth_initialize`] — the same `attrs[:k] || <default>` slot write,
/// the same two-step temporal normalize through `format_db_time`, the
/// same `Cast`-to-target `.id` write for a `belongs_to` object key. That
/// is deliberate: those shapes are the ones all eleven targets already
/// compile for mass assignment, so `update` introduces no new emit
/// surface. The one addition is the enclosing `attrs.key?(:k)` guard —
/// `update` is PATCH-shaped, and a key the caller omitted must not
/// overwrite the stored value with a type default.
///
/// `update!` differs only in the tail: `save!` (Base raises on invalid)
/// and an explicit `self` read, so the call's value keeps the concrete
/// model type instead of `save!`'s Base-typed return.
/// Every name the model is assigned through other than a column: the
/// `writable_field_set` virtuals (`attr_accessor` / `attr_writer`,
/// `typed_store` attrs, the Attributes API, `has_secure_password`'s
/// plaintext keys, `has_rich_text` attrs) and each public hand-written
/// `def <field>=`. `writable_field_set` deliberately leaves the
/// hand-written writers out (its callers hold a field name and ask
/// `model_defines_writer` per field), but mass assignment has to
/// ENUMERATE, and a user-defined writer is exactly as assignable as a
/// synthesized one (lobsters' `def category_name=`; `permit_writer_filter`
/// holds the pair together). A `belongs_to` name is in the set too; the
/// callers that route it differently skip it themselves.
/// The has_many and has_one names `new(attrs)` assigns through the association's writer: a through association's
/// collection writer, an autosaved has_one's, or one the model defines (`ingest::has_one_write` writes it there).
fn associations_assigned_by_writer(
    model: &Model,
    through_joins: &super::associations::ThroughJoins,
    runtime_relation: super::RuntimeRelation,
) -> Vec<Symbol> {
    let defined = |name: &Symbol| super::associations::model_defines_instance_method(model, &Symbol::from(format!("{}=", name.as_str())));
    model
        .associations()
        .filter_map(|assoc| match assoc {
            Association::HasMany { name, .. } if through_joins.writer(name) || defined(name) => Some(name.clone()),
            Association::HasOne { name, through: None, .. } if runtime_relation == super::RuntimeRelation::Present && defined(name) => Some(name.clone()),
            _ => None,
        })
        .chain(autosaved_has_ones(model, runtime_relation))
        .collect()
}

/// A has_one whose writer the shared lowerer synthesizes. Not on a strict target, where the slot it is handed is untyped.
fn autosaved_has_ones(model: &Model, runtime_relation: super::RuntimeRelation) -> Vec<Symbol> {
    if runtime_relation != super::RuntimeRelation::Present {
        return Vec::new();
    }
    model
        .associations()
        .filter_map(|assoc| match assoc {
            Association::HasOne { name, autosave: true, through: None, .. }
                if !super::associations::model_defines_instance_method(model, &Symbol::from(format!("{}=", name.as_str()))) =>
            {
                Some(name.clone())
            }
            _ => None,
        })
        .collect()
}

/// Whether the attributes are assigned in the order they are given: a writer the app defines, in the model or in what the
/// model's records have besides, may write a column too.
fn assigns_in_turn(model: &Model, table: &Table, runtime_relation: super::RuntimeRelation) -> bool {
    runtime_relation == super::RuntimeRelation::Present
        && (super::has_writer_elsewhere(&model.name, None)
            || virtual_writer_fields(model, table)
                .iter()
                .any(|field| super::associations::model_defines_instance_method(model, &Symbol::from(format!("{}=", field.as_str()))))
            || table.columns.iter().any(|col| app_defines_writer(model, &col.name)))
}

fn virtual_writer_fields(model: &Model, table: &Table) -> std::collections::BTreeSet<Symbol> {
    let mut virtuals = super::writable_field_set(model, table);
    // A module's public writer is assignable too (Devise's `DatabaseAuthenticatable#password=`): Rails assigns through `public_send`.
    for module in crate::analyze::model_includes(model) {
        for writer in super::included_module_writers(module.0.as_str()) {
            // One the model redefines is taken below, where it is public.
            if !super::model_defines_writer(model, &writer) {
                virtuals.insert(writer);
            }
        }
    }
    for item in &model.body {
        let crate::dialect::ModelBodyItem::Method { method, .. } = item else { continue };
        // Rails assigns through `public_send`: a private or protected
        // writer is not a mass-assignment key.
        if method.receiver != MethodReceiver::Instance
            || method.visibility != crate::dialect::MethodVisibility::Public
        {
            continue;
        }
        // An identifier writer only: `==`, `!=`, `[]=` and `<=` end in
        // `=` too, and name no attribute.
        let Some(base) = method.name.as_str().strip_suffix('=') else { continue };
        let mut chars = base.chars();
        if chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            virtuals.insert(Symbol::from(base));
        }
    }
    virtuals.retain(|field| !table.columns.iter().any(|c| c.name == *field));
    virtuals
}

/// The writer `attributes=` calls for `col` and the value it hands it: the
/// column's public writer, with `value` as given where the app wrote it and
/// otherwise cast as ActiveModel casts it for the column whatever its type.
/// `None` for a private hand-written writer,
/// which `attributes=` does not reach.
fn mass_assigned_column(model: &Model, col: &Column, value: Expr) -> Option<(String, Expr)> {
    let setter = format!("{}=", col.name.as_str());
    let source = model.body.iter().find_map(|item| match item {
        crate::dialect::ModelBodyItem::Method { method, .. }
            if method.receiver == MethodReceiver::Instance
                && method.name.as_str() == setter =>
        {
            Some(method)
        }
        _ => None,
    });
    if source
        .is_some_and(|method| method.visibility != crate::dialect::MethodVisibility::Public)
    {
        return None;
    }
    let slot = ColumnSlot::classify(col, model);
    let argument = if source.is_some() || app_writer_casts_below(model, col) || slot.is_json() || col.array {
        value
    } else if crate::lower::has_json::column_assign(
        model,
        &col.name,
        value.clone(),
        super::ty_of_column_slot(col),
    )
    .is_some()
    {
        value
    } else if slot.is_temporal() {
        Expr::new(
            Span::synthetic(),
            ExprNode::Cast {
                value,
                target_ty: slot.temporal_writer_types().expect("temporal column").0,
            },
        )
    } else if enum_setter_value(model, col, value.clone()).is_some() {
        value
    } else if matches!(col.col_type, crate::schema::ColumnType::Decimal { .. }) && DECIMAL_READS.with(std::cell::Cell::get) {
        // The writer casts it itself, a Rational too, whose text is no number.
        value
    } else {
        active_support_cast(col, value)
    };
    Some((setter, argument))
}

/// `value` as Rails casts it for `col`: a blank is no number and no boolean.
fn active_support_cast(col: &Column, value: Expr) -> Expr {
    let cast = match ty_of_column(&col.col_type) {
        Ty::Int if matches!(col.col_type, crate::schema::ColumnType::BigInt) => "cast_bigint",
        Ty::Int => "cast_integer",
        Ty::Float => "cast_float",
        Ty::Bool => "cast_boolean",
        _ => "cast_string",
    };
    with_ty(
        Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(class_const(&ClassId(Symbol::from("ActiveSupport")))),
                method: Symbol::from(cast),
                args: vec![value],
                block: None,
                parenthesized: true,
            },
        ),
        super::ty_of_column_slot(col),
    )
}

/// Whether `col` has a writer of the app's, in the model or in what its records have besides, that is handed the value as
/// it was given, and the generated one that stores what it hands on (`super`, `_write_<col>_raw`) casts it. A text's
/// casts on Ruby and JRuby alone, and not a primary key's.
pub(crate) fn app_writer_casts_below(model: &Model, col: &Column) -> bool {
    use crate::schema::ColumnType;
    let text = || {
        let slot = ColumnSlot::classify(col, model);
        !crate::emit::ruby::expr::spinel_app_emit_enabled()
            && !col.primary_key
            && matches!(col.col_type, ColumnType::String { .. } | ColumnType::Text)
            && (app_defines_writer(model, &col.name) || !super::writes_over_parents(&model.name))
            // A coder's text or a ciphertext: its writer makes that of what it is given.
            && !slot.is_json()
            && slot.encrypt_value(nil_lit()).is_none()
    };
    reads_decimals()
        && !col.array
        && !model.enums.contains_key(&col.name)
        && (matches!(ty_of_column(&col.col_type), Ty::Int | Ty::Float | Ty::Bool) || text())
        && (app_defines_writer(model, &col.name) || super::has_writer_elsewhere(&model.name, Some(&col.name)))
}

/// `def _columns_written_by_app; [:code]; end`: of a name given twice, the columns whose writer is called for each value.
fn synth_columns_written_by_app(owner: &ClassId, model: &Model, table: &Table) -> Option<MethodDef> {
    if crate::emit::ruby::expr::spinel_app_emit_enabled() {
        return None;
    }
    let written: Vec<String> = table
        .columns
        .iter()
        .filter(|col| app_defines_writer(model, &col.name) || super::has_writer_elsewhere(&model.name, Some(&col.name)))
        .map(|col| format!(":{}", col.name.as_str()))
        .collect();
    if written.is_empty() {
        return None;
    }
    let source = format!("def _columns_written_by_app\n  [{}]\nend\n", written.join(", "));
    let mut method = crate::runtime_src::parse_methods(&source).expect("the list of columns parses").pop()?;
    method.enclosing_class = Some(owner.0.clone());
    Some(method)
}

fn synth_mass_attribute_writer(model: &Model, table: &Table, through_joins: &super::associations::ThroughJoins) -> MethodDef {
    let name = Symbol::from("name");
    let value = Symbol::from("value");
    let raw = || with_ty(var_ref(value.clone()), Ty::Untyped);
    let send = |recv: Expr, method: &str, args: Vec<Expr>| {
        Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(recv),
                method: Symbol::from(method),
                args,
                block: None,
                parenthesized: true,
            },
        )
    };
    let mut writes = Vec::new();
    for col in &table.columns {
        let Some((writer, argument)) = mass_assigned_column(model, col, raw()) else { continue };
        // Spinel's generated writer takes a Date or a Time alone, the Ruby family's a String too.
        let logical = (crate::emit::ruby::expr::spinel_app_emit_enabled() && !app_defines_writer(model, &col.name))
            .then(|| ColumnSlot::classify(col, model).logical_cast(raw()))
            .flatten();
        let argument = logical.unwrap_or(argument);
        writes.push((col.name.clone(), send(self_ref(), &writer, vec![argument])));
    }
    for field in virtual_writer_fields(model, table) {
        let setter = format!("{}=", field.as_str());
        let private = model.body.iter().any(|item| {
            matches!(item,
            crate::dialect::ModelBodyItem::Method { method, .. }
                if method.receiver == MethodReceiver::Instance && method.name.as_str() == setter
                    && method.visibility != crate::dialect::MethodVisibility::Public)
        });
        if !private {
            writes.push((field, send(self_ref(), &setter, vec![raw()])));
        }
    }
    // `update(tag_ids: [...])`.
    for field in super::associations::through_ids_writer_fields(model, through_joins, super::RuntimeRelation::Present) {
        let setter = format!("{}=", field.as_str());
        writes.push((field, send(self_ref(), &setter, vec![raw()])));
    }
    for name in autosaved_has_ones(model, super::RuntimeRelation::Present) {
        let setter = format!("{}=", name.as_str());
        writes.push((name, send(self_ref(), &setter, vec![raw()])));
    }
    let unknown = send(
        self_ref(),
        "_unknown_mass_attribute",
        vec![var_ref(name.clone())],
    );
    let mut body = send(self_ref(), "_assign_undeclared_attribute", vec![var_ref(name.clone()), raw()]);
    for (field, write) in writes.into_iter().rev() {
        let public = with_ty(
            send(
                self_ref(),
                "respond_to?",
                vec![lit_sym(Symbol::from(format!("{}=", field.as_str())))],
            ),
            Ty::Bool,
        );
        let write = Expr::new(
            Span::synthetic(),
            ExprNode::If {
                cond: public,
                then_branch: write,
                else_branch: unknown.clone(),
            },
        );
        let cond = with_ty(
            send(
                var_ref(name.clone()),
                "==",
                vec![lit_str(field.as_str().to_string())],
            ),
            Ty::Bool,
        );
        body = Expr::new(
            Span::synthetic(),
            ExprNode::If {
                cond,
                then_branch: write,
                else_branch: body,
            },
        );
    }
    MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: Span::synthetic(),
        name: Symbol::from("_assign_mass_attribute"),
        receiver: MethodReceiver::Instance,
        params: vec![
            Param::positional(name.clone()),
            Param::positional(value.clone()),
        ],
        body: seq(vec![body, nil_lit()]),
        signature: Some(fn_sig(vec![(name, Ty::Str), (value, Ty::Untyped)], Ty::Nil)),
        effects: EffectSet::default(),
        enclosing_class: Some(model.name.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
        mutates_self: true,
        block_param: None,
    }
}

/// `_each_attribute_given(given) { |name, from| _assign_mass_attribute(name.to_s, from[name]) }`, but for the names of `apart`, assigned by its own.
// Not `_each_attribute_in_turn`: a relation's own values come in the same Hash, and Rails assigns those first.
fn assign_given_in_turn(given: &Symbol, mut before: Vec<Expr>, apart: Vec<(Symbol, Expr)>) -> Expr {
    let syn = |node| Expr::new(Span::synthetic(), node);
    let key = Symbol::from("__rh_name");
    let key_ref = || syn(ExprNode::Var { id: crate::ident::VarId(0), name: key.clone() });
    let call = |recv, method: &str, args, block| syn(ExprNode::Send { recv, method: Symbol::from(method), args, block, parenthesized: true });
    let value = syn(ExprNode::Send { recv: Some(var_ref(given.clone())), method: Symbol::from("[]"), args: vec![key_ref()], block: None, parenthesized: false });
    let text = with_ty(syn(ExprNode::Send { recv: Some(key_ref()), method: Symbol::from("to_s"), args: vec![], block: None, parenthesized: false }), Ty::Str);
    let assign = call(Some(self_ref()), "_assign_mass_attribute", vec![text, value], None);
    let mut arms: Vec<crate::expr::Arm> = apart
        .into_iter()
        .map(|(name, body)| crate::expr::Arm { pattern: crate::expr::Pattern::Lit { value: Literal::Sym { value: name } }, guard: None, body })
        .collect();
    let body = if arms.is_empty() {
        assign
    } else {
        arms.push(crate::expr::Arm { pattern: crate::expr::Pattern::Wildcard, guard: None, body: assign });
        syn(ExprNode::Case { scrutinee: key_ref(), arms })
    };
    before.push(body);
    let mut body = seq(before);
    // Not from what was given: a relation's own value may have the same name.
    let from = Symbol::from("__rh_from");
    crate::lower::tag_block_passing::rename_var(&mut body, given.as_str(), from.as_str());
    let block = syn(ExprNode::Lambda {
        params: vec![key.clone(), from],
        rest_param: None,
        extra_params: Vec::new(),
        block_param: None,
        block_locals: Vec::new(),
        body,
        block_style: Default::default(),
    });
    call(Some(self_ref()), "_each_attribute_given", vec![var_ref(given.clone())], Some(block))
}

/// Whether the model's own writer of `field`, or a method of the model it calls, may read or assign `name`: by the name,
/// through what takes any (`attributes`, `self[key]`, `send`), or by handing the record on.
fn own_writer_may_use(model: &Model, field: &Symbol, name: &Symbol) -> bool {
    fn uses(e: &Expr, name: &str, calls: &mut Vec<Symbol>) -> bool {
        // `token`, `token?`, `token=` and what Rails names after it (`token_before_type_cast`, `token_was`).
        let named = |text: &str| text.strip_prefix(name).is_some_and(|rest| matches!(rest, "" | "?" | "=") || rest.starts_with('_'));
        let literal = |key: &Expr| matches!(&*key.node, ExprNode::Lit { .. });
        let assigns = |target: &LValue| match target {
            LValue::Attr { name, .. } | LValue::Ivar { name } => named(name.as_str()),
            LValue::Index { recv, index } => matches!(&*recv.node, ExprNode::SelfRef) && !literal(index),
            _ => false,
        };
        let mut found = match &*e.node {
            ExprNode::Send { recv, method, args, .. } => {
                if recv.as_ref().is_none_or(|recv| matches!(&*recv.node, ExprNode::SelfRef)) {
                    calls.push(method.clone());
                }
                named(method.as_str())
                    || matches!(method.as_str(), "attributes" | "attributes_before_type_cast" | "as_json" | "to_json" | "serializable_hash" | "send" | "public_send" | "__send__" | "slice" | "inspect" | "attributes=" | "assign_attributes" | "instance_variable_set")
                    || matches!(method.as_str(), "[]" | "[]=" | "read_attribute" | "_read_attribute" | "read_attribute_before_type_cast" | "write_attribute" | "_write_attribute") && !args.first().is_some_and(literal)
                    || args.iter().any(|a| matches!(&*a.node, ExprNode::SelfRef))
            }
            ExprNode::Assign { target: LValue::Attr { recv, name }, .. } | ExprNode::OpAssign { target: LValue::Attr { recv, name }, .. }
                if matches!(&*recv.node, ExprNode::SelfRef) =>
            {
                calls.push(Symbol::from(format!("{}=", name.as_str())));
                calls.push(name.clone());
                false
            }
            ExprNode::Lit { value: Literal::Sym { value } } => named(value.as_str()),
            ExprNode::Lit { value: Literal::Str { value } } => named(value),
            ExprNode::Ivar { name: ivar } => named(ivar.as_str()),
            _ => false,
        };
        found |= match &*e.node {
            ExprNode::Assign { target, .. } | ExprNode::OpAssign { target, .. } => assigns(target),
            ExprNode::MultiAssign { targets, .. } => targets.iter().any(assigns),
            _ => false,
        };
        e.node.for_each_child(&mut |child| found |= uses(child, name, calls));
        found
    }
    let mut left = vec![Symbol::from(format!("{}=", field.as_str()))];
    let mut seen = std::collections::BTreeSet::new();
    while let Some(called) = left.pop() {
        if !seen.insert(called.clone()) {
            continue;
        }
        if model.methods().any(|m| m.receiver == MethodReceiver::Instance && !m.name_span.is_synthetic() && m.name == called && uses(&m.body, name.as_str(), &mut left)) {
            return true;
        }
    }
    false
}

/// `attrs.each_key`, handing each name that `stmts` does not read from `attrs` to `_assign_unlisted_attribute`.
// Not left alone: a name nothing here reads (`tag_ids`, a writer of a parent class, a typo) lost its value without a word.
fn assign_unlisted_attributes(stmts: &[Expr], attrs: &Symbol) -> Expr {
    let syn = |node| Expr::new(Span::synthetic(), node);
    let key = Symbol::from("__rh_name");
    let mut arms = arms_reading(stmts, attrs);
    let assign = assign_unlisted(&key, attrs);
    // Not a `case` with only an `else`, which Ruby does not parse: a model may have no column.
    let body = if arms.is_empty() {
        assign
    } else {
        arms.push(crate::expr::Arm { pattern: crate::expr::Pattern::Wildcard, guard: None, body: assign });
        syn(ExprNode::Case { scrutinee: syn(ExprNode::Var { id: crate::ident::VarId(0), name: key.clone() }), arms })
    };
    let block = syn(ExprNode::Lambda {
        params: vec![key],
        rest_param: None,
        extra_params: Vec::new(),
        block_param: None,
        block_locals: Vec::new(),
        body,
        block_style: Default::default(),
    });
    let each = syn(ExprNode::Send { recv: Some(var_ref(attrs.clone())), method: Symbol::from("each_key"), args: Vec::new(), block: Some(block), parenthesized: false });
    where_a_hash(attrs, each)
}

/// Not a permitted `<Resource>Params`: it lists its names itself, and one without a writer is reported when it is lowered.
fn where_a_hash(attrs: &Symbol, body: Expr) -> Expr {
    let syn = |node| Expr::new(Span::synthetic(), node);
    let hash = syn(ExprNode::Const { path: vec![Symbol::from("Hash")] });
    let cond = with_ty(
        syn(ExprNode::Send { recv: Some(var_ref(attrs.clone())), method: Symbol::from("is_a?"), args: vec![hash], block: None, parenthesized: true }),
        Ty::Bool,
    );
    syn(ExprNode::If { cond, then_branch: body, else_branch: nil_lit() })
}

/// `_assign_unlisted_attribute(<key>, attrs[<key>])`.
fn assign_unlisted(key: &Symbol, attrs: &Symbol) -> Expr {
    let syn = |node| Expr::new(Span::synthetic(), node);
    let key_ref = || syn(ExprNode::Var { id: crate::ident::VarId(0), name: key.clone() });
    let value = syn(ExprNode::Send { recv: Some(var_ref(attrs.clone())), method: Symbol::from("[]"), args: vec![key_ref()], block: None, parenthesized: false });
    syn(ExprNode::Send {
        recv: None,
        method: Symbol::from("_assign_unlisted_attribute"),
        args: vec![key_ref(), value],
        block: None,
        parenthesized: true,
    })
}

/// An arm that does nothing for each name `stmts` read from `attrs`.
fn arms_reading(stmts: &[Expr], attrs: &Symbol) -> Vec<crate::expr::Arm> {
    fn names_read(e: &Expr, attrs: &Symbol, names: &mut std::collections::BTreeSet<Symbol>) {
        match &*e.node {
            ExprNode::Send { recv: Some(recv), method, args, .. }
                if matches!(method.as_str(), "[]" | "key?") && matches!(&*recv.node, ExprNode::Var { name, .. } if name == attrs) =>
            {
                if let [Expr { node, .. }] = args.as_slice()
                    && let ExprNode::Lit { value: Literal::Sym { value } } = &**node
                {
                    names.insert(value.clone());
                }
            }
            ExprNode::Case { arms, .. } => {
                names.extend(arms.iter().filter_map(|arm| match &arm.pattern {
                    crate::expr::Pattern::Lit { value: Literal::Sym { value } } => Some(value.clone()),
                    _ => None,
                }));
            }
            _ => {}
        }
        e.node.for_each_child(&mut |child| names_read(child, attrs, names));
    }
    let mut names = std::collections::BTreeSet::new();
    for stmt in stmts {
        names_read(stmt, attrs, &mut names);
    }
    names
        .into_iter()
        .map(|name| crate::expr::Arm { pattern: crate::expr::Pattern::Lit { value: Literal::Sym { value: name } }, guard: None, body: nil_lit() })
        .collect()
}

fn synth_update_hash(
    owner: &ClassId,
    model: &Model,
    table: &Table,
    bang: bool,
    runtime_relation: super::RuntimeRelation,
) -> MethodDef {
    let attrs = Symbol::from("attrs");

    let lookup = |field: &Symbol| {
        Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(var_ref(attrs.clone())),
                method: Symbol::from("[]"),
                args: vec![lit_sym(field.clone())],
                block: None,
                parenthesized: false,
            },
        )
    };
    // `if attrs.key?(:field) then <body> end` — the PATCH guard.
    let when_present = |field: &Symbol, body: Expr| {
        let cond = Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(var_ref(attrs.clone())),
                method: Symbol::from("key?"),
                args: vec![lit_sym(field.clone())],
                block: None,
                parenthesized: true,
            },
        );
        Expr::new(
            Span::synthetic(),
            ExprNode::If { cond, then_branch: body, else_branch: nil_lit() },
        )
    };

    let mut stmts: Vec<Expr> = Vec::new();
    let assoc_names: std::collections::BTreeSet<Symbol> = model
        .associations()
        .into_iter()
        .filter_map(|a| match a {
            Association::BelongsTo { name, .. } => Some(name.clone()),
            _ => None,
        })
        .collect();
    let column_names: std::collections::BTreeSet<Symbol> =
        table.columns.iter().map(|c| c.name.clone()).collect();
    let ruby_belongs_to_writers: Vec<(Symbol, Symbol)> =
        if runtime_relation == super::RuntimeRelation::Present {
            model
                .associations()
                .into_iter()
                .filter_map(|assoc| {
                    let Association::BelongsTo { name, foreign_key, polymorphic, polymorphic_targets, .. } = assoc else {
                        return None;
                    };
                    if column_names.contains(name) {
                        return None;
                    }
                    let writer = Symbol::from(format!("{}=", name.as_str()));
                    let has_writer = if *polymorphic {
                        !polymorphic_targets.is_empty()
                            || super::associations::model_defines_instance_method(model, &writer)
                    } else {
                        table.columns.iter().any(|c| &c.name == foreign_key)
                            || super::associations::model_defines_instance_method(model, &writer)
                    };
                    has_writer.then(|| (name.clone(), writer))
                })
                .collect()
        } else {
            Vec::new()
        };
    // A writer the app defines may write a column too, so it takes its turn among them.
    let virtuals_in_turn = assigns_in_turn(model, table, runtime_relation);
    let ordered_dispatch = virtuals_in_turn || !ruby_belongs_to_writers.is_empty();
    let mut ordered_arms: Vec<crate::expr::Arm> = Vec::new();

    for col in &table.columns {
        if col.name.as_str() == "id" {
            continue;
        }
        let slot_ty = super::ty_of_column_slot(col);
        let column = ColumnSlot::classify(col, model);
        // `Cast` to the column's SLOT type is the bridge from the
        // untyped attrs value on every strict target — the same node,
        // for the same reason, that `synth_index_write` wraps its
        // `value` param in (`self[:title] = v`). No `|| <default>`
        // fallback: this sits inside `attrs.key?`, so the value is
        // present by construction, and a nullable slot has somewhere to
        // put an explicit nil — which is what makes
        // `update!(unread_at: nil)` clear the column rather than stamp
        // a type zero.
        //
        // `synth_initialize`'s `attrs[:col] || <default>` shape is NOT
        // reusable here: rust compiles the constructor through a
        // let-binding path that coerces hash reads on its own, and
        // outside it a bare `serde_json::Value` reaches the typed setter
        // unconverted. The Hash-shaped `update` had never been compiled
        // by a strict target before — every corpus model carried a
        // permit list, so only the typed variant existed — which is how
        // that gap stayed invisible.
        // An enum column takes its LABEL here (`update(role:
        // "administrator")`) — the `Cast` to `Int` would read that as
        // zero. See `enum_label_cast`.
        // A has_json column takes a whole Hash here (`update!(settings:
        // { … })`) — Rails' per-key cast-and-merge, through the seam.
        let has_json_normalized = runtime_relation == super::RuntimeRelation::Present
            && crate::lower::has_json::declares(model, &col.name)
            && crate::lower::normalizes::normalizations(model).contains_key(&col.name);
        let by_app = temporal_with_app_writer(model, col);
        let slot_value = if has_json_normalized {
            None
        } else {
            crate::lower::has_json::column_assign(
                model,
                &col.name,
                lookup(&col.name),
                slot_ty.clone(),
            )
        }
        .or_else(|| enum_writer_input(model, col, lookup(&col.name), runtime_relation))
        .or_else(|| (column.is_json() || has_json_normalized).then(|| lookup(&col.name)))
        // A mounted uploader takes the file it is given, not its name.
        .or_else(|| model.mounted_uploaders.contains(&col.name).then(|| lookup(&col.name)))
        .unwrap_or_else(|| {
            if by_app || app_writer_casts_below(model, col) { lookup(&col.name) } else { slot_cast(col, lookup(&col.name)) }
        });
        let raw_assign = Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(self_ref()),
                method: if by_app { Symbol::from(format!("{}=", col.name.as_str())) } else { col_storage_setter(col) },
                args: vec![slot_value],
                block: None,
                parenthesized: false,
            },
        );

        let normalize_assign = if column.is_temporal() && !by_app {
            // Normalize a native `Time` into the raw ISO-text slot
            // through the slot's formatter, the same funnel
            // `synth_initialize` uses. `update! last_active_at:
            // Time.now` is the campfire shape, and without this the slot
            // keeps a Time whose `to_s` is not Rails' storage form.
            let normalized = column.format_cast(lookup(&col.name)).expect("temporal format");
            Some(Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: Some(self_ref()),
                    method: col_storage_setter(col),
                    args: vec![normalized],
                    block: None,
                    parenthesized: false,
                },
            ))
        } else {
            None
        };

        if ordered_dispatch {
            let body = match normalize_assign {
                Some(norm) => seq(vec![raw_assign, norm]),
                None => raw_assign,
            };
            ordered_arms.push(crate::expr::Arm {
                pattern: crate::expr::Pattern::Lit { value: Literal::Sym { value: col.name.clone() } },
                guard: None,
                body,
            });
        } else {
            stmts.push(when_present(&col.name, raw_assign));
            if let Some(norm) = normalize_assign {
                // A SIBLING statement, not nested inside the `key?` guard.
                // Nesting an `If` in then-position is a shape the python
                // emitter renders on one line (`if a: if b: …`), which is a
                // syntax error.
                stmts.push(when_present(&col.name, norm));
            }
        }
    }

    // Association-object keys (`membership.update!(room: other_room)`):
    // on strict targets (`RuntimeRelation::Absent`) the attrs Hash is
    // `HashMap<String, serde_json::Value>` and cannot carry a record
    // instance, so `lower::assoc_attr_key` rewrites call sites and the
    // key is claimed here to keep it out of the virtual-writer loop.
    // On the Ruby family (`RuntimeRelation::Present`), `attrs` is a
    // plain Ruby Hash that CAN hold records (including through dynamic
    // `**{ vm: vm }.merge(...)` splats call-site rewriting cannot see),
    // so dispatch column and `belongs_to` keys together in `attrs`
    // iteration order so `{ vm: a, vm_id: b.id }` preserves the later
    // key's value just like Rails' `assign_attributes`.
    if ordered_dispatch {
        for (name, writer) in ruby_belongs_to_writers {
            let assign = Expr::new(
                Span::synthetic(),
                ExprNode::Send {
                    recv: Some(self_ref()),
                    method: writer,
                    args: vec![lookup(&name)],
                    block: None,
                    parenthesized: false,
                },
            );
            ordered_arms.push(crate::expr::Arm {
                pattern: crate::expr::Pattern::Lit { value: Literal::Sym { value: name } },
                guard: None,
                body: assign,
            });
        }
    }
    let ordered_at = stmts.len();

    // Everything else the model can be assigned through: `attr_accessor`
    // / `attr_writer` virtuals, `typed_store` attrs, the Attributes API,
    // `has_secure_password`'s plaintext pair, `has_rich_text` attrs.
    // Each has a synthesized `<attr>=` writer; route through it, exactly
    // as `synth_initialize` routes the password and rich-text keys.
    let rich_text: std::collections::BTreeSet<Symbol> = crate::lower::rich_text::rich_text_attrs(
        model,
    )
    .into_iter()
    .chain(crate::lower::plain_text_attr::plain_text_attrs(model))
    .map(|(_s, a)| a)
    .collect();
    let secure_password = crate::lower::secure_password::secure_password_attr(&model.body);
    let typed_store: std::collections::BTreeSet<Symbol> =
        crate::lower::typed_store::typed_store_decls(&model.body).into_iter().flat_map(|(_, attrs)| attrs.into_iter().map(|a| a.name)).collect();
    let mut typed_store_arms: Vec<crate::expr::Arm> = Vec::new();
    let has_ones: Vec<Symbol> = model
        .associations()
        .filter_map(|a| match a {
            Association::HasOne { name, through: None, .. } if runtime_relation == super::RuntimeRelation::Present => Some(name.clone()),
            _ => None,
        })
        .collect();
    for field in virtual_writer_fields(model, table).into_iter().chain(autosaved_has_ones(model, runtime_relation)) {
        if assoc_names.contains(&field) {
            continue;
        }
        // `Cast` to `Str` bridges the untyped attrs value into the
        // rich-text writer's String parameter on strict targets — the
        // one place `synth_initialize` needs it, and for the same
        // reason.
        let value = if rich_text.contains(&field) {
            Expr::new(
                Span::synthetic(),
                ExprNode::Cast { value: lookup(&field), target_ty: Ty::Str },
            )
        } else {
            lookup(&field)
        };
        let assign = Expr::new(
            Span::synthetic(),
            ExprNode::Send {
                recv: Some(self_ref()),
                method: Symbol::from(format!("{}=", field.as_str())),
                args: vec![value],
                block: None,
                parenthesized: false,
            },
        );
        // Only the secure-password pair changes nil dispatch here; other
        // virtual writers retain their existing value guard.
        let password_field = secure_password.as_ref().is_some_and(|attr| {
            &field == attr || field.as_str() == format!("{}_confirmation", attr.as_str())
        });
        // A typed_store attribute is assigned whatever its value (nil included), in the order the attributes come:
        // its writer adds a key to the TypedHash, whose order is the stored YAML's.
        if typed_store.contains(&field) && !virtuals_in_turn {
            typed_store_arms.push(crate::expr::Arm { pattern: crate::expr::Pattern::Lit { value: Literal::Sym { value: field.clone() } }, guard: None, body: assign });
            continue;
        }
        if virtuals_in_turn {
            ordered_arms.push(crate::expr::Arm { pattern: crate::expr::Pattern::Lit { value: Literal::Sym { value: field } }, guard: None, body: assign });
            continue;
        }
        // A nil given is assigned, as Rails assigns it: it takes a has_one's old target off, and a store's value.
        stmts.push(if password_field || has_ones.contains(&field) || runtime_relation == super::RuntimeRelation::Present {
            when_present(&field, assign)
        } else {
            guard_unless_nil(lookup(&field), assign)
        });
    }
    if ordered_dispatch {
        let key = Symbol::from("__rh_attr_key");
        let key_ref = Expr::new(Span::synthetic(), ExprNode::Var { id: crate::ident::VarId(0), name: key.clone() });
        if virtuals_in_turn {
            // A name listed nowhere here may have a writer in a module or a subclass, and takes its turn too.
            let body = where_a_hash(&attrs, assign_unlisted(&key, &attrs));
            ordered_arms.push(crate::expr::Arm { pattern: crate::expr::Pattern::Wildcard, guard: None, body });
        }
        // Not a `case` with only an `else`, which Ruby does not parse: a model may have no column.
        let case = if virtuals_in_turn && ordered_arms.len() == 1 {
            ordered_arms.remove(0).body
        } else {
            Expr::new(Span::synthetic(), ExprNode::Case { scrutinee: key_ref, arms: ordered_arms })
        };
        let block = Expr::new(
            Span::synthetic(),
            ExprNode::Lambda {
                params: vec![key],
                rest_param: None,
                extra_params: Vec::new(),
                block_param: None,
                block_locals: Vec::new(),
                body: case,
                block_style: Default::default(),
            },
        );
        let (recv, method, args) = if virtuals_in_turn {
            (self_ref(), "_each_attribute_in_turn", vec![var_ref(attrs.clone())])
        } else {
            (var_ref(attrs.clone()), "each_key", Vec::new())
        };
        let each = ExprNode::Send { recv: Some(recv), method: Symbol::from(method), args, block: Some(block), parenthesized: false };
        stmts.insert(ordered_at, Expr::new(Span::synthetic(), each));
    }
    if !typed_store_arms.is_empty() {
        let key = Symbol::from("__rh_key");
        let key_ref = Expr::new(Span::synthetic(), ExprNode::Var { id: crate::ident::VarId(0), name: key.clone() });
        let case = Expr::new(Span::synthetic(), ExprNode::Case { scrutinee: key_ref, arms: typed_store_arms });
        let block = Expr::new(
            Span::synthetic(),
            ExprNode::Lambda { params: vec![key], rest_param: None, extra_params: Vec::new(), block_param: None, block_locals: Vec::new(), body: case, block_style: Default::default() },
        );
        stmts.push(Expr::new(
            Span::synthetic(),
            ExprNode::Send { recv: Some(var_ref(attrs.clone())), method: Symbol::from("each_key"), args: Vec::new(), block: Some(block), parenthesized: false },
        ));
    }

    if runtime_relation == super::RuntimeRelation::Present && !virtuals_in_turn {
        stmts.push(assign_unlisted_attributes(&stmts, &attrs));
    }
    stmts.push(Expr::new(
        Span::synthetic(),
        ExprNode::Send {
            recv: None,
            method: Symbol::from(if bang { "save!" } else { "save" }),
            args: Vec::new(),
            block: None,
            parenthesized: false,
        },
    ));
    if bang {
        // Explicit `self` read — `save!` is declared on Base and returns
        // Base, so without this the call's value types as the base class
        // and every downstream typed read fails on a strict target.
        stmts.push(Expr::new(Span::synthetic(), ExprNode::SelfRef));
    }

    let attrs_ty = Ty::Hash { key: std::sync::Arc::new(Ty::Sym), value: std::sync::Arc::new(Ty::Untyped) };
    let ret_ty = if bang { Ty::Class { id: owner.clone(), args: vec![].into() } } else { Ty::Bool };
    MethodDef {
        visibility: crate::dialect::MethodVisibility::Public,
        unsupported_formals: None,
        has_anonymous_block: false,
        name_span: crate::span::Span::synthetic(),
        name: Symbol::from(if bang { "update!" } else { "update" }),
        receiver: MethodReceiver::Instance,
        params: vec![Param::positional(attrs.clone())],
        body: seq(stmts),
        signature: Some(fn_sig(vec![(attrs, attrs_ty)], ret_ty)),
        effects: EffectSet::default(),
        enclosing_class: Some(owner.0.clone()),
        kind: AccessorKind::Method,
        is_async: false,
            mutates_self: false,
            block_param: None,
    }
}

/// An Integer enum a label of which spells another entry's value (`{ other: 1, "1" => 0 }`): Rails tells the Integer 1
/// from the String "1", and a target that casts the input as text cannot.
pub(crate) fn enum_label_spells_value_diagnostics(app: &crate::App, target: &str) -> Vec<crate::diagnostic::Diagnostic> {
    let mut out = Vec::new();
    for model in &app.models {
        for (column, mapping) in &model.enums {
            let clash = mapping.iter().find(|(label, own)| {
                mapping.iter().any(|(_, value)| value != own && matches!(value, Literal::Int { value } if value.to_string() == *label))
            });
            let Some((label, _)) = clash else { continue };
            let mut diagnostic = crate::diagnostic::Diagnostic::unsupported(
                model.span,
                Some(Symbol::from(target)),
                format!("enum :{column}"),
                format!("the label {label:?} spells another label's value; an Integer assigned is read as that label, where Rails reads the value"),
            );
            diagnostic.severity = crate::diagnostic::Severity::Warning;
            out.push(diagnostic);
        }
    }
    out
}

/// `attribute :col, default:` over a temporal column is lowered by the
/// Ruby-family constructor only (`RuntimeRelation::Present`): a strict
/// target's constructor has no formatted-default route yet, so the
/// declaration is reported rather than dropped.
pub(crate) fn temporal_attribute_default_diagnostics(app: &crate::App, target: &str) -> Vec<crate::diagnostic::Diagnostic> {
    let mut out = Vec::new();
    for model in &app.models {
        let Some(table) = app.schema.tables.get(&model.table.0) else { continue };
        for (name, default) in &model.attribute_defaults {
            let Some(col) = table.columns.iter().find(|c| &c.name == name) else { continue };
            if !ColumnSlot::classify(col, model).is_temporal() {
                continue;
            }
            out.push(crate::diagnostic::Diagnostic::unsupported(
                default.span,
                Some(Symbol::from(target)),
                "attribute",
                format!("`attribute :{name}, default:` over a date/time column is lowered for the Ruby-family targets only"),
            ));
        }
    }
    out
}
