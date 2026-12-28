//! `self.primary_key = [:user_id, :team_id]`: a model, mostly a join model, keyed on several columns.
//!
//! The declaration stays the class-body statement it is written as, and [`columns`] reads the key off it. The Ruby
//! family then keys the model's own writes on every column (`model_to_library::adapter_emit`), gives it the methods of
//! [`methods`], and reads it through its Relation, whose key methods `runtime/ruby/active_record/composite_key.rb`
//! answers. [`refusal`] names what those do not carry, and a strict target refuses the declaration
//! (`project::report_composite_keys`).

use crate::app::App;
use crate::dialect::{Association, MethodDef, Model, ModelBodyItem};
use crate::expr::{Expr, ExprNode, Literal};
use crate::ident::Symbol;
use crate::schema::{Column, ColumnType, Schema, Table};
use crate::span::Span;
use crate::ty::Ty;

/// The columns of `self.primary_key = <literal list>`.
fn listed(expr: &Expr) -> Option<Vec<Symbol>> {
    let ExprNode::Send { recv: Some(recv), method, args, block: None, .. } = &*expr.node else { return None };
    if method.as_str() != "primary_key=" || !matches!(&*recv.node, ExprNode::SelfRef) {
        return None;
    }
    let [list] = args.as_slice() else { return None };
    let list = match &*list.node {
        ExprNode::Send { recv: Some(list), method, args, block: None, .. } if method.as_str() == "freeze" && args.is_empty() => list,
        _ => list,
    };
    let ExprNode::Array { elements, .. } = &*list.node else { return None };
    let names = elements
        .iter()
        .map(|e| match &*e.node {
            ExprNode::Lit { value: Literal::Sym { value } } => Some(value.clone()),
            ExprNode::Lit { value: Literal::Str { value } } => Some(Symbol::from(value.as_str())),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    let distinct = names.iter().enumerate().all(|(i, name)| !names[..i].contains(name));
    (names.len() > 1 && distinct).then_some(names)
}

fn writes_key(expr: &Expr) -> bool {
    matches!(&*expr.node, ExprNode::Send { method, .. } if method.as_str() == "primary_key=")
}

fn statements(model: &Model) -> impl Iterator<Item = &Expr> {
    model.body.iter().filter_map(|item| match item {
        ModelBodyItem::Unknown { expr, .. } => Some(expr),
        _ => None,
    })
}

/// The key the model's one declaration names, and where it is written.
pub fn declared(model: &Model) -> Option<(Vec<Symbol>, Span)> {
    let mut writes = statements(model).filter(|e| writes_key(e));
    let write = writes.next()?;
    if writes.next().is_some() || model.primary_key.is_some() {
        return None;
    }
    Some((listed(write)?, write.span))
}

/// The table's columns the key names, in the order written.
pub fn columns<'a>(model: &Model, table: &'a Table) -> Option<Vec<&'a Column>> {
    declared(model)?.0.iter().map(|name| table.columns.iter().find(|c| c.name == *name)).collect()
}

pub fn is_keyed(model: &Model, schema: &Schema) -> bool {
    schema.tables.get(&model.table.0).is_some_and(|table| columns(model, table).is_some())
}

pub fn used(app: &App) -> bool {
    app.models.iter().any(|model| is_keyed(model, &app.schema))
}

/// The type of `id`: the list of the columns' values, nil in a new record.
pub fn key_ty(columns: &[&Column]) -> Ty {
    let mut variants: Vec<Ty> = Vec::new();
    for column in columns {
        let ty = crate::lower::model_to_library::ty_of_column(&column.col_type);
        if !variants.contains(&ty) {
            variants.push(ty);
        }
    }
    variants.push(Ty::Nil);
    Ty::Array { elem: std::sync::Arc::new(Ty::Union { variants: variants.into() }) }
}

/// Why the declaration is not carried.
fn refusal(app: &App, model: &Model, names: &[Symbol]) -> Option<String> {
    let Some(table) = app.schema.tables.get(&model.table.0) else {
        return Some("it has no table in the schema".to_string());
    };
    for name in names {
        let Some(column) = table.columns.iter().find(|c| c.name == *name) else {
            return Some(format!("`{}` has no column `{}`", table.name.as_str(), name.as_str()));
        };
        let plain = matches!(
            column.col_type,
            ColumnType::Integer | ColumnType::BigInt | ColumnType::String { .. } | ColumnType::Text | ColumnType::Uuid
        );
        if !plain || column.array || column.generated.is_some() || model.enums.contains_key(name) {
            return Some(format!("`{}` is not a plain integer, text or uuid column", name.as_str()));
        }
    }
    // `id` is then the key as a list and the column `id_value`.
    if table.columns.iter().any(|c| c.primary_key || c.name.as_str() == "id") {
        return Some(format!("`{}` has an `id` column beside the key", table.name.as_str()));
    }
    let related = app.models.iter().filter(|m| m.name == model.name).count() > 1
        || app.models.iter().any(|m| m.parent.as_ref() == Some(&model.name))
        || app.library_classes.iter().any(|c| c.parent.as_ref() == Some(&model.name))
        || app.models.iter().any(|m| Some(&m.name) == model.parent.as_ref() && app.schema.tables.contains_key(&m.table.0));
    if related {
        return Some("it is reopened, or a model inherits from or is inherited by it".to_string());
    }
    if model.imported_by_gem {
        return Some("activerecord-import writes it".to_string());
    }
    if let Some(assoc) = model.associations().find(|a| !matches!(a, Association::BelongsTo { .. })) {
        return Some(format!("its association `{}` is matched on the key", assoc.name().as_str()));
    }
    let keyed_macro = |name: &str| name.starts_with("has_") && name != "has_secure_password" && name != "has_secure_token"
        || name.starts_with("broadcasts")
        || matches!(name, "friendly_id" | "accepts_nested_attributes_for" | "generates_token_for");
    for statement in statements(model) {
        if let ExprNode::Send { method, .. } = &*statement.node
            && keyed_macro(method.as_str())
        {
            return Some(format!("its `{}` stores or names a single key", method.as_str()));
        }
    }
    for owner in &app.models {
        for assoc in owner.associations() {
            let held = match assoc {
                Association::BelongsTo { target, polymorphic_targets, .. } => *target == model.name || polymorphic_targets.contains(&model.name),
                Association::HasAndBelongsToMany { target, .. } => *target == model.name,
                _ => false,
            };
            if held {
                return Some(format!("`{}` of `{}` holds its key in one column", assoc.name().as_str(), owner.name.0.as_str()));
            }
        }
    }
    None
}

/// One error per declaration [`refusal`] turns down.
pub fn diagnostics(app: &App) -> Vec<crate::diagnostic::Diagnostic> {
    app.models
        .iter()
        .filter_map(|model| {
            let (names, span) = declared(model)?;
            let why = refusal(app, model, &names)?;
            let key = names.iter().map(|n| n.as_str()).collect::<Vec<_>>().join(", ");
            let detail = format!("the composite key ({key}) of `{}` is not supported here: {why}", model.name.0.as_str());
            Some(crate::diagnostic::Diagnostic::unsupported(span, None, "primary_key=", detail))
        })
        .collect()
}

/// The query methods that read a column by name, where `:id` is not the key but a column such a table does not have.
const NAMES_COLUMNS: &[&str] = &["order", "reorder", "pluck", "pick", "select", "reselect", "group", "regroup", "in_order_of"];

/// One error per query that names `:id` on a keyed model. Rails writes a bare `"id"` for it: PostgreSQL refuses that, and
/// SQLite reads it as the text `id` (or, in a join, as another table's column), so no answer here would be the app's.
pub fn id_reads(app: &App) -> Vec<crate::diagnostic::Diagnostic> {
    let keyed: Vec<&Model> = app.models.iter().filter(|m| is_keyed(m, &app.schema)).collect();
    if keyed.is_empty() {
        return Vec::new();
    }
    let named = |id: &crate::ident::ClassId| keyed.iter().find(|m| m.name == *id).copied();
    let of = |ty: &Ty| -> Option<&Model> {
        let one = |ty: &Ty| match ty {
            Ty::Class { id, .. } | Ty::Relation { of: id } => named(id),
            Ty::Array { elem } => match &**elem {
                Ty::Class { id, .. } => named(id),
                _ => None,
            },
            _ => None,
        };
        match ty {
            Ty::Union { variants } => variants.iter().find_map(one),
            _ => one(ty),
        }
    };
    let is_id = |e: &Expr| matches!(&*e.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "id");
    let mut out: Vec<crate::diagnostic::Diagnostic> = Vec::new();
    // `own`: the keyed model `self` is, or is a relation of.
    let mut walk = |e: &Expr, own: Option<&Model>| {
        fn each(e: &Expr, f: &mut dyn FnMut(&Expr)) {
            f(e);
            e.node.for_each_child(&mut |c| each(c, f));
        }
        each(e, &mut |e| {
            let ExprNode::Send { recv, method, args, .. } = &*e.node else { return };
            if !NAMES_COLUMNS.contains(&method.as_str()) {
                return;
            }
            let id = args.iter().any(|a| {
                is_id(a)
                    || matches!(&*a.node, ExprNode::Hash { entries, .. } if entries.iter().any(|(k, _)| is_id(k)))
                    || matches!(&*a.node, ExprNode::Array { elements, .. } if elements.iter().any(is_id))
            });
            if !id {
                return;
            }
            let model = match recv {
                None => own,
                Some(r) if matches!(&*r.node, ExprNode::SelfRef) => own,
                Some(r) => match &*r.node {
                    ExprNode::Const { path } => {
                        let name = path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("::");
                        named(&crate::ident::ClassId(Symbol::from(name.as_str()))).or_else(|| r.ty.as_ref().and_then(&of))
                    }
                    _ => r.ty.as_ref().and_then(&of),
                },
            };
            let Some(model) = model else { return };
            if out.iter().any(|d| d.span == e.span) {
                return;
            }
            let names: Vec<String> = declared(model).map(|(names, _)| names.iter().map(|n| format!(":{}", n.as_str())).collect()).unwrap_or_default();
            let instead = match method.as_str() {
                "pluck" if args.len() == 1 => format!("`ids` answers the keys, and `pluck({})` their columns", names.join(", ")),
                _ => format!("name the key's columns, `{method}({})`", names.join(", ")),
            };
            let detail = format!(
                "`{}` is keyed on several columns and its table has no `id`: Rails sends the database a bare `\"id\"`, which PostgreSQL refuses and SQLite reads as the text \"id\"; {instead}",
                model.name.0.as_str(),
            );
            out.push(crate::diagnostic::Diagnostic::unsupported(e.span, None, format!("{method}(:id)").as_str(), detail));
        });
    };
    crate::lower::for_each_sided_hook_body_ref(app, &mut |owner, side, body| {
        let own = owner.and_then(&named).filter(|_| side != Some(crate::dialect::MethodReceiver::Instance));
        walk(body, own);
    });
    crate::lower::for_each_view_and_test_body_ref(app, &mut |body| walk(body, None));
    for assoc in app.models.iter().flat_map(|m| m.associations()) {
        if let Association::HasMany { target, scope: Some(scope), .. } | Association::HasOne { target, scope: Some(scope), .. } = assoc {
            walk(scope, named(target));
        }
    }
    out
}

/// The methods of a keyed model that are its own, beside the adapter's: the key as a list, read, written and cast.
pub(crate) fn methods(model: &Model, table: &Table) -> Vec<MethodDef> {
    let Some(columns) = columns(model, table) else { return Vec::new() };
    let each = |f: &dyn Fn(usize, &Column) -> String| columns.iter().enumerate().map(|(i, c)| f(i, c)).collect::<Vec<_>>();
    let quoted = |names: Vec<String>| names.iter().map(|n| format!("{n:?}")).collect::<Vec<_>>().join(", ");
    let names = quoted(each(&|_, c| c.name.as_str().to_string()));
    let returned = quoted(table.primary_key_columns.iter().map(|c| c.as_str().to_string()).collect());
    let width = columns.len();
    let cast = |i: usize, c: &Column| {
        let part = format!("id[{i}]");
        let value = match crate::lower::model_to_library::ty_of_column(&c.col_type) {
            Ty::Int => format!("ActiveRecord::IntegerKeyCast.parse({part})"),
            _ => format!("ActiveRecord::IntegerKeyCast.input_text({part})"),
        };
        match crate::lower::model_to_library::ty_of_column(&c.col_type) {
            Ty::Int => format!("  cast{i} = {value}\n  key << ({part}.nil? || !cast{i}.valid ? nil : cast{i}.value)\n"),
            _ => format!("  key << ({part}.nil? ? nil : {value})\n"),
        }
    };
    let source = format!(
        "def self.primary_key\n  [{names}]\nend\n\n\
         def self._key_columns\n  [{names}]\nend\n\n\
         def self._returned_key_columns\n  [{returned}]\nend\n\n\
         def self.composite_primary_key?\n  true\nend\n\n\
         def self._read_through_relation?\n  true\nend\n\n\
         def self._cast_primary_key(id)\n  raise ArgumentError, \"Expected corresponding value for #{{primary_key.inspect}} to be an Array\" unless id.is_a?(Array)\n  return nil unless id.length == {width}\n  key = []\n{casts}  key\nend\n\n\
         def self._find_in_scope(id)\n  all.find(id)\nend\n\n\
         def id\n  [{ivars}]\nend\n\n\
         def id=(value)\n  raise TypeError, \"Expected value matching #{{self.class.primary_key.inspect}}, got #{{value.inspect}}.\" unless value.is_a?(Array)\n{writes}  value\nend\n\n\
         def to_key\n  id\nend\n\n\
         def to_param\n  id.join(\"_\")\nend\n\n\
         def cache_key\n  persisted? ? \"{table}/#{{id}}\" : \"{table}/new\"\nend\n",
        table = table.name.as_str(),
        casts = each(&cast).concat(),
        ivars = each(&|_, c| format!("@{}", c.name.as_str())).join(", "),
        writes = each(&|i, c| format!("  self.{} = value[{i}]\n", c.name.as_str())).concat(),
    );
    let mut methods = crate::runtime_src::parse_methods(&source)
        .unwrap_or_else(|e| panic!("composite key methods: generated source failed to parse: {e}\n{source}"));
    // The model's own `to_param` or `cache_key` stands, as over Rails'.
    methods.retain(|method| !model.methods().any(|own| own.name == method.name && own.receiver == method.receiver));
    let strings = Ty::Array { elem: std::sync::Arc::new(Ty::Str) };
    let key = key_ty(&columns);
    for method in &mut methods {
        method.enclosing_class = Some(model.name.0.clone());
        let ret = match method.name.as_str() {
            "primary_key" | "_key_columns" | "_returned_key_columns" => strings.clone(),
            "composite_primary_key?" | "_read_through_relation?" => Ty::Bool,
            "to_param" | "cache_key" => Ty::Str,
            "_find_in_scope" => Ty::Untyped,
            "_cast_primary_key" => Ty::Union { variants: vec![key.clone(), Ty::Nil].into() },
            _ => key.clone(),
        };
        let params = method.params.iter().map(|p| (p.name.clone(), Ty::Untyped)).collect();
        method.signature = Some(crate::lower::typing::fn_sig(params, ret));
    }
    methods
}
