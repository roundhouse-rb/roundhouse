//! scenic's part of `db/schema.rb`: the `create_view` it adds to Rails' schema dump. What a view is once read is the
//! database's, not the gem's: its columns (`view_columns`) and its DDL (`emit::shared::schema_sql`).

use indexmap::IndexMap;

use super::schema::{name_value, view_columns_from_sql};
use super::util::{bool_value, string_value, symbol_value};
use crate::ident::Symbol;
use crate::schema::Table;

/// `create_view "name", sql_definition: "<SELECT …>"` → (view key,
/// Table), whose columns are the definition's select list (`view_columns`).
pub(super) fn view_from_create_view(
    call: &ruby_prism::CallNode<'_>,
    tables: &IndexMap<Symbol, Table>,
) -> Option<(Symbol, Table)> {
    let args = call.arguments()?;
    let first = args.arguments().iter().next();
    let view_name = first.as_ref().and_then(name_value)?;

    let mut sql: Option<String> = None;
    let (mut materialized, mut no_data) = (false, false);
    for arg in args.arguments().iter().skip(1) {
        let Some(kh) = arg.as_keyword_hash_node() else { continue };
        for el in kh.elements().iter() {
            let Some(assoc) = el.as_assoc_node() else { continue };
            let Some(key) = symbol_value(&assoc.key()) else { continue };
            if key.as_str() == "sql_definition" {
                sql = string_value(&assoc.value());
            } else if key.as_str() == "materialized" {
                let value = assoc.value();
                materialized = value.as_nil_node().is_none() && bool_value(&value) != Some(false);
                no_data = value.as_hash_node().is_some_and(|options| {
                    options.elements().iter().filter_map(|el| el.as_assoc_node()).any(|option| {
                        symbol_value(&option.key()).as_deref() == Some("no_data") && bool_value(&option.value()) == Some(true)
                    })
                });
            }
        }
    }
    let sql = sql?;
    let columns = view_columns_from_sql(&sql, tables);
    if columns.is_empty() {
        return None;
    }
    let definition = crate::schema::ViewDefinition { sql: sql.trim().trim_end_matches(';').to_string(), materialized, no_data };

    Some((
        Symbol::from(view_name.clone()),
        Table {
            name: Symbol::from(view_name),
            columns,
            indexes: vec![],
            foreign_keys: vec![],
            check_constraints: Vec::new(),
            virtual_module: None,
            view: Some(definition),
            // Whatever its columns are: a database gives no view a key.
            known_keyless: true,
            primary_key_columns: Vec::new(),
        },
    ))
}
