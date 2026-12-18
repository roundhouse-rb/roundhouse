//! `alias_attribute :new, :old` over a column: the alias's reader, writer and
//! predicate, written into the model as the Ruby that forwards to the
//! column's own.
//!
//! Rails 8.1 aliases every attribute method of the column (`ActiveModel::
//! AttributeMethods#alias_attribute`); the three a program calls by the
//! alias's name are written here:
//!
//! ```ruby
//! def name
//!   self.title
//! end
//!
//! def name=(value)
//!   self.title = value
//! end
//!
//! def name?
//!   title?
//! end
//! ```
//!
//! A reader or writer the model writes for the column is passed by, as Rails' alias reads and writes the stored
//! value: the alias calls the generated accessor that override's `super` reaches. The predicate still asks the
//! column's, which reads through the model's reader on the Ruby-family targets, as Rails' `query_attribute` does.
//!
//! Written as source, they are typed by the analyzer and lowered by every
//! target like the app's own. The declaration stays in the body: the query
//! lowering reads it to put the column where a condition, an order or a
//! pluck names the alias ([`aliases`]), `uniqueness:` to query it
//! ([`query_column`]), and `has_secure_password` to find a digest kept
//! under another name ([`method_column`]). The alias's dirty methods
//! (`name_changed?`, `saved_change_to_name?`, …) are not written, so a call
//! to one is reported where it is made.
//!
//! Not expanded, and so still reported: an alias of anything but a column
//! (Rails 8.1 no longer aliases a plain method), an alias that is itself a
//! column, names that are not literal Symbols or Strings, and an abstract
//! class's, even one that names a table (`self.table_name =`): a subclass's
//! `uniqueness:` and `has_secure_password` read only its own declarations.

use crate::App;
use crate::dialect::{MethodDef, Model, ModelBodyItem};
use crate::expr::{Expr, ExprNode};
use crate::ident::Symbol;
use crate::lower::model_to_library::markers::is_abstract_class;
use crate::lower::model_to_library::{model_defines_instance_method, model_defines_writer};
use crate::schema::Schema;
use crate::span::Span;

use super::model_macros::interned_name;

/// Whether the model's `alias_attribute` `expr` is one this pass expands.
pub(crate) fn claims(model: &Model, schema: &Schema, expr: &Expr) -> bool {
    alias(model, schema, expr).is_some()
}

/// The column `name` stands for in `model`'s queries: the one the last `alias_attribute :name, :old` names, as Rails'
/// `attribute_aliases` keeps it, or `name` itself. Not checked against the schema: an alias of anything but a column
/// is reported where it is declared.
pub(crate) fn query_column(model: &Model, name: &str) -> Symbol {
    declared(model, name).last().unwrap_or_else(|| Symbol::from(name))
}

/// The column `name`'s methods read and write in `model`: the first declaration's, as Rails generates them (a later
/// `alias_attribute` of the same name leaves them), or `name` itself.
pub(crate) fn method_column(model: &Model, name: &str) -> Symbol {
    declared(model, name).next().unwrap_or_else(|| Symbol::from(name))
}

/// The columns `model`'s `alias_attribute :name, …` declarations name, in body order.
fn declared<'a>(model: &'a Model, name: &'a str) -> impl Iterator<Item = Symbol> + 'a {
    model.body.iter().filter_map(move |item| {
        let ModelBodyItem::Unknown { expr, .. } = item else { return None };
        let (new, old) = declaration(expr)?;
        (new.as_str() == name).then_some(old)
    })
}

/// Each expanded `(alias, column)` of `model`.
pub(crate) fn aliases(model: &Model, schema: &Schema) -> Vec<(Symbol, Symbol)> {
    model
        .body
        .iter()
        .filter_map(|item| match item {
            ModelBodyItem::Unknown { expr, .. } => alias(model, schema, expr),
            _ => None,
        })
        .collect()
}

fn alias(model: &Model, schema: &Schema, expr: &Expr) -> Option<(Symbol, Symbol)> {
    let columns = &schema.tables.get(&model.table.0)?.columns;
    alias_over(model, columns, expr)
}

/// [`aliases`], over a table's columns already in hand.
pub(crate) fn aliases_over(model: &Model, columns: &[crate::schema::Column]) -> Vec<(Symbol, Symbol)> {
    model
        .body
        .iter()
        .filter_map(|item| match item {
            ModelBodyItem::Unknown { expr, .. } => alias_over(model, columns, expr),
            _ => None,
        })
        .fold(Vec::new(), |mut out: Vec<(Symbol, Symbol)>, (new, old)| {
            // Not the first: a redeclared alias answers its last declaration in Rails' `attribute_aliases`.
            out.retain(|(seen, _)| *seen != new);
            out.push((new, old));
            out
        })
}

fn alias_over(model: &Model, columns: &[crate::schema::Column], expr: &Expr) -> Option<(Symbol, Symbol)> {
    let (new, old) = declaration(expr)?;
    let is_column = |name: &str| columns.iter().any(|c| c.name.as_str() == name);
    let (n, o) = (new.as_str(), old.as_str());
    (identifier(n) && identifier(o) && is_column(o) && !is_column(n) && !is_abstract_class(model)).then_some((new, old))
}

/// `alias_attribute :new, :old`'s two names, as written.
fn declaration(expr: &Expr) -> Option<(Symbol, Symbol)> {
    let ExprNode::Send { recv: None, method, args, block: None, .. } = &*expr.node else { return None };
    let [new, old] = args.as_slice() else { return None };
    if method.as_str() != "alias_attribute" {
        return None;
    }
    Some((interned_name(new)?, interned_name(old)?))
}

fn identifier(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c == '_' || c.is_ascii_lowercase()) && chars.all(|c| c == '_' || c.is_ascii_alphanumeric())
}

/// Write each expanded alias's methods into its model, after the declaration. A method the model defines itself
/// keeps its own body, and so does one an earlier declaration of the alias wrote, as in Rails.
pub(super) fn expand(app: &mut App) {
    for model in &mut app.models {
        let mut at = 0;
        while at < model.body.len() {
            if let ModelBodyItem::Unknown { expr, .. } = &model.body[at]
                && let Some((new, old)) = alias(model, &app.schema, expr)
            {
                // Rails' alias reads and writes the stored column (`_read_attribute`), past an accessor the model
                // writes for it: that one's `super`, the generated accessor (`ingest::column_accessors`).
                let read = if model_defines_instance_method(model, &old) { format!("_read_{old}_raw") } else { format!("self.{old}") };
                let write = if model_defines_writer(model, &old) { format!("_write_{old}_raw(value)") } else { format!("self.{old} = value") };
                let source =
                    format!("def {new}\n  {read}\nend\n\ndef {new}=(value)\n  {write}\nend\n\ndef {new}?\n  {old}?\nend\n");
                for method in methods(&source, expr.span) {
                    if !model_defines_instance_method(model, &method.name) {
                        at += 1;
                        model.body.insert(at, ModelBodyItem::Method { method, leading_comments: Vec::new(), leading_blank_line: false });
                    }
                }
            }
            at += 1;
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
    let program = parsed.node().as_program_node().expect("a generated attribute alias parses");
    program
        .statements()
        .body()
        .iter()
        .map(|stmt| {
            let def = stmt.as_def_node().expect("a generated attribute alias parses as a def");
            let mut method = super::model::ingest_method(&def, &file).expect("a generated attribute alias ingests");
            method.name_span = span;
            respan(&mut method.body, span);
            method
        })
        .collect()
}
