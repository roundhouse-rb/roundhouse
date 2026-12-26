//! `has_encrypted :secret` (lockbox 2.2.0): a text kept encrypted in `secret_ciphertext`, read and written as `secret`.
//!
//! Each attribute's methods are written on the model over `runtime/gems/lockbox/lockbox.rb`, which reads what the gem wrote
//! and writes what it reads. The ciphertext columns are left out of the record's JSON (`_unserialized_columns`) and shown as
//! `[FILTERED]` by `inspect`, as the gem leaves and shows them.
//!
//! # Boundary
//!
//! * The gem is in `Gemfile.lock`, and the table has the ciphertext's column and none of the attribute's own name. Options: `encrypted_attribute:`, `key_table:`,
//!   `key_attribute:` and `type: :string`, with literal values; any other is refused.
//! * The master key is `Lockbox.master_key=`'s or `LOCKBOX_MASTER_KEY`'s, not the credentials': without either, the first
//!   read or write raises `Missing master key`.
//! * Read as the column alone: `attributes`, `[]` and `changed` have no `secret` beside `secret_ciphertext`, and a text
//!   changed in place (`record.secret << "x"`) is not saved. `secret_was` is what the ciphertext column held before, also
//!   where the app writes that column itself, which the gem takes for the text it began with.
//! * Not generated, so a call stays reported: attachments, `Lockbox.new`, `Lockbox.migrate` and `Lockbox.rotate`.

use super::{IngestError, IngestResult, is_ident, survey};
use crate::App;
use crate::dialect::{Model, ModelBodyItem};
use crate::expr::{Expr, ExprNode, Literal};
use crate::ident::Symbol;

pub(crate) const UNSERIALIZED: &str = "_unserialized_columns";

/// Whether some model keeps an attribute through the runtime.
pub(crate) fn used(app: &App) -> bool {
    app.gem_lock.as_ref().is_some_and(|lock| lock.has("lockbox")) && app.models.iter().any(|m| !unserialized(m).is_empty())
}

/// The columns a record's JSON leaves out, which the model's own `_unserialized_columns` lists.
pub(crate) fn unserialized(model: &Model) -> Vec<Symbol> {
    let Some(method) = model.methods().find(|m| m.name.as_str() == UNSERIALIZED) else { return Vec::new() };
    let ExprNode::Array { elements, .. } = &*method.body.node else { return Vec::new() };
    elements
        .iter()
        .filter_map(|e| match &*e.node {
            ExprNode::Lit { value: Literal::Sym { value } } => Some(value.clone()),
            _ => None,
        })
        .collect()
}

struct Encrypted {
    name: String,
    column: String,
    key_table: String,
    key_column: String,
}

pub(crate) fn expand(app: &mut App) -> IngestResult<()> {
    if !app.gem_lock.as_ref().is_some_and(|lock| lock.has("lockbox")) {
        return Ok(());
    }
    for at in 0..app.models.len() {
        let model = &app.models[at];
        let calls: Vec<usize> = model.body.iter().enumerate().filter(|(_, item)| macro_args(item).is_some()).map(|(i, _)| i).collect();
        let Some(&first) = calls.first() else { continue };
        let mut encrypted = Vec::new();
        let mut refused = None;
        for args in calls.iter().filter_map(|&i| macro_args(&model.body[i])) {
            match declared(model, args, app) {
                Ok(more) => encrypted.extend(more),
                Err(why) => refused = Some(why),
            }
        }
        if let Some(why) = refused {
            survey::continue_or_fail(IngestError::Unsupported {
                file: model.name.0.to_string(),
                message: format!("`has_encrypted` on {} is not supported: {why}", model.name.0),
            })?;
            continue;
        }
        let Some(synth) = super::acts_as_votable::synthesize(&source(model, &encrypted, app), "<lockbox>", "has_encrypted", app) else { continue };
        let model = &mut app.models[at];
        // The gem's methods stand on the class, and one the model writes after the macro replaces them.
        let own = |item: &ModelBodyItem| match item {
            ModelBodyItem::Method { method, .. } => model.methods().any(|m| m.name == method.name && m.receiver == method.receiver),
            _ => true,
        };
        let added: Vec<ModelBodyItem> = synth.body.into_iter().filter(|item| !own(item)).collect();
        for &i in calls.iter().rev() {
            model.body.remove(i);
        }
        model.body.splice(first..first, added);
    }
    Ok(())
}

fn macro_args(item: &ModelBodyItem) -> Option<&[Expr]> {
    let ModelBodyItem::Unknown { expr, .. } = item else { return None };
    match &*expr.node {
        ExprNode::Send { recv: None, method, args, block: None, .. } if method.as_str() == "has_encrypted" => Some(args),
        _ => None,
    }
}

fn declared(model: &Model, args: &[Expr], app: &App) -> Result<Vec<Encrypted>, String> {
    let text = |e: &Expr| match &*e.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.to_string()),
        ExprNode::Lit { value: Literal::Str { value } } => Some(value.clone()),
        _ => None,
    };
    let (options, names) = match args.split_last() {
        Some((last, names)) => match &*last.node {
            ExprNode::Hash { entries, .. } => (entries.as_slice(), names),
            _ => (&[][..], args),
        },
        None => return Err("it names no attribute".into()),
    };
    let names: Vec<String> = names.iter().map(|e| text(e).filter(|n| is_ident(n))).collect::<Option<_>>().ok_or("its attributes are not written out")?;
    let (mut column, mut key_table, mut key_column) = (None, model.table.0.to_string(), None);
    for (key, value) in options {
        let (Some(key), Some(value)) = (text(key), text(value)) else { return Err("an option is not written out".into()) };
        match key.as_str() {
            "encrypted_attribute" if names.len() == 1 && is_ident(&value) => column = Some(value),
            "key_table" if is_ident(&value) => key_table = value,
            "key_attribute" if names.len() == 1 && is_ident(&value) => key_column = Some(value),
            "type" if value == "string" => {}
            _ => return Err(format!("`{key}:` is not modelled")),
        }
    }
    let table = app.schema.tables.get(&model.table.0);
    names
        .into_iter()
        .map(|name| {
            let column = column.clone().unwrap_or_else(|| format!("{name}_ciphertext"));
            let texts = |c: &crate::schema::Column| matches!(c.col_type, crate::schema::ColumnType::String { .. } | crate::schema::ColumnType::Text);
            if !table.is_some_and(|t| t.columns.iter().any(|c| c.name.as_str() == column && texts(c))) {
                return Err(format!("`{}` has no text column `{column}`", model.table.0));
            }
            // The gem writes the text there too, and only warns: here the plain column would take it instead of the other.
            if table.is_some_and(|t| t.columns.iter().any(|c| c.name.as_str() == name)) {
                return Err(format!("`{}` has a column `{name}` as well, which holds the text in the open", model.table.0));
            }
            let key_column = key_column.clone().unwrap_or_else(|| column.clone());
            Ok(Encrypted { name, column, key_table: key_table.clone(), key_column })
        })
        .collect()
}

fn source(model: &Model, encrypted: &[Encrypted], app: &App) -> String {
    let mut body = String::new();
    for Encrypted { name, column, key_table, key_column } in encrypted {
        let key = format!("\"{key_table}\", \"{key_column}\"");
        body.push_str(&format!(
            r#"  def {name}
    ::Lockbox.decrypt_text({key}, {column})
  end
  def {name}=(value)
    self.{column} = ::Lockbox.encrypt_text({key}, value.nil? ? nil : value.to_s)
  end
  def {name}?
    !{column}.nil? && {column} != ""
  end
  def {name}_was
    ::Lockbox.decrypt_text({key}, {column}_was)
  end
  def {name}_changed?
    {name}_was != {name}
  end
"#
        ));
    }
    let shown = app.schema.tables.get(&model.table.0).into_iter().flat_map(|t| &t.columns).map(|c| {
        let column = c.name.as_str();
        match encrypted.iter().find(|e| e.column == column) {
            Some(e) => format!("{}: #{{{column}.nil? ? \"nil\" : \"[FILTERED]\"}}", e.name),
            None => format!("{column}: #{{::Lockbox.shown({column})}}"),
        }
    });
    let shown: Vec<String> = shown.collect();
    let columns: Vec<String> = encrypted.iter().map(|e| format!(":{}", e.column)).collect();
    format!(
        "class LockboxSynth < ApplicationRecord\n{body}  def inspect\n    \"#<{} {}>\"\n  end\n  def self.{UNSERIALIZED}\n    [{}]\n  end\nend\n",
        model.name.0,
        shown.join(", "),
        columns.join(", ")
    )
}
