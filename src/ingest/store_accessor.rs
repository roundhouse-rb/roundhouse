//! `store_accessor :col, :key, …` over a JSON column: a reader and a writer
//! per key, written into the model as the Ruby Rails runs.
//!
//! Rails 8.1 (`ActiveRecord::Store`) defines both through the column type's
//! accessor. A `json`/`jsonb` column's is `StringKeyedHashAccessor` and a
//! `store :col, coder: JSON` column's is `IndifferentHashAccessor`; for a key
//! written as a Symbol, both read and write the Hash by its String:
//!
//! ```ruby
//! def theme
//!   self.preferences = {} if self.preferences.nil?
//!   self.preferences["theme"]
//! end
//!
//! def theme=(value)
//!   self.preferences = {} if self.preferences.nil?
//!   self.preferences["theme"] = value if value != self.preferences["theme"]
//! end
//! ```
//!
//! (`prepare` assigns the new Hash before either touches it, so reading a key
//! of a nil column makes it `{}`, as in Rails. An `hstore` column's writer
//! assigns the first pair with that Hash, whose values are cast then: Rails
//! casts it at the next read, a String for a Symbol. The column is read through
//! `self.`, so a column named `value` is not the writer's parameter.) A later
//! declaration of the same accessor replaces an earlier one's, as Rails
//! redefines it. Rails defines them in a module the class includes, so a
//! model's own method of the same name wins and its `super` reaches the
//! store: here the store's method is written under `_read_store_<name>` /
//! `_write_store_<name>` and the `super` calls it, as
//! `column_accessors::rewrite_super` does for a column (a bare `super` only
//! when the override's parameters fit the accessor's, since it passes them).
//! The model's last definition of the name is the override, as Ruby keeps
//! it. Written as source, the methods are typed by the analyzer and
//! lowered by every target like the app's own; the column's reader and writer
//! already hold its decoded value, so a key written in place is saved. The
//! declaration stays in the body for the
//! passes that read the stored keys (`params_wrapper`, `as_json_record`), and
//! [`claims`] answers for it in the unclaimed report.
//!
//! Not expanded, and so still reported: `serialize :col, coder: JSON` (Rails
//! turns its value into a HashWithIndifferentAccess the first time an accessor
//! runs), a coder class, YAML, any other column, a splatted or computed key
//! list, an option other than a literal `prefix:` / `suffix:`, and an
//! accessor named like one of the table's columns (Rails' store takes the
//! name over, down to `new(title: …)` writing the store). The per-key
//! dirty methods (`theme_changed?`, `saved_change_to_theme?`, …) and
//! `stored_attributes` are not written: a call to one is reported where it is
//! made.
use std::fmt::Write;

use crate::App;
use crate::dialect::{MethodDef, MethodReceiver, Model, ModelBodyItem};
use crate::expr::{Expr, ExprNode, Literal};
use crate::lower::column_slot::ColumnSlot;
use crate::schema::Schema;
use crate::span::Span;

/// Whether the model's `store_accessor` `expr` is one this pass expands.
pub(crate) fn claims(model: &Model, schema: &Schema, expr: &Expr) -> bool {
    accessors(model, schema, expr).is_some()
}

pub(super) fn reader_names(model: &Model, schema: &Schema, expr: &Expr) -> Vec<String> {
    accessors(model, schema, expr).map(|(_, keys)| keys.into_iter().map(|(_, accessor)| accessor).collect()).unwrap_or_default()
}

/// The column, and per key its accessor's name, of a `store_accessor` this pass expands.
fn accessors(model: &Model, schema: &Schema, expr: &Expr) -> Option<(String, Vec<(String, String)>)> {
    let ExprNode::Send { recv: None, method, args, block: None, .. } = &*expr.node else { return None };
    if method.as_str() != "store_accessor" {
        return None;
    }
    let (first, rest) = args.split_first()?;
    let ExprNode::Lit { value: Literal::Sym { value: column } } = &*first.node else { return None };
    if !identifier(column.as_str()) || !json_column(model, schema, column) {
        return None;
    }
    let (keys, options): (&[Expr], &[(Expr, Expr)]) = match rest.split_last().map(|(last, keys)| (&*last.node, keys)) {
        Some((ExprNode::Hash { entries, .. }, keys)) => (keys, entries),
        _ => (rest, &[]),
    };
    let mut prefix = String::new();
    let mut suffix = String::new();
    for (key, value) in options {
        let ExprNode::Lit { value: Literal::Sym { value: key } } = &*key.node else { return None };
        // Rails: a String or Symbol names the affix, `true` is the column's name, anything else none.
        let affix = match &*value.node {
            ExprNode::Lit { value: Literal::Sym { value } } => Some(value.as_str().to_string()),
            ExprNode::Lit { value: Literal::Str { value } } => Some(value.clone()),
            ExprNode::Lit { value: Literal::Bool { value: true } } => Some(column.as_str().to_string()),
            ExprNode::Lit { value: Literal::Bool { value: false } | Literal::Nil } => None,
            _ => return None,
        };
        match key.as_str() {
            "prefix" => prefix = affix.map(|a| format!("{a}_")).unwrap_or_default(),
            "suffix" => suffix = affix.map(|a| format!("_{a}")).unwrap_or_default(),
            _ => return None,
        }
    }
    // Rails flattens the key list, so `[:locale]` names one key too.
    let mut names = Vec::new();
    for key in keys {
        names.extend(super::controller_macro_synth::expr_symbol_list(key)?);
    }
    if names.is_empty() {
        return None;
    }
    let columns = &schema.tables.get(&model.table.0)?.columns;
    let mut accessors = Vec::new();
    for key in &names {
        let key = key.as_str();
        let accessor = format!("{prefix}{key}{suffix}");
        // Written into a `def`: a name Ruby would not parse there (`:"dark-mode"`) is defined by Rails through
        // `define_method`, and stays unexpanded here. An accessor named like a column takes the name over in Rails,
        // down to `new(theme: …)` writing the store, and stays unexpanded too.
        if !identifier(key) || !identifier(&accessor) || columns.iter().any(|c| c.name.as_str() == accessor) {
            return None;
        }
        accessors.push((key.to_string(), accessor));
    }
    Some((column.as_str().to_string(), accessors))
}

fn identifier(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c == '_' || c.is_ascii_lowercase()) && chars.all(|c| c == '_' || c.is_ascii_alphanumeric())
}

fn model_column<'a>(model: &Model, schema: &'a Schema, column: &str) -> Option<&'a crate::schema::Column> {
    schema.tables.get(&model.table.0)?.columns.iter().find(|c| c.name.as_str() == column)
}

/// A column whose reader answers the decoded Hash a String key reads as Rails' accessor does: a `store :col, coder:
/// JSON` column, or a `json`/`jsonb` column of its own (not `serialize`d, coded or `has_json`'s), as the reader the
/// emit writes classifies it.
fn json_column(model: &Model, schema: &Schema, column: &crate::ident::Symbol) -> bool {
    let Some(col) = model_column(model, schema, column.as_str()) else {
        return false;
    };
    let slot = ColumnSlot::classify(col, model);
    slot.is_store() || (slot.is_json() && !slot.is_serialized() && !slot.is_coded() && !col.array)
}

/// `store :col, accessors: […], coder: JSON` as the two declarations Rails' `store` makes of it.
fn split_stores(model: &mut Model) {
    for at in (0..model.body.len()).rev() {
        let ModelBodyItem::Unknown { expr, .. } = &mut model.body[at] else { continue };
        let ExprNode::Send { recv: None, method, args, block: None, .. } = &mut *expr.node else { continue };
        let ("store", [_, options]) = (method.as_str(), args.as_mut_slice()) else { continue };
        let ExprNode::Hash { entries, .. } = &mut *options.node else { continue };
        let named = |k: &Expr, name: &str| matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == name);
        let Some(keys) = entries.iter().rev().find(|(k, _)| named(k, "accessors")).map(|(_, keys)| keys.clone()) else { continue };
        let affixes: Vec<_> = entries.iter().filter(|(k, _)| named(k, "prefix") || named(k, "suffix")).cloned().collect();
        entries.retain(|(k, _)| !["accessors", "prefix", "suffix"].iter().any(|name| named(k, name)));
        let mut call = expr.clone();
        let ExprNode::Send { method, args, .. } = &mut *call.node else { continue };
        *method = crate::ident::Symbol::from("store_accessor");
        let column = args.swap_remove(0);
        *args = vec![column, keys];
        if !affixes.is_empty() {
            args.push(Expr::new(call.span, ExprNode::Hash { entries: affixes, kwargs: true }));
        }
        model.body.insert(at + 1, ModelBodyItem::Unknown { expr: call, leading_comments: Vec::new(), leading_blank_line: false });
    }
}

/// Write each expanded declaration's reader and writer into its model, after the declaration that last defines
/// it. A method the model defines itself keeps its own body, and its `super` calls the store's.
pub(super) fn expand(app: &mut App) {
    for model in &mut app.models {
        split_stores(model);
        // Not the text column's own type: its reader answers the decoded value, as a JSON column's does.
        for decl in crate::lower::serialize::serialize_decls(model) {
            if let Some(ty) = model.attributes.fields.get_mut(&decl.column) {
                *ty = crate::ty::Ty::Untyped;
            }
        }
        // From the last declaration back, so a later declaration's accessor replaces an earlier one's and inserting
        // after one leaves the earlier positions as they were.
        let mut defined = std::collections::HashSet::new();
        for at in (0..model.body.len()).rev() {
            let ModelBodyItem::Unknown { expr, .. } = &model.body[at] else { continue };
            let span = expr.span;
            let Some((column, keys)) = accessors(model, &app.schema, expr) else { continue };
            let hstore = model_column(model, &app.schema, &column).is_some_and(|col| ColumnSlot::classify(col, model).is_hstore());
            let mut source = String::new();
            for (key, accessor) in keys {
                let init = format!("  self.{column} = {{}} if self.{column}.nil?\n");
                let slot = format!("self.{column}[{key:?}]");
                // Rails casts the Hash a write into a NULL column makes only when it is read, so an hstore's first
                // value is a String at once; one written into a Hash already read is one after the save.
                let write = if hstore {
                    format!(
                        "  if self.{column}.nil? && value.nil?\n    self.{column} = {{}}\n  elsif self.{column}.nil?\n    \
                         self.{column} = {{ {key:?} => value }}\n  elsif value != {slot}\n    {slot} = value\n  end\n"
                    )
                } else {
                    format!("{init}  {slot} = value if value != {slot}\n")
                };
                for (name, store, params, body) in [
                    (accessor.clone(), format!("_read_store_{accessor}"), "", format!("{init}  {slot}\n")),
                    (format!("{accessor}="), format!("_write_store_{accessor}"), "(value)", write),
                ] {
                    if !defined.insert(name.clone()) {
                        continue;
                    }
                    // The last definition, as Ruby keeps it.
                    let own = model.body.iter_mut().rev().find_map(|item| match item {
                        ModelBodyItem::Method { method, .. } if method.name.as_str() == name && method.receiver == MethodReceiver::Instance => Some(method),
                        _ => None,
                    });
                    let def_name = match own {
                        None => name,
                        Some(method) => {
                            if !super::column_accessors::super_as_call(method, &store) {
                                continue;
                            }
                            store
                        }
                    };
                    write!(source, "def {def_name}{params}\n{body}end\n\n").unwrap();
                }
            }
            let generated = methods(&source, span).into_iter().map(|method| ModelBodyItem::Method { method, leading_comments: Vec::new(), leading_blank_line: false });
            model.body.splice(at + 1..at + 1, generated);
        }
    }
}

/// The `def`s in `source`, every node at the declaration's span.
fn methods(source: &str, span: Span) -> Vec<MethodDef> {
    fn respan(e: &mut Expr, span: Span) {
        e.span = span;
        e.node.for_each_child_mut(&mut |c| respan(c, span));
    }
    let file = super::sources::path_of(span.file).unwrap_or_default();
    let parsed = super::prism::parse_silent(source.as_bytes());
    let program = parsed.node().as_program_node().expect("a generated store accessor parses");
    program
        .statements()
        .body()
        .iter()
        .map(|stmt| {
            let def = stmt.as_def_node().expect("a generated store accessor parses as a def");
            let mut method = super::model::ingest_method(&def, &file).expect("a generated store accessor ingests");
            method.name_span = span;
            respan(&mut method.body, span);
            method
        })
        .collect()
}
