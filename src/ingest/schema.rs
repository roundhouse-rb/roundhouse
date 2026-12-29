//! `db/schema.rb` — parse the Rails schema DSL (`ActiveRecord::Schema`
//! plus a sequence of `create_table`s with column calls) into a
//! target-neutral `Schema`. Rails' implicit bigint `id` primary key is
//! synthesized here unless `id: false` is passed to `create_table`.
//!
//! When `db/schema.rb` is absent (never migrated locally, gitignored,
//! or a juntos-style app that only ships migrations), the same column
//! facts can usually be recovered by folding `db/migrate/*.rb` in
//! timestamp order — [`ingest_migration`] handles one file of that
//! fold. Both paths share the `create_table` recognizer: schema.rb is
//! itself a sequence of `create_table` calls, just with string names
//! where migrations use symbols and with `t.timestamps` already
//! materialized into explicit datetime columns.

use ruby_prism::Node;
use sha2::{Digest, Sha256};
use super::prism_api::PrismLocation;

use indexmap::IndexMap;

use crate::schema::generated::GeneratedExpressionDialect;
use crate::schema::{Column, ColumnType, GeneratedColumn, GeneratedColumnStorage, Index, Schema, Table};
use crate::{Symbol, TableRef};

use super::util::{
    bool_value, constant_id_str, find_first_class, flatten_statements, integer_value,
    string_value, symbol_or_string_value, symbol_value, walk_calls,
};
use super::{IngestError, IngestResult};

/// Ingest a Rails schema with the Portable generated-expression grammar.
/// PostgreSQL-only casts require the explicit DDL-dialect entry point.
pub fn ingest_schema(source: &[u8], file: &str) -> IngestResult<Schema> {
    ingest_schema_with_generated_expression_dialect(
        source,
        file,
        GeneratedExpressionDialect::Portable,
    )
}

/// Ingest a Rails schema while validating generated expressions for an
/// explicit DDL source dialect. Application ingestion passes the one its
/// `config/database.yml` settles, never Postgres; [`ingest_schema`] is Portable.
/// Under `OtherDatabase` a CHECK or index expression the grammar can't
/// read is left out with a warning (in the [`super::prism::scope`] buffer).
pub fn ingest_schema_with_generated_expression_dialect(
    source: &[u8],
    file: &str,
    dialect: GeneratedExpressionDialect,
) -> IngestResult<Schema> {
    super::sources::register(file, &String::from_utf8_lossy(source));
    let result = super::prism::parse(source, file);
    let root = result.node();

    let mut schema = Schema::default();
    // Columns the walk could not model. A dropped column used to be
    // silent, and its index was still emitted — so the DDL failed
    // with `no such column` on the first uuid-keyed app (#83). Survey
    // runs ledger every one; a strict run fails on the first.
    let mut gaps: Vec<IngestError> = Vec::new();
    walk_calls(&root, &mut |call| {
        match constant_id_str(&call.name()) {
            "create_table" => {
                if let Some((name, table, table_pg_defaults)) =
                    table_from_create_table(call, file, &mut gaps, dialect)
                {
                    if table_pg_defaults.is_empty() {
                        schema.postgres_default_expressions.remove(&name);
                    } else {
                        schema.postgres_default_expressions.insert(name.clone(), table_pg_defaults);
                    }
                    schema.tables.insert(name, table);
                }
            }
            // `create_view "name", sql_definition: <<~SQL …`, which the
            // scenic gem writes (`super::scenic`). A SQL view backs a
            // model just like a table, so register its columns —
            // the SELECT's list — as a Table. ReplyingComment is the
            // lobsters case.
            // `create_virtual_table "message_search_index", "fts5",
            // ["body", "tokenize=porter"]` — campfire's full-text
            // search index. It is a real table the app writes to
            // (`Message::Searchable` keeps it in step through
            // after_*_commit callbacks), so it has to reach the DDL;
            // unregistered, every message insert died on "no such
            // table".
            "create_virtual_table" => {
                if let Some((name, table)) = virtual_table_from_call(call) {
                    schema.tables.insert(name, table);
                }
            }
            "create_view" => {
                // `create_table`s are dumped before views, so the
                // tables a view projects are already in `schema.tables`
                // — pass them so direct column projections get their
                // real types instead of a name guess.
                if let Some((name, table)) = super::scenic::view_from_create_view(call, &schema.tables) {
                    schema.tables.insert(name, table);
                }
            }
            // Dumped after every create_table, so the target tables are
            // in place by the time these fold in.
            "add_foreign_key" => {
                let args: Vec<Node<'_>> = call
                    .arguments()
                    .map(|a| a.arguments().iter().collect())
                    .unwrap_or_default();
                if let Err(gap) = apply_add_foreign_key(&args, &mut schema, file) { gaps.push(gap); }
            }
            "change_table" => {
                if let Err(gap) = apply_change_table(call, &call_arguments(call), file, &mut schema, dialect) { gaps.push(gap); }
            }
            verb @ ("add_check_constraint" | "add_index" | "add_reference" | "add_belongs_to") => {
                if let Err(gap) = apply_table_verb(verb, &call_arguments(call), file, &mut schema, dialect) { gaps.push(gap); }
            }
            // Dumped ahead of the tables (`create_schema`, then
            // `enable_extension`), as the PostgreSQL DDL creates them.
            verb @ ("enable_extension" | "disable_extension" | "create_schema" | "drop_schema") => {
                if let Err(gap) = apply_database_object_verb(verb, &call_arguments(call), file, &mut schema) { gaps.push(gap); }
            }
            _ => {}
        }
    });

    if !gaps.is_empty() {
        if super::survey::is_active() {
            for gap in &gaps {
                super::survey::record(gap);
            }
        } else {
            return Err(gaps.swap_remove(0));
        }
    }
    Ok(schema)
}

/// Fold one `db/migrate/*.rb` file into `schema` — the fallback schema
/// source when `db/schema.rb` is absent. The caller iterates files in
/// filename order (timestamp prefixes sort chronologically).
///
/// Only the migration's `change` method is replayed (`up` when no
/// `change` exists; `down` is never touched). `change_table` blocks
/// fold through the verbs their `t.<method>` calls stand for
/// ([`apply_change_table`]), and `execute` folds when its SQL only
/// changes a table's default character set or collation
/// ([`apply_execute`]). Schema-mutating verbs we can't fold
/// deterministically (other raw SQL, the verbs in
/// `UNSUPPORTED_VERBS`, or a verb whose table or column name is not a
/// literal) error with a pointer to
/// `rails db:migrate`, which materializes the schema.rb this fallback
/// substitutes for. Receiver-less calls that aren't recognized verbs
/// are ignored: migrations legitimately contain arbitrary Ruby (data
/// backfills, `say`, …) that doesn't affect the schema.
pub fn ingest_migration(source: &[u8], file: &str, schema: &mut Schema) -> IngestResult<()> {
    ingest_migration_with_generated_expression_dialect(
        source,
        file,
        schema,
        GeneratedExpressionDialect::Portable,
    )
}

/// Fold one migration using an explicit generated-expression grammar.
/// Application ingest passes its schema's; [`ingest_migration`] is Portable.
pub fn ingest_migration_with_generated_expression_dialect(
    source: &[u8],
    file: &str,
    schema: &mut Schema,
    dialect: GeneratedExpressionDialect,
) -> IngestResult<()> {
    super::sources::register(file, &String::from_utf8_lossy(source));
    let result = super::prism::parse(source, file);
    let root = result.node();
    let Some(class) = find_first_class(&root) else {
        return Ok(());
    };

    let mut change_body: Option<Node<'_>> = None;
    let mut up_body: Option<Node<'_>> = None;
    if let Some(body) = class.body() {
        for stmt in flatten_statements(body) {
            if let Some(def) = stmt.as_def_node() {
                let name = constant_id_str(&def.name()).to_string();
                match name.as_str() {
                    "change" => change_body = def.body(),
                    "up" => up_body = def.body(),
                    _ => {}
                }
            }
        }
    }
    let Some(body) = change_body.or(up_body) else {
        return Ok(());
    };

    let mut err: Option<IngestError> = None;
    walk_migration(&body, schema, &mut |call, schema| {
        // Top-level migration verbs are receiver-less; receiver-bearing
        // calls are either `t.<column>` (handled inside create_table)
        // or app code in a backfill (not schema-affecting).
        let schema_self_call = call.receiver().is_some_and(|r| r.as_self_node().is_some())
            && matches!(constant_id_str(&call.name()), "add_foreign_key" | "add_reference" | "add_belongs_to");
        if err.is_some() || call.receiver().is_some() && !schema_self_call {
            return;
        }
        let verb = constant_id_str(&call.name()).to_string();
        if let Err(e) = apply_migration_verb(&verb, call, file, schema, dialect) {
            err = Some(e);
        }
    });
    match err {
        Some(e) => Err(e),
        None => {
            for table in schema.tables.values() {
                if let Some((column, reason)) = crate::schema::generated::validate_table_with_dialect(table, dialect).into_iter().next() {
                    return Err(IngestError::Unsupported {
                        file: file.into(),
                        message: format!("generated column dropped: {}.{column}: {reason}", table.name),
                    });
                }
            }
            Ok(())
        }
    }
}

/// Not `walk_calls` alone, which leaves out both branches of an `add_column … unless column_exists?(…)`. `false` once a `return` ran.
fn walk_migration(node: &Node<'_>, schema: &mut Schema, f: &mut impl FnMut(&ruby_prism::CallNode<'_>, &mut Schema)) -> bool {
    if let Some(statements) = node.as_statements_node() {
        return statements.body().iter().all(|statement| walk_migration(&statement, schema, f));
    }
    if node.as_return_node().is_some() {
        return false;
    }
    let (condition, holds, otherwise) = if let Some(n) = node.as_if_node() {
        (n.predicate(), n.statements(), n.subsequent())
    } else if let Some(n) = node.as_unless_node() {
        // `unless c; a; else; b; end` runs `b` where `c` holds.
        let Some(answer) = schema_answers(&n.predicate(), schema) else { return true };
        let branch = if answer { n.else_clause().and_then(|e| e.statements()) } else { n.statements() };
        return branch.is_none_or(|b| walk_migration(&b.as_node(), schema, f));
    } else {
        walk_calls(node, &mut |call| f(call, schema));
        return true;
    };
    match schema_answers(&condition, schema) {
        Some(true) => holds.is_none_or(|b| walk_migration(&b.as_node(), schema, f)),
        Some(false) => match otherwise {
            Some(next) => match next.as_else_node() {
                Some(e) => e.statements().is_none_or(|b| walk_migration(&b.as_node(), schema, f)),
                None => walk_migration(&next, schema, f),
            },
            None => true,
        },
        None => true,
    }
}

fn schema_answers(condition: &Node<'_>, schema: &Schema) -> Option<bool> {
    if let Some(group) = condition.as_parentheses_node() {
        let body = group.body()?.as_statements_node()?.body();
        return if body.len() == 1 { schema_answers(&body.iter().next()?, schema) } else { None };
    }
    if let Some(both) = condition.as_and_node() {
        return Some(schema_answers(&both.left(), schema)? && schema_answers(&both.right(), schema)?);
    }
    if let Some(either) = condition.as_or_node() {
        return Some(schema_answers(&either.left(), schema)? || schema_answers(&either.right(), schema)?);
    }
    let call = condition.as_call_node()?;
    let name = constant_id_str(&call.name());
    if name == "!" {
        return Some(!schema_answers(&call.receiver()?, schema)?);
    }
    if call.receiver().is_some_and(|r| r.as_self_node().is_none()) || call.block().is_some() {
        return None;
    }
    let args = call_arguments(&call);
    let table = schema.tables.get(&Symbol::from(table_name_value(args.first()?)?.as_str()));
    match (name, args.as_slice()) {
        ("table_exists?", [_]) => Some(table.is_some()),
        // Not with a type or options: Rails compares those too.
        ("column_exists?", [_, column]) => {
            let column = name_value(column)?;
            Some(table.is_some_and(|t| t.columns.iter().any(|c| c.name.as_str() == column)))
        }
        _ => None,
    }
}

/// Verbs that mutate schema in ways the fold doesn't model. Erroring
/// (rather than skipping) keeps the derived schema honest — a silently
/// missed `revert` would surface later as baffling type errors. Raw SQL
/// (`execute`) gets the same treatment unless [`apply_execute`] can
/// prove it changes nothing the fold models.
const UNSUPPORTED_VERBS: &[&str] = &[
    "create_join_table",
    "drop_join_table",
    "rename_schema",
    "reversible",
    "revert",
    "up_only",
];

/// Apply one recognized schema-changing migration verb under the selected expression dialect.
fn apply_migration_verb(
    verb: &str,
    call: &ruby_prism::CallNode<'_>,
    file: &str,
    schema: &mut Schema,
    dialect: GeneratedExpressionDialect,
) -> Result<(), IngestError> {
    if UNSUPPORTED_VERBS.contains(&verb) {
        return Err(IngestError::Unsupported {
            file: file.into(),
            message: format!(
                "migration verb `{verb}` not supported by the schema fold — run \
                 `rails db:migrate` to materialize db/schema.rb"
            ),
        });
    }

    let args = call_arguments(call);
    match verb {
        "execute" => apply_execute(&args, file),
        "create_table" => {
            let mut gaps: Vec<IngestError> = Vec::new();
            let built = table_from_create_table(call, file, &mut gaps, dialect);
            if let Some(gap) = gaps.into_iter().next() {
                return Err(gap);
            }
            if let Some((name, table, table_pg_defaults)) = built {
                if table_pg_defaults.is_empty() {
                    schema.postgres_default_expressions.remove(&name);
                } else {
                    schema.postgres_default_expressions.insert(name.clone(), table_pg_defaults);
                }
                schema.tables.insert(name, table);
            }
            Ok(())
        }
        "change_table" => apply_change_table(call, &args, file, schema, dialect),
        _ => apply_table_verb(verb, &args, file, schema, dialect),
    }
}

/// `execute "<SQL>"`. The fold cannot run SQL, so a statement folds
/// only when it provably changes nothing the fold models, and anything
/// else stays a gap naming the verb, like `UNSUPPORTED_VERBS`. What
/// folds today are MySQL table options that set a table's default
/// character set or collation, the usual tail of a charset migration:
///
/// ```sql
/// ALTER TABLE posts COLLATE=utf8mb4_bin
/// ALTER TABLE posts DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_bin
/// ```
///
/// The fold models neither, and a table default only applies to columns
/// added later, so no column changes. `CONVERT TO CHARACTER SET` is not
/// one of them: it rewrites the existing string columns, and MySQL may
/// change their types to keep their length (a long `VARCHAR` can become
/// a `TEXT` type). The SQL must be a literal string (a heredoc with no
/// interpolation counts), and every statement in it has to be one of
/// these.
fn apply_execute(args: &[Node<'_>], file: &str) -> Result<(), IngestError> {
    let refuse = |why: String| {
        Err(IngestError::Unsupported {
            file: file.into(),
            message: format!(
                "migration verb `execute` {why}, which the schema fold does not model — run \
                 `rails db:migrate` to materialize db/schema.rb"
            ),
        })
    };
    // `execute(sql, name = nil)`: the name only labels the log line.
    let Some(sql) = args.first().and_then(literal_text) else {
        return refuse("is not given a literal SQL string".to_string());
    };
    let unmodeled = || {
        let collapsed = sql.split_whitespace().collect::<Vec<_>>().join(" ");
        let shown: String = collapsed.chars().take(80).collect();
        let ellipsis = if collapsed.chars().count() > 80 { "…" } else { "" };
        refuse(format!("runs `{shown}{ellipsis}`"))
    };
    let Some(tokens) = sql_tokens(&sql) else {
        return unmodeled();
    };
    for statement in tokens.split(|token| *token == SqlToken::Punct(';')) {
        if !statement.is_empty() && !is_table_charset_change(statement) {
            return unmodeled();
        }
    }
    Ok(())
}

/// The text of a string literal, including a heredoc whose parts are
/// all literal text (`<<~SQL` dedents into several string parts).
/// `None` for anything that interpolates or is not a string.
fn literal_text(node: &Node<'_>) -> Option<String> {
    if let Some(string) = node.as_string_node() {
        return std::str::from_utf8(string.unescaped()).ok().map(str::to_string);
    }
    let mut text = String::new();
    for part in node.as_interpolated_string_node()?.parts().iter() {
        text.push_str(&literal_text(&part)?);
    }
    Some(text)
}

/// One token of the SQL [`apply_execute`] reads.
#[derive(Debug, PartialEq)]
enum SqlToken {
    /// A bare word, uppercased: a keyword or an unquoted name.
    Word(String),
    /// A quoted name (`` `posts` ``, `"posts"`) or string (`'utf8mb4'`).
    Quoted(String),
    /// `=`, `,`, `.` or `;`.
    Punct(char),
}

/// Tokenize `sql`, dropping whitespace and comments. `None` for anything
/// outside the small grammar the fold reads, including MySQL's
/// executable comments (`/*! … */`), MariaDB's (`/*M! … */`) and
/// optimizer hints (`/*+ … */`), which run their contents rather than
/// hiding them.
fn sql_tokens(sql: &str) -> Option<Vec<SqlToken>> {
    let characters: Vec<char> = sql.chars().collect();
    let mut tokens = Vec::new();
    let mut position = 0;
    while let Some(&character) = characters.get(position) {
        let next = characters.get(position + 1).copied();
        match character {
            _ if character.is_whitespace() => position += 1,
            '-' if next == Some('-') => {
                while characters.get(position).is_some_and(|&c| c != '\n') {
                    position += 1;
                }
            }
            '/' if next == Some('*') => {
                let third = characters.get(position + 2).copied();
                if matches!(third, Some('!' | '+'))
                    || (matches!(third, Some('M' | 'm')) && characters.get(position + 3) == Some(&'!'))
                {
                    return None;
                }
                let close = (position + 2..characters.len().saturating_sub(1))
                    .find(|&at| characters[at] == '*' && characters[at + 1] == '/')?;
                position = close + 2;
            }
            '\'' | '"' | '`' => {
                let mut text = String::new();
                position += 1;
                loop {
                    match characters.get(position) {
                        None | Some('\\') => return None,
                        Some(&c) if c == character => {
                            if characters.get(position + 1) == Some(&character) {
                                text.push(character);
                                position += 2;
                            } else {
                                position += 1;
                                break;
                            }
                        }
                        Some(&c) => {
                            text.push(c);
                            position += 1;
                        }
                    }
                }
                tokens.push(SqlToken::Quoted(text));
            }
            '=' | ',' | '.' | ';' => {
                tokens.push(SqlToken::Punct(character));
                position += 1;
            }
            _ if character.is_ascii_alphanumeric() || character == '_' || character == '$' => {
                let start = position;
                while characters
                    .get(position)
                    .is_some_and(|&c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
                {
                    position += 1;
                }
                let word: String = characters[start..position].iter().collect();
                tokens.push(SqlToken::Word(word.to_ascii_uppercase()));
            }
            _ => return None,
        }
    }
    Some(tokens)
}

/// `ALTER TABLE <name> <option>[[,] <option>]…` where every option sets
/// the table's default character set or collation:
/// `[DEFAULT] {CHARACTER SET | CHARSET} [=] <name>` or
/// `[DEFAULT] COLLATE [=] <name>`.
fn is_table_charset_change(statement: &[SqlToken]) -> bool {
    let word = |at: usize, keyword: &str| matches!(statement.get(at), Some(SqlToken::Word(w)) if w == keyword);
    let punct = |at: usize, mark: char| statement.get(at) == Some(&SqlToken::Punct(mark));
    let name = |at: usize| matches!(statement.get(at), Some(SqlToken::Word(_) | SqlToken::Quoted(_)));
    // `CHARACTER SET` or `CHARSET` at `at`: the position after it.
    let charset = |at: usize| match () {
        _ if word(at, "CHARACTER") && word(at + 1, "SET") => Some(at + 2),
        _ if word(at, "CHARSET") => Some(at + 1),
        _ => None,
    };
    if !(word(0, "ALTER") && word(1, "TABLE") && name(2)) {
        return false;
    }
    let mut at = 3;
    if punct(at, '.') {
        if !name(at + 1) {
            return false;
        }
        at += 2;
    }
    let mut options = 0;
    while at < statement.len() {
        if options > 0 && punct(at, ',') {
            at += 1;
        }
        if word(at, "DEFAULT") {
            at += 1;
        }
        let Some(after) = charset(at).or_else(|| word(at, "COLLATE").then_some(at + 1)) else {
            return false;
        };
        at = if punct(after, '=') { after + 1 } else { after };
        if !name(at) {
            return false;
        }
        at += 1;
        options += 1;
    }
    options > 0
}

/// A call's arguments, in order.
fn call_arguments<'pr>(call: &ruby_prism::CallNode<'pr>) -> Vec<Node<'pr>> {
    call.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default()
}

/// Apply one migration verb whose first argument names the table it
/// changes. `change_table`'s `t.<method>` calls come here too, with the
/// block's table prepended to their own arguments.
fn apply_table_verb(
    verb: &str,
    args: &[Node<'_>],
    file: &str,
    schema: &mut Schema,
    dialect: GeneratedExpressionDialect,
) -> Result<(), IngestError> {
    let arg_name = |i: usize| args.get(i).and_then(table_name_value);
    // A verb whose table or column name is not a literal cannot apply,
    // and skipping it left the column typed: a
    // `remove_column(:idx, :"col_#{n}")` in an `each` loop
    // kept the dropped columns.
    let named = match verb {
        "drop_table" | "add_timestamps" | "remove_timestamps"
        | "add_index" | "add_check_constraint" | "remove_check_constraint" | "validate_check_constraint" | "validate_constraint" => 1,
        "rename_table" | "remove_column" | "change_column_null" | "change_column_default"
        | "add_reference" | "add_belongs_to" | "remove_reference" | "remove_belongs_to" => 2,
        "add_column" | "change_column" | "rename_column" | "rename_index" => 3,
        _ => 0,
    };
    if let Some(i) = (0..named).find(|&i| arg_name(i).is_none()) {
        let line = args.get(i).and_then(|n| super::sources::line_at(file, n.location().start_offset())).unwrap_or(1);
        return Err(IngestError::Unsupported {
            file: file.into(),
            message: format!(
                "line {line}: migration `{verb}` argument {} is not a literal name; the schema fold cannot apply it",
                i + 1
            ),
        });
    }

    // Not a braced hash: `change_column_default :posts, :meta, { 1 => "a" }` is data.
    let unchecked_below = matches!(
        verb,
        "drop_table" | "rename_table" | "remove_column" | "rename_column" | "change_column_null" | "change_column_default"
            | "add_timestamps" | "remove_timestamps" | "add_reference" | "add_belongs_to" | "remove_reference"
            | "remove_belongs_to" | "add_index" | "remove_index"
    );
    if unchecked_below && args.iter().any(|arg| arg.as_keyword_hash_node().is_some() && hides_options(std::slice::from_ref(arg))) {
        let line = super::sources::line_at(file, args[0].location().start_offset()).unwrap_or(1);
        return Err(IngestError::Unsupported {
            file: file.into(),
            message: format!("line {line}: migration `{verb}` options cannot use keyword splats or computed keys: the schema fold cannot tell which options they set"),
        });
    }

    // Key changes cancel the evidence for a plain id:false table; they
    // do not infer new constraints with adapter-specific semantics.
    let changes_key = match verb {
        "add_primary_key" | "remove_primary_key" => true,
        "add_column" | "change_column" | "remove_column" | "remove_columns" | "rename_column" => {
            args.iter().skip(1).any(|arg| {
                name_value(arg).is_some_and(|name| name == "id" || name == "primary_key")
            }) || kwarg_value(args.iter(), "primary_key").is_some()
        }
        _ => false,
    };
    if changes_key {
        if let Some(table) = arg_name(0).and_then(|name| schema.tables.get_mut(&Symbol::from(name))) {
            table.known_keyless = false;
        }
    }

    match verb {
        "drop_table" => {
            if let Some(name) = arg_name(0) {
                let key = Symbol::from(name);
                schema.tables.shift_remove(&key);
                schema.postgres_default_expressions.remove(&key);
            }
        }
        "rename_table" => {
            if let (Some(old), Some(new)) = (arg_name(0), arg_name(1)) {
                if let Some(mut table) = schema.tables.shift_remove(&Symbol::from(old.as_str())) {
                    table.name = Symbol::from(new.clone());
                    // an index carrying the generated name follows the table's
                    // (Rails' rename_table_indexes)
                    for idx in &mut table.indexes {
                        let cols: Vec<&str> = idx.columns.iter().map(|c| c.as_str()).collect();
                        if idx.name.as_str() == default_index_name(&old, &cols) {
                            idx.name = Symbol::from(default_index_name(&new, &cols));
                        }
                    }
                    schema.tables.insert(Symbol::from(new.clone()), table);
                    if let Some(pg) = schema.postgres_default_expressions.remove(&Symbol::from(old.as_str())) {
                        schema.postgres_default_expressions.insert(Symbol::from(new.as_str()), pg);
                    } else {
                        schema.postgres_default_expressions.remove(&Symbol::from(new.as_str()));
                    }
                    // Foreign keys follow the table: SQLite and PostgreSQL both retarget them.
                    for fk in schema.tables.values_mut().flat_map(|t| t.foreign_keys.iter_mut()).filter(|fk| fk.to_table.0.as_str() == old) {
                        fk.to_table = TableRef(Symbol::from(new.as_str()));
                    }
                }
            }
        }
        "add_column" | "change_column" => {
            if let (Some(t), Some(c), Some(ty)) = (arg_name(0), arg_name(1), arg_name(2)) {
                // An unconfigured app refuses a change its conditions no longer
                // read alike under; the table stays as it was, as when the
                // column itself is refused.
                let t_sym = Symbol::from(t.as_str());
                let before = (dialect == GeneratedExpressionDialect::Portable).then(|| schema.tables.get(&t_sym).cloned()).flatten();
                let before_pg = (dialect == GeneratedExpressionDialect::Portable)
                    .then(|| schema.postgres_default_expressions.get(&t_sym).cloned());
                fold_column(verb, &t, c, &ty, &args[3..], file, schema, dialect)?;
                if let Some(table) = schema.tables.get_mut(&t_sym) {
                    if let Err(refusal) = read_conditions_again(table, dialect, file, node_span(&args[1])) {
                        if let Some(before) = before {
                            *table = before;
                        }
                        if let Some(before_pg) = before_pg {
                            match before_pg {
                                Some(pg) => {
                                    schema.postgres_default_expressions.insert(t_sym, pg);
                                }
                                None => {
                                    schema.postgres_default_expressions.remove(&t_sym);
                                }
                            }
                        }
                        return Err(refusal);
                    }
                }
            }
        }
        "remove_column" => {
            if let (Some(t), Some(c)) = (arg_name(0), arg_name(1)) {
                remove_named_column(verb, &t, &c, file, schema, dialect)?;
            }
        }
        "rename_column" => {
            if let (Some(t), Some(old), Some(new)) = (arg_name(0), arg_name(1), arg_name(2)) {
                if let Some(table) = schema.tables.get(&Symbol::from(t.as_str())) {
                    refuse_composite_primary_key_mutation(verb, table, &old, file)?;
                    refuse_predicate_column(verb, table, &old, file)?;
                    if old != new {
                        refuse_indexed_generated_column_mutation(verb, table, &old, file)?;
                        if table.columns.iter().any(|column| column.generated.is_some()) {
                            let mut candidate = table.clone();
                            for column in &mut candidate.columns {
                                if column.name.as_str() == old {
                                    column.name = Symbol::from(new.clone());
                                }
                            }
                            validate_generated_migration_candidate(&candidate, verb, file, dialect)?;
                        }
                    }
                }
                if let Some(table) = schema.tables.get_mut(&Symbol::from(t.as_str())) {
                    for col in &mut table.columns {
                        if col.name.as_str() == old {
                            col.name = Symbol::from(new.clone());
                        }
                    }
                    // the indexes and foreign keys over it follow the column,
                    // as SQLite's RENAME COLUMN carries them: left on the old
                    // name, the schema's CREATE INDEX named a column that no
                    // longer exists
                    for idx in &mut table.indexes {
                        for c in &mut idx.columns {
                            if c.as_str() == old {
                                *c = Symbol::from(new.clone());
                            }
                        }
                    }
                    for key in table.foreign_keys.iter_mut().flat_map(|fk| fk.from_columns.iter_mut()) {
                        if key.as_str() == old {
                            *key = Symbol::from(new.clone());
                        }
                    }
                    // an index over it carrying the generated name is
                    // renamed for the new column (Rails'
                    // rename_column_indexes)
                    for idx in &mut table.indexes {
                        let cols: Vec<&str> = idx.columns.iter().map(|c| c.as_str()).collect();
                        if !cols.contains(&new.as_str()) {
                            continue;
                        }
                        let old_cols: Vec<&str> =
                            cols.iter().map(|c| if *c == new.as_str() { old.as_str() } else { c }).collect();
                        if idx.name.as_str() == default_index_name(&t, &old_cols) {
                            idx.name = Symbol::from(default_index_name(&t, &cols));
                        }
                    }
                }
                // keys in any table that point at the column follow it too, as
                // SQLite's RENAME COLUMN rewrites their REFERENCES (self-references included)
                for fk in schema.tables.values_mut().flat_map(|table| table.foreign_keys.iter_mut()) {
                    if fk.to_table.0.as_str() == t {
                        for key in &mut fk.to_columns {
                            if key.as_str() == old {
                                *key = Symbol::from(new.clone());
                            }
                        }
                    }
                }
                if old != new {
                    let t_sym = Symbol::from(t.as_str());
                    if let Some(cols) = schema.postgres_default_expressions.get_mut(&t_sym) {
                        if let Some(sql) = cols.remove(&Symbol::from(old.as_str())) {
                            cols.insert(Symbol::from(new.as_str()), sql);
                        } else {
                            cols.remove(&Symbol::from(new.as_str()));
                        }
                        if cols.is_empty() {
                            schema.postgres_default_expressions.remove(&t_sym);
                        }
                    }
                }
            }
        }
        "change_column_null" => {
            // change_column_null :table, :col, <allow-null bool>
            if let (Some(t), Some(c), Some(allow)) =
                (arg_name(0), arg_name(1), args.get(2).and_then(bool_value))
            {
                if let Some(table) = schema.tables.get_mut(&Symbol::from(t)) {
                    for col in &mut table.columns {
                        if col.name.as_str() == c {
                            col.nullable = allow;
                        }
                    }
                }
            }
        }
        "change_column_default" => {
            // Positional literal or `from:`/`to:` kwargs; only literals
            // are retained (parity with the schema.rb parser).
            if let (Some(t), Some(c)) = (arg_name(0), arg_name(1)) {
                let to_kwarg = kwarg_value(args.iter().skip(2), "to");
                let value = to_kwarg.as_ref().or_else(|| args.get(2));
                let is_hstore = schema.tables.get(&Symbol::from(t.as_str()))
                    .is_some_and(|table| table.columns.iter().any(|col| col.name.as_str() == c && col.col_type == ColumnType::Hstore));
                let hstore = value.filter(|_| is_hstore).and_then(hstore_default_value);
                let mut left_out_pg: Option<String> = None;
                let expression = value.filter(|n| hstore.is_none() && sql_default_candidate(n))
                    .map(sql_default_expression).transpose()
                    .or_else(|gap| match value {
                        Some(n) if leave_out_default(&gap, dialect, file, node_span(n), &t, &c) => {
                            left_out_pg = gap.sql.clone();
                            Ok(None)
                        }
                        _ => Err(gap),
                    })
                    .map_err(|gap| IngestError::Unsupported { file: file.into(), message: gap.to_string() }).and_then(|expression| {
                        if let Some(sql) = expression.as_deref() {
                            if let Some(col) = schema.tables.get(&Symbol::from(t.as_str())).and_then(|table| table.columns.iter().find(|col| col.name.as_str() == c)) {
                                validate_sql_default_type(sql, col.col_type == ColumnType::Boolean, !col.array && col.col_type.stores_sql_literal_default_as_text())
                                    .map_err(|message| IngestError::Unsupported { file: file.into(), message: format!("default for {t}.{c}: {message}") })?;
                            }
                        }
                        Ok(expression)
                    }).or_else(|gap| super::survey::continue_or_fail(gap).map(|()| None))?;
                // (one the column cannot hold is reported, and then left out as a default no rule reads is)
                let hstore = hstore_default(hstore, file, &t, &c)?;
                let default_for = |col: &Column| {
                    if col.col_type == ColumnType::Hstore {
                        return hstore.clone();
                    }
                    value.and_then(|value| {
                        if !col.array && matches!(col.col_type, ColumnType::Json | ColumnType::Jsonb) {
                            json_default_value(value)
                        } else {
                            default_value(value)
                        }
                    })
                };
                if let Some(table) = schema.tables.get(&Symbol::from(t.as_str())) {
                    if table.columns.iter().any(|column| column.generated.is_some()) {
                        let mut candidate = table.clone();
                        for col in &mut candidate.columns {
                            if col.name.as_str() == c {
                                col.default = default_for(col);
                                col.default_expression = expression.clone();
                            }
                        }
                        validate_generated_migration_candidate(&candidate, verb, file, dialect)?;
                    }
                }
                let mut updated = false;
                if let Some(table) = schema.tables.get_mut(&Symbol::from(t.as_str())) {
                    for col in &mut table.columns {
                        if col.name.as_str() == c {
                            col.default = default_for(col);
                            col.default_expression = expression.clone();
                            updated = true;
                        }
                    }
                }
                if updated {
                    if let Some(pg_sql) = left_out_pg {
                        set_pg_default(schema, &t, &c, pg_sql);
                    } else {
                        remove_pg_default(schema, &t, &c);
                    }
                }
            }
        }
        "add_timestamps" => {
            if let Some(t) = arg_name(0) {
                // Rails' `add_timestamps` makes both columns `null: false`
                // unless the options say otherwise.
                let opts = parse_column_opts(args.iter().skip(1));
                if let Some(table) = schema.tables.get_mut(&Symbol::from(t.as_str())) {
                    for col in timestamp_columns_with(opts.nullable.unwrap_or(false)) {
                        table.columns.retain(|x| x.name != col.name);
                        table.columns.push(col);
                    }
                }
                remove_pg_default(schema, &t, "created_at");
                remove_pg_default(schema, &t, "updated_at");
            }
        }
        "remove_timestamps" => {
            if let Some(t) = arg_name(0) {
                for c in ["created_at", "updated_at"] {
                    remove_named_column(verb, &t, c, file, schema, dialect)?;
                }
            }
        }
        "add_reference" | "add_belongs_to" => {
            if let (Some(t), Some(name)) = (arg_name(0), arg_name(1)) {
                // `add_reference :comments, :article` adds what Rails'
                // ReferenceDefinition does: `article_id` (with `null:`), its
                // index and, below, its foreign key
                let options = &args[2.min(args.len())..];
                let mut id = reference_column(&name);
                let mut opts = parse_column_opts(options.iter());
                let physical_name = format!("{name}_id");
                let pg_default = leave_out_column_default(&mut opts, "references", dialect, file, &t, &physical_name);
                if opts.array && pg_default.is_some() {
                    return Err(IngestError::Unsupported {
                        file: file.into(),
                        message: format!("`{verb} :{t}, :{name}, array: true` with a database default is not modeled: the column would be a scalar"),
                    });
                }
                // A default the fold cannot read would leave the column with none where Rails sets one.
                if let Some(value) = kwarg_value(options.iter(), "default").filter(|v| v.as_nil_node().is_none()) {
                    if opts.default.is_none()
                        && !matches!(opts.default_expression, Some((_, Ok(_))))
                        && pg_default.is_none()
                    {
                        return Err(IngestError::Unsupported {
                            file: file.into(),
                            message: format!("`{verb} :{t}, :{name}, default:` is `{}`, a value the migration fold does not read", String::from_utf8_lossy(value.location().as_slice())),
                        });
                    }
                }
                id.nullable = opts.nullable.unwrap_or(true);
                id.integer_limit = integer_reference_limit(options, opts.limit);
                id.default = opts.default;
                id.default_expression = opts.default_expression.and_then(|(_, sql)| sql.ok());
                let (cols, idxs) = reference_definition(&t, id, options, file)?;
                let mut added_id_col: Option<Symbol> = None;
                if let Some(table) = schema.tables.get_mut(&Symbol::from(t.as_str())) {
                    // Stage columns, indexes, and foreign key on a candidate clone so a
                    // failing foreign-key parse leaves neither the table nor pg_defaults
                    // partially mutated (e.g. in survey mode).
                    let mut candidate = table.clone();
                    // A column under the logical name goes only when it is a reference an
                    // earlier fold stored that way; an ordinary `author` stays, as in Rails.
                    // `if_not_exists: true` keeps a column already there, as Rails skips it.
                    let if_not_exists = kwarg_value(options.iter(), "if_not_exists").is_some_and(|v| bool_value(&v) == Some(true));
                    let cols: Vec<Column> = cols
                        .into_iter()
                        .filter(|c| !(if_not_exists && candidate.columns.iter().any(|x| x.name == c.name)))
                        .collect();
                    added_id_col = cols.iter().find(|c| c.name.as_str() == physical_name).map(|c| c.name.clone());
                    candidate.columns.retain(|x| {
                        !(x.name.as_str() == name && !name.ends_with("_id") && matches!(x.col_type, ColumnType::Reference { .. }))
                            && !cols.iter().any(|c| c.name == x.name)
                    });
                    candidate.columns.extend(cols);
                    // `if_not_exists` reaches the index too: one already under the name stays as it is (its `unique:` and all).
                    let idxs: Vec<Index> = idxs.into_iter().filter(|n| !(if_not_exists && candidate.indexes.iter().any(|i| i.name == n.name))).collect();
                    candidate.indexes.retain(|i| !idxs.iter().any(|n| n.name == i.name));
                    candidate.indexes.extend(idxs);
                    apply_reference_foreign_key(&args[1..], &mut candidate, file)?;
                    *table = candidate;
                }
                if let Some(id_col) = added_id_col {
                    if let Some(pg_sql) = pg_default {
                        set_pg_default(schema, &t, id_col.as_str(), pg_sql);
                    } else {
                        remove_pg_default(schema, &t, id_col.as_str());
                    }
                }
            }
        }
        "remove_reference" | "remove_belongs_to" => {
            if let (Some(t), Some(name)) = (arg_name(0), arg_name(1)) {
                // Rails removes `<name>_id` (and `<name>_type` with
                // `polymorphic: true`), the indexes over them and the foreign
                // key from them. A schema folded before references were
                // named `_id` may still hold one under its logical name.
                let physical = format!("{name}_id");
                let polymorphic = kwarg_value(args.iter().skip(2), "polymorphic")
                    .is_some_and(|v| v.as_nil_node().is_none() && bool_value(&v) != Some(false));
                let type_column = format!("{name}_type");
                let removed = |column: &Column| column.name.as_str() == physical
                    || (column.name.as_str() == name && !name.ends_with("_id") && matches!(column.col_type, ColumnType::Reference { .. }))
                    || (polymorphic && column.name.as_str() == type_column);
                if let Some(table) = schema.tables.get(&Symbol::from(t.as_str())) {
                    let no_id = !table.columns.iter().any(|column| column.name.as_str() == physical);
                    for column in table.columns.iter().filter(|column| removed(column)) {
                        refuse_composite_primary_key_mutation(verb, table, column.name.as_str(), file)?;
                    }
                    let mut dropped = vec![physical.as_str()];
                    if polymorphic {
                        dropped.push(type_column.as_str());
                    }
                    refuse_composite_foreign_key_mutation(verb, table, &dropped, file)?;
                    for column in &dropped {
                        refuse_predicate_column(verb, table, column, file)?;
                    }
                    if no_id && table.columns.iter().any(|column| {
                        column.name.as_str() == name && column.generated.is_some()
                    }) {
                        return Err(IngestError::Unsupported {
                            file: file.into(),
                            message: format!(
                                "generated column cannot be removed with `{verb}`: {}.{name} is not a reference",
                                table.name.as_str()
                            ),
                        });
                    }
                    if table.columns.iter().any(|column| column.generated.is_some()) {
                        // Without a `<name>_id`, PostgreSQL fails the removal (SQLite skips
                        // it), so a generated column reading an ordinary `<name>` still refuses.
                        let mut candidate = table.clone();
                        candidate.columns.retain(|column| !removed(column) && !(no_id && column.name.as_str() == name));
                        validate_generated_migration_candidate(&candidate, verb, file, dialect)?;
                    }
                }
                if let Some(table) = schema.tables.get_mut(&Symbol::from(t.as_str())) {
                    table.columns.retain(|x| !removed(x));
                    table.foreign_keys.retain(|fk| {
                        !matches!(fk.from_columns.as_slice(), [key] if key.as_str() == physical
                            || (polymorphic && key.as_str() == type_column))
                    });
                    // Indexes over the removed column go too, as `remove_named_column` drops them.
                    let columns = &table.columns;
                    table.indexes.retain(|idx| idx.columns.iter().all(|name| columns.iter().any(|col| col.name == *name)));
                }
                remove_pg_default(schema, &t, &physical);
                if polymorphic {
                    remove_pg_default(schema, &t, &type_column);
                }
            }
        }
        "add_index" => {
            if let (Some(t), Some(keys)) = (arg_name(0), args.get(1)) {
                let (columns, expression) = index_keys(keys, file)?;
                if expression.is_some() || !columns.is_empty() {
                    if let Some(table) = schema.tables.get_mut(&Symbol::from(t.clone())) {
                        if expression.is_some() || columns.iter().all(|c| table.columns.iter().any(|col| col.name == *c)) {
                            if let Some(e) = expression.as_ref().filter(|e| !crate::emit::shared::schema_sql::schema_expression_supported(e, Some(table), dialect)) {
                                return leave_out_or_refuse(dialect, file, node_span(keys), &t, "index expression", e, || {
                                    IngestError::Unsupported { file: file.into(), message: format!("unsupported index expression on {t}") }
                                });
                            }
                            let index = build_index(&t, columns, expression, args.iter().skip(2), file)?;
                            if let Some(p) = index.predicate.as_ref().filter(|p| index.expression.is_some()
                                && !crate::emit::shared::schema_sql::schema_condition_supported(p, table, dialect)) {
                                return leave_out_or_refuse(dialect, file, node_span(keys), &t, "expression index `where:`", p, || {
                                    let line = super::sources::line_at(file, keys.location().start_offset()).unwrap_or(1);
                                    IngestError::Unsupported { file: file.into(), message: format!("line {line}: unsupported index predicate on {t}") }
                                });
                            }
                            table.indexes.push(index);
                        }
                    }
                }
            }
        }
        "remove_index" => {
            if let Some(t) = arg_name(0) {
                // `remove_index :t, :col`, or the `column:` / `name:` options.
                let keys = args.get(1).filter(|n| n.as_keyword_hash_node().is_none());
                let (mut columns, mut expression) = keys.map(|n| index_keys(n, file)).transpose()?.unwrap_or_default();
                if columns.is_empty() && expression.is_none() {
                    if let Some(value) = kwarg_value(args.iter().skip(1), "column") {
                        (columns, expression) = index_keys(&value, file)?;
                    }
                }
                if expression.is_some() && (hides_options(&args[1..])
                    || kwarg_value(args.iter().skip(1), "name").is_some_and(|v| name_value(&v).is_none())) {
                    let line = super::sources::line_at(file, args[1].location().start_offset()).unwrap_or(1);
                    return Err(IngestError::Unsupported { file: file.into(), message: format!("line {line}: expression index removal options must be literal") });
                }
                let by_name =
                    kwarg_value(args.iter().skip(1), "name").and_then(|v| string_value(&v).or_else(|| symbol_value(&v)));
                if let Some(table) = schema.tables.get_mut(&Symbol::from(t)) {
                    table.indexes.retain(|idx| {
                        let col_match = expression.as_ref().is_some_and(|e| idx.expression.as_ref() == Some(e))
                            || expression.is_none() && !columns.is_empty() && idx.expression.is_none() && idx.columns == columns;
                        let name_match =
                            by_name.as_deref().is_some_and(|n| idx.name.as_str() == n);
                        !(if expression.is_some() && by_name.is_some() { name_match } else { col_match || name_match })
                    });
                }
            }
        }
        "rename_index" => {
            if let (Some(t), Some(old), Some(new)) = (arg_name(0), arg_name(1), arg_name(2)) {
                if let Some(table) = schema.tables.get_mut(&Symbol::from(t)) {
                    for index in &mut table.indexes {
                        if index.name.as_str() == old {
                            index.name = Symbol::from(new.as_str());
                        }
                    }
                }
            }
        }
        // `add_foreign_key "comments", "articles"[, column:, primary_key:,
        // on_delete:, on_update:]` — recorded into `Table.foreign_keys` so
        // downstream consumers see the referential shape (the Roda/Sequel
        // conversion emits real `foreign_key` migration lines from it).
        // Column typing itself is unaffected: the FK column is already an
        // ordinary integer column from `create_table`.
        "add_foreign_key" => apply_add_foreign_key(args, schema, file)?,
        "remove_foreign_key" => apply_remove_foreign_key(args, file, schema)?,
        "add_check_constraint" | "remove_check_constraint" | "validate_check_constraint" | "validate_constraint" => {
            if let Some(table) = arg_name(0).and_then(|n| schema.tables.get_mut(&Symbol::from(n))) {
                if verb == "add_check_constraint" {
                    let mut check = check_constraint(&args[1..], file, table.name.as_str())?;
                    if !crate::emit::shared::schema_sql::schema_condition_supported(&check.expression, table, dialect)
                        && !crate::emit::shared::schema_sql::sqlite_check_expression(&check.expression, table, dialect) {
                        match carry_check(dialect, &check.expression, table) {
                            Some(carried) => check.carried_from = Some(std::mem::replace(&mut check.expression, carried)),
                            None => return leave_out_or_refuse(dialect, file, node_span(&args[1]), table.name.as_str(), "CHECK", &check.expression, || {
                                IngestError::Unsupported { file: file.into(), message: format!("unsupported CHECK expression on {}", table.name) }
                            }),
                        }
                    }
                    table.check_constraints.push(check);
                } else if verb == "remove_check_constraint" {
                    let name = kwarg_value(args.iter().skip(1), "name").map(|n| name_value(&n).ok_or_else(|| IngestError::Unsupported { file: file.into(), message: "CHECK name must be literal".into() })).transpose()?;
                    let expression = args.get(1).and_then(string_value);
                    if hides_options(&args[1..]) || name.is_none() && expression.is_none()
                        || args.get(1).is_some_and(|n| n.as_keyword_hash_node().is_none() && n.as_nil_node().is_none() && string_value(n).is_none()) {
                        return Err(IngestError::Unsupported { file: file.into(), message: "remove_check_constraint requires a literal name or expression".into() });
                    }
                    // Rails 8.1.4 removes the CHECK named `name:`, or else the
                    // name the expression generates, and compares names only
                    // (`check_constraint_for`): another CHECK that reads the
                    // same, or a carried one's rewritten text, stays.
                    let name = name.or_else(|| expression.as_deref().map(|e| rails_check_name(table.name.as_str(), e)));
                    table.check_constraints.retain(|c| c.name != name);
                } else if verb == "validate_check_constraint" {
                    let name = kwarg_value(args.iter().skip(1), "name").map(|n| name_value(&n).ok_or_else(|| IngestError::Unsupported { file: file.into(), message: "CHECK name must be literal".into() })).transpose()?;
                    let kw_expression = kwarg_value(args.iter().skip(1), "expression").map(|e| string_value(&e).ok_or_else(|| IngestError::Unsupported { file: file.into(), message: "CHECK expression must be literal".into() })).transpose()?;
                    let expression = kw_expression.or_else(|| args.get(1).and_then(string_value));
                    if hides_options(&args[1..]) || name.is_none() && expression.is_none()
                        || args.get(1).is_some_and(|n| n.as_keyword_hash_node().is_none() && n.as_nil_node().is_none() && string_value(n).is_none()) {
                        return Err(IngestError::Unsupported { file: file.into(), message: "validate_check_constraint requires a literal name or expression".into() });
                    }
                    let target_name = name.or_else(|| expression.as_deref().map(|e| rails_check_name(table.name.as_str(), e)));
                    let Some(existing) = table.check_constraints.iter_mut().find(|c| c.name == target_name) else {
                        return Err(IngestError::Unsupported {
                            file: file.into(),
                            message: format!("validate_check_constraint could not find matching CHECK constraint on {}", table.name),
                        });
                    };
                    existing.validated = true;
                } else {
                    // Generic `validate_constraint :table, :constraint_name` (or `name:` kwarg):
                    // update matching recorded CHECK constraints; other constraint kinds (e.g. FK) remain no-ops.
                    let kw_name = kwarg_value(args.iter().skip(1), "name").map(|n| name_value(&n).ok_or_else(|| IngestError::Unsupported { file: file.into(), message: "constraint name must be literal".into() })).transpose()?;
                    let pos_name = args.get(1).filter(|n| n.as_keyword_hash_node().is_none()).map(|n| name_value(n).ok_or_else(|| IngestError::Unsupported { file: file.into(), message: "validate_constraint requires a literal constraint name".into() })).transpose()?;
                    let target_name = kw_name.or(pos_name);
                    if hides_options(&args[1..]) || target_name.is_none() {
                        return Err(IngestError::Unsupported { file: file.into(), message: "validate_constraint requires a literal constraint name".into() });
                    }
                    if let Some(existing) = table.check_constraints.iter_mut().find(|c| c.name == target_name) {
                        existing.validated = true;
                    }
                }
            }
        }
        // Extensions and schemas don't affect column typing. They are
        // recorded for the PostgreSQL DDL, which creates them ahead of the
        // tables.
        "enable_extension" | "disable_extension" | "create_schema" | "drop_schema" => apply_database_object_verb(verb, args, file, schema)?,
        // Anything else receiver-less is arbitrary migration Ruby
        // (`say`, backfill helpers) — not schema-affecting.
        _ => {}
    }
    Ok(())
}

/// `enable_extension` / `disable_extension` / `create_schema` /
/// `drop_schema` with a literal name, folded into the schema's
/// [`Schema::extensions`] and [`Schema::schemas`]. A name that is not a
/// literal is left out of what the call creates, as every one was before;
/// a call with such a name that could remove what is already recorded is
/// refused (see [`unread_name`]).
///
/// Each verb follows what Rails runs. `enable_extension` is `CREATE
/// EXTENSION IF NOT EXISTS`, so enabling one already recorded keeps its
/// place and schema. `drop_schema` (and `create_schema` with `force:`) is
/// `DROP SCHEMA ... CASCADE`; see [`drop_folded_schema`]. `disable_extension`
/// with `force: :cascade` also drops whatever depends on the extension
/// (other extensions, columns of its types), which the fold can't tell,
/// so it is refused.
fn apply_database_object_verb(verb: &str, args: &[Node<'_>], file: &str, schema: &mut Schema) -> Result<(), IngestError> {
    let Some(name) = args.first().and_then(name_value) else { return unread_name(verb, args, file, schema) };
    // Rails' PostgreSQL adapter takes the last two dot-separated parts
    // as the schema and the extension (`name.to_s.split(".").values_at(-2, -1)`).
    let parts: Vec<&str> = name.split('.').collect();
    let bare = parts.last().copied().unwrap_or_default();
    match verb {
        "enable_extension" => {
            if !schema.extensions.iter().any(|e| e.name.as_str() == bare) {
                let in_schema = (parts.len() > 1).then(|| Symbol::from(parts[parts.len() - 2]));
                schema.extensions.push(crate::schema::Extension { name: Symbol::from(bare), schema: in_schema });
            }
        }
        "disable_extension" => {
            // A keyword splat (`**{ force: :cascade }`, `**options`) or a
            // computed key (`key => :cascade`) hides the `force:` it may carry.
            if hides_options(&args[1..]) {
                return Err(IngestError::Unsupported {
                    file: file.into(),
                    message: format!("disable_extension \"{name}\" with a ** keyword splat or a computed key may carry force: :cascade, which drops what depends on the extension and is not modelled; a db/schema.rb dumped after it holds the result"),
                });
            }
            // Rails adds CASCADE only for `force: :cascade`; any other
            // literal is a plain drop.
            if let Some(force) = kwarg_value(args.iter().skip(1), "force") {
                let plain = force.as_false_node().is_some()
                    || force.as_nil_node().is_some()
                    || force.as_true_node().is_some()
                    || force.as_symbol_node().is_some_and(|s| s.unescaped() != b"cascade");
                if !plain {
                    let option = if force.as_symbol_node().is_some() { "force: :cascade" } else { "a non-literal force:" };
                    return Err(IngestError::Unsupported {
                        file: file.into(),
                        message: format!("disable_extension \"{name}\" with {option} can drop what depends on the extension (other extensions, columns of its types), which is not modelled; a db/schema.rb dumped after it holds the result"),
                    });
                }
            }
            schema.extensions.retain(|e| e.name.as_str() != bare);
        }
        "create_schema" => {
            // `force:` (anything but a literal false or nil, or a `**`
            // splat or computed key that may carry it) is `drop_schema` first.
            if create_schema_forced(args) {
                drop_folded_schema(&name, &format!("create_schema \"{name}\" with force:"), file, schema)?;
            }
            if !schema.schemas.iter().any(|s| s.as_str() == name) {
                schema.schemas.push(Symbol::from(name.as_str()));
            }
        }
        _ => drop_folded_schema(&name, &format!("drop_schema \"{name}\""), file, schema)?,
    }
    Ok(())
}

/// `create_schema`'s `force:`: anything but a literal false or nil, or a
/// `**` splat or computed key that may carry it, runs `drop_schema` first.
fn create_schema_forced(args: &[Node<'_>]) -> bool {
    args.get(1..).is_some_and(hides_options)
        || kwarg_value(args.iter().skip(1), "force").is_some_and(|force| force.as_false_node().is_none() && force.as_nil_node().is_none())
}

/// A call whose name the fold can't read (`disable_extension target`).
/// Rails still runs it, so one that could remove what is already recorded
/// (`disable_extension` an extension, `drop_schema` or a forced
/// `create_schema` a schema and the extensions in it) is refused rather
/// than skipped, which would create at boot what the migration removed.
/// With nothing recorded it changes nothing the fold holds, unless it is
/// a `disable_extension` with `force:`, refused as a literal one is.
fn unread_name(verb: &str, args: &[Node<'_>], file: &str, schema: &Schema) -> Result<(), IngestError> {
    let (call, removes) = match verb {
        // Its only keyword is `force:`, so one given (or a `**` splat or computed key) may cascade to what the fold can't see.
        "disable_extension" => ("disable_extension", !schema.extensions.is_empty() || args.iter().skip(1).any(|arg| arg.as_keyword_hash_node().is_some())),
        "drop_schema" => ("drop_schema", !schema.schemas.is_empty() || !schema.extensions.is_empty()),
        "create_schema" if create_schema_forced(args) => ("create_schema with force:", !schema.schemas.is_empty() || !schema.extensions.is_empty()),
        _ => return Ok(()),
    };
    if !removes {
        return Ok(());
    }
    Err(IngestError::Unsupported {
        file: file.into(),
        message: format!("{call} with a name that is not a literal may remove a schema or extension recorded before it, or what depends on one, which boot would then create; a db/schema.rb dumped after it holds the result"),
    })
}

/// The schema an extension's qualifier names, as PostgreSQL reads it.
/// Rails writes it unquoted (`SCHEMA EXTENSIONS`), so it folds to
/// lowercase unless the qualifier is itself quoted (`'"Ext".pgcrypto'`).
/// `create_schema` and `drop_schema` quote their names, which keep their
/// case.
pub(super) fn extension_schema(qualifier: &str) -> String {
    match qualifier.strip_prefix('"').and_then(|q| q.strip_suffix('"')) {
        Some(quoted) => quoted.replace("\"\"", "\""),
        None => qualifier.to_ascii_lowercase(),
    }
}

/// Not only the path's first name: PostgreSQL passes over a schema that doesn't exist, and only `public` surely does.
pub(crate) fn unqualified_extension_schemas(path: &str) -> Vec<String> {
    let mut out = Vec::new();
    for name in path.split(',').map(str::trim).filter(|name| !name.is_empty() && name.trim_matches(['"', '\'']) != "$user") {
        let name = match name.strip_prefix('\'').and_then(|n| n.strip_suffix('\'')) {
            Some(quoted) => quoted.to_string(),
            None => extension_schema(name),
        };
        let last = name == "public";
        out.push(name);
        if last {
            break;
        }
    }
    out
}

/// Rails' `DROP SCHEMA ... CASCADE`, folded. A schema that holds none of
/// the recorded extensions is removed. One that may hold an extension is
/// refused: CASCADE also drops what depends on that extension in other
/// schemas (another extension, a column of its type), which the fold
/// can't tell. An extension enabled without a schema is in the first
/// schema on the search path that exists, so in any
/// `config/database.yml`'s `schema_search_path` names up to `public`.
/// With no path in the file it is taken to be in `public`: PostgreSQL's
/// default, `"$user", public`, puts it there unless a schema named after
/// the user exists. A role's or a database's own setting is not read.
fn drop_folded_schema(name: &str, call: &str, file: &str, schema: &mut Schema) -> Result<(), IngestError> {
    let on_path = &schema.unqualified_extension_schemas;
    let holds_unqualified = if on_path.is_empty() { name == "public" } else { on_path.iter().any(|s| s == name) };
    let held: Vec<&str> = schema
        .extensions
        .iter()
        .filter(|e| match &e.schema {
            Some(s) => extension_schema(s.as_str()) == name,
            None => holds_unqualified,
        })
        .map(|e| e.name.as_str())
        .collect();
    if !held.is_empty() {
        let unqualified = holds_unqualified && schema.extensions.iter().any(|e| e.schema.is_none());
        let note = if unqualified && !on_path.is_empty() {
            " (an extension enabled without a schema is in the first schema of config/database.yml's schema_search_path that exists, which may be this one)"
        } else if unqualified { " (an extension enabled without a schema is taken to be in public, where PostgreSQL's default search path puts it unless a schema named after the user exists)" } else { "" };
        return Err(IngestError::Unsupported {
            file: file.into(),
            message: format!("{call} drops the schema with CASCADE, taking extension {}{note} and what depends on it in other schemas (other extensions, columns of its types), which is not modelled; a db/schema.rb dumped after it holds the result", held.join(", ")),
        });
    }
    schema.schemas.retain(|s| s.as_str() != name);
    Ok(())
}

/// `add_column`/`change_column` of one literal column, as either verb
/// or as `change_table`'s `t.<type>`, `t.column` and `t.change` spell it.
#[allow(clippy::too_many_arguments)]
fn fold_column(
    verb: &str,
    t: &str,
    c: String,
    ty: &str,
    option_args: &[Node<'_>],
    file: &str,
    schema: &mut Schema,
    dialect: GeneratedExpressionDialect,
) -> Result<(), IngestError> {
    // Check an existing generated target before interpreting the
    // requested type/options. Even an unknown replacement type
    // must not bypass the explicit generated-column boundary.
    if verb == "change_column" {
        let targets_generated = schema.tables.get(&Symbol::from(t)).is_some_and(|table| {
            table
                .columns
                .iter()
                .any(|column| column.name.as_str() == c.as_str() && column.generated.is_some())
        });
        if targets_generated {
            return Err(IngestError::Unsupported {
                file: file.into(),
                message: format!("generated column changes are not supported: {t}.{c}"),
            });
        }
    }
    if hides_options(option_args) {
        return Err(IngestError::Unsupported {
            file: file.into(),
            message: format!(
                "column options for {t}.{c} cannot use keyword splats or computed keys because generated-column metadata may be hidden"
            ),
        });
    }
    let generated_option = has_generated_column_options(option_args);
    let generated = ty == "virtual" || generated_option;
    let mut staged_pg_default: Option<String> = None;
    let mut default_given = generated;
    let mut col = if generated {
        if verb == "change_column" {
            return Err(IngestError::Unsupported {
                file: file.into(),
                message: format!("generated column changes are not supported: {t}.{c}"),
            });
        }
        generated_column_from_options(c, t, file, if ty == "virtual" { None } else { Some(ty) }, option_args)?
    } else {
        let mut opts = parse_column_opts(option_args.iter());
        default_given = opts.default_given;
        staged_pg_default = leave_out_column_default(&mut opts, ty, dialect, file, t, &c);
        let mut col = column_with_type(ty, c, &opts, t, file)?;
        // Every Rails adapter's `change_column` keeps the column's
        // nullability and default unless the call gives them (MySQL
        // copies them into its `CHANGE`, PostgreSQL alters only the
        // type, SQLite copies the old definition), so a collation-only
        // `change_column :posts, :title, :string, collation: "..."`
        // leaves a `NOT NULL` column `NOT NULL`. The key stays the key.
        if verb == "change_column" {
            let existing = schema
                .tables
                .get(&Symbol::from(t))
                .and_then(|table| table.columns.iter().find(|x| x.name == col.name));
            if let Some(existing) = existing {
                if opts.nullable.is_none() {
                    col.nullable = existing.nullable;
                }
                if !opts.default_given {
                    col.default = existing.default.clone();
                    col.default_expression = existing.default_expression.clone();
                }
                col.primary_key = existing.primary_key;
            }
        }
        if let Some(sql) = col.default_expression.as_deref() {
            if let Err(message) = validate_sql_default_type(sql, col.col_type == ColumnType::Boolean, !col.array && col.col_type.stores_sql_literal_default_as_text()) {
                super::survey::continue_or_fail(IngestError::Unsupported { file: file.into(), message: format!("default for {t}.{}: {message}", col.name) })?;
                col.default = None;
                col.default_expression = None;
            }
        }
        col
    };
    let mut promoted_others: Vec<Symbol> = Vec::new();
    if let Some(table) = schema.tables.get(&Symbol::from(t)) {
        // This fold replaces a same-named column for both
        // verbs. Do not let an ordinary add/change erase the
        // generated expression and make the field writable.
        if col.generated.is_none()
            && table
                .columns
                .iter()
                .any(|existing| existing.name == col.name && existing.generated.is_some())
        {
            return Err(IngestError::Unsupported {
                file: file.into(),
                message: format!(
                    "generated column `{}.{}` cannot be replaced by an ordinary column with `{verb}`",
                    t,
                    col.name.as_str(),
                ),
            });
        }
        // Validate the replacement against the complete
        // candidate before changing the folded schema. This
        // keeps failed generated replacements (and ordinary
        // replacements that invalidate generated operands)
        // from erasing the previous metadata in survey mode.
        let mut candidate = table.clone();
        candidate.columns.retain(|existing| existing.name != col.name);
        candidate.columns.push(col.clone());
        promote_native_generated(&mut candidate, dialect);
        if let Some(promoted) = candidate.columns.last() {
            col = promoted.clone();
        }
        // Not only the folded column: a change to an operand may move another's expression out of the shared grammar.
        promoted_others = candidate.columns.iter().filter(|c| c.name != col.name && c.generated.as_ref().is_some_and(|g| g.native)).map(|c| c.name.clone()).collect();
        if table.columns.iter().any(|column| column.generated.is_some()) || col.generated.is_some() {
            validate_generated_migration_candidate(&candidate, verb, file, dialect)?;
        }
    }
    let mut committed_col: Option<Symbol> = None;
    if let Some(table) = schema.tables.get_mut(&Symbol::from(t)) {
        for other in table.columns.iter_mut().filter(|c| promoted_others.contains(&c.name)) {
            if let Some(generated) = other.generated.as_mut() {
                generated.native = true;
            }
        }
        committed_col = Some(col.name.clone());
        match table.columns.iter().position(|x| x.name == col.name) {
            // `change_column` redefines the column where it stands.
            Some(at) if verb == "change_column" => table.columns[at] = col,
            // add_column after a replace-shaped history stays idempotent.
            _ => {
                table.columns.retain(|x| x.name != col.name);
                table.columns.push(col);
            }
        }
    }
    if let Some(col_name) = committed_col {
        if let Some(pg_sql) = staged_pg_default {
            set_pg_default(schema, t, col_name.as_str(), pg_sql);
        } else if verb == "add_column" || default_given {
            remove_pg_default(schema, t, col_name.as_str());
        }
    }
    Ok(())
}

/// `remove_column` of one literal column, as the verb or as
/// `change_table`'s `t.remove` and `t.remove_timestamps` spell it.
fn remove_named_column(
    verb: &str,
    t: &str,
    c: &str,
    file: &str,
    schema: &mut Schema,
    dialect: GeneratedExpressionDialect,
) -> Result<(), IngestError> {
    // A reference column is stored under its logical name (`author`), but
    // Rails names the database column `author_id`, so `remove_column
    // :posts, :author_id` removes the reference.
    let stored = schema.tables.get(&Symbol::from(t)).and_then(|table| {
        let column = c.strip_suffix("_id")?;
        (!table.columns.iter().any(|col| col.name.as_str() == c)
            && table.columns.iter().any(|col| {
                col.name.as_str() == column && matches!(col.col_type, ColumnType::Reference { .. })
            }))
        .then(|| column.to_string())
    });
    let removed = stored.as_deref().unwrap_or(c);
    if let Some(table) = schema.tables.get(&Symbol::from(t)) {
        refuse_composite_primary_key_mutation(verb, table, removed, file)?;
        refuse_composite_foreign_key_mutation(verb, table, &[removed, c], file)?;
        refuse_predicate_column(verb, table, c, file)?;
        refuse_indexed_generated_column_mutation(verb, table, removed, file)?;
        if table.columns.iter().any(|column| column.generated.is_some()) {
            let mut candidate = table.clone();
            candidate.columns.retain(|column| column.name.as_str() != removed);
            validate_generated_migration_candidate(&candidate, verb, file, dialect)?;
        }
    }
    if let Some(table) = schema.tables.get_mut(&Symbol::from(t)) {
        table.columns.retain(|x| x.name.as_str() != removed);
        // An index over the removed column goes with it (Rails drops it;
        // left here, the schema SQL indexes a column that is not there).
        let columns = &table.columns;
        table.indexes.retain(|idx| idx.columns.iter().all(|name| columns.iter().any(|col| col.name == *name)));
        // So does a foreign key on that column alone, as Rails' SQLite adapter drops it.
        table.foreign_keys.retain(|fk| !matches!(fk.from_columns.as_slice(), [key] if key.as_str() == removed || key.as_str() == c));
    }
    remove_pg_default(schema, t, removed);
    if c != removed {
        remove_pg_default(schema, t, c);
    }
    Ok(())
}

fn set_pg_default(schema: &mut Schema, table: &str, col: &str, sql: String) {
    schema
        .postgres_default_expressions
        .entry(Symbol::from(table))
        .or_default()
        .insert(Symbol::from(col), sql);
}

fn remove_pg_default(schema: &mut Schema, table: &str, col: &str) {
    let key = Symbol::from(table);
    if let Some(cols) = schema.postgres_default_expressions.get_mut(&key) {
        cols.remove(&Symbol::from(col));
        if cols.is_empty() {
            schema.postgres_default_expressions.remove(&key);
        }
    }
}

/// Removing one column of a composite foreign key has no single Rails
/// result: the SQLite adapter fails to rebuild the table, while PostgreSQL
/// drops the whole key.
fn refuse_composite_foreign_key_mutation(verb: &str, table: &Table, columns: &[&str], file: &str) -> IngestResult<()> {
    if let Some(fk) = table.foreign_keys.iter().find(|fk| fk.from_columns.len() > 1 && fk.from_columns.iter().any(|c| columns.contains(&c.as_str()))) {
        return Err(IngestError::Unsupported {
            file: file.into(),
            message: format!("migration `{verb}` on {}.{} removes part of the composite foreign key ({}); SQLite and PostgreSQL disagree on the result", table.name, columns[0], fk.from_columns.iter().map(|c| c.as_str()).collect::<Vec<_>>().join(", ")),
        });
    }
    Ok(())
}

fn refuse_composite_primary_key_mutation(verb: &str, table: &Table, column: &str, file: &str) -> IngestResult<()> {
    if table.primary_key_columns.iter().any(|key| key.as_str() == column) {
        return Err(IngestError::Unsupported {
            file: file.into(),
            message: format!("migration `{verb}` on {}.{column} changes a composite primary key; run `rails db:migrate` to materialize db/schema.rb", table.name),
        });
    }
    Ok(())
}

/// `change_table :posts do |t| … end`: each `t.<method>` folds as the
/// migration verb Rails' `ActiveRecord::ConnectionAdapters::Table`
/// delegates it to, against the block's table.
fn apply_change_table(
    call: &ruby_prism::CallNode<'_>,
    args: &[Node<'_>],
    file: &str,
    schema: &mut Schema,
    dialect: GeneratedExpressionDialect,
) -> Result<(), IngestError> {
    let unsupported = |message: &str| IngestError::Unsupported {
        file: file.into(),
        message: format!("migration `change_table` {message}; the schema fold cannot apply it"),
    };
    if args.first().and_then(table_name_value).is_none() {
        return Err(unsupported("argument 1 is not a literal name"));
    }
    let Some(block) = call.block().and_then(|node| node.as_block_node()) else {
        return Err(unsupported("has no literal block"));
    };
    if block.parameters().is_none() {
        // No `|t|`: nothing in the block can reach the table.
        return Ok(());
    }
    let Some(parameter) = block_parameter_name(&block) else {
        return Err(unsupported("block does not take one plain parameter"));
    };
    let Some(body) = block.body() else { return Ok(()) };
    let on_table = |inner: &ruby_prism::CallNode<'_>| {
        inner
            .receiver()
            .and_then(|receiver| receiver.as_local_variable_read_node())
            .is_some_and(|receiver| constant_id_str(&receiver.name()) == parameter)
    };
    // The walk reaches calls, statements and blocks only. A `t` read it
    // does not reach as a call's receiver (`t.string :slug if …`, a
    // `case`, `add_columns(t)`) would be skipped, leaving the schema
    // short of what Rails builds; refuse the block instead.
    struct Reads<'a>(&'a str, usize);
    impl<'pr> ruby_prism::Visit<'pr> for Reads<'_> {
        fn visit_local_variable_read_node(&mut self, node: &ruby_prism::LocalVariableReadNode<'pr>) {
            if constant_id_str(&node.name()) == self.0 {
                self.1 += 1;
            }
        }
    }
    let mut reads = Reads(&parameter, 0);
    ruby_prism::Visit::visit(&mut reads, &body);
    let mut walked = 0;
    walk_calls(&body, &mut |inner| {
        if on_table(inner) {
            walked += 1;
        }
    });
    if walked != reads.1 {
        return Err(unsupported(&format!(
            "block reads `{parameter}` outside a plain `{parameter}.<method>` call (a conditional, a loop or an argument)"
        )));
    }
    let mut result = Ok(());
    walk_calls(&body, &mut |inner| {
        if result.is_ok() && on_table(inner) {
            result = apply_table_method(call, inner, file, schema, dialect);
        }
    });
    result
}

/// The name of a block's single plain required parameter (`|t|`).
fn block_parameter_name(block: &ruby_prism::BlockNode<'_>) -> Option<String> {
    let parameters = block.parameters()?.as_block_parameters_node()?.parameters()?;
    let requireds: Vec<Node<'_>> = parameters.requireds().iter().collect();
    let [only] = requireds.as_slice() else { return None };
    let plain = parameters.optionals().iter().next().is_none()
        && parameters.rest().is_none()
        && parameters.posts().iter().next().is_none()
        && parameters.keywords().iter().next().is_none()
        && parameters.keyword_rest().is_none()
        && parameters.block().is_none();
    if !plain {
        return None;
    }
    only.as_required_parameter_node().map(|p| constant_id_str(&p.name()).to_string())
}

/// One `t.<method>` call in a `change_table` block.
fn apply_table_method<'pr>(
    change_table: &ruby_prism::CallNode<'pr>,
    inner: &ruby_prism::CallNode<'pr>,
    file: &str,
    schema: &mut Schema,
    dialect: GeneratedExpressionDialect,
) -> Result<(), IngestError> {
    let method = constant_id_str(&inner.name()).to_string();
    let Some(table) = call_arguments(change_table).first().and_then(table_name_value) else {
        return Ok(());
    };
    // The verb's arguments: the table, then the call's own.
    let with_table = |rest: Vec<Node<'pr>>| {
        let mut args: Vec<Node<'pr>> = call_arguments(change_table).into_iter().take(1).collect();
        args.extend(rest);
        args
    };
    // `Table`'s `*names, **options` methods apply once per name, each
    // with every option: `t.remove :a, :b` is two `remove_column`s.
    let positions: Vec<usize> = call_arguments(inner)
        .iter()
        .enumerate()
        .filter(|(_, arg)| arg.as_keyword_hash_node().is_none())
        .map(|(at, _)| at)
        .collect();
    let per_name = |at: usize| {
        let (mut name, mut options) = (Vec::new(), Vec::new());
        for (i, arg) in call_arguments(inner).into_iter().enumerate() {
            if i == at {
                name.push(arg);
            } else if arg.as_keyword_hash_node().is_some() {
                options.push(arg);
            }
        }
        (name, options)
    };
    let delegate = |verb: &str, schema: &mut Schema| {
        apply_table_verb(verb, &with_table(call_arguments(inner)), file, schema, dialect)
    };
    match method.as_str() {
        "change" => delegate("change_column", schema),
        "change_default" => delegate("change_column_default", schema),
        "change_null" => delegate("change_column_null", schema),
        "rename" => delegate("rename_column", schema),
        "index" => delegate("add_index", schema),
        "remove_index" => delegate("remove_index", schema),
        "rename_index" => delegate("rename_index", schema),
        "timestamps" => delegate("add_timestamps", schema),
        "remove_timestamps" => delegate("remove_timestamps", schema),
        "foreign_key" => {
            let args = call_arguments(inner);
            let line = super::sources::line_at_parse(&inner.location()).unwrap_or(1);
            let table = schema.tables.get_mut(&Symbol::from(table))
                .ok_or_else(|| foreign_key_gap(file, line, "requires an existing source table"))?;
            apply_table_foreign_key(&args, table, file, line)
        }
        "remove_foreign_key" => delegate("remove_foreign_key", schema),
        "check_constraint" => delegate("add_check_constraint", schema),
        "remove_check_constraint" => delegate("remove_check_constraint", schema),
        "validate_check_constraint" => delegate("validate_check_constraint", schema),
        "validate_constraint" => delegate("validate_constraint", schema),
        "column" => {
            delegate("add_column", schema)?;
            let args = call_arguments(inner);
            match args.first().and_then(name_value) {
                Some(column) => add_column_index(&table, &column, &args[1..], file, schema),
                None => Ok(()),
            }
        }
        "remove" | "references" | "belongs_to" | "remove_references" | "remove_belongs_to" => {
            let verb = match method.as_str() {
                "remove" => "remove_column",
                "references" | "belongs_to" => "add_reference",
                _ => "remove_reference",
            };
            for at in positions {
                let (mut rest, options) = per_name(at);
                rest.extend(options);
                apply_table_verb(verb, &with_table(rest), file, schema, dialect)?;
            }
            Ok(())
        }
        // Questions about the table, and other unmodeled constraint kinds.
        "name" | "column_exists?" | "index_exists?" | "foreign_key_exists?"
        | "check_constraint_exists?"
        | "unique_constraint" | "remove_unique_constraint" | "exclusion_constraint"
        | "remove_exclusion_constraint" => Ok(()),
        // Everything else is a column type: `t.string :title, null:
        // false` is `add_column :posts, :title, :string, null: false`,
        // and a type the fold cannot map is a gap, as in `create_table`.
        column_type => {
            for at in positions {
                let (name, options) = per_name(at);
                let Some(column) = name.first().and_then(name_value) else {
                    return Err(IngestError::Unsupported {
                        file: file.into(),
                        message: format!(
                            "migration `change_table` `t.{column_type}` argument {} is not a literal name; the schema fold cannot apply it",
                            at + 1
                        ),
                    });
                };
                if column == "id" || column == "primary_key" || kwarg_value(options.iter(), "primary_key").is_some() {
                    if let Some(table) = schema.tables.get_mut(&Symbol::from(table.as_str())) {
                        table.known_keyless = false;
                    }
                }
                fold_column("add_column", &table, column.clone(), column_type, &options, file, schema, dialect)?;
                add_column_index(&table, &column, &options, file, schema)?;
            }
            Ok(())
        }
    }
}

/// The index a column add's `index:` option asks for (`index: true`, or
/// a hash of the index's own options).
fn add_column_index(
    table: &str,
    column: &str,
    options: &[Node<'_>],
    file: &str,
    schema: &mut Schema,
) -> Result<(), IngestError> {
    let Some(value) = kwarg_value(options.iter(), "index") else { return Ok(()) };
    if value.as_nil_node().is_some() || bool_value(&value) == Some(false) {
        return Ok(());
    }
    let index = build_index(table, vec![Symbol::from(column)], None, std::iter::once(&value), file)?;
    if let Some(table) = schema.tables.get_mut(&Symbol::from(table)) {
        if table.columns.iter().any(|col| col.name.as_str() == column) {
            table.indexes.push(index);
        }
    }
    Ok(())
}

/// A column a partial index's predicate names can't be renamed or
/// removed by the fold. The database rewrites the predicate, or drops
/// the index, and the fold has only the predicate's text, so it would
/// render a `WHERE` naming a column that is gone. Erroring keeps the
/// derived schema honest, like `UNSUPPORTED_VERBS`.
fn refuse_predicate_column(
    verb: &str,
    table: &Table,
    column: &str,
    file: &str,
) -> Result<(), IngestError> {
    if table.check_constraints.iter().any(|c| predicate_names(&c.expression, column))
        || table.indexes.iter().any(|i| i.expression.as_deref().is_some_and(|e| predicate_names(e, column)))
    {
        return Err(IngestError::Unsupported { file: file.into(), message: format!("migration `{verb}` on {}.{column} would change a CHECK or index expression; materialize db/schema.rb with Rails", table.name) });
    }
    let Some(index) = table
        .indexes
        .iter()
        .find(|i| i.predicate.as_deref().is_some_and(|p| predicate_names(p, column)))
    else {
        return Ok(());
    };
    Err(IngestError::Unsupported {
        file: file.into(),
        message: format!(
            "migration verb `{verb}` on {}.{column}, which the `where:` of index `{}` names, \
             is not supported by the schema fold — run `rails db:migrate` to materialize \
             db/schema.rb",
            table.name.as_str(),
            index.name.as_str()
        ),
    })
}

/// Renaming or removing an indexed generated output would leave its index
/// referring to a column name the fold no longer knows. Ordinary index
/// mutation remains governed by the existing migration-fold behavior.
fn refuse_indexed_generated_column_mutation(
    verb: &str,
    table: &Table,
    column: &str,
    file: &str,
) -> Result<(), IngestError> {
    let is_generated = table.columns.iter().any(|existing| {
        existing.name.as_str() == column && existing.generated.is_some()
    });
    if !is_generated {
        return Ok(());
    }
    let Some(index) = table
        .indexes
        .iter()
        .find(|index| index.columns.iter().any(|indexed| indexed.as_str() == column))
    else {
        return Ok(());
    };
    let action = match verb {
        "rename_column" => "renamed",
        "remove_column" => "removed",
        _ => "mutated",
    };
    Err(IngestError::Unsupported {
        file: file.into(),
        message: format!(
            "generated column index mutation is unsupported: {}.{column} is used by index `{}` and cannot be {action} without rewriting the index",
            table.name.as_str(),
            index.name.as_str()
        ),
    })
}

/// Keep migration-derived schema state unchanged when a candidate
/// mutation breaks a generated expression or another generated-table
/// invariant. Expressions remain source SQL; renames never rewrite them.
/// Under [`GeneratedExpressionDialect::OtherDatabase`], a generated
/// expression the shared grammar can't read is the app's database's own SQL:
/// it is kept as written, marked native, when nothing else about the column
/// is refused.
fn promote_native_generated(table: &mut Table, dialect: GeneratedExpressionDialect) {
    if dialect != GeneratedExpressionDialect::OtherDatabase {
        return;
    }
    for at in 0..table.columns.len() {
        let column = &table.columns[at];
        if column.generated.as_ref().is_none_or(|g| g.native)
            || crate::schema::generated::validate_column_with_dialect(table, column, dialect).is_ok()
        {
            continue;
        }
        let mut native = column.clone();
        if let Some(generated) = native.generated.as_mut() {
            generated.native = true;
        }
        if crate::schema::generated::validate_column_with_dialect(table, &native, dialect).is_ok() {
            table.columns[at] = native;
        }
    }
}

fn validate_generated_migration_candidate(
    table: &Table,
    verb: &str,
    file: &str,
    dialect: GeneratedExpressionDialect,
) -> Result<(), IngestError> {
    if let Some((column, reason)) = crate::schema::generated::validate_table_with_dialect(table, dialect)
        .into_iter()
        .next()
    {
        return Err(IngestError::Unsupported {
            file: file.into(),
            message: format!(
                "generated column mutation is unsupported: {verb} on {}.{column}: {reason}",
                table.name.as_str()
            ),
        });
    }
    Ok(())
}

/// Whether `predicate` names `column`: outside its string literals, a
/// bare word equal to it (ignoring case, as Postgres folds an unquoted
/// name) or a double-quoted identifier spelling it exactly, `""` being
/// a quote inside one.
fn predicate_names(predicate: &str, column: &str) -> bool {
    let chars: Vec<char> = predicate.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '\'' => {
                i += 1;
                while i < chars.len() {
                    if chars[i] == '\'' && chars.get(i + 1) == Some(&'\'') {
                        i += 2;
                    } else if chars[i] == '\'' {
                        break;
                    } else {
                        i += 1;
                    }
                }
                i += 1;
            }
            '"' => {
                let mut name = String::new();
                i += 1;
                while i < chars.len() {
                    if chars[i] == '"' && chars.get(i + 1) == Some(&'"') {
                        name.push('"');
                        i += 2;
                    } else if chars[i] == '"' {
                        break;
                    } else {
                        name.push(chars[i]);
                        i += 1;
                    }
                }
                i += 1;
                if name == column {
                    return true;
                }
            }
            c if c.is_alphanumeric() || c == '_' => {
                let start = i;
                while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                    i += 1;
                }
                let word: String = chars[start..i].iter().collect();
                if word.eq_ignore_ascii_case(column) {
                    return true;
                }
            }
            _ => i += 1,
        }
    }
    false
}

/// schema.rb writes string literals (`create_table "clips"`); hand-
/// written migrations write symbols (`create_table :clips`). Accept
/// both anywhere a table/column name is read.
pub(super) fn name_value(node: &Node<'_>) -> Option<String> {
    string_value(node).or_else(|| symbol_value(node))
}

/// A table name as the Postgres schema dumper writes it when the
/// search path has more than one schema (`"public.companies"`): the
/// qualifier is not part of the table's name anywhere else in the app.
fn table_name_value(node: &Node<'_>) -> Option<String> {
    name_value(node).map(|s| match s.rsplit_once('.') {
        Some((_, bare)) => bare.to_string(),
        None => s,
    })
}

/// `add_foreign_key "comments", "articles"[, column:, primary_key:,
/// on_delete:, on_update:]` — recorded into `Table.foreign_keys` so
/// downstream consumers see the referential shape (the Roda/Sequel
/// conversion emits real `foreign_key` migration lines from it).
/// Shared by the schema.rb walk and the migration fold; column typing
/// itself is unaffected (the FK column is already an ordinary integer
/// column from `create_table`).
fn literal_key_columns(node: &Node<'_>, file: &str) -> IngestResult<Vec<Symbol>> {
    let columns = column_name_list(node);
    let expected = node.as_array_node().map(|a| a.elements().len()).unwrap_or(1);
    if columns.is_empty() || columns.len() != expected || columns.iter().any(|c| c.as_str().is_empty()) {
        return Err(IngestError::Unsupported { file: file.into(), message: "key columns must be a literal name or nonempty list of literal names".into() });
    }
    Ok(columns)
}

fn apply_add_foreign_key(args: &[Node<'_>], schema: &mut Schema, file: &str) -> IngestResult<()> {
    let line = args
        .first()
        .and_then(|n| super::sources::line_at_parse(&n.location()))
        .unwrap_or(1);
    let gap = || foreign_key_gap(file, line, "requires literal tables and options");
    let Some(from_t) = args.first().and_then(table_name_value) else {
        return Err(gap());
    };
    let table = schema
        .tables
        .get_mut(&Symbol::from(from_t))
        .ok_or_else(gap)?;
    apply_table_foreign_key(&args[1..], table, file, line)
}

fn foreign_key_gap(file: &str, line: u32, why: &str) -> IngestError {
    IngestError::Unsupported {
        file: file.into(),
        message: format!("line {line}: foreign key {why}"),
    }
}

fn apply_table_foreign_key(
    args: &[Node<'_>],
    table: &mut Table,
    file: &str,
    line: u32,
) -> IngestResult<()> {
    let gap = || foreign_key_gap(file, line, "requires a literal target and keyword options");
    let to = args.first().and_then(table_name_value).ok_or_else(gap)?;
    if args[1..].iter().any(|n| n.as_keyword_hash_node().is_none()) {
        return Err(gap());
    }
    add_table_foreign_key(&to, &args[1..], None, table, file, line)
}

// Both keyword options and the literal hash inside `foreign_key:` use
// Ruby's last-value-wins rule. Top-level positional hashes remain refused.
fn foreign_key_option<'pr>(options: &[Node<'pr>], key: &str) -> Option<Node<'pr>> {
    options.iter().rev().find_map(|node| {
        let elements = node
            .as_keyword_hash_node()
            .map(|h| h.elements())
            .or_else(|| node.as_hash_node().map(|h| h.elements()))?;
        elements
            .iter()
            .filter_map(|el| el.as_assoc_node())
            .filter(|a| symbol_value(&a.key()).as_deref() == Some(key))
            .last()
            .map(|a| a.value())
    })
}

fn add_table_foreign_key(
    to_t: &str,
    options: &[Node<'_>],
    source_column: Option<Symbol>,
    table: &mut Table,
    file: &str,
    line: u32,
) -> IngestResult<()> {
    let gap = || {
        foreign_key_gap(
            file,
            line,
            "requires literal, compatible key options and existing source columns",
        )
    };
    if hides_options(options) {
        return Err(gap());
    }
    let kw = |key: &str| foreign_key_option(options, key);
    let truthy = |n: &Node<'_>| n.as_nil_node().is_none() && bool_value(n) != Some(false);
    let primary_key = kw("primary_key");
    let primary_array = primary_key
        .as_ref()
        .is_some_and(|n| n.as_array_node().is_some());
    let to_columns = primary_key
        .as_ref()
        .filter(|n| truthy(n))
        .map(|n| literal_key_columns(n, file).map_err(|_| gap()))
        .transpose()?
        .unwrap_or_else(|| vec![Symbol::from("id")]);
    let column = if source_column.is_none() {
        kw("column").filter(truthy)
    } else {
        None
    };
    let column_array = column.as_ref().is_some_and(|n| n.as_array_node().is_some());
    let from_columns = match source_column {
        Some(column) => vec![column],
        None => match column {
            Some(n) => literal_key_columns(&n, file).map_err(|_| gap())?,
            None => {
                let prefix = crate::naming::singularize(to_t);
                if primary_array {
                    to_columns
                        .iter()
                        .map(|key| Symbol::from(format!("{prefix}_{key}")))
                        .collect()
                } else {
                    vec![Symbol::from(format!("{prefix}_id"))]
                }
            }
        },
    };
    if from_columns.len() != to_columns.len()
        || column_array
            && primary_key
                .as_ref()
                .is_none_or(|n| n.as_nil_node().is_some())
    {
        return Err(gap());
    }
    let deferrable = match kw("deferrable") {
        None => None,
        Some(n) if !truthy(&n) => None,
        Some(n) => Some(match symbol_value(&n).as_deref() {
            Some("deferred") => crate::schema::Deferrable::Deferred,
            Some("immediate") => crate::schema::Deferrable::Immediate,
            _ => return Err(gap()),
        }),
    };
    let action = |key: &str| match kw(key).filter(truthy) {
        None => Ok(crate::schema::ReferentialAction::default()),
        Some(n) => match symbol_value(&n).as_deref() {
            Some(s @ ("cascade" | "nullify" | "restrict")) => Ok(referential_action(s)),
            _ => Err(gap()),
        },
    };
    let (on_delete, on_update) = (action("on_delete")?, action("on_update")?);
    // Rails references retain their logical name in the Reference carrier
    // until a key materializes it. Its target keeps that original name.
    let physical_name = |col: &Column| match &col.col_type {
        ColumnType::Reference { table: target } if col.name == target.0 => {
            Symbol::from(format!("{}_id", col.name))
        }
        _ => col.name.clone(),
    };
    if from_columns
        .iter()
        .any(|key| !table.columns.iter().any(|col| physical_name(col) == *key))
    {
        return Err(gap());
    }
    for col in &mut table.columns {
        let physical = physical_name(col);
        if from_columns.contains(&physical) {
            col.name = physical;
        }
    }
    table.foreign_keys.push(crate::schema::ForeignKey {
        from_columns,
        to_table: TableRef(Symbol::from(to_t)),
        to_columns,
        on_delete,
        on_update,
        deferrable,
    });
    Ok(())
}

fn apply_reference_foreign_key(
    args: &[Node<'_>],
    table: &mut Table,
    file: &str,
) -> IngestResult<()> {
    let line = args
        .first()
        .and_then(|n| super::sources::line_at_parse(&n.location()))
        .unwrap_or(1);
    let gap = || foreign_key_gap(file, line, "requires a literal reference and options");
    let name = args.first().and_then(name_value).ok_or_else(gap)?;
    if hides_options(&args[1..]) {
        return Err(gap());
    }
    let Some(fk) = foreign_key_option(&args[1..], "foreign_key")
        .filter(|n| n.as_nil_node().is_none() && bool_value(n) != Some(false))
    else {
        return Ok(());
    };
    if foreign_key_option(&args[1..], "polymorphic")
        .is_some_and(|n| n.as_nil_node().is_none() && bool_value(&n) != Some(false))
    {
        return Err(gap());
    }
    if fk.as_hash_node().is_none() && bool_value(&fk) != Some(true) {
        return Err(gap());
    }
    let options = if fk.as_hash_node().is_some() {
        std::slice::from_ref(&fk)
    } else {
        &[]
    };
    let to = foreign_key_option(options, "to_table")
        .map(|n| table_name_value(&n).ok_or_else(gap))
        .transpose()?
        .unwrap_or_else(|| crate::naming::pluralize(&name));
    // ReferenceDefinition always overwrites even an explicit `column:`.
    add_table_foreign_key(
        &to,
        options,
        Some(Symbol::from(format!("{name}_id"))),
        table,
        file,
        line,
    )
}

/// `remove_foreign_key "comments", "articles"` (or `to_table:`,
/// `column:`, `primary_key:`) drops the key Rails' `foreign_key_for`
/// picks: without `column:`, among the keys on the default column
/// (`article_id`) when there are any, the first that matches every part
/// given. A key named
/// by `name:` cannot be matched (the fold does not record names), so it
/// is a gap rather than a key left in place. No recorded key to
/// match changes nothing: the add was one the fold does not record.
fn apply_remove_foreign_key(args: &[Node<'_>], file: &str, schema: &mut Schema) -> IngestResult<()> {
    let gap = |why: &str| IngestError::Unsupported {
        file: file.into(),
        message: format!("migration `remove_foreign_key` {why}; the schema fold cannot apply it"),
    };
    let Some(from_t) = args.first().and_then(table_name_value) else {
        return Err(gap("names its table by a non-literal"));
    };
    if hides_options(&args[1..]) { return Err(gap("uses keyword splats or computed keys")); }
    let positional_to = args.get(1).filter(|arg| arg.as_keyword_hash_node().is_none());
    let to_table = match positional_to {
        Some(arg) => Some(table_name_value(arg).ok_or_else(|| gap("names its target table by a non-literal"))?),
        None => kwarg_value(args.iter().skip(1), "to_table").map(|v| table_name_value(&v).ok_or_else(|| gap("names its target table by a non-literal"))).transpose()?,
    };
    let kw = |key: &str| kwarg_value(args.iter().skip(1), key);
    let literal = |key: &str| kw(key).map(|v| literal_key_columns(&v, file)).transpose();
    let column = literal("column")?;
    let primary_key = literal("primary_key")?;
    if kw("name").is_some() {
        return Err(gap("names its key by `name:`, which the fold does not record"));
    }
    if to_table.is_none() && column.is_none() {
        return Err(gap("names no target table or column"));
    }
    if let Some(table) = schema.tables.get_mut(&Symbol::from(from_t)) {
        let matches = |fk: &crate::schema::ForeignKey| {
            to_table.as_deref().is_none_or(|to| fk.to_table.0.as_str() == to)
                && column.as_ref().is_none_or(|c| &fk.from_columns == c)
                && primary_key.as_ref().is_none_or(|pk| &fk.to_columns == pk)
        };
        // Without `column:`, Rails first narrows to the keys on the
        // default column (`author_id` for `:authors`), when any exist.
        let default_column = match (&column, &to_table) {
            (None, Some(to)) => Some(format!("{}_id", crate::naming::singularize(to))),
            _ => None,
        };
        let on_default = |fk: &crate::schema::ForeignKey| {
            default_column.as_deref().is_some_and(|c| fk.from_columns.len() == 1 && fk.from_columns[0].as_str() == c)
        };
        let narrowed = table.foreign_keys.iter().any(on_default);
        if let Some(at) = table.foreign_keys.iter().position(|fk| (!narrowed || on_default(fk)) && matches(fk)) {
            table.foreign_keys.remove(at);
        }
    }
    Ok(())
}

/// `on_delete:`/`on_update:` symbol → the neutral referential action.
/// Rails' spelling for SET NULL is `:nullify`.
fn referential_action(sym: &str) -> crate::schema::ReferentialAction {
    use crate::schema::ReferentialAction::*;
    match sym {
        "cascade" => Cascade,
        "nullify" => SetNull,
        "restrict" => Restrict,
        _ => NoAction,
    }
}

/// Not the first match: Ruby keeps the last of repeated keywords.
fn kwarg_value<'pr>(
    nodes: impl Iterator<Item = &'pr Node<'pr>>,
    key: &str,
) -> Option<Node<'pr>> {
    nodes
        .filter_map(|node| node.as_keyword_hash_node())
        .flat_map(|kh| last_values(&kh.elements()))
        .filter(|(k, _)| k == key)
        .last()
        .map(|(_, value)| value)
}

/// Not the elements in turn: a reader that skips a value it can't use (`limit: 5, limit: nil`) would keep the one Ruby dropped.
fn last_values<'pr>(elements: &ruby_prism::NodeList<'pr>) -> Vec<(String, Node<'pr>)> {
    let mut out: Vec<(String, Node<'pr>)> = Vec::new();
    for assoc in elements.iter().filter_map(|el| el.as_assoc_node()) {
        let Some(key) = symbol_value(&assoc.key()) else { continue };
        out.retain(|(k, _)| *k != key);
        out.push((key, assoc.value()));
    }
    out
}

/// One column-name positional: a bare name or an array of names.
fn column_name_list(node: &Node<'_>) -> Vec<Symbol> {
    if let Some(arr) = node.as_array_node() {
        arr.elements()
            .iter()
            .filter_map(|el| name_value(&el))
            .map(Symbol::from)
            .collect()
    } else {
        name_value(node).map(Symbol::from).into_iter().collect()
    }
}

fn build_index<'pr>(
    table_name: &str,
    columns: Vec<Symbol>,
    expression: Option<String>,
    kwarg_nodes: impl Iterator<Item = &'pr Node<'pr>>,
    file: &str,
) -> IngestResult<Index> {
    let mut explicit_name: Option<String> = None;
    let mut unique = false;
    let mut using: Option<String> = None;
    let mut predicate: Option<String> = None;
    for node in kwarg_nodes {
        // Keyword options, or the hash a column add's `index: { … }` gives.
        let elements = if let Some(kh) = node.as_keyword_hash_node() {
            kh.elements()
        } else if let Some(hash) = node.as_hash_node() {
            hash.elements()
        } else {
            continue;
        };
        if hides_options(std::slice::from_ref(node)) {
            return Err(IngestError::Unsupported { file: file.into(), message: format!("index options on {table_name} must be literal") });
        }
        for (key, value) in last_values(&elements) {
            let value = &value;
            match key.as_str() {
                "name" => explicit_name = Some(name_value(value).ok_or_else(|| IngestError::Unsupported { file: file.into(), message: format!("index name on {table_name} must be literal") })?),
                "unique" => unique = bool_value(value).ok_or_else(|| IngestError::Unsupported { file: file.into(), message: format!("index unique: on {table_name} must be literal") })?,
                // `where: "(archived_at IS NULL)"`: a partial index. On
                // a unique one, dropping it widened the constraint to
                // every row.
                "where" => predicate = Some(string_value(value).ok_or_else(|| IngestError::Unsupported { file: file.into(), message: format!("index where: on {table_name} must be literal") })?),
                "using" => using = Some(index_access_method(value, file, table_name)?),
                _ => {}
            }
        }
    }
    let name = explicit_name.unwrap_or_else(|| {
        let cols: Vec<&str> = expression.as_deref().map(|e| {
            e.split(|c: char| !c.is_alphanumeric() && c != '_').filter(|s| !s.is_empty()).collect()
        }).unwrap_or_else(|| columns.iter().map(|c| c.as_str()).collect());
        if expression.is_some() {
            format!("index_{}_on_{}", table_name, cols.join("_"))
        } else {
            default_index_name(table_name, &cols)
        }
    });
    Ok(Index { name: Symbol::from(name), columns, expression, unique, using, predicate })
}

fn index_keys(node: &Node<'_>, file: &str) -> IngestResult<(Vec<Symbol>, Option<String>)> {
    if let Some(sql) = string_value(node) {
        if sql.bytes().any(|b| !b.is_ascii_alphanumeric() && b != b'_') {
            return Ok((Vec::new(), Some(sql)));
        }
    }
    let columns = column_name_list(node);
    let expected = node.as_array_node().map(|a| a.elements().len()).unwrap_or(1);
    if columns.is_empty() || columns.len() != expected || columns.iter().any(|c| c.as_str().is_empty()) {
        return Err(IngestError::Unsupported { file: file.into(), message: "index keys must be literal columns or SQL".into() });
    }
    Ok((columns, None))
}

fn check_constraint(args: &[Node<'_>], file: &str, table: &str) -> IngestResult<crate::schema::CheckConstraint> {
    let gap = || IngestError::Unsupported { file: file.into(), message: "CHECK requires literal SQL and literal options".into() };
    let expression = args.first().and_then(string_value).filter(|s| !s.trim().is_empty()).ok_or_else(gap)?;
    if hides_options(&args[1..]) || args[1..].iter().any(|n| n.as_keyword_hash_node().is_none()) { return Err(gap()); }
    for options in &args[1..] {
        for element in options.as_keyword_hash_node().unwrap().elements().iter() {
            let key = element.as_assoc_node().and_then(|a| symbol_value(&a.key()));
            if !matches!(key.as_deref(), Some("name" | "validate")) { return Err(gap()); }
        }
    }
    let name = kwarg_value(args.iter().skip(1), "name").map(|n| name_value(&n).ok_or_else(gap)).transpose()?.unwrap_or_else(|| rails_check_name(table, &expression));
    let validated = match kwarg_value(args.iter().skip(1), "validate") {
        Some(v) => bool_value(&v).ok_or_else(gap)?,
        None => true,
    };
    Ok(crate::schema::CheckConstraint { name: Some(name), expression, validated, carried_from: None })
}

/// Rails 8.1.4's name for a CHECK given without `name:`
/// (`check_constraint_name`): `chk_rails_` and the first ten hex digits
/// of the SHA-256 of `<table>_<expression>_chk`.
fn rails_check_name(table: &str, expression: &str) -> String {
    let digest = format!("{:x}", Sha256::digest(format!("{table}_{expression}_chk")));
    format!("chk_rails_{}", &digest[..10])
}

/// Rails interpolates `using:` as an unquoted SQL identifier. Fold its
/// spelling as PostgreSQL does, and reject values that would not safely
/// round-trip through that schema DSL instead of silently using btree.
fn index_access_method(value: &Node<'_>, file: &str, table: &str) -> IngestResult<String> {
    let method = string_value(value).or_else(|| symbol_value(value)).ok_or_else(|| {
        IngestError::Unsupported {
            file: file.into(),
            message: format!("index access method for `{table}` must be a literal symbol or string"),
        }
    })?;
    let mut chars = method.chars();
    let valid_identifier = chars
        .next()
        .is_some_and(|ch| ch.is_ascii_alphabetic() || ch == '_')
        && chars.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '$'));
    if !valid_identifier || method.len() > 63 {
        return Err(IngestError::Unsupported {
            file: file.into(),
            message: format!(
                "index access method for `{table}` must be an ASCII unquoted SQL identifier"
            ),
        });
    }
    Ok(method.to_ascii_lowercase())
}

/// Where a `create_table` block's SQL text stands: a CHECK, an index's
/// keys, or the `where:` of the expression index named.
enum SqlSite {
    Check,
    Index,
    Predicate(Symbol),
}

fn node_span(node: &Node<'_>) -> (usize, usize) {
    (node.location().start_offset(), node.location().end_offset())
}

/// Under [`GeneratedExpressionDialect::OtherDatabase`], a CHECK the
/// grammar can't read rewritten to what SQLite reads alike, when it is in
/// the forms Rails' PostgreSQL dump writes for plain comparisons
/// ([`carry_postgres_check`](crate::emit::shared::schema_sql::carry_postgres_check)).
/// Index expressions are never carried: PostgreSQL's `lower` folds case
/// beyond ASCII, which SQLite's does not.
fn carry_check(dialect: GeneratedExpressionDialect, expression: &str, table: &Table) -> Option<String> {
    (dialect == GeneratedExpressionDialect::OtherDatabase)
        .then(|| crate::emit::shared::schema_sql::carry_postgres_check(expression, table))
        .flatten()
}

/// After a column changes, PostgreSQL rereads each CHECK and index
/// predicate against the new type or collation (`ALTER COLUMN ... TYPE`).
/// For an app whose database may not be SQLite, ingest reads them again
/// too: a carried CHECK is carried again from its PostgreSQL text, and any
/// other CHECK or expression index's `where:` must still read alike
/// ([`schema_condition_supported`](crate::emit::shared::schema_sql::schema_condition_supported)).
/// One that no longer does is left out with the warning, or refused, as
/// when it was added; the caller then restores the table. A SQLite app's
/// text is SQLite's own.
fn read_conditions_again(table: &mut Table, dialect: GeneratedExpressionDialect, file: &str, span: (usize, usize)) -> IngestResult<()> {
    use crate::emit::shared::schema_sql::schema_condition_supported;
    if !matches!(dialect, GeneratedExpressionDialect::Portable | GeneratedExpressionDialect::OtherDatabase) {
        return Ok(());
    }
    let name = table.name.clone();
    let refusal = |what: &str| IngestError::Unsupported { file: file.into(), message: format!("unsupported {what} on {name}") };
    let again: Vec<_> = table.check_constraints.iter().map(|c| match &c.carried_from {
        Some(source) => carry_check(dialect, source, table),
        None => schema_condition_supported(&c.expression, table, dialect).then(|| c.expression.clone()),
    }).collect();
    let mut kept = Vec::new();
    for (mut check, again) in std::mem::take(&mut table.check_constraints).into_iter().zip(again) {
        match again {
            Some(expression) => {
                check.expression = expression;
                kept.push(check);
            }
            None => leave_out_or_refuse(dialect, file, span, name.as_str(), "CHECK", check.carried_from.as_deref().unwrap_or(&check.expression), || refusal("CHECK expression"))?,
        }
    }
    table.check_constraints = kept;
    let mut kept = Vec::new();
    for index in std::mem::take(&mut table.indexes) {
        match index.predicate.as_deref().filter(|p| index.expression.is_some() && !schema_condition_supported(p, table, dialect)) {
            Some(predicate) => leave_out_or_refuse(dialect, file, span, name.as_str(), "expression index `where:`", predicate, || refusal("index predicate"))?,
            None => kept.push(index),
        }
    }
    table.indexes = kept;
    Ok(())
}

/// A CHECK, index expression or expression-index predicate the grammar
/// can't read. Under [`GeneratedExpressionDialect::OtherDatabase`] it is
/// the app's database's own SQL: the caller leaves it out of the schema,
/// as ingest did before it modeled them, and this warns that the
/// compiled app does not enforce it. Any other grammar refuses it.
fn leave_out_or_refuse(
    dialect: GeneratedExpressionDialect,
    file: &str,
    (start, end): (usize, usize),
    table: &str,
    what: &str,
    expression: &str,
    refusal: impl FnOnce() -> IngestError,
) -> IngestResult<()> {
    if dialect != GeneratedExpressionDialect::OtherDatabase {
        return Err(refusal());
    }
    warn_left_out(file, (start, end), "schema_expression", format!(
        "{what} `{expression}` on {table} is left out of the emitted schema: config/database.yml names a database other than SQLite, \
         and SQLite does not read this text alike, so the compiled app does not enforce it"
    ));
    Ok(())
}

/// A SQL default the app's other database applies and SQLite may not: a
/// function or expression from a literal proc. Under
/// [`GeneratedExpressionDialect::OtherDatabase`] the caller leaves it out
/// of the column, as ingest did before it modeled SQL defaults, and this
/// warns and returns true. Any other grammar keeps the refusal.
fn leave_out_default(gap: &SqlDefaultGap, dialect: GeneratedExpressionDialect, file: &str, span: (usize, usize), table: &str, column: &str) -> bool {
    let Some(sql) = gap.sql.as_deref().filter(|_| dialect == GeneratedExpressionDialect::OtherDatabase) else { return false };
    warn_left_out(file, span, "sql_default", format!(
        "SQL default `{sql}` for {table}.{column} is left out of the emitted schema: config/database.yml names a database other than SQLite, \
         and SQLite does not apply this text alike, so the compiled app's column has no default"
    ));
    true
}

/// [`leave_out_default`] for a parsed column's options.
/// Returns the left-out database-specific SQL default (when `dialect == OtherDatabase`)
/// so PostgreSQL DDL can still emit it while SQLite DDL leaves `col.default_expression` empty.
fn leave_out_column_default(
    opts: &mut ColumnOpts,
    type_name: &str,
    dialect: GeneratedExpressionDialect,
    file: &str,
    table: &str,
    column: &str,
) -> Option<String> {
    // (an SQL literal is the column's default as a Hash is, for every database)
    if type_name == "hstore" && opts.hstore_default.is_some() {
        opts.default_expression = None;
    }
    // `now()` is MySQL's and PostgreSQL's clock, the one CURRENT_TIMESTAMP is. SQLite has no such function: Rails'
    // table takes the text there and an insert relying on it fails, so a SQLite app's DDL keeps it as written. An app
    // whose database is not known keeps the refusal.
    if let Some((span, Err(gap))) = &opts.default_expression
        && gap.sql.as_deref().is_some_and(|sql| sql.replace(' ', "").eq_ignore_ascii_case("now()"))
    {
        let carried = match dialect {
            GeneratedExpressionDialect::OtherDatabase => Some("CURRENT_TIMESTAMP"),
            GeneratedExpressionDialect::Sqlite => Some("now()"),
            _ => None,
        };
        if let Some(sql) = carried {
            opts.default_expression = Some((*span, Ok(sql.to_string())));
            return None;
        }
    }
    if let Some((span, Err(gap))) = &opts.default_expression {
        if leave_out_default(gap, dialect, file, *span, table, column) {
            let saved = gap.sql.clone();
            opts.default_expression = None;
            return saved;
        }
    }
    None
}

fn warn_left_out(file: &str, (start, end): (usize, usize), construct: &str, message: String) {
    let span = crate::span::Span { file: super::sources::file_id(file), start: start as u32, end: end as u32 };
    let mut warning = crate::diagnostic::Diagnostic::unsupported(span, None, construct, message);
    warning.severity = crate::diagnostic::Severity::Warning;
    super::prism::push(warning);
}

/// `create_table NAME[, opts] do |t| … end` → (table key, Table).
/// Shared by the schema.rb walker and the migration fold.
fn table_from_create_table(
    call: &ruby_prism::CallNode<'_>,
    file: &str,
    gaps: &mut Vec<IngestError>,
    dialect: GeneratedExpressionDialect,
) -> Option<(Symbol, Table, std::collections::BTreeMap<Symbol, String>)> {
    let args = call.arguments()?;
    let first = args.arguments().iter().next();
    let table_name = first.as_ref().and_then(table_name_value)?;

    // Rails convention: every table has an implicit bigint primary-key `id`
    // unless `id: false` is passed to `create_table`. We honor that here by
    // synthesizing the column; the Ruby emitter's `primary_key` skip keeps
    // schema.rb round-trip-equal to the source.
    //
    // `id: :uuid` / `id: :string` names the key's TYPE, and
    // `primary_key: "identifier"` its NAME. Both used to be ignored, so
    // the table got an `id INTEGER PRIMARY KEY AUTOINCREMENT` the app
    // never declared and lost the column it did (#83).
    //
    // When the key has options beyond its type and default, Rails'
    // schema dumper writes them as a hash, `id: { type: :string, limit:
    // 32 }`, and leaves out `type:` for the default key. The hash used
    // to be read as no `id:` at all, so it always gave the default key.
    // `create_table`'s own `limit:` and `default:` are the key's too
    // (Rails merges the hash over them), so a hash's `limit:`, even
    // `nil`, wins over the outer one.
    let mut has_id = true;
    let mut id_type: Option<String> = None;
    let mut outer_limit: Option<u32> = None;
    let mut hash_limit: Option<Option<u32>> = None;
    let mut id_default = false;
    let mut id_name = "id".to_string();
    let limit_of = |node: &Node<'_>| integer_value(node).and_then(|n| u32::try_from(n).ok());
    for arg in args.arguments().iter().skip(1) {
        let Some(kh) = arg.as_keyword_hash_node() else { continue };
        for (key, value) in last_values(&kh.elements()) {
            match key.as_str() {
                "id" => {
                    if let Some(false) = bool_value(&value) {
                        has_id = false;
                    } else if let Some(t) = symbol_value(&value) {
                        id_type = Some(t);
                    } else if let Some(hash) = value.as_hash_node() {
                        for (key, value) in last_values(&hash.elements()) {
                            match key.as_str() {
                                "type" => id_type = name_value(&value),
                                "limit" => hash_limit = Some(limit_of(&value)),
                                "default" => id_default = true,
                                _ => {}
                            }
                        }
                    }
                }
                "limit" => outer_limit = limit_of(&value),
                "default" => id_default = true,
                "primary_key" => {
                    if let Some(n) = name_value(&value) {
                        id_name = n;
                    }
                }
                _ => {}
            }
        }
    }

    let table_options: Vec<_> = args.arguments().iter().skip(1).collect();
    if hides_options(&table_options) {
        gaps.push(IngestError::Unsupported { file: file.into(), message: format!("key options for {table_name} cannot use keyword splats or computed keys") });
    }
    let mut primary_key_columns = Vec::new();
    if has_id {
        if let Some(value) = kwarg_value(table_options.iter(), "primary_key").filter(|n| n.as_nil_node().is_none()) {
            match literal_key_columns(&value, file) {
                Ok(keys) if value.as_array_node().is_some() => { primary_key_columns = keys; has_id = false; }
                Ok(_) => {}
                Err(gap) => gaps.push(gap),
            }
        }
    }
    let mut known_keyless = !has_id
        && !hides_options(&table_options)
        && kwarg_value(table_options.iter(), "primary_key").is_none();
    let mut columns = Vec::new();
    let mut table_pg_defaults: std::collections::BTreeMap<Symbol, String> = std::collections::BTreeMap::new();
    let mut indexes: Vec<Index> = Vec::new();
    let mut check_constraints = Vec::new();
    let mut sql_locations = Vec::new();
    if has_id {
        let id_limit = hash_limit.unwrap_or(outer_limit);
        // `serial` and `bigserial` are the integer keys Postgres fills
        // from a sequence: Rails' PostgreSQL adapter makes `id: :integer`
        // a `serial`, and dumps it as `id: :serial`. An `integer` key
        // with no explicit `default:` has a sequence, and is a
        // `bigserial` when its `limit:` is 8 and a `serial` otherwise;
        // the sequence spends the `limit:`. Any other key is a column
        // of its type, and `column_with_type` reads its `limit:` as any
        // column's: an integer's 5 to 8 is a `bigint`, a string's is
        // its length.
        let (key_type, key_limit) = match id_type.as_deref() {
            Some("serial") => (Some("integer"), None),
            Some("bigserial") => (Some("bigint"), None),
            Some("integer") if !id_default && id_limit == Some(8) => (Some("bigint"), None),
            Some("integer") if !id_default => (Some("integer"), None),
            other => (other, id_limit),
        };
        let opts = ColumnOpts {
            nullable: Some(false),
            default: None,
            limit: key_limit,
            ..ColumnOpts::default()
        };
        let key = match key_type {
            None | Some("bigint") | Some("primary_key") => Ok(Column {
                name: Symbol::from(id_name.as_str()),
                col_type: ColumnType::BigInt,
                nullable: false,
                default: None,
                default_expression: None,
                legacy_default_persistence: false,
                nil_until_saved: false,
                enum_input_kept: false,
                in_database: None,
                integer_limit: None,
                primary_key: true,
                generated: None,
                generated_text_compatible: None,
                generated_int4_compatible: None,
                array: false,
                array_stored: false,
                unset_until_assigned: false,
                collated: false,
            }),
            Some(t) => column_with_type(t, id_name.clone(), &opts, &table_name, file),
        };
        match key {
            Ok(mut col) => {
                col.primary_key = true;
                // A non-integer key is a schema fact, not an ingest gap:
                // the DDL renders `TEXT PRIMARY KEY`, the analyzer types
                // `id`/`ids`/the finders from this column, and the
                // ruby-shape emit's insert writes and answers it. The
                // targets whose model layer still pins an integer id
                // say so at emit time, per target (`project::
                // target_files`), where "unsupported" can be true of one
                // lane and false of another (#90).
                columns.push(col);
            }
            Err(gap) => gaps.push(gap),
        }
    }
    if let Some(block_node) = call.block() {
        if let Some(block) = block_node.as_block_node() {
            if let Some(body) = block.body() {
                for stmt in flatten_statements(body) {
                    if let Some(call) = stmt.as_call_node() {
                        let call_name = constant_id_str(&call.name()).to_string();
                        if matches!(call_name.as_str(), "index" | "check_constraint") {
                            let site = if call_name == "check_constraint" { SqlSite::Check } else { SqlSite::Index };
                            if let Some(value) = call_arguments(&call).first().and_then(|n| string_value(n).map(|s| (s, node_span(n), site)))
                                .filter(|(s, _, site)| matches!(site, SqlSite::Check) || s.bytes().any(|b| !b.is_ascii_alphanumeric() && b != b'_'))
                            {
                                sql_locations.push(value);
                            }
                        }
                        if call_name != "index" {
                            let column_args: Vec<_> = call.arguments()
                                .map(|args| args.arguments().iter().collect()).unwrap_or_default();
                            if call_name == "primary_key"
                                || column_args.iter().any(|arg| {
                                    name_value(arg).is_some_and(|name| name == "id" || name == "primary_key")
                                })
                                || kwarg_value(column_args.iter(), "primary_key").is_some()
                            {
                                known_keyless = false;
                            }
                        }
                        if call_name == "index" {
                            match index_from_call(&call, &table_name, file) {
                                Ok(Some(idx)) => {
                                    if idx.expression.is_some() {
                                        if let Some(value) = kwarg_value(call_arguments(&call).iter().skip(1), "where") {
                                            if let Some(sql) = string_value(&value) { sql_locations.push((sql, node_span(&value), SqlSite::Predicate(idx.name.clone()))); }
                                        }
                                    }
                                    indexes.push(idx);
                                }
                                Ok(None) => {}
                                Err(gap) => gaps.push(gap),
                            }
                        } else if call_name == "check_constraint" {
                            match check_constraint(&call_arguments(&call), file, &table_name) {
                                Ok(check) => check_constraints.push(check),
                                Err(gap) => gaps.push(gap),
                            }
                        } else if call_name == "timestamps" {
                            // Migration macro; schema.rb has these
                            // already materialized as two datetimes.
                            columns.extend(timestamp_columns());
                        } else if call_name == "references" || call_name == "belongs_to" {
                            // The column as any `t.<type>` reads it, then
                            // what Rails' ReferenceDefinition makes of it:
                            // `<name>_id`, `<name>_type` and the index. The
                            // foreign key follows below, once every column
                            // is in place. `t.references :author, :editor`
                            // makes each, with every option.
                            let rargs = call_arguments(&call);
                            // Every positional name must be literal: a dropped one would be a reference silently missing.
                            if rargs.iter().any(|a| a.as_keyword_hash_node().is_none() && a.as_hash_node().is_none() && name_value(a).is_none()) {
                                gaps.push(IngestError::Unsupported {
                                    file: file.into(),
                                    message: format!("`t.references` on {table_name} names a reference by a non-literal"),
                                });
                                continue;
                            }
                            let names: Vec<String> = rargs.iter().filter_map(name_value).collect();
                            let integer_limit = integer_reference_limit(&rargs, parse_column_opts(rargs.iter()).limit);
                            match column_from_call(&call, &table_name, file, dialect) {
                                Ok(Some((col, pg_default))) => {
                                    for name in &names {
                                        // Each name its own target, not the first name's.
                                        let col_type = match &col.col_type {
                                            ColumnType::Reference { .. } => ColumnType::Reference { table: TableRef(Symbol::from(name.as_str())) },
                                            other => other.clone(),
                                        };
                                        let col = Column { name: Symbol::from(name.as_str()), col_type, integer_limit, ..col.clone() };
                                        match reference_definition(&table_name, col, &rargs[1.min(rargs.len())..], file) {
                                            Ok((cols, idxs)) => {
                                                if let Some(id_col) = cols.first() {
                                                    if let Some(pg_sql) = &pg_default {
                                                        table_pg_defaults.insert(id_col.name.clone(), pg_sql.clone());
                                                    } else {
                                                        table_pg_defaults.remove(&id_col.name);
                                                    }
                                                }
                                                columns.extend(cols);
                                                indexes.extend(idxs);
                                            }
                                            Err(gap) => gaps.push(gap),
                                        }
                                    }
                                }
                                Ok(None) => {}
                                Err(gap) => gaps.push(gap),
                            }
                        } else {
                            match column_from_call(&call, &table_name, file, dialect) {
                                Ok(Some((col, pg_default))) => {
                                    if let Some(pg_sql) = pg_default {
                                        table_pg_defaults.insert(col.name.clone(), pg_sql);
                                    } else {
                                        table_pg_defaults.remove(&col.name);
                                    }
                                    columns.push(col);
                                }
                                Ok(None) => {}
                                Err(gap) => gaps.push(gap),
                            }
                        }
                    }
                }
            }
        }
    }

    for col in columns.iter_mut().filter(|col| matches!(col.col_type, ColumnType::Reference { .. })) {
        let physical = Symbol::from(format!("{}_id", col.name).as_str());
        if primary_key_columns.contains(&physical) { col.name = physical; }
    }

    let mut table = Table {
        name: Symbol::from(table_name.as_str()),
        columns,
        indexes,
        foreign_keys: vec![],
        check_constraints,
        virtual_module: None,
        view: None,
        known_keyless,
        primary_key_columns,
    };
    if let Some(block) = call.block().and_then(|b| b.as_block_node())
        && let Some(body) = block.body()
    {
        let parameter = block_parameter_name(&block);
        for stmt in flatten_statements(body) {
            let Some(inner) = stmt.as_call_node() else { continue };
            let args = call_arguments(&inner);
            let line = super::sources::line_at_parse(&inner.location()).unwrap_or(1);
            let method = constant_id_str(&inner.name());
            if !matches!(method, "foreign_key" | "references" | "belongs_to") { continue; }
            let receiver = inner.receiver().and_then(|n| n.as_local_variable_read_node())
                .map(|n| constant_id_str(&n.name()).to_string());
            if parameter.is_none() || receiver != parameter {
                gaps.push(foreign_key_gap(file, line, "requires a call on the table block parameter"));
                continue;
            }
            let result = match method {
                "foreign_key" => apply_table_foreign_key(&args, &mut table, file, line),
                "references" | "belongs_to" => {
                    // once per name, each with every option, as above
                    let positions: Vec<usize> = args.iter().enumerate().filter(|(_, a)| name_value(a).is_some()).map(|(at, _)| at).collect();
                    positions.into_iter().try_for_each(|at| {
                        let one: Vec<Node<'_>> = call_arguments(&inner)
                            .into_iter()
                            .enumerate()
                            .filter(|(i, a)| *i == at || name_value(a).is_none())
                            .map(|(_, a)| a)
                            .collect();
                        apply_reference_foreign_key(&one, &mut table, file)
                    })
                }
                _ => Ok(()),
            };
            if let Err(gap) = result { gaps.push(gap); }
        }
    }
    // Drop indexes naming unmodeled columns after references have their
    // physical key names, so a valid index over `<reference>_id` survives.
    table.indexes.retain(|idx| idx.columns.iter().all(|c| table.columns.iter().any(|col| col.name == *c)));
    if table.primary_key_columns.iter().any(|k| !table.columns.iter().any(|c| &c.name == k)) {
        gaps.push(IngestError::Unsupported { file: file.into(), message: format!("primary key on {table_name} names a column the schema does not model") });
    }
    promote_native_generated(&mut table, dialect);
    let invalid_generated = crate::schema::generated::validate_table_with_dialect(&table, dialect);
    for (column, reason) in &invalid_generated {
        gaps.push(IngestError::Unsupported {
            file: file.into(),
            message: format!("generated column dropped: {table_name}.{column}: {reason}"),
        });
    }
    if !invalid_generated.is_empty() {
        table.columns.retain(|col| {
            !invalid_generated.iter().any(|(name, _)| name == col.name.as_str())
        });
        table.indexes.retain(|idx| {
            idx.columns.iter().all(|name| table.columns.iter().any(|col| col.name == *name))
        });
    }
    for (expression, span, site) in sql_locations {
        let check = matches!(site, SqlSite::Check);
        let supported = match site {
            SqlSite::Index => crate::emit::shared::schema_sql::schema_expression_supported(&expression, Some(&table), dialect),
            SqlSite::Check | SqlSite::Predicate(_) => crate::emit::shared::schema_sql::schema_condition_supported(&expression, &table, dialect),
        };
        if !supported && !(check && crate::emit::shared::schema_sql::sqlite_check_expression(&expression, &table, dialect))
        {
            if check && let Some(carried) = carry_check(dialect, &expression, &table) {
                for c in table.check_constraints.iter_mut().filter(|c| c.expression == expression) {
                    c.expression = carried.clone();
                    c.carried_from = Some(expression.clone());
                }
                continue;
            }
            let what = match &site { SqlSite::Check => "CHECK", SqlSite::Index => "index expression", SqlSite::Predicate(_) => "expression index `where:`" };
            if let Err(gap) = leave_out_or_refuse(dialect, file, span, &table_name, what, &expression, || {
                let line = super::sources::line_at(file, span.0).unwrap_or(1);
                IngestError::Unsupported { file: file.into(), message: format!("line {line}: unsupported schema expression on {table_name}: {expression}") }
            }) {
                gaps.push(gap);
            }
            // Only the rejected kind goes: SQLite may accept a CHECK whose text an index can't use.
            match site {
                SqlSite::Check => table.check_constraints.retain(|c| c.expression != expression),
                SqlSite::Index => table.indexes.retain(|i| i.expression.as_deref() != Some(expression.as_str())),
                // Left out, the predicate's index goes with it, as the whole index did before predicates were kept.
                SqlSite::Predicate(name) if dialect == GeneratedExpressionDialect::OtherDatabase => table.indexes.retain(|i| i.name != name),
                SqlSite::Predicate(_) => table.indexes.retain(|i| i.expression.as_deref() != Some(expression.as_str())),
            }
        }
    }
    table_pg_defaults.retain(|col, _| table.columns.iter().any(|c| c.name == *col));
    Some((Symbol::from(table_name), table, table_pg_defaults))
}

/// `create_virtual_table "name", "module", ["arg", …]` → (key, Table).
///
/// The arguments are the MODULE's own DSL, kept verbatim (see
/// [`crate::schema::VirtualModule`]). Those that name a column — the
/// ones with no `=` — are registered as Text columns so a query naming
/// them types, which is what fts5's `body` is. There is no `id`: a
/// virtual table's implicit key is `rowid`, and declaring one would put
/// a column in the DDL that fts5 rejects.
fn virtual_table_from_call(call: &ruby_prism::CallNode<'_>) -> Option<(Symbol, Table)> {
    let args = call.arguments()?;
    let mut it = args.arguments().iter();
    let name = name_value(&it.next()?)?;
    let module = name_value(&it.next()?)?;
    let mut module_args: Vec<String> = Vec::new();
    if let Some(list) = it.next().and_then(|a| a.as_array_node()) {
        for el in list.elements().iter() {
            if let Some(v) = string_value(&el).or_else(|| symbol_value(&el).map(|s| s.to_string()))
            {
                module_args.push(v);
            }
        }
    }
    let columns: Vec<Column> = module_args
        .iter()
        .filter(|a| !a.contains('='))
        .map(|a| Column {
            name: Symbol::from(a.as_str()),
            col_type: ColumnType::Text,
            nullable: true,
            default: None,
            default_expression: None,
            legacy_default_persistence: false,
            nil_until_saved: false,
            enum_input_kept: false,
            in_database: None,
            integer_limit: None,
            primary_key: false,
            generated: None,
            generated_text_compatible: None,
            generated_int4_compatible: None,
            array: false,
            array_stored: false,
            unset_until_assigned: false,
            collated: false,
        })
        .collect();
    Some((
        Symbol::from(name.clone()),
        Table {
            name: Symbol::from(name),
            columns,
            indexes: vec![],
            foreign_keys: vec![],
            check_constraints: Vec::new(),
            virtual_module: Some(crate::schema::VirtualModule { module, args: module_args }),
            view: None,
            known_keyless: false,
            primary_key_columns: Vec::new(),
        },
    ))
}

/// A view's columns. A value the definition names no one column for (`a - b AS gap`) takes `view_column_type`'s guess by name.
pub(super) fn view_columns_from_sql(sql: &str, tables: &IndexMap<Symbol, Table>) -> Vec<Column> {
    super::view_columns::of(sql, tables)
        .into_iter()
        .map(|super::view_columns::ViewColumn { name, kind }| (name, kind.known()))
        .map(|(name, known)| Column {
            array: known.as_ref().is_some_and(|(_, array)| *array),
            col_type: known.map(|(col_type, _)| col_type).unwrap_or_else(|| view_column_type(&name)),
            name: Symbol::from(name),
            nullable: true,
            default: None,
            default_expression: None,
            legacy_default_persistence: false,
            nil_until_saved: false,
            enum_input_kept: false,
            in_database: None,
            integer_limit: None,
            primary_key: false,
            generated: None,
            generated_text_compatible: None,
            generated_int4_compatible: None,
            array_stored: false,
            unset_until_assigned: false,
            collated: false,
        })
        .collect()
}

/// Fallback column type for a computed view column (no single source
/// column to consult), keyed on the alias name (AR conventions).
fn view_column_type(name: &str) -> ColumnType {
    if name == "id" || name.ends_with("_id") {
        ColumnType::Integer
    } else if name.ends_with("_at") {
        ColumnType::DateTime
    } else if name.starts_with("is_") || name.starts_with("has_") {
        ColumnType::Boolean
    } else {
        ColumnType::String { limit: None }
    }
}

/// The two columns `t.timestamps` expands to (Rails 5+ default:
/// `null: false`, no default value).
fn timestamp_columns() -> [Column; 2] {
    timestamp_columns_with(false)
}

/// The two timestamp columns with the given nullability (`add_timestamps
/// :posts, null: true`).
fn timestamp_columns_with(nullable: bool) -> [Column; 2] {
    let col = |name: &str| Column {
        name: Symbol::from(name),
        col_type: ColumnType::DateTime,
        nullable,
        default: None,
        default_expression: None,
        legacy_default_persistence: false,
        nil_until_saved: false,
        enum_input_kept: false,
        in_database: None,
        integer_limit: None,
        primary_key: false,
        generated: None,
        generated_text_compatible: None,
        generated_int4_compatible: None,
        array: false,
        array_stored: false,
        unset_until_assigned: false,
        collated: false,
    };
    [col("created_at"), col("updated_at")]
}

/// What Rails' ReferenceDefinition makes of `t.references :article` /
/// `add_reference :comments, :article`, given the column read under the
/// reference's own name: the column is `article_id`, with `article_type`
/// beside it when `polymorphic: true`, and an index unless `index: false`
/// (`index_<table>_on_article_id`, or `index_<table>_on_article` over both
/// columns of a polymorphic one; `index: { unique: true, name: ... }` is
/// honored). The foreign key `foreign_key:` asks for is
/// apply_reference_foreign_key's, once the columns are in place.
fn reference_definition(
    table: &str,
    mut id: Column,
    options: &[Node<'_>],
    file: &str,
) -> IngestResult<(Vec<Column>, Vec<Index>)> {
    let truthy = |n: &Node<'_>| n.as_nil_node().is_none() && bool_value(n) != Some(false);
    let name = id.name.as_str().to_string();
    // Not folded as an integer reference: Rails stores `type: :uuid` (or `:string`) as that type, which the Reference
    // column cannot carry, so its foreign key would not hold the target's key.
    if let Some(ty) = foreign_key_option(options, "type") {
        let written = String::from_utf8_lossy(ty.location().as_slice()).to_string();
        if !matches!(name_value(&ty).as_deref(), Some("integer" | "bigint")) {
            return Err(IngestError::Unsupported {
                file: file.into(),
                message: format!("the `{name}` reference's `type: {written}` is not supported: its `{name}_id` would be folded as an integer"),
            });
        }
    }
    let polymorphic_option = foreign_key_option(options, "polymorphic");
    let polymorphic = polymorphic_option.as_ref().is_some_and(|n| truthy(n));
    let id_name = format!("{name}_id");
    id.name = Symbol::from(id_name.as_str());
    let mut index_columns = vec![Symbol::from(id_name.as_str())];
    let mut columns = Vec::new();
    if polymorphic {
        let type_name = format!("{name}_type");
        // `polymorphic: { null:, default: }` shapes the type column; the outer `null:` still wins.
        let shape = polymorphic_option.as_ref().filter(|n| n.as_hash_node().is_some()).map(|n| parse_column_opts(std::slice::from_ref(n).iter()));
        let outer_null = parse_column_opts(options.iter()).nullable;
        columns.push(Column {
            name: Symbol::from(type_name.as_str()),
            col_type: ColumnType::String { limit: None },
            nullable: outer_null.or(shape.as_ref().and_then(|o| o.nullable)).unwrap_or(id.nullable),
            default: shape.as_ref().and_then(|o| o.default.clone()),
            ..reference_column(&type_name)
        });
        index_columns.insert(0, Symbol::from(type_name.as_str()));
    }
    columns.insert(0, id);
    let indexes = match foreign_key_option(options, "index") {
        Some(value) if !truthy(&value) => vec![],
        Some(value) => {
            let mut index = build_index(table, index_columns, None, std::iter::once(&value), file)?;
            if polymorphic && foreign_key_option(std::slice::from_ref(&value), "name").is_none() {
                // Rails' `polymorphic_index_name`, which is not shortened as a generated name is.
                index.name = Symbol::from(format!("index_{table}_on_{name}"));
            }
            vec![index]
        }
        None => {
            let index_name = if polymorphic {
                format!("index_{table}_on_{name}")
            } else {
                default_index_name(table, &[id_name.as_str()])
            };
            vec![Index { name: Symbol::from(index_name), columns: index_columns, expression: None, unique: false, using: None, predicate: None }]
        }
    };
    Ok((columns, indexes))
}

/// The name Rails gives an index it names itself:
/// `index_<table>_on_<column>_and_<column>`.
///
/// A name over Rails' 62 bytes is the short form Rails 7.1+ gives instead:
/// `idx_on_<columns joined by _>`, cut to fit, then `_` and the first ten
/// hex digits of the full name's SHA-256. PostgreSQL would otherwise cut two
/// long names to the same 63 bytes.
fn default_index_name(table: &str, columns: &[&str]) -> String {
    length_safe_index_name(format!("index_{table}_on_{}", columns.join("_and_")), columns)
}

fn length_safe_index_name(full: String, columns: &[&str]) -> String {
    const MAX: usize = 62;
    if full.len() <= MAX {
        return full;
    }
    use sha2::Digest;
    let digest = sha2::Sha256::digest(full.as_bytes());
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    let suffix = format!("_{}", &hex[..10]);
    let mut short = format!("idx_on_{}", columns.join("_"));
    let limit = MAX - suffix.len();
    while short.len() > limit {
        short.pop();
    }
    format!("{short}{suffix}")
}

/// Not a reference's `limit:` whatever its type: a `:string` key's counts characters.
fn integer_reference_limit(options: &[Node<'_>], limit: Option<u32>) -> Option<u8> {
    let integer = kwarg_value(options.iter(), "type").and_then(|t| name_value(&t)).is_some_and(|t| t == "integer");
    limit.filter(|limit| integer && (1..=7).contains(limit)).map(|limit| limit as u8)
}

/// A `references`/`belongs_to` column under the reference's own name (the
/// Reference type carries the target table), as `t.references` reads
/// it; reference_definition then names it `<name>_id`, as Rails does.
fn reference_column(name: &str) -> Column {
    Column {
        name: Symbol::from(name),
        col_type: ColumnType::Reference { table: TableRef(Symbol::from(name)) },
        nullable: true,
        default: None,
        default_expression: None,
        legacy_default_persistence: false,
        nil_until_saved: false,
        enum_input_kept: false,
        in_database: None,
        integer_limit: None,
        primary_key: false,
        generated: None,
        generated_text_compatible: None,
        generated_int4_compatible: None,
        array: false,
        array_stored: false,
        unset_until_assigned: false,
        collated: false,
    }
}

/// Kwarg options shared by `t.<type> NAME, opts` column calls and the
/// migration-verb forms (`add_column TABLE, NAME, TYPE, opts`).
#[derive(Default)]
struct ColumnOpts {
    nullable: Option<bool>,
    default: Option<String>,
    default_expression: Option<((usize, usize), Result<String, SqlDefaultGap>)>,
    json_default: Option<String>,
    /// The `default:` of an hstore column ([`hstore_default_value`]).
    hstore_default: Option<Result<String, String>>,
    /// Whether `default:` was given at all (`default: nil` included):
    /// `change_column` keeps the old default only when it was not.
    default_given: bool,
    limit: Option<u32>,
    /// A decimal's `precision:` and `scale:` (PostgreSQL's `numeric(p,s)` rounds to them).
    precision: Option<u32>,
    scale: Option<u32>,
    /// A `precision:`/`scale:` written as a value the column type can't hold (a negative scale).
    unheld_decimal: Option<String>,
    /// A present array option is non-scalar unless explicitly false or nil.
    array: bool,
    /// An array literal `default:` (`[]`, `[0]`, `["a"]`), as JSON, which
    /// `default_value` reads as no default.
    array_default: Option<String>,
    /// `collation:` with a value ([`Column::collated`]).
    collated: bool,
}

// Not `string_value` alone: schema.rb dumps an integer, float or boolean default unquoted (`default: 0`, `default: true`).
fn default_value(node: &Node<'_>) -> Option<String> {
    if let Some(n) = integer_value(node) {
        return Some(n.to_string());
    }
    if let Some(f) = node.as_float_node() {
        return Some(f.value().to_string());
    }
    bool_value(node).map(|b| b.to_string()).or_else(|| string_value(node))
}

/// Why ingest doesn't carry a SQL `default:`. `sql` is the text when the
/// default is a literal proc returning SQL other than a quoted literal:
/// a function or expression, which SQLite DDL may not apply alike.
#[derive(Clone, Debug)]
struct SqlDefaultGap {
    sql: Option<String>,
}

impl std::fmt::Display for SqlDefaultGap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SQL defaults require a zero-argument literal proc returning a SQL string literal, clock keyword, or supported scalar function expression")
    }
}

fn sql_default_expression(node: &Node<'_>) -> Result<String, SqlDefaultGap> {
    let gap = || SqlDefaultGap { sql: None };
    if let Some(parens) = node.as_parentheses_node() {
        let statements = parens.body().map(flatten_statements).ok_or_else(gap)?;
        return if statements.len() == 1 { sql_default_expression(&statements[0]) } else { Err(gap()) };
    }
    let (body, parameters) = if let Some(lambda) = node.as_lambda_node() {
        (lambda.body(), lambda.parameters())
    } else if let Some(call) = node.as_call_node().filter(|c| c.receiver().is_none() && matches!(constant_id_str(&c.name()), "lambda" | "proc") && c.arguments().is_none_or(|a| a.arguments().len() == 0)) {
        let block = call.block().and_then(|b| b.as_block_node()).ok_or_else(gap)?;
        (block.body(), block.parameters())
    } else { return Err(gap()); };
    if let Some(params) = parameters.and_then(|n| n.as_block_parameters_node()).and_then(|p| p.parameters()) {
        if params.requireds().len() != 0 || params.optionals().len() != 0 || params.posts().len() != 0
            || params.keywords().len() != 0 || params.rest().is_some() || params.keyword_rest().is_some() || params.block().is_some()
        { return Err(gap()); }
    }
    let statements = body.map(flatten_statements).ok_or_else(gap)?;
    if statements.len() != 1 { return Err(gap()); }
    let sql = string_value(&statements[0]).ok_or_else(gap)?.trim().to_string();
    // SQLite's datetime('now') is the same clock default in portable DDL.
    let sql = if sql.eq_ignore_ascii_case("DATETIME('now')") { "CURRENT_TIMESTAMP".into() } else { sql };
    let quoted = sql.len() >= 2 && sql.starts_with('\'') && sql.ends_with('\'')
        && !sql[1..sql.len() - 1].replace("''", "").contains('\'');
    if quoted && sql.contains('|') { return Err(gap()); }
    // Each refusal below is of SQL text that is no quoted literal.
    let unapplied = || SqlDefaultGap { sql: Some(sql.clone()) };
    // Only direct calls have the lazy classification Rails' SQLite quoting
    // and default extraction establish here; parentheses can expose a literal.
    if !quoted && !["CURRENT_TIMESTAMP", "CURRENT_DATE", "CURRENT_TIME"].contains(&sql.to_ascii_uppercase().as_str())
        && !regex::Regex::new(r"\A[a-zA-Z_]\w*\(.*\)\z").unwrap().is_match(&sql) { return Err(unapplied()); }
    // Rails' default-function regexp does not span lines; its binary-literal
    // extraction also takes precedence over function recognition (`x'…'`).
    if !quoted && (sql.contains(['\n', '\r']) || regex::Regex::new("x'[^\\n]*'").unwrap().is_match(&sql)) {
        return Err(unapplied());
    }
    if !quoted && !["CURRENT_TIMESTAMP", "CURRENT_DATE", "CURRENT_TIME"].contains(&sql.to_ascii_uppercase().as_str())
        && !crate::emit::shared::schema_sql::schema_expression_supported(&sql, None, GeneratedExpressionDialect::Portable) { return Err(unapplied()); }
    Ok(sql)
}

fn sql_default_candidate(node: &Node<'_>) -> bool {
    default_value(node).is_none() && json_default_value(node).is_none()
        && node.as_nil_node().is_none() && node.as_symbol_node().is_none()
        && node.as_array_node().is_none() && node.as_hash_node().is_none()
}

fn json_default_value(node: &Node<'_>) -> Option<String> {
    if node.as_nil_node().is_some() {
        None
    } else {
        json_literal(node)
    }
}

/// An hstore column's `default:` as the text it stores: a Hash of scalars, a String or an SQL literal of hstore's text
/// (`-> { "''::hstore" }`). `None` for `nil` and for another SQL default, and why, for what is no such default.
fn hstore_default_value(node: &Node<'_>) -> Option<Result<String, String>> {
    if node.as_nil_node().is_some() {
        return None;
    }
    if sql_default_candidate(node) {
        let sql = sql_default_expression(node).map_or_else(|gap| gap.sql, Some)?;
        let (text, rest) = super::structure_sql::hstore_literal(&sql)?;
        return if rest.trim().is_empty() { text.map(hstore_readable) } else { None };
    }
    if let Some(text) = string_value(node) {
        return Some(hstore_readable(text));
    }
    Some(hstore_pairs(node).map(crate::lower::column_slot::hstore_text).ok_or_else(|| match json_default_value(node) {
        Some(json) => format!("an hstore holds Strings, and `{json}` is not a Hash of them, each under its own key"),
        None => "an hstore's default is read only from a Hash of literals".into(),
    }))
}

/// A Hash literal's keys and values as hstore writes them, each its `to_s`. `None` where one is no scalar literal, and
/// for two keys written alike (`a: 1, "a" => 2`), of which PostgreSQL keeps one.
fn hstore_pairs(node: &Node<'_>) -> Option<Vec<(String, Option<String>)>> {
    let scalar = |node: &Node<'_>| {
        if node.as_nil_node().is_some() {
            return Some(None);
        }
        let number = |n: ruby_prism::FloatNode<'_>| Some(n.value()).filter(|n| n.is_finite()).map(ruby_float);
        string_value(node)
            .or_else(|| symbol_value(node))
            .or_else(|| integer_value(node).map(|n| n.to_string()))
            .or_else(|| node.as_float_node().and_then(number))
            .or_else(|| bool_value(node).map(|b| b.to_string()))
            .map(Some)
    };
    let mut pairs = IndexMap::new();
    for element in &node.as_hash_node()?.elements() {
        let assoc = element.as_assoc_node()?;
        let key = assoc.key();
        // (a nil key is written as a bare NULL, which PostgreSQL reads as the key "NULL")
        let text = scalar(&key)?.unwrap_or_else(|| "NULL".into());
        pairs.insert((std::mem::discriminant(&key), text), scalar(&assoc.value())?);
    }
    let pairs: Vec<_> = pairs.into_iter().map(|((_, key), value)| (key, value)).collect();
    let own_keys = pairs.iter().enumerate().all(|(at, (key, _))| pairs[..at].iter().all(|(earlier, _)| earlier != key));
    own_keys.then_some(pairs)
}

/// Ruby's `Float#to_s`: `1.0`, `1.0e+15`, `1.0e-05`. The fewest digits that read back as the value, and of those the
/// nearest to it, a tie going to the even digit. (Rust's own shortest breaks a tie upwards.)
pub(super) fn ruby_float(value: f64) -> String {
    let shortest = format!("{value:e}");
    let places = shortest.split_once('e').map_or(0, |(digits, _)| digits.trim_start_matches('-').len().saturating_sub(2));
    let nearest = format!("{value:.places$e}");
    let written = if nearest.parse() == Ok(value) { nearest } else { shortest };
    let (digits, exponent) = written.split_once('e').unwrap_or((&written, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let count = digits.trim_start_matches('-').replace('.', "").len() as i32;
    // (`1.0e+15`, but `1125899906842624.2`, which has a digit after its point)
    if exponent < -4 || (exponent >= 15 && count <= exponent + 1) {
        let point = if digits.contains('.') { "" } else { ".0" };
        return format!("{digits}{point}e{}{:02}", if exponent < 0 { '-' } else { '+' }, exponent.abs());
    }
    let sign = if digits.starts_with('-') { "-" } else { "" };
    let digits = digits.replace(['-', '.'], "");
    if exponent < 0 {
        return format!("{sign}0.{}{digits}", "0".repeat(exponent.unsigned_abs() as usize - 1));
    }
    let whole = exponent as usize + 1;
    let digits = format!("{digits:0<width$}", width = whole + 1);
    format!("{sign}{}.{}", &digits[..whole], &digits[whole..])
}

/// Text that is an hstore's default, or why it is not: the runtime could not read it back.
pub(super) fn hstore_readable(text: String) -> Result<String, String> {
    if crate::lower::column_slot::hstore_reads(&text) {
        return Ok(text);
    }
    Err(format!("`{text}` is not hstore text as PostgreSQL prints it (`\"a\"=>\"1\", \"b\"=>NULL`), the only form read back; a Hash is"))
}

/// The default an hstore column keeps. One it cannot carry is an error, and in survey the column stays without it.
pub(super) fn hstore_default(read: Option<Result<String, String>>, file: &str, table: &str, column: &str) -> IngestResult<Option<String>> {
    read.transpose().or_else(|why| {
        let gap = IngestError::Unsupported { file: file.into(), message: format!("default for {table}.{column}: {why}") };
        super::survey::continue_or_fail(gap).map(|()| None)
    })
}

fn json_literal(node: &Node<'_>) -> Option<String> {
    if node.as_nil_node().is_some() {
        return Some("null".into());
    }
    if let Some(value) = string_value(node).or_else(|| symbol_value(node)) {
        return serde_json::to_string(&value).ok();
    }
    if let Some(value) = integer_value(node) {
        return Some(value.to_string());
    }
    if let Some(value) = node.as_float_node().map(|n| n.value()).filter(|n| n.is_finite()) {
        return serde_json::to_string(&value).ok();
    }
    if let Some(value) = bool_value(node) {
        return Some(value.to_string());
    }
    if let Some(array) = node.as_array_node() {
        let values = array.elements().iter().map(|value| json_literal(&value)).collect::<Option<Vec<_>>>()?;
        return Some(format!("[{}]", values.join(",")));
    }
    if let Some(hash) = node.as_hash_node() {
        let entries = hash.elements().iter().map(|element| {
            let assoc = element.as_assoc_node()?;
            let key = assoc.key();
            let key_kind = std::mem::discriminant(&key);
            let key = string_value(&key).or_else(|| symbol_value(&key))
                .or_else(|| default_value(&key))
                .or_else(|| key.as_nil_node().map(|_| String::new()))?;
            Some(((key_kind, key), json_literal(&assoc.value())?))
        }).collect::<Option<IndexMap<_, _>>>()?;
        let entries = entries.iter().map(|((_, key), value)| {
            format!("{}:{value}", serde_json::to_string(key).unwrap())
        }).collect::<Vec<_>>();
        return Some(format!("{{{}}}", entries.join(",")));
    }
    None
}

/// Whether an array column's JSON default holds only elements of the
/// column's kind: integers for an integer column, strings for a string
/// one (`lower::array_columns::stores_element`). Any other default is
/// dropped, as one that ingest cannot read.
fn array_default_matches(json: &str, col_type: &ColumnType) -> bool {
    let Ok(serde_json::Value::Array(elements)) = serde_json::from_str::<serde_json::Value>(json) else { return false };
    match col_type {
        ColumnType::Integer | ColumnType::BigInt => elements.iter().all(|e| e.as_i64().is_some()),
        ColumnType::String { .. } | ColumnType::Text => elements.iter().all(|e| e.is_string()),
        _ => elements.is_empty(),
    }
}

/// Collect column options while retaining array metadata omitted by the normalized column type.
fn parse_column_opts<'pr>(nodes: impl Iterator<Item = &'pr Node<'pr>>) -> ColumnOpts {
    let mut opts = ColumnOpts::default();
    for node in nodes {
        // A braced Hash too: `polymorphic: { null: false }` shapes the type column.
        let elements = match (node.as_keyword_hash_node(), node.as_hash_node()) {
            (Some(kh), _) => kh.elements(),
            (None, Some(h)) => h.elements(),
            _ => continue,
        };
        for (key, value) in last_values(&elements) {
            let value = &value;
            match key.as_str() {
                "null" => opts.nullable = bool_value(value),
                "default" => {
                    opts.default_given = true;
                    opts.default = default_value(value);
                    opts.default_expression = None;
                    if sql_default_candidate(value) {
                        opts.default_expression = Some((node_span(value), sql_default_expression(value)));
                    }
                    opts.json_default = json_default_value(value);
                    opts.hstore_default = hstore_default_value(value);
                    opts.array_default = value.as_array_node().and_then(|_| opts.json_default.clone());
                }
                "limit" => {
                    if let Some(n) = integer_value(value) {
                        if n >= 0 {
                            opts.limit = Some(n as u32);
                        }
                    }
                }
                "precision" | "scale" => match integer_value(value).map(u32::try_from) {
                    Some(Ok(n)) => if key == "precision" { opts.precision = Some(n) } else { opts.scale = Some(n) },
                    Some(Err(_)) => opts.unheld_decimal = Some(format!("{key} {}", integer_value(value).unwrap_or_default())),
                    None => {}
                },
                "array" => {
                    opts.array = match bool_value(value) {
                        Some(enabled) => enabled,
                        None => value.as_nil_node().is_none(),
                    };
                }
                "collation" => opts.collated = value.as_nil_node().is_none(),
                _ => {}
            }
        }
    }
    opts
}

/// Whether the option list names any Rails-generated-column field.
/// `as:` and `stored:` must never be ignored and turn a computed column
/// into an ordinary writable column. `type:` alone is not a generated
/// column marker: ordinary references/belongs_to declarations may carry
/// it as an option.
fn has_generated_column_options(nodes: &[Node<'_>]) -> bool {
    nodes.iter().any(|node| {
        node.as_keyword_hash_node().is_some_and(|hash| {
            hash.elements().iter().any(|element| {
                element.as_assoc_node().is_some_and(|assoc| {
                    matches!(symbol_value(&assoc.key()).as_deref(), Some("as" | "stored"))
                })
            })
        }) || node.as_hash_node().is_some_and(|hash| {
            hash.elements().iter().any(|element| {
                element.as_assoc_node().is_some_and(|assoc| {
                    matches!(symbol_value(&assoc.key()).as_deref(), Some("as" | "stored"))
                })
            })
        })
    })
}

/// Not splats alone: a computed key (`key => :cascade`) hides an option as `**options` does. A `default: { … }` hash is data.
fn hides_options(nodes: &[Node<'_>]) -> bool {
    nodes.iter().any(|node| {
        let elements = match (node.as_keyword_hash_node(), node.as_hash_node()) {
            (Some(hash), _) => hash.elements(),
            (None, Some(hash)) => hash.elements(),
            _ => return node.as_assoc_splat_node().is_some(),
        };
        elements.iter().any(|element| {
            let Some(assoc) = element.as_assoc_node() else { return true };
            match symbol_or_string_value(&assoc.key()).as_deref() {
                None => true,
                Some("id" | "index" | "foreign_key" | "polymorphic") => hides_options(&[assoc.value()]),
                Some(_) => false,
            }
        })
    })
}

/// Parse the strict option set for a generated schema/migration column.
/// For `t.virtual`, `fallback_type` is absent and `type:` is required.
/// For `add_column` with an ordinary type and `as:`, the positional type
/// is retained and a conflicting `type:` is rejected.
fn generated_column_from_options(
    col_name: String,
    table: &str,
    file: &str,
    fallback_type: Option<&str>,
    nodes: &[Node<'_>],
) -> Result<Column, IngestError> {
    let unsupported = |message: String| IngestError::Unsupported { file: file.into(), message };
    let mut type_name = fallback_type.map(str::to_string);
    let mut expression: Option<String> = None;
    let mut stored: Option<bool> = None;
    let mut opts = ColumnOpts::default();
    let mut seen: Vec<String> = Vec::new();

    for node in nodes {
        let Some(hash) = node.as_keyword_hash_node() else {
            return Err(unsupported(format!(
                "generated column options for {table}.{col_name} must be keyword arguments"
            )));
        };
        for element in hash.elements().iter() {
            let Some(assoc) = element.as_assoc_node() else {
                return Err(unsupported(format!(
                    "generated column options for {table}.{col_name} are not supported"
                )));
            };
            let Some(key) = symbol_value(&assoc.key()) else {
                return Err(unsupported(format!(
                    "generated column option key for {table}.{col_name} must be a symbol"
                )));
            };
            if seen.iter().any(|existing| existing == &key) {
                return Err(unsupported(format!(
                    "generated column option `{key}` is repeated for {table}.{col_name}"
                )));
            }
            seen.push(key.clone());

            let value = assoc.value();
            match key.as_str() {
                "type" => {
                    if type_name.is_some() {
                        return Err(unsupported(format!(
                            "generated column {table}.{col_name} has both a positional type and `type:`"
                        )));
                    }
                    type_name = name_value(&value);
                    if type_name.is_none() {
                        return Err(unsupported(format!(
                            "generated column type for {table}.{col_name} must be a string or symbol"
                        )));
                    }
                }
                "as" => {
                    expression = string_value(&value);
                    if expression.is_none() {
                        return Err(unsupported(format!(
                            "generated expression for {table}.{col_name} must be a string literal"
                        )));
                    }
                }
                "stored" => {
                    stored = bool_value(&value);
                    if stored.is_none() {
                        return Err(unsupported(format!(
                            "generated storage mode for {table}.{col_name} must be a boolean"
                        )));
                    }
                }
                "null" => {
                    opts.nullable = bool_value(&value);
                    if opts.nullable.is_none() {
                        return Err(unsupported(format!(
                            "generated column nullability for {table}.{col_name} must be a boolean"
                        )));
                    }
                }
                "limit" => {
                    let Some(limit) = integer_value(&value).and_then(|n| u32::try_from(n).ok()) else {
                        return Err(unsupported(format!(
                            "generated column limit for {table}.{col_name} must be a non-negative integer"
                        )));
                    };
                    opts.limit = Some(limit);
                }
                "precision" | "scale" => {
                    let Some(n) = integer_value(&value).and_then(|n| u32::try_from(n).ok()) else {
                        return Err(unsupported(format!(
                            "generated column {key} for {table}.{col_name} must be a non-negative integer"
                        )));
                    };
                    if key == "precision" { opts.precision = Some(n) } else { opts.scale = Some(n) }
                }
                "default" => {
                    return Err(unsupported(format!(
                        "generated columns cannot also have a default: {table}.{col_name}"
                    )));
                }
                "primary_key" => {
                    if bool_value(&value).unwrap_or(true) {
                        return Err(unsupported(format!(
                            "generated columns cannot be primary keys: {table}.{col_name}"
                        )));
                    }
                }
                _ => {
                    return Err(unsupported(format!(
                        "generated column option `{key}` is unsupported for {table}.{col_name}"
                    )));
                }
            }
        }
    }

    let type_name = type_name.ok_or_else(|| {
        unsupported(format!("generated column type is missing for {table}.{col_name}"))
    })?;
    let expression = expression.ok_or_else(|| {
        unsupported(format!("generated expression is missing for {table}.{col_name}"))
    })?;
    let mut column = column_with_type(&type_name, col_name.clone(), &opts, table, file)?;
    column.generated = Some(GeneratedColumn {
        expression,
        storage: if stored.unwrap_or(false) {
            GeneratedColumnStorage::Stored
        } else {
            GeneratedColumnStorage::Virtual
        },
        native: false,
    });
    Ok(column)
}

fn validate_sql_default_type(sql: &str, boolean: bool, stores_quoted_text: bool) -> Result<(), String> {
    if sql.starts_with('\'') && !stores_quoted_text {
        Err("quoted SQL literal defaults on this column type are not modeled".into())
    } else if boolean && !sql.starts_with('\'') && !["CURRENT_TIMESTAMP", "CURRENT_DATE", "CURRENT_TIME"].contains(&sql.to_ascii_uppercase().as_str()) {
        Err("Boolean function defaults require an unset value distinct from false".into())
    } else { Ok(()) }
}

/// A column-type name (`t.<type>` / `add_column …, :<type>`) to its
/// `ColumnType`. The Postgres-only types map to their SQLite storage:
/// `uuid`, `json`, and `jsonb` retain distinct schema variants even when
/// their shared SQLite/runtime representation uses text;
/// `citext` is text; `timestamptz` is a datetime; `interval` keeps its
/// own variant; the network types and a PG `enum` are strings. `timestamp` is Rails' own alias for
/// `datetime` (`TableDefinition#timestamp`), which a MySQL-backed
/// app's `schema.rb` dumps for a `TIMESTAMP` column — lobsters'
/// `story_texts.created_at`. A type not listed is an error, not a
/// silent drop — its index would still be emitted and the DDL would
/// not apply (#83).
fn column_with_type(
    type_name: &str,
    col_name: String,
    opts: &ColumnOpts,
    table: &str,
    file: &str,
) -> Result<Column, IngestError> {
    // Strict ingest refuses a default it cannot carry. Survey records it and
    // keeps the column without it: the name and type are still known, and a
    // dropped column would make every use of its reader another error.
    let default_expression = opts.default_expression.as_ref().map(|(span, result)| {
        result.clone().map_err(|gap| gap.to_string()).and_then(|sql| {
            validate_sql_default_type(&sql, type_name == "boolean", !opts.array && matches!(type_name, "string" | "text" | "json" | "jsonb" | "hstore" | "uuid" | "inet" | "cidr" | "macaddr" | "enum" | "citext"))
                .map(|()| sql)
        }).map_err(|why| IngestError::Unsupported { file: file.into(), message: format!("line {}: default for {table}.{col_name}: {why}", super::sources::line_at(file, span.0).unwrap_or(1)) })
    }).transpose().or_else(|gap| super::survey::continue_or_fail(gap).map(|()| None))?;
    let integer_limit = match (type_name, opts.limit) {
        ("integer", Some(limit @ 1..=7)) => Some(limit as u8),
        _ => None,
    };
    let col_type = match type_name {
        // An integer's `limit:` is its size in bytes, and Rails' PostgreSQL
        // and MySQL adapters make 5 to 8 a `bigint`. Rails 4.2 and earlier
        // dumped a bigint column as `t.integer …, limit: 8`, and
        // solid_cache's and solid_cable's schemas still write it for their
        // hash columns.
        "integer" if matches!(opts.limit, Some(5..=8)) => ColumnType::BigInt,
        // `smallint` is the PostgreSQL adapter's native type name, which
        // `t.column :island, :smallint` passes through; structure.sql's
        // `smallint` reads alike.
        "integer" | "smallint" => ColumnType::Integer,
        "bigint" => ColumnType::BigInt,
        "float" => ColumnType::Float,
        "decimal" | "numeric" => {
            if let Some(unheld) = &opts.unheld_decimal {
                return Err(IngestError::Unsupported {
                    file: file.into(),
                    message: format!("decimal {unheld} for {table}.{col_name} is beyond what this build carries"),
                });
            }
            let narrow = |n: Option<u32>, what: &str| n.map(u8::try_from).transpose().map_err(|_| IngestError::Unsupported {
                file: file.into(),
                message: format!("decimal {what} {} for {table}.{col_name} is beyond what this build carries", n.unwrap_or_default()),
            });
            ColumnType::Decimal { precision: narrow(opts.precision, "precision")?, scale: narrow(opts.precision.and(opts.scale), "scale")? }
        }
        "string" | "inet" | "cidr" | "macaddr" | "enum" => ColumnType::String { limit: opts.limit },
        "text" | "citext" => ColumnType::Text,
        "boolean" => ColumnType::Boolean,
        "date" => ColumnType::Date,
        "datetime" | "timestamp" | "timestamptz" => ColumnType::DateTime,
        "time" => ColumnType::Time,
        "binary" => ColumnType::Binary,
        "json" => ColumnType::Json,
        "jsonb" => ColumnType::Jsonb,
        // (an array of them is still a gap: its elements are not read)
        "hstore" if !opts.array => ColumnType::Hstore,
        "uuid" => ColumnType::Uuid,
        // Rails' PostgreSQL adapter: `t.interval` / `t.column :span, :interval`.
        // `precision:` is the typmod Rails may dump; the value is still one interval.
        "interval" => ColumnType::Interval,
        "references" | "belongs_to" => {
            ColumnType::Reference { table: TableRef(Symbol::from(col_name.as_str())) }
        }
        _ => {
            return Err(IngestError::Unsupported {
                file: file.into(),
                message: format!(
                    "column dropped: {table}.{col_name} has unsupported type `{type_name}`"
                ),
            })
        }
    };

    // Several PostgreSQL-only aliases are represented as ordinary
    // strings/text for existing application typing. Preserve just the
    // negative provenance needed by the generated-expression validator:
    // these source types do not have the portable text semantics of
    // Rails `string`/`text` columns.
    let generated_text_compatible = (opts.array || matches!(
        type_name,
        "inet" | "cidr" | "macaddr" | "enum" | "citext" | "interval"
    ) || (type_name == "text" && opts.limit.is_some()))
    .then_some(false);
    // Rails' PostgreSQL adapter maps integer limits 1 and 2 to smallint,
    // 3 and 4 to integer, and 5 through 8 to bigint. The shared ordinary
    // IR keeps limits 1/2 as Integer, so preserve only the negative fact
    // needed to reject them as generated int4 results. Invalid sizes also
    // cannot be treated as exact int4; 5..=8 are already BigInt above.
    let generated_int4_compatible = if type_name == "integer" {
        match opts.limit {
            Some(0 | 1 | 2) => Some(false),
            Some(3 | 4) | None | Some(5..=8) => None,
            Some(_) => Some(false),
        }
    } else {
        None
    };

    let array_default = opts.array_default.clone().filter(|json| array_default_matches(json, &col_type));
    let hstore_default = if col_type == ColumnType::Hstore {
        // (survey keeps the column without it, as above)
        hstore_default(opts.hstore_default.clone(), file, table, &col_name)?
    } else {
        None
    };
    Ok(Column {
        name: Symbol::from(col_name),
        col_type,
        nullable: opts.nullable.unwrap_or(true),
        // An array column's literal default (`[]`, `[0]`, `["a"]`) is kept
        // as JSON when each element is of the column's kind; a target that
        // stores the Array reads it (`Column::stored_default`).
        default: if opts.array {
            array_default
        } else if !opts.array && matches!(type_name, "json" | "jsonb") {
            opts.json_default.clone()
        } else if !opts.array && type_name == "hstore" {
            hstore_default
        } else {
            opts.default.clone()
        },
        default_expression,
        legacy_default_persistence: false,
        nil_until_saved: false,
        enum_input_kept: false,
        in_database: None,
        integer_limit,
        primary_key: false,
        generated: None,
        generated_text_compatible,
        generated_int4_compatible,
        array: opts.array,
        array_stored: false,
        unset_until_assigned: false,
        collated: opts.collated,
    })
}

/// `Ok(None)` when the call is not a `t.<type> name` column line at
/// all; `Err` when it is one whose type has no mapping.
fn column_from_call(
    call: &ruby_prism::CallNode<'_>,
    table: &str,
    file: &str,
    dialect: GeneratedExpressionDialect,
) -> Result<Option<(Column, Option<String>)>, IngestError> {
    // Expected: t.string "title", null: false  (schema.rb)
    //       or: t.string :title               (migration)
    // Receiver is a LocalVariableReadNode named "t".
    let Some(recv) = call.receiver() else { return Ok(None) };
    if recv.as_local_variable_read_node().is_none() {
        return Ok(None);
    }

    let col_type_name = constant_id_str(&call.name()).to_string();
    if col_type_name == "virtual" {
        let Some(args_node) = call.arguments() else {
            return Err(IngestError::Unsupported {
                file: file.into(),
                message: format!("generated column declaration has no arguments in {table}"),
            });
        };
        let args: Vec<Node<'_>> = args_node.arguments().iter().collect();
        let Some(col_name) = args.first().and_then(name_value) else {
            return Err(IngestError::Unsupported {
                file: file.into(),
                message: format!("generated column declaration has no name in {table}"),
            });
        };
        if hides_options(&args[1..]) {
            return Err(IngestError::Unsupported {
                file: file.into(),
                message: format!(
                    "column options for {table}.{col_name} cannot use keyword splats or computed keys because generated-column metadata may be hidden"
                ),
            });
        }
        return generated_column_from_options(col_name, table, file, None, &args[1..]).map(|c| Some((c, None)));
    }
    // Table-level declarations are not columns. CHECKs are collected
    // separately by table_from_create_table.
    if matches!(
        col_type_name.as_str(),
        "check_constraint" | "foreign_key" | "exclusion_constraint" | "unique_constraint"
    ) {
        return Ok(None);
    }
    let Some(args_node) = call.arguments() else { return Ok(None) };
    let args: Vec<Node<'_>> = args_node.arguments().iter().collect();
    let Some(col_name) = args.first().and_then(name_value) else { return Ok(None) };
    if kwarg_value(args.iter().skip(1), "primary_key").is_some()
        && kwarg_value(args.iter().skip(1), "default").is_some_and(|n| sql_default_candidate(&n)) {
        let line = super::sources::line_at(file, call.location().start_offset()).unwrap_or(1);
        return Err(IngestError::Unsupported { file: file.into(), message: format!("line {line}: SQL defaults with primary_key options are unsupported: {table}.{col_name}") });
    }
    if hides_options(&args[1..]) {
        return Err(IngestError::Unsupported {
            file: file.into(),
            message: format!(
                "column options for {table}.{col_name} cannot use keyword splats or computed keys because generated-column metadata may be hidden"
            ),
        });
    }
    if has_generated_column_options(&args[1..]) {
        return Err(IngestError::Unsupported {
            file: file.into(),
            message: format!(
                "generated column options on `t.{col_type_name}` are unsupported in {table}; use `t.virtual`"
            ),
        });
    }
    // `t.column :name, :type, …` is the generic form of `t.<type> :name, …`
    // (`TableDefinition#column`).
    if col_type_name == "column" {
        let Some(type_name) = args.get(1).and_then(name_value) else {
            return Err(IngestError::Unsupported {
                file: file.into(),
                message: format!("column dropped: {table}.{col_name} has no literal type"),
            });
        };
        let mut opts = parse_column_opts(args.iter().skip(2));
        let pg_default = leave_out_column_default(&mut opts, &type_name, dialect, file, table, &col_name);
        let col = column_with_type(&type_name, col_name, &opts, table, file)?;
        return Ok(Some((col, pg_default)));
    }
    let mut opts = parse_column_opts(args.iter().skip(1));
    let pg_default = leave_out_column_default(&mut opts, &col_type_name, dialect, file, table, &col_name);
    let col = column_with_type(&col_type_name, col_name, &opts, table, file)?;
    Ok(Some((col, pg_default)))
}

fn index_from_call(
    call: &ruby_prism::CallNode<'_>,
    table_name: &str,
    file: &str,
) -> IngestResult<Option<Index>> {
    // Expected: t.index ["article_id"], name: "...", unique: true
    //       or: t.index :article_id  (migration single-column form)
    let Some(recv) = call.receiver() else { return Ok(None) };
    if recv.as_local_variable_read_node().is_none() {
        return Ok(None);
    }

    let Some(args_node) = call.arguments() else { return Ok(None) };
    let args: Vec<Node<'_>> = args_node.arguments().iter().collect();
    let Some(first) = args.first() else { return Ok(None) };
    let (columns, expression) = index_keys(first, file)?;
    build_index(table_name, columns, expression, args.iter().skip(1), file).map(Some)
}

/// Read one migration as `rails db:migrate` runs it: its version and the
/// schema changes it makes, in order, folding them into `schema` (the
/// scratch state the migrations before it left). Never fails: anything
/// the steps cannot express (a verb the fold does not model, Ruby beside
/// the verbs) is recorded as [`Migration::not_renderable`], and the verbs
/// inside such a statement still fold, so later migrations see the state
/// the fold would have. A table such a migration changed without the fold
/// following it is not known from then on, and a later migration that
/// would rebuild it is not renderable either: the rebuild would drop what
/// the database has and the fold does not.
pub fn record_migration(source: &[u8], file: &str, fold: &mut MigrationFold) -> crate::schema::Migration {
    use crate::schema::Migration;
    let MigrationFold { schema, unknown } = fold;
    let stem = std::path::Path::new(file).file_name().and_then(|n| n.to_str()).unwrap_or(file);
    let version: String = stem.chars().take_while(|c| c.is_ascii_digit()).collect();
    let mut migration = Migration { version, file: file.into(), steps: Vec::new(), not_renderable: None, in_schema: false };
    super::sources::register(file, &String::from_utf8_lossy(source));
    // Silent: a migration that does not parse is a pending one this fold cannot render, not an error for an app whose schema file stands.
    let result = super::prism::parse_silent(source);
    if result.errors().next().is_some() {
        migration.not_renderable = Some("the migration does not parse".into());
        unknown.push((None, file.to_string()));
        return migration;
    }
    let root = result.node();
    let Some(class) = find_first_class(&root) else {
        migration.not_renderable = Some("no migration class".into());
        return migration;
    };
    let mut change_body: Option<Node<'_>> = None;
    let mut up_body: Option<Node<'_>> = None;
    if let Some(body) = class.body() {
        for stmt in flatten_statements(body) {
            if let Some(def) = stmt.as_def_node() {
                match constant_id_str(&def.name()) {
                    "change" => change_body = def.body(),
                    "up" => up_body = def.body(),
                    _ => {}
                }
            }
        }
    }
    let Some(body) = change_body.or(up_body) else { return migration };
    let surveyed = super::survey::recorded().len();
    let gap = |m: &mut Migration, why: String| {
        if m.not_renderable.is_none() {
            m.not_renderable = Some(why);
        }
    };
    for stmt in flatten_statements(body) {
        let call = stmt.as_call_node().filter(|c| c.receiver().is_none_or(|r| r.as_self_node().is_some()));
        let verb = call.as_ref().map(|c| constant_id_str(&c.name()).to_string());
        match (call, verb.as_deref()) {
            // `say "..."` prints and changes nothing
            (Some(c), Some("say")) if c.block().is_none() => {}
            (Some(c), Some(v)) if is_schema_verb(v) => {
                let table = first_table(&c);
                if v == "execute" {
                    match data_only_sql(&c) {
                        Some(sql) => migration.steps.push(crate::schema::MigrationStep::Execute { sql }),
                        None => {
                            gap(&mut migration, "`execute` with SQL that is not a literal data change (UPDATE / INSERT / DELETE)".into());
                            // folded as `ingest_migration` folds it: what the
                            // fold follows (a table's charset or collation)
                            // changes no column it models; any other DDL can
                            // change any table
                            if apply_migration_verb(v, &c, file, schema, GeneratedExpressionDialect::Portable).is_err() {
                                unknown.push((None, file.to_string()));
                            }
                        }
                    }
                    continue;
                }
                if v == "change_table" {
                    // The fold follows it (apply_change_table), so later
                    // migrations see its changes; its own statements are
                    // not rendered yet.
                    gap(&mut migration, "`change_table` is not a change roundhouse renders as SQL yet".into());
                    if apply_migration_verb(v, &c, file, schema, GeneratedExpressionDialect::Portable).is_err() {
                        unknown.push((table.clone(), file.to_string()));
                    }
                    // The fold reads the block's `t.` calls only; a receiverless `execute` there runs too.
                    if let Some(block) = c.block() {
                        walk_calls(&block, &mut |inner| {
                            let v = constant_id_str(&inner.name()).to_string();
                            if inner.receiver().is_none_or(|r| r.as_self_node().is_some()) && !matches!(v.as_str(), "say" | "puts") {
                                unknown.push((None, file.to_string()));
                            }
                        });
                    }
                    continue;
                }
                if UNSUPPORTED_VERBS.contains(&v) {
                    gap(&mut migration, format!("`{v}` is not a change roundhouse renders as SQL"));
                    // a block (`reversible`, `up_only`, `revert`) can change
                    // any table
                    if !matches!(v, "create_join_table" | "drop_join_table") {
                        unknown.push((None, file.to_string()));
                    }
                    continue;
                }
                match record_verb(v, &c, file, schema) {
                    Ok(steps) => {
                        for step in &steps {
                            match step {
                                crate::schema::MigrationStep::RebuildTable { before, .. } => {
                                    let name = before.name.as_str();
                                    if let Some((_, by)) = unknown.iter().find(|(t, _)| t.as_deref().is_none_or(|t| t == name)) {
                                        gap(&mut migration, format!("the state of `{name}` before this migration is not known (`{by}` changed it in a way the migration fold does not follow), so rebuilding it could drop columns"));
                                    }
                                    // The rebuild's DROP TABLE runs the children's ON DELETE action even with deferred keys, and copying the parent back does not bring their rows back.
                                    let acting = schema.tables.iter().filter(|(t, _)| t.as_str() != name).find_map(|(t, table)| {
                                        table.foreign_keys.iter().find(|fk| fk.to_table.0.as_str() == name && !matches!(fk.on_delete, crate::schema::ReferentialAction::NoAction | crate::schema::ReferentialAction::Restrict)).map(|_| t.as_str().to_string())
                                    });
                                    if schema.tables.contains_key(&Symbol::from(format!("{name}__rh_alter").as_str())) {
                                        gap(&mut migration, format!("rebuilding `{name}` moves its rows through `{name}__rh_alter`, a table the app already has"));
                                    }
                                    if let Some(child) = acting {
                                        gap(&mut migration, format!("rebuilding `{name}` drops it, which runs the ON DELETE action of `{child}`'s foreign key to it and loses `{child}`'s rows"));
                                    }
                                }
                                crate::schema::MigrationStep::RenameTable { from, to } => {
                                    let by = unknown.iter().find(|(t, _)| t.as_deref() == Some(from.as_str())).map(|(_, b)| b.clone());
                                    if let Some(by) = by {
                                        unknown.push((Some(to.as_str().to_string()), by));
                                    }
                                }
                                _ => {}
                            }
                        }
                        migration.steps.extend(steps);
                    }
                    Err(e) => {
                        gap(&mut migration, match e {
                            IngestError::Unsupported { message, .. } => message,
                            e => e.to_string(),
                        });
                        unknown.push((table, file.to_string()));
                    }
                }
            }
            _ => {
                let text = String::from_utf8_lossy(stmt.location().as_slice());
                let first = text.lines().next().unwrap_or("").trim();
                gap(&mut migration, format!("`{first}` is not a schema change the migration fold models"));
                // its verbs still fold, as `ingest_migration` would fold them
                let went_on = walk_migration(&stmt, schema, &mut |inner, schema| {
                    let v = constant_id_str(&inner.name()).to_string();
                    // `connection.execute` or a receiver's schema verb changes tables the fold cannot name.
                    if inner.receiver().is_some_and(|r| r.as_self_node().is_none()) {
                        if v == "execute" || is_schema_verb(&v) {
                            unknown.push((None, file.to_string()));
                        }
                    } else {
                        if !is_schema_verb(&v) {
                            // A helper's body is not read, so it may have changed any table.
                            if !matches!(v.as_str(), "say" | "say_with_time" | "puts" | "raise" | "table_exists?" | "column_exists?" | "index_exists?" | "foreign_key_exists?") {
                                unknown.push((None, file.to_string()));
                            }
                        } else if apply_migration_verb(&v, inner, file, schema, GeneratedExpressionDialect::Portable).is_err() {
                            unknown.push((first_table(inner), file.to_string()));
                        }
                    }
                });
                if !went_on {
                    break;
                }
            }
        }
    }
    // Not runnable when survey mode kept going past part of it (a refused SQL default): the steps would build a
    // schema other than the source's.
    if super::survey::recorded().len() > surveyed {
        gap(&mut migration, "survey mode dropped part of its effect".into());
    }
    migration
}

/// The scratch schema [`record_migration`] folds the migrations into, in
/// order, and the tables whose state there is not known: a migration
/// changed them in a way the fold does not follow (DDL through `execute`,
/// a `reversible` block, a `change_table` it refused), with that
/// migration's file. `None` is any table.
#[derive(Clone, Debug, Default)]
pub struct MigrationFold {
    pub schema: Schema,
    unknown: Vec<(Option<String>, String)>,
}

/// The table a migration verb names first (`change_table :posts`).
fn first_table(call: &ruby_prism::CallNode<'_>) -> Option<String> {
    call.arguments().and_then(|a| a.arguments().iter().next()).and_then(|n| table_name_value(&n))
}

/// The SQL of `execute "..."` when it is a literal that changes data only
/// (UPDATE, INSERT, DELETE): the schema the fold follows stays as it is.
/// Anything else (DDL, interpolation) the fold could not follow.
fn data_only_sql(call: &ruby_prism::CallNode<'_>) -> Option<String> {
    let args: Vec<Node<'_>> = call.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
    if args.len() != 1 {
        return None;
    }
    let sql = string_value(&args[0])?;
    // A second statement after the first could be DDL the fold does not see.
    if separates_statements(sql.trim_end().trim_end_matches(';')) {
        return None;
    }
    let head = sql.trim_start().split_whitespace().next().unwrap_or("").to_ascii_uppercase();
    matches!(head.as_str(), "UPDATE" | "INSERT" | "DELETE").then_some(sql)
}

/// Whether `sql` has a `;` outside its quoted text and comments.
fn separates_statements(sql: &str) -> bool {
    let b = sql.as_bytes();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            q @ (b'\'' | b'"' | b'`') => {
                i += 1;
                while i < b.len() {
                    if b[i] == q {
                        // a doubled quote is the quote character itself
                        if b.get(i + 1) == Some(&q) {
                            i += 2;
                            continue;
                        }
                        break;
                    }
                    i += 1;
                }
            }
            b'-' if b.get(i + 1) == Some(&b'-') => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i + 1 < b.len() && !(b[i] == b'*' && b[i + 1] == b'/') {
                    i += 1;
                }
                i += 1;
            }
            b';' => return true,
            _ => {}
        }
        i += 1;
    }
    false
}

/// The verbs [`apply_migration_verb`] folds (and [`UNSUPPORTED_VERBS`],
/// which it refuses with a message).
fn is_schema_verb(verb: &str) -> bool {
    UNSUPPORTED_VERBS.contains(&verb)
        || matches!(
            verb,
            "execute" | "change_table" | "create_table" | "drop_table" | "rename_table" | "add_column" | "change_column"
                | "remove_column" | "rename_column" | "change_column_null" | "change_column_default"
                | "add_timestamps" | "add_reference" | "add_belongs_to" | "remove_reference"
                | "remove_belongs_to" | "add_index" | "remove_index" | "add_foreign_key"
                | "remove_foreign_key" | "enable_extension" | "disable_extension"
        )
}

/// Fold one verb and say what it did to the database, from the touched
/// tables before and after.
fn record_verb(
    verb: &str,
    call: &ruby_prism::CallNode<'_>,
    file: &str,
    schema: &mut Schema,
) -> Result<Vec<crate::schema::MigrationStep>, IngestError> {
    use crate::schema::MigrationStep as S;
    let args: Vec<Node<'_>> = call.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
    let name = |i: usize| args.get(i).and_then(table_name_value);
    let table = name(0).unwrap_or_default();
    let before = schema.tables.get(&Symbol::from(table.as_str())).cloned();
    // A change to a table the fold does not hold (made by `execute`, say)
    // has nothing to render; recorded as run, it would claim an effect it
    // never had
    if before.is_none() && !matches!(verb, "create_table" | "drop_table") {
        return Err(IngestError::Unsupported {
            file: file.into(),
            message: format!("`{verb}` changes `{table}`, a table the migration fold does not hold"),
        });
    }
    // `change_column_null :posts, :title, false, "untitled"`: Rails'
    // SQLite adapter first sets the NULLs to the value, then rebuilds
    let mut steps = Vec::new();
    if verb == "change_column_null" && args.get(2).and_then(bool_value) == Some(false) {
        // `nil` is Rails' default: no UPDATE, only the nullability changes
        if let (Some(column), Some(value)) = (name(1), args.get(3).filter(|v| v.as_nil_node().is_none())) {
            let literal = if let Some(n) = integer_value(value) {
                n.to_string()
            } else if let Some(f) = value.as_float_node().map(|n| n.value()).filter(|f| f.is_finite()) {
                f.to_string()
            } else if let Some(b) = bool_value(value) {
                if b { "1" } else { "0" }.to_string()
            } else if let Some(text) = string_value(value) {
                format!("'{}'", text.replace('\'', "''"))
            } else {
                return Err(IngestError::Unsupported {
                    file: file.into(),
                    message: format!("`change_column_null` on {table}.{column} replaces NULLs with a value that is not a literal"),
                });
            };
            let q = |name: &str| format!("\"{}\"", name.replace('"', "\"\""));
            steps.push(S::Execute { sql: format!("UPDATE {} SET {} = {literal} WHERE {} IS NULL", q(&table), q(&column), q(&column)) });
        }
    }
    // Rendered as a plain CREATE TABLE it would stop the migration where Rails skips an existing table;
    // folded over a table already there it would replace the layout Rails keeps.
    if verb == "create_table" && kwarg_value(args.iter(), "if_not_exists").is_some_and(|v| bool_value(&v) != Some(false)) {
        if before.is_none() {
            apply_migration_verb(verb, call, file, schema, GeneratedExpressionDialect::Portable)?;
        }
        return Err(IngestError::Unsupported { file: file.into(), message: format!("`create_table :{table}, if_not_exists:` is not rendered as SQL") });
    }
    // Rails drops every table named; the step drops one.
    if verb == "drop_table" && args.iter().filter(|a| table_name_value(a).is_some()).count() > 1 {
        return Err(IngestError::Unsupported { file: file.into(), message: format!("`drop_table` of several tables (`{table}`, …) is not rendered as SQL") });
    }
    apply_migration_verb(verb, call, file, schema, GeneratedExpressionDialect::Portable)?;
    match verb {
        "create_table" => {
            if let Some(t) = schema.tables.get(&Symbol::from(table.as_str())) {
                steps.push(S::CreateTable { table: t.clone() });
            }
        }
        "drop_table" => steps.push(S::DropTable { name: Symbol::from(table.as_str()) }),
        "rename_table" => {
            let to = name(1).unwrap_or_default();
            steps.push(S::RenameTable { from: Symbol::from(table.as_str()), to: Symbol::from(to.as_str()) });
            // the fold renamed the indexes carrying the generated name
            let after = schema.tables.get(&Symbol::from(to.as_str())).cloned();
            steps.extend(index_changes(before.as_ref(), after.as_ref()));
        }
        "add_column" | "add_timestamps" | "add_reference" | "add_belongs_to" => {
            let after = schema.tables.get(&Symbol::from(table.as_str())).cloned();
            // `foreign_key: true`: SQLite cannot add a constraint in place,
            // so Rails' adapter rebuilds the table (alter_table), which also
            // recreates its indexes
            if let (Some(b), Some(a)) = (&before, &after) {
                if b.foreign_keys != a.foreign_keys {
                    steps.push(S::RebuildTable { before: b.clone(), after: a.clone() });
                    return Ok(steps);
                }
            }
            if let (Some(b), Some(a)) = (&before, &after) {
                let added: Vec<Column> =
                    a.columns.iter().filter(|c| !b.columns.iter().any(|o| o.name == c.name)).cloned().collect();
                // what SQLite cannot add in place, Rails' adapter adds by a
                // rebuild (`invalid_alter_table_type?`): a stored generated
                // column, or NOT NULL with no default
                if added.iter().any(|c| {
                    c.generated.as_ref().is_some_and(|g| matches!(g.storage, GeneratedColumnStorage::Stored))
                        || (c.refuses_null() && c.generated.is_none() && c.default.is_none() && c.default_expression.is_none())
                        // SQLite's ADD COLUMN takes no expression default (`CURRENT_TIMESTAMP`, `(…)`)
                        || c.default_expression.is_some()
                }) {
                    steps.push(S::RebuildTable { before: b.clone(), after: a.clone() });
                    return Ok(steps);
                }
                if !added.is_empty() {
                    steps.push(S::AddColumns { table: Symbol::from(table.as_str()), columns: added });
                }
            }
            steps.extend(index_changes(before.as_ref(), after.as_ref()));
        }
        "rename_column" => {
            let (from, to) = (name(1).unwrap_or_default(), name(2).unwrap_or_default());
            steps.push(S::RenameColumn {
                table: Symbol::from(table.as_str()),
                from: Symbol::from(from.as_str()),
                to: Symbol::from(to.as_str()),
            });
            // the fold renamed an index over it carrying the generated name
            let after = schema.tables.get(&Symbol::from(table.as_str())).cloned();
            steps.extend(index_changes(before.as_ref(), after.as_ref()));
        }
        "remove_column" | "remove_reference" | "remove_belongs_to" | "change_column" | "change_column_null"
        | "change_column_default" | "add_foreign_key" | "remove_foreign_key" => {
            let after = schema.tables.get(&Symbol::from(table.as_str())).cloned();
            if let (Some(b), Some(a)) = (before, after) {
                if b != a {
                    steps.push(S::RebuildTable { before: b, after: a });
                }
            }
        }
        "add_index" | "remove_index" => {
            let after = schema.tables.get(&Symbol::from(table.as_str())).cloned();
            steps.extend(index_changes(before.as_ref(), after.as_ref()));
        }
        _ => {}
    }
    Ok(steps)
}

/// The index changes between two states of one table: removed (or
/// redefined) ones dropped, then new ones created.
fn index_changes(before: Option<&Table>, after: Option<&Table>) -> Vec<crate::schema::MigrationStep> {
    use crate::schema::MigrationStep as S;
    let empty: Vec<Index> = Vec::new();
    let old = before.map(|t| &t.indexes).unwrap_or(&empty);
    let new = after.map(|t| &t.indexes).unwrap_or(&empty);
    let mut steps = Vec::new();
    for i in old {
        if !new.iter().any(|n| n == i) {
            steps.push(S::RemoveIndex { name: i.name.clone() });
        }
    }
    if let Some(t) = after {
        for n in new {
            if !old.iter().any(|i| i == n) {
                steps.push(S::AddIndex { table: t.clone(), index: n.clone() });
            }
        }
    }
    steps
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fold(files: &[&str]) -> Schema {
        let mut schema = Schema::default();
        for (i, src) in files.iter().enumerate() {
            ingest_migration(src.as_bytes(), &format!("{i}_migration.rb"), &mut schema)
                .expect("fold");
        }
        schema
    }

    fn col_names(schema: &Schema, table: &str) -> Vec<String> {
        schema.tables[&Symbol::from(table)]
            .columns
            .iter()
            .map(|c| c.name.as_str().to_string())
            .collect()
    }

    fn col<'s>(schema: &'s Schema, table: &str, name: &str) -> &'s Column {
        schema.tables[&Symbol::from(table)]
            .columns
            .iter()
            .find(|c| c.name.as_str() == name)
            .unwrap_or_else(|| panic!("{table}.{name}"))
    }

    /// `type: :uuid` on a reference is refused, not folded as an integer `account_id`; `type: :bigint` folds as before.
    #[test]
    fn a_reference_of_another_type_is_refused() {
        let mut schema = fold(&[CREATE_POSTS]);
        for (i, (ty, refused)) in [(":uuid", true), (":string", true), ("\"uuid\"", true), (":bigint", false), (":'integer'", false), ("'bigint'", false)].into_iter().enumerate() {
            let src = format!(
                "class AddAccount < ActiveRecord::Migration[8.1]\n  def change\n    add_reference :posts, :account{i}, type: {ty}\n  end\nend\n"
            );
            let got = ingest_migration(src.as_bytes(), "9_migration.rb", &mut schema);
            assert_eq!(got.is_err(), refused, "{ty}: {got:?}");
        }
    }

    const CREATE_POSTS: &str = r#"
        class CreatePosts < ActiveRecord::Migration[8.1]
          def change
            create_table :posts do |t|
              t.string :title, limit: 64, null: false, default: ""
              t.text :body
              t.string :legacy
              t.string :obsolete
              t.integer :views
            end
          end
        end
    "#;

    /// The bulk form of a charset/collation change: `t.change` is
    /// `change_column`, which keeps the column's nullability, default
    /// and position unless the call gives them.
    #[test]
    fn change_table_change_keeps_null_default_and_position() {
        let schema = fold(&[
            CREATE_POSTS,
            r#"
            class PostsToBinaryCollation < ActiveRecord::Migration[8.1]
              def change
                change_table(:posts, bulk: true) do |t|
                  t.change(:title, :string, collation: "utf8mb4_bin", limit: 64)
                  t.change :body, :text, collation: "utf8mb4_bin"
                end
                change_table :posts do |t|
                  t.change :views, :bigint
                end
              end
            end
            "#,
        ]);
        assert_eq!(col_names(&schema, "posts"), ["id", "title", "body", "legacy", "obsolete", "views"]);
        let title = col(&schema, "posts", "title");
        assert_eq!(title.col_type, ColumnType::String { limit: Some(64) });
        assert!(!title.nullable, "a collation change keeps NOT NULL");
        assert_eq!(title.default.as_deref(), Some(""), "and the default");
        assert_eq!(col(&schema, "posts", "views").col_type, ColumnType::BigInt);
        assert!(col(&schema, "posts", "id").primary_key);
    }

    /// `change_column` itself: given options win, `default: nil`
    /// clears, and changing the key keeps it the key.
    #[test]
    fn change_column_replaces_only_what_it_names() {
        let schema = fold(&[
            CREATE_POSTS,
            r#"
            class Retype < ActiveRecord::Migration[8.1]
              def change
                change_column :posts, :title, :text
                change_table :posts do |t|
                  t.change :legacy, :string, null: false, default: "x"
                end
              end
            end
            "#,
            r#"
            class Relax < ActiveRecord::Migration[8.1]
              def change
                change_column :posts, :legacy, :string, null: true, default: nil
                change_column :posts, :id, :bigint
              end
            end
            "#,
        ]);
        let title = col(&schema, "posts", "title");
        assert_eq!(title.col_type, ColumnType::Text);
        assert!(!title.nullable);
        assert_eq!(title.default.as_deref(), Some(""));
        let legacy = col(&schema, "posts", "legacy");
        assert!(legacy.nullable);
        assert_eq!(legacy.default, None);
        assert!(col(&schema, "posts", "id").primary_key);
        assert_eq!(col_names(&schema, "posts"), ["id", "title", "body", "legacy", "obsolete", "views"]);
    }

    /// Every `Table` method that changes the schema folds as the verb it
    /// delegates to; `*names` methods apply once per name.
    #[test]
    fn change_table_folds_each_table_method_as_its_verb() {
        let schema = fold(&[
            CREATE_POSTS,
            r#"
            class ReworkPosts < ActiveRecord::Migration[8.1]
              def change
                change_table :posts, bulk: true do |t|
                  t.string :slug, :subtitle, null: false, default: "", index: { unique: true }
                  t.bigint :author_id, null: true
                  t.column :score, :decimal, index: true
                  t.remove :legacy, :obsolete
                  t.rename :body, :content
                  t.change_default :views, from: nil, to: 0
                  t.change_null :score, false
                  t.references :editor
                  t.belongs_to :reviewer
                  t.timestamps null: true
                  t.index :views, name: "by_views"
                  t.rename_index "by_views", "posts_by_views"
                  t.check_constraint "views >= 0", name: "views_non_negative"
                  t.remove_check_constraint name: "views_non_negative"
                  t.column_exists?(:views)
                end
              end
            end
            "#,
        ]);
        assert_eq!(
            col_names(&schema, "posts"),
            [
                "id", "title", "content", "views", "slug", "subtitle", "author_id", "score",
                "editor_id", "reviewer_id", "created_at", "updated_at",
            ]
        );
        assert!(!col(&schema, "posts", "slug").nullable && !col(&schema, "posts", "subtitle").nullable);
        assert_eq!(col(&schema, "posts", "slug").default.as_deref(), Some(""));
        assert!(col(&schema, "posts", "author_id").nullable);
        assert_eq!(col(&schema, "posts", "author_id").col_type, ColumnType::BigInt);
        let score = col(&schema, "posts", "score");
        assert!(matches!(score.col_type, ColumnType::Decimal { .. }));
        assert!(!score.nullable, "change_null :score, false");
        assert_eq!(col(&schema, "posts", "views").default.as_deref(), Some("0"));
        // `t.references :editor` delegates to add_reference: an `editor_id`
        // column with its index, as Rails creates it
        assert!(matches!(col(&schema, "posts", "editor_id").col_type, ColumnType::Reference { .. }));
        assert!(matches!(col(&schema, "posts", "reviewer_id").col_type, ColumnType::Reference { .. }));
        assert!(col(&schema, "posts", "created_at").nullable, "timestamps null: true");
        let indexes: Vec<(&str, Vec<&str>, bool)> = schema.tables[&Symbol::from("posts")]
            .indexes
            .iter()
            .map(|i| (i.name.as_str(), i.columns.iter().map(|c| c.as_str()).collect(), i.unique))
            .collect();
        assert_eq!(
            indexes,
            [
                ("index_posts_on_slug", vec!["slug"], true),
                ("index_posts_on_subtitle", vec!["subtitle"], true),
                ("index_posts_on_score", vec!["score"], false),
                ("index_posts_on_editor_id", vec!["editor_id"], false),
                ("index_posts_on_reviewer_id", vec!["reviewer_id"], false),
                ("posts_by_views", vec!["views"], false),
            ]
        );
    }

    #[test]
    fn change_table_removes_references_timestamps_and_indexes() {
        let schema = fold(&[
            CREATE_POSTS,
            r#"
            class Grow < ActiveRecord::Migration[8.1]
              def change
                change_table :posts do |t|
                  t.references :editor
                  t.timestamps
                  t.index :title
                  t.index :views, name: "by_views"
                  t.index [:title, :views]
                end
              end
            end
            "#,
            r#"
            class Shrink < ActiveRecord::Migration[8.1]
              def change
                change_table :posts do |t|
                  t.remove_references :editor
                  t.remove_timestamps
                  t.remove_index :title
                  t.remove_index name: "by_views"
                  t.remove_index column: [:title, :views]
                end
              end
            end
            "#,
        ]);
        assert_eq!(col_names(&schema, "posts"), ["id", "title", "body", "legacy", "obsolete", "views"]);
        assert!(schema.tables[&Symbol::from("posts")].indexes.is_empty());
    }

    /// Removing a column removes the indexes over it, top-level and in a
    /// `change_table`, so the schema SQL never indexes a missing column.
    #[test]
    fn removing_a_column_removes_its_indexes() {
        let index_names = |schema: &Schema| -> Vec<String> {
            schema.tables[&Symbol::from("posts")].indexes.iter().map(|i| i.name.as_str().to_string()).collect()
        };
        let indexed = r#"
            class Index < ActiveRecord::Migration[8.1]
              def change
                add_timestamps :posts
                add_index :posts, :legacy, name: "by_legacy"
                add_index :posts, [:obsolete, :views], name: "by_obsolete_views"
                add_index :posts, :created_at, name: "by_created"
                add_index :posts, :views, name: "by_views"
              end
            end
        "#;
        let schema = fold(&[
            CREATE_POSTS,
            indexed,
            "class A < ActiveRecord::Migration[8.1]\n  def change\n    remove_column :posts, :legacy\n    change_table :posts do |t|\n      t.remove :obsolete\n      t.remove_timestamps\n    end\n  end\nend\n",
        ]);
        assert_eq!(index_names(&schema), ["by_views"]);
    }

    /// A reference is Rails' `author_id` column, so removing that column,
    /// top-level or in a `change_table`, removes it.
    #[test]
    fn removing_a_references_id_column_removes_the_reference() {
        let schema = fold(&[
            CREATE_POSTS,
            "class A < ActiveRecord::Migration[8.1]\n  def change\n    add_reference :posts, :author\n    change_table :posts do |t|\n      t.references :editor\n    end\n  end\nend\n",
            "class B < ActiveRecord::Migration[8.1]\n  def change\n    remove_column :posts, :author_id\n    change_table :posts do |t|\n      t.remove :editor_id\n    end\n  end\nend\n",
        ]);
        assert_eq!(col_names(&schema, "posts"), ["id", "title", "body", "legacy", "obsolete", "views"]);
    }

    /// A `t` the walk would not reach as a call's receiver (under a
    /// conditional or a `case`, or handed to a helper) is a gap, not a
    /// silently skipped column.
    #[test]
    fn change_table_refuses_t_outside_a_plain_call() {
        for body in [
            "t.string :slug if ENV[\"SLUG\"]",
            "if ENV[\"SLUG\"]\n  t.string :slug\nend",
            "unless ENV[\"SLUG\"]\n  t.remove :legacy\nend",
            "case ENV[\"KIND\"]\nwhen \"a\" then t.string :slug\nend",
            "t.remove :legacy if t.column_exists?(:legacy)",
            "add_slug(t)",
        ] {
            let mut schema = fold(&[CREATE_POSTS]);
            let source = format!("class A < ActiveRecord::Migration[8.1]\n  def change\n    change_table :posts do |t|\n{body}\n    end\n  end\nend\n");
            let message = ingest_migration(source.as_bytes(), "2_change.rb", &mut schema).expect_err(body).to_string();
            assert!(message.contains("migration `change_table` block reads `t` outside"), "{body}: {message}");
            assert_eq!(col_names(&schema, "posts"), ["id", "title", "body", "legacy", "obsolete", "views"], "{body}");
        }
        // Plain calls are still reached.
        let schema = fold(&[
            CREATE_POSTS,
            "class A < ActiveRecord::Migration[8.1]\n  def change\n    change_table :posts do |t|\n      t.string :slug\n      t.remove :legacy, :obsolete\n    end\n  end\nend\n",
        ]);
        assert_eq!(col_names(&schema, "posts"), ["id", "title", "body", "views", "slug"]);
    }

    /// Top-level `add_timestamps` honors `null:`, and `rename_index` and
    /// `remove_timestamps` fold rather than being skipped.
    #[test]
    fn top_level_timestamp_and_index_verbs_fold() {
        let schema = fold(&[
            CREATE_POSTS,
            r#"
            class Stamps < ActiveRecord::Migration[8.1]
              def change
                add_timestamps :posts, null: true
                add_index :posts, :views, name: "by_views"
                rename_index :posts, "by_views", "posts_by_views"
              end
            end
            "#,
        ]);
        assert!(col(&schema, "posts", "created_at").nullable);
        assert_eq!(schema.tables[&Symbol::from("posts")].indexes[0].name.as_str(), "posts_by_views");
        let schema = fold(&[
            CREATE_POSTS,
            "class A < ActiveRecord::Migration[8.1]\n  def change\n    add_timestamps :posts\n    remove_timestamps :posts\n  end\nend\n",
        ]);
        assert_eq!(col_names(&schema, "posts"), ["id", "title", "body", "legacy", "obsolete", "views"]);
    }

    /// A `change_table` that adds `id` takes away the evidence for a
    /// plain `id: false` table, as `add_column :t, :id` does.
    #[test]
    fn change_table_key_columns_cancel_known_keyless() {
        let keyless = "class A < ActiveRecord::Migration[8.1]\n  def change\n    create_table :tags, id: false do |t|\n      t.string :name\n    end\n  end\nend\n";
        assert!(fold(&[keyless]).tables[&Symbol::from("tags")].known_keyless);
        let schema = fold(&[
            keyless,
            "class B < ActiveRecord::Migration[8.1]\n  def change\n    change_table :tags do |t|\n      t.bigint :id\n    end\n  end\nend\n",
        ]);
        assert!(!schema.tables[&Symbol::from("tags")].known_keyless);
    }

    /// What `change_table` cannot apply is a gap, as for the top-level
    /// verbs: a name that is not a literal, or a type with no mapping.
    #[test]
    fn change_table_reports_what_it_cannot_apply() {
        let attempt = |body: &str| {
            let mut schema = fold(&[CREATE_POSTS]);
            let source = format!(
                "class Change < ActiveRecord::Migration[8.1]\n  def change\n{body}\n  end\nend\n"
            );
            ingest_migration(source.as_bytes(), "2_change.rb", &mut schema).map(|()| schema)
        };
        let message = |body: &str| attempt(body).expect_err(body).to_string();
        assert!(message("change_table(table_name) { |t| t.remove :legacy }").contains("`change_table` argument 1 is not a literal name"));
        assert!(message("change_table :posts do |t|\n  %i[legacy obsolete].each { |c| t.change c, :text }\nend")
            .contains("`change_column` argument 2 is not a literal name"));
        assert!(message("change_table :posts do |t|\n  t.string name\nend").contains("`t.string` argument 1 is not a literal name"));
        assert!(message("change_table :posts do |t|\n  t.tsvector :settings\nend").contains("unsupported type `tsvector`"));
        assert!(message("change_table :posts do |t|\n  t.hstore :settings, array: true\nend").contains("unsupported type `hstore`"));
        assert!(message("change_table :posts do |t|\n  t.hstore :settings, default: { a: { b: 1 } }\nend").contains("default for posts.settings: an hstore holds Strings"));
        assert!(message("add_column :posts, :settings, :hstore\nchange_column_default :posts, :settings, [1]").contains("default for posts.settings: an hstore holds Strings"));
        let schema = attempt("add_column :posts, :settings, :hstore\nchange_column_default :posts, :settings, from: nil, to: { a: 1, \"b\" => nil }").expect("a Hash default");
        let settings = schema.tables[&Symbol::from("posts")].columns.iter().find(|c| c.name.as_str() == "settings").unwrap();
        assert_eq!(settings.default.as_deref(), Some("\"a\"=>\"1\", \"b\"=>NULL"));
        for unread in ["{ \"dim\" => Lamp::DIM }", "{ a: [Lamp::DIM] }", "[Lamp::DIM]"] {
            assert!(message(&format!("add_column :posts, :settings, :hstore, default: {unread}")).contains("default for posts.settings: an hstore's default is read only"), "{unread}");
            assert!(message(&format!("add_column :posts, :settings, :hstore\nchange_column_default :posts, :settings, from: nil, to: {unread}")).contains("default for posts.settings: an hstore's default is read only"), "{unread}");
        }
        for text in ["a=>1", "\\\"a\\\"=>\\\"1\\\",\\\"b\\\"=>\\\"2\\\""] {
            assert!(message(&format!("add_column :posts, :settings, :hstore, default: \"{text}\"")).contains("is not hstore text as PostgreSQL prints it"), "{text}");
            assert!(message(&format!("add_column :posts, :settings, :hstore\nchange_column_default :posts, :settings, \"{text}\"")).contains("is not hstore text as PostgreSQL prints it"), "{text}");
        }
        for (given, kept) in [("nil", None), ("\"\"", Some("")), ("'\"a\"=>\"1\"'", Some("\"a\"=>\"1\""))] {
            let schema = attempt(&format!("add_column :posts, :settings, :hstore, default: {given}")).expect(given);
            let settings = schema.tables[&Symbol::from("posts")].columns.iter().find(|c| c.name.as_str() == "settings").unwrap();
            assert_eq!(settings.default.as_deref(), kept, "{given}");
        }
        // As native Rails 8.1 writes each: a Float's `to_s`, a nil key as "NULL", an SQL literal as its text.
        let text = |sql: &str| format!("-> {{ {sql:?} }}");
        for (given, kept) in [
            ("{ \"z\" => \"1\", \"a\" => \"2\" }".to_string(), Some(r#""z"=>"1", "a"=>"2""#)),
            ("{ z: 1, a: 2, z: 3 }".to_string(), Some(r#""z"=>"3", "a"=>"2""#)),
            ("{ a: 1.0, b: 1e20, c: 1.0e-7, d: 1e15, e: 1125899906842624.2, f: 600000000000000.25, 2.0 => :x, nil => true }".to_string(),
                Some(r#""a"=>"1.0", "b"=>"1.0e+20", "c"=>"1.0e-07", "d"=>"1.0e+15", "e"=>"1125899906842624.2", "f"=>"600000000000000.2", "2.0"=>"x", "NULL"=>"true""#)),
            (text("''"), Some("")),
            (text("''::hstore"), Some("")),
            (text(r#"'"a"=>"it''s"'"#), Some(r#""a"=>"it's""#)),
            (text(r#"('"a"=>NULL'::public.hstore)"#), Some(r#""a"=>NULL"#)),
        ] {
            for body in [format!("add_column :posts, :settings, :hstore, default: {given}"), format!("add_column :posts, :settings, :hstore\nchange_column_default :posts, :settings, {given}")] {
                let schema = attempt(&body).expect(&body);
                let settings = schema.tables[&Symbol::from("posts")].columns.iter().find(|c| c.name.as_str() == "settings").unwrap();
                assert_eq!((settings.default.as_deref(), &settings.default_expression), (kept, &None), "{body}");
            }
        }
        for (given, why) in [
            (text("'a=>1'"), "is not hstore text"),
            (text("'a=>1'::hstore"), "is not hstore text"),
            (text("hstore('a','1')"), "SQL defaults require"),
            ("{ a: 1, \"a\" => 2 }".to_string(), "each under its own key"),
        ] {
            for body in [format!("add_column :posts, :settings, :hstore, default: {given}"), format!("add_column :posts, :settings, :hstore\nchange_column_default :posts, :settings, from: nil, to: {given}")] {
                assert!(message(&body).contains(why), "{body}: {}", message(&body));
            }
        }
        assert!(message("change_table(:posts, &block)").contains("has no literal block"));
        let schema = attempt("change_table :posts do |t|\n  say \"nothing to see\"\nend").expect("no table call");
        assert_eq!(col_names(&schema, "posts"), ["id", "title", "body", "legacy", "obsolete", "views"]);
    }

    /// Survey records an hstore default it cannot carry once, and keeps the column without it.
    #[test]
    fn survey_keeps_an_hstore_column_whose_default_it_cannot_carry() {
        super::super::survey::activate();
        let source = b"ActiveRecord::Schema[8.1].define(version: 1) do\n  create_table \"lamps\" do |t|\n    t.hstore \"nested\", default: { a: { b: 1 } }\n    t.hstore \"computed\", default: { a: Lamp::DIM }\n    t.hstore \"plain\", default: { a: 1 }\n  end\nend\n";
        let schema = ingest_schema(source, "db/schema.rb");
        let gaps: Vec<String> = super::super::survey::drain().iter().map(|gap| gap.to_string()).collect();
        let schema = schema.expect("survey goes on");
        let defaults: Vec<(&str, Option<&str>)> =
            schema.tables[&Symbol::from("lamps")].columns.iter().map(|c| (c.name.as_str(), c.default.as_deref())).collect();
        assert_eq!(defaults, [("id", None), ("nested", None), ("computed", None), ("plain", Some("\"a\"=>\"1\""))]);
        assert_eq!(gaps.len(), 2, "{gaps:#?}");
        assert!(gaps[0].contains("default for lamps.nested") && gaps[1].contains("default for lamps.computed"), "{gaps:#?}");
    }

    /// The tail of a charset migration: the columns change through
    /// `change_table`, then raw SQL moves the table's own default.
    /// Table options change nothing the fold models, in any spelling.
    #[test]
    fn execute_of_table_charset_and_collation_changes_folds() {
        let schema = fold(&[
            CREATE_POSTS,
            r#"
            class PostsToBinaryCollation < ActiveRecord::Migration[8.1]
              def up
                change_table(:posts, bulk: true) do |t|
                  t.change(:title, :string, limit: 64, null: false, collation: "utf8mb4_bin")
                end
                execute("ALTER TABLE posts COLLATE=utf8mb4_bin")
                execute "alter table `posts` default charset = utf8mb4, collate 'utf8mb4_bin';", "posts collation"
                execute <<~SQL
                  -- the table default, then every string column
                  ALTER TABLE app.posts DEFAULT CHARACTER SET utf8mb4 DEFAULT COLLATE = utf8mb4_bin;
                  ALTER TABLE "posts" /* the default */ CHARSET utf8mb4;
                SQL
                execute <<-SQL
                  ALTER TABLE never_created COLLATE utf8mb4_bin
                SQL
              end
            end
            "#,
        ]);
        assert_eq!(col_names(&schema, "posts"), ["id", "title", "body", "legacy", "obsolete", "views"]);
        let title = col(&schema, "posts", "title");
        assert_eq!(title.col_type, ColumnType::String { limit: Some(64) });
        assert!(!title.nullable);
        assert_eq!(col(&schema, "posts", "body").col_type, ColumnType::Text);
        assert!(!schema.tables.contains_key(&Symbol::from("never_created")));
    }

    /// `remove_foreign_key`, top-level or `t.remove_foreign_key`, drops
    /// the key it matches, so derived schema SQL does not keep a
    /// constraint the migrations dropped. A key named by `name:` is a gap.
    #[test]
    fn remove_foreign_key_drops_the_matching_key() {
        let keys = |schema: &Schema| -> Vec<(String, String)> {
            schema.tables[&Symbol::from("posts")]
                .foreign_keys
                .iter()
                .map(|fk| (fk.from_columns[0].as_str().to_string(), fk.to_table.0.as_str().to_string()))
                .collect()
        };
        let create = r#"
            class CreateAuthors < ActiveRecord::Migration[8.1]
              def change
                create_table :authors do |t|
                  t.string :name
                end
                create_table :posts do |t|
                  t.integer :author_id
                  t.integer :editor_id
                end
                change_table :posts do |t|
                  t.foreign_key :authors
                end
                add_foreign_key :posts, :authors, column: :editor_id
              end
            end
        "#;
        let mut schema = fold(&[create]);
        assert_eq!(
            keys(&schema),
            [("author_id".into(), "authors".into()), ("editor_id".into(), "authors".into())]
        );
        let change = |body: &str| format!("class Drop < ActiveRecord::Migration[8.1]\n  def change\n{body}\n  end\nend\n");
        ingest_migration(change("change_table :posts do |t|\n  t.remove_foreign_key column: :editor_id\nend").as_bytes(), "2_drop.rb", &mut schema)
            .expect("t.remove_foreign_key");
        assert_eq!(keys(&schema), [("author_id".to_string(), "authors".to_string())]);
        ingest_migration(change("remove_foreign_key :posts, :authors").as_bytes(), "3_drop.rb", &mut schema)
            .expect("remove_foreign_key");
        assert!(keys(&schema).is_empty(), "{:?}", keys(&schema));

        // The default column wins even when its key was recorded later.
        let mut schema = fold(&[&create.replace(
            "change_table :posts do |t|\n                  t.foreign_key :authors\n                end\n                add_foreign_key :posts, :authors, column: :editor_id",
            "add_foreign_key :posts, :authors, column: :editor_id\n                change_table :posts do |t|\n                  t.foreign_key :authors\n                end",
        )]);
        assert_eq!(
            keys(&schema),
            [("editor_id".into(), "authors".into()), ("author_id".into(), "authors".into())]
        );
        ingest_migration(change("remove_foreign_key :posts, :authors").as_bytes(), "2_drop.rb", &mut schema)
            .expect("remove_foreign_key");
        assert_eq!(keys(&schema), [("editor_id".to_string(), "authors".to_string())]);

        let mut schema = fold(&[create]);
        for body in ["remove_foreign_key :posts, name: :fk_rails_1", "remove_foreign_key :posts"] {
            let message = ingest_migration(change(body).as_bytes(), "2_drop.rb", &mut schema).expect_err(body).to_string();
            assert!(message.contains("migration `remove_foreign_key`"), "{message}");
        }
        assert_eq!(keys(&schema).len(), 2);
    }

    /// Any other SQL stays a gap naming the verb and the statement, so
    /// a column added, dropped or redefined in raw SQL is never missed.
    #[test]
    fn execute_reports_sql_it_cannot_prove_changes_nothing() {
        let message = |body: &str| {
            let mut schema = fold(&[CREATE_POSTS]);
            let source = format!("class Raw < ActiveRecord::Migration[8.1]\n  def up\n{body}\n  end\nend\n");
            let message = ingest_migration(source.as_bytes(), "2_raw.rb", &mut schema).expect_err(body).to_string();
            assert!(message.contains("migration verb `execute`"), "names the verb: {message}");
            assert!(message.contains("rails db:migrate"), "points at the fix: {message}");
            message
        };
        for body in [
            r#"execute "ALTER TABLE posts ADD COLUMN slug varchar(255)""#,
            r#"execute "ALTER TABLE posts MODIFY title varchar(64) COLLATE utf8mb4_bin""#,
            r#"execute "ALTER TABLE posts DROP PRIMARY KEY, ADD PRIMARY KEY (title)""#,
            r#"execute "ALTER TABLE posts COLLATE=utf8mb4_bin, DROP COLUMN legacy""#,
            r#"execute "ALTER TABLE posts COLLATE=utf8mb4_bin; DROP TABLE posts""#,
            r#"execute "ALTER TABLE posts /*!50100 DROP COLUMN legacy */ COLLATE=utf8mb4_bin""#,
            r#"execute "ALTER TABLE posts /*M! DROP COLUMN legacy, */ COLLATE=utf8mb4_bin""#,
            r#"execute "ALTER TABLE posts /*M!100500 DROP COLUMN legacy, */ COLLATE=utf8mb4_bin""#,
            r#"execute "ALTER TABLE posts COLLATE=""#,
            r#"execute "ALTER TABLE posts COLLATE=utf8mb4_bin,""#,
            r#"execute "ALTER TABLE posts CONVERT TO CHARACTER SET utf8mb4 COLLATE utf8mb4_bin""#,
            r#"execute "ALTER TABLE posts""#,
            r#"execute "UPDATE posts SET views = 0""#,
        ] {
            assert!(message(body).contains("runs `"), "quotes the SQL: {body}");
        }
        assert!(message("execute \"ALTER TABLE posts ADD COLUMN slug varchar(255)\"")
            .contains("runs `ALTER TABLE posts ADD COLUMN slug varchar(255)`"));
        for body in [
            r#"execute "ALTER TABLE #{table} COLLATE=utf8mb4_bin""#,
            "execute sql",
            "execute <<~SQL.squish\n  ALTER TABLE posts COLLATE=utf8mb4_bin\nSQL",
            "execute",
        ] {
            assert!(message(body).contains("is not given a literal SQL string"), "{body}");
        }
    }


    #[test]
    fn create_table_with_symbols_and_timestamps() {
        let schema = fold(&[r#"
            class CreateClips < ActiveRecord::Migration[8.1]
              def change
                create_table :clips do |t|
                  t.string :name
                  t.text :transcript
                  t.float :duration

                  t.timestamps
                end
              end
            end
        "#]);
        assert_eq!(
            col_names(&schema, "clips"),
            ["id", "name", "transcript", "duration", "created_at", "updated_at"]
        );
        let clips = &schema.tables[&Symbol::from("clips")];
        assert!(matches!(clips.columns[3].col_type, ColumnType::Float));
        assert!(!clips.columns[4].nullable, "timestamps are null: false");
    }

    #[test]
    fn a_non_literal_column_name_is_a_gap_not_a_skip() {
        let mut schema = fold(&[r#"
            class CreateIdx < ActiveRecord::Migration[8.1]
              def change
                create_table :idx do |t|
                  t.string :col_1
                end
              end
            end
        "#]);
        let err = ingest_migration(
            br#"
            class DropSlots < ActiveRecord::Migration[8.1]
              def up
                (1..1).each { |n| remove_column(:idx, :"col_#{n}") }
              end
            end
        "#,
            "drop.rb",
            &mut schema,
        )
        .expect_err("a non-literal name cannot apply");
        assert!(err.to_string().contains("`remove_column` argument 2 is not a literal"), "{err}");
    }

    #[test]
    fn generic_column_with_a_native_type() {
        // `t.column(:island, :smallint, …)`.
        let schema = fold(&[r#"
            class CreateCounts < ActiveRecord::Migration[8.1]
              def change
                create_table :counts do |t|
                  t.column(:island, :smallint, null: false)
                  t.column "label", "string"
                end
              end
            end
        "#]);
        assert_eq!(col_names(&schema, "counts"), ["id", "island", "label"]);
        let counts = &schema.tables[&Symbol::from("counts")];
        assert!(matches!(counts.columns[1].col_type, ColumnType::Integer));
        assert!(!counts.columns[1].nullable);
        assert!(matches!(counts.columns[2].col_type, ColumnType::String { .. }));
    }

    #[test]
    fn incremental_verbs_fold_in_order() {
        let schema = fold(&[
            r#"
            class CreatePosts < ActiveRecord::Migration[8.0]
              def change
                create_table :posts do |t|
                  t.string :titel
                end
              end
            end
            "#,
            r#"
            class FixPosts < ActiveRecord::Migration[8.0]
              def change
                rename_column :posts, :titel, :title
                add_column :posts, :body, :text
                add_column :posts, :draft, :boolean, default: "true", null: false
                add_reference :posts, :author
              end
            end
            "#,
            r#"
            class TrimPosts < ActiveRecord::Migration[8.0]
              def change
                remove_column :posts, :draft
              end
            end
            "#,
        ]);
        // `add_reference :posts, :author` is an `author_id` column with an
        // index, as Rails creates it
        assert_eq!(col_names(&schema, "posts"), ["id", "title", "body", "author_id"]);
        let posts = &schema.tables[&Symbol::from("posts")];
        assert!(matches!(posts.columns[3].col_type, ColumnType::Reference { .. }));
        assert_eq!(posts.indexes[0].name.as_str(), "index_posts_on_author_id");
    }

    #[test]
    fn references_in_create_table_are_id_columns_with_index_and_foreign_key() {
        let schema = fold(&[r#"
            class CreateComments < ActiveRecord::Migration[8.0]
              def change
                create_table :comments do |t|
                  t.references :article, null: false, foreign_key: true
                  t.references :commentable, polymorphic: true
                  t.belongs_to :editor, index: false, foreign_key: { to_table: :users }
                end
              end
            end
            "#]);
        assert_eq!(
            col_names(&schema, "comments"),
            ["id", "article_id", "commentable_id", "commentable_type", "editor_id"]
        );
        let comments = &schema.tables[&Symbol::from("comments")];
        assert!(!comments.columns[1].nullable);
        let indexes: Vec<(&str, Vec<&str>)> = comments
            .indexes
            .iter()
            .map(|i| (i.name.as_str(), i.columns.iter().map(|c| c.as_str()).collect()))
            .collect();
        assert_eq!(
            indexes,
            [
                ("index_comments_on_article_id", vec!["article_id"]),
                ("index_comments_on_commentable", vec!["commentable_type", "commentable_id"]),
            ]
        );
        let fks: Vec<(&str, &str)> =
            comments.foreign_keys.iter().map(|f| (f.from_columns[0].as_str(), f.to_table.0.as_str())).collect();
        assert_eq!(fks, [("article_id", "articles"), ("editor_id", "users")]);
    }

    #[test]
    fn references_in_change_table_are_id_columns_with_index_and_foreign_key() {
        let schema = fold(&[
            r#"
            class CreateComments < ActiveRecord::Migration[8.0]
              def change
                create_table :comments do |t|
                  t.text :body
                end
              end
            end
            "#,
            r#"
            class LinkComments < ActiveRecord::Migration[8.0]
              def change
                change_table :comments do |t|
                  t.references :article, null: false, foreign_key: true
                  t.references :commentable, polymorphic: true
                  t.belongs_to :editor, index: { unique: true }, foreign_key: { to_table: :users }
                end
              end
            end
            "#,
        ]);
        assert_eq!(
            col_names(&schema, "comments"),
            ["id", "body", "article_id", "commentable_id", "commentable_type", "editor_id"]
        );
        let comments = &schema.tables[&Symbol::from("comments")];
        assert!(!comments.columns[2].nullable);
        assert!(matches!(comments.columns[2].col_type, ColumnType::Reference { .. }));
        let indexes: Vec<(&str, Vec<&str>, bool)> = comments
            .indexes
            .iter()
            .map(|i| (i.name.as_str(), i.columns.iter().map(|c| c.as_str()).collect(), i.unique))
            .collect();
        assert_eq!(
            indexes,
            [
                ("index_comments_on_article_id", vec!["article_id"], false),
                ("index_comments_on_commentable", vec!["commentable_type", "commentable_id"], false),
                ("index_comments_on_editor_id", vec!["editor_id"], true),
            ]
        );
        let fks: Vec<(&str, &str)> =
            comments.foreign_keys.iter().map(|f| (f.from_columns[0].as_str(), f.to_table.0.as_str())).collect();
        assert_eq!(fks, [("article_id", "articles"), ("editor_id", "users")]);

        // `t.remove_references` takes back what `t.references` added: the
        // columns (both of a polymorphic one), their indexes and keys
        let schema = fold(&[
            r#"
            class CreateComments < ActiveRecord::Migration[8.0]
              def change
                create_table :comments do |t|
                  t.text :body
                  t.references :article, foreign_key: true
                  t.references :commentable, polymorphic: true
                end
              end
            end
            "#,
            r#"
            class UnlinkComments < ActiveRecord::Migration[8.0]
              def change
                change_table :comments do |t|
                  t.remove_references :article
                  t.remove_references :commentable, polymorphic: true
                end
              end
            end
            "#,
        ]);
        assert_eq!(col_names(&schema, "comments"), ["id", "body"]);
        let comments = &schema.tables[&Symbol::from("comments")];
        assert!(comments.indexes.is_empty());
        assert!(comments.foreign_keys.is_empty());
    }

    #[test]
    fn references_with_several_names_in_create_table_make_each() {
        let schema = fold(&[r#"
            class CreatePosts < ActiveRecord::Migration[8.0]
              def change
                create_table :posts do |t|
                  t.references :author, :editor, null: false, foreign_key: { to_table: :users }
                end
              end
            end
            "#]);
        assert_eq!(col_names(&schema, "posts"), ["id", "author_id", "editor_id"]);
        let posts = &schema.tables[&Symbol::from("posts")];
        assert!(posts.columns[1..].iter().all(|c| !c.nullable));
        let names: Vec<&str> = posts.indexes.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, ["index_posts_on_author_id", "index_posts_on_editor_id"]);
        let fks: Vec<&str> = posts.foreign_keys.iter().map(|f| f.from_columns[0].as_str()).collect();
        assert_eq!(fks, ["author_id", "editor_id"]);
    }

    #[test]
    fn reference_options_shape_the_columns_as_rails_does() {
        let schema = fold(&[r#"
            class CreateEvents < ActiveRecord::Migration[8.0]
              def change
                create_table :content_management_publication_events do |t|
                  t.references :subject, polymorphic: { null: false, default: "Post" }
                  t.references :primary_publication_author, index: { unique: true }
                  t.references :primary_publication_editor, index: { unique: true }
                end
              end
            end
            "#]);
        let table = &schema.tables[&Symbol::from("content_management_publication_events")];
        let subject_type = col(&schema, "content_management_publication_events", "subject_type");
        assert!(!subject_type.nullable);
        assert!(subject_type.default.is_some());
        // Rails 8.1's generated name over 62 bytes: the short `idx_on_` form and a SHA-256 suffix, distinct for both.
        let names: Vec<&str> = table.indexes.iter().map(|i| i.name.as_str()).collect();
        assert!(names.contains(&"idx_on_primary_publication_author_id_cb2bf9cf32"), "{names:?}");
        assert!(names.contains(&"idx_on_primary_publication_editor_id_2e1dce0499"), "{names:?}");
    }

    #[test]
    fn add_reference_if_not_exists_keeps_the_column_there() {
        let schema = fold(&[
            r#"
            class CreatePosts < ActiveRecord::Migration[8.0]
              def change
                create_table :posts do |t|
                  t.integer :author_id, null: false, default: 1
                  t.index :author_id, unique: true
                end
              end
            end
            "#,
            r#"
            class AddAuthorToPosts < ActiveRecord::Migration[8.0]
              def change
                add_reference :posts, :author, if_not_exists: true
              end
            end
            "#,
        ]);
        let author = col(&schema, "posts", "author_id");
        assert!(!author.nullable);
        assert!(author.default.is_some());
        let indexes = &schema.tables[&Symbol::from("posts")].indexes;
        assert_eq!(indexes.len(), 1, "{indexes:?}");
        assert!(indexes[0].unique, "the index already there keeps its uniqueness");
    }

    #[test]
    fn add_reference_keeps_an_ordinary_column_with_the_logical_name() {
        // Rails adds `author_id` beside a string `author`; neither the column
        // nor its index goes
        let schema = fold(&[
            r#"
            class CreatePosts < ActiveRecord::Migration[8.0]
              def change
                create_table :posts do |t|
                  t.string :author
                  t.index :author
                end
              end
            end
            "#,
            r#"
            class AddAuthorToPosts < ActiveRecord::Migration[8.0]
              def change
                add_reference :posts, :author
              end
            end
            "#,
        ]);
        assert_eq!(col_names(&schema, "posts"), ["id", "author", "author_id"]);
        let names: Vec<&str> =
            schema.tables[&Symbol::from("posts")].indexes.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, ["index_posts_on_author", "index_posts_on_author_id"]);
    }

    #[test]
    fn remove_polymorphic_reference_takes_the_type_columns_key_and_refuses_its_predicate() {
        let create = r#"
            class CreateEvents < ActiveRecord::Migration[8.0]
              def change
                create_table :kinds do |t|
                  t.string :name
                end
                create_table :events do |t|
                  t.references :subject, polymorphic: true, index: false
                end
                add_foreign_key :events, :kinds, column: :subject_type, primary_key: :name
              end
            end
            "#;
        let remove = r#"
            class RemoveSubject < ActiveRecord::Migration[8.0]
              def change
                remove_reference :events, :subject, polymorphic: true, index: false
              end
            end
            "#;
        let schema = fold(&[create, remove]);
        let events = &schema.tables[&Symbol::from("events")];
        assert_eq!(col_names(&schema, "events"), ["id"]);
        assert!(events.foreign_keys.is_empty());

        // An index whose `where:` names `subject_type` would be left naming a
        // column that is gone, so the fold refuses, as `remove_column` does
        let partial = r#"
            class IndexEvents < ActiveRecord::Migration[8.0]
              def change
                add_index :events, :id, name: "index_typed_events", where: "subject_type IS NOT NULL"
              end
            end
            "#;
        let mut schema = Schema::default();
        for (i, src) in [create, partial].iter().enumerate() {
            ingest_migration(src.as_bytes(), &format!("{i}_migration.rb"), &mut schema).expect("fold");
        }
        let err = ingest_migration(remove.as_bytes(), "2_remove.rb", &mut schema).unwrap_err();
        assert!(err.to_string().contains("index_typed_events"), "{err}");
    }

    #[test]
    fn rename_column_carries_its_indexes_and_foreign_keys() {
        let schema = fold(&[
            r#"
            class CreatePosts < ActiveRecord::Migration[8.0]
              def change
                create_table :posts do |t|
                  t.string :titel
                  t.references :writer, foreign_key: { to_table: :users }
                  t.index [:titel, :writer_id]
                end
              end
            end
            "#,
            r#"
            class Fix < ActiveRecord::Migration[8.0]
              def change
                rename_column :posts, :titel, :title
                rename_column :posts, :writer_id, :author_id
              end
            end
            "#,
        ]);
        let posts = &schema.tables[&Symbol::from("posts")];
        let columns: Vec<Vec<&str>> =
            posts.indexes.iter().map(|i| i.columns.iter().map(|c| c.as_str()).collect()).collect();
        assert_eq!(columns, [vec!["author_id"], vec!["title", "author_id"]]);
        assert_eq!(posts.foreign_keys[0].from_columns[0].as_str(), "author_id");
        // the generated names follow, as Rails' rename_column_indexes
        let names: Vec<&str> = posts.indexes.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, ["index_posts_on_author_id", "index_posts_on_title_and_author_id"]);
    }

    #[test]
    fn rename_column_retargets_the_keys_that_reference_it() {
        // `posts.author_id REFERENCES authors(id)`: renaming `authors.id`
        // rewrites the reference, as SQLite's RENAME COLUMN does
        let schema = fold(&[
            r#"
            class Create < ActiveRecord::Migration[8.0]
              def change
                create_table :authors do |t|
                  t.references :mentor, foreign_key: { to_table: :authors }
                end
                create_table :posts do |t|
                  t.references :author, foreign_key: true
                end
              end
            end
            "#,
            r#"
            class Rekey < ActiveRecord::Migration[8.0]
              def change
                rename_column :authors, :id, :author_key
              end
            end
            "#,
        ]);
        for table in ["posts", "authors"] {
            let fk = &schema.tables[&Symbol::from(table)].foreign_keys[0];
            assert_eq!(fk.to_table.0.as_str(), "authors");
            let to: Vec<&str> = fk.to_columns.iter().map(|c| c.as_str()).collect();
            assert_eq!(to, ["author_key"], "{table}");
        }
    }

    #[test]
    fn rename_table_renames_the_indexes_carrying_the_generated_name() {
        let schema = fold(&[
            r#"
            class CreatePosts < ActiveRecord::Migration[8.0]
              def change
                create_table :posts do |t|
                  t.string :title
                  t.string :slug
                  t.index :title
                  t.index :slug, name: "by_slug"
                end
              end
            end
            "#,
            r#"
            class Rename < ActiveRecord::Migration[8.0]
              def change
                rename_table :posts, :articles
              end
            end
            "#,
        ]);
        let articles = &schema.tables[&Symbol::from("articles")];
        let names: Vec<&str> = articles.indexes.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, ["index_articles_on_title", "by_slug"]);
    }

    #[test]
    fn drop_and_rename_table() {
        let schema = fold(&[
            r#"
            class A < ActiveRecord::Migration[8.0]
              def change
                create_table :tmp do |t|
                  t.string :x
                end
                create_table :olds do |t|
                  t.string :y
                end
              end
            end
            "#,
            r#"
            class B < ActiveRecord::Migration[8.0]
              def change
                drop_table :tmp
                rename_table :olds, :news
              end
            end
            "#,
        ]);
        assert!(!schema.tables.contains_key(&Symbol::from("tmp")));
        assert!(!schema.tables.contains_key(&Symbol::from("olds")));
        assert_eq!(col_names(&schema, "news"), ["id", "y"]);
    }

    #[test]
    fn up_method_used_when_no_change_down_ignored() {
        let schema = fold(&[r#"
            class Legacy < ActiveRecord::Migration[6.0]
              def up
                create_table :things do |t|
                  t.string :name
                end
              end

              def down
                drop_table :things
              end
            end
        "#]);
        assert!(schema.tables.contains_key(&Symbol::from("things")));
    }

    #[test]
    fn unsupported_verb_errors_with_guidance() {
        let mut schema = Schema::default();
        let err = ingest_migration(
            b"class X < ActiveRecord::Migration[8.0]\n  def change\n    execute \"DROP TABLE foo\"\n  end\nend",
            "1_x.rb",
            &mut schema,
        )
        .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("execute"), "names the verb: {msg}");
        assert!(msg.contains("rails db:migrate"), "points at the fix: {msg}");
    }

    #[test]
    fn backfill_ruby_is_ignored() {
        // Receiver-bearing calls and unknown receiver-less helpers are
        // not schema-affecting; the fold must not trip on them.
        let schema = fold(&[r#"
            class Backfill < ActiveRecord::Migration[8.0]
              def change
                create_table :users do |t|
                  t.string :email
                end
                say "backfilling"
              end
            end
        "#]);
        assert_eq!(col_names(&schema, "users"), ["id", "email"]);
    }

    /// Index metadata from both table-block `t.index` and migration
    /// `add_index` calls survives the same schema fold.
    #[test]
    fn migration_index_options_keep_predicate_and_access_method() {
        let schema = fold(&[r#"
            class CreateTokens < ActiveRecord::Migration[8.1]
              def change
                create_table :tokens do |t|
                  t.bigint :user_id, null: false
                  t.datetime :revoked_at
                  t.jsonb :payload
                  t.index :user_id, unique: true, where: "revoked_at IS NULL", name: "live"
                end
                add_index :tokens, :revoked_at, where: "revoked_at IS NOT NULL"
                add_index :tokens, [:user_id, :revoked_at]
                add_index :tokens, :payload, using: :gin, name: "payload_gin"
              end
            end
        "#]);
        let indexes: Vec<(&str, bool, Option<&str>, Option<&str>)> = schema.tables[&Symbol::from("tokens")]
            .indexes
            .iter()
            .map(|i| (i.name.as_str(), i.unique, i.predicate.as_deref(), i.using.as_deref()))
            .collect();
        assert_eq!(
            indexes,
            [
                ("live", true, Some("revoked_at IS NULL"), None),
                ("index_tokens_on_revoked_at", false, Some("revoked_at IS NOT NULL"), None),
                ("index_tokens_on_user_id_and_revoked_at", false, None, None),
                ("payload_gin", false, None, Some("gin")),
            ]
        );
    }

    /// The fold has only a predicate's text, so it refuses to rename or
    /// remove a column the predicate names, rather than render a `WHERE`
    /// naming a column that is gone. A column it doesn't name is fine.
    #[test]
    fn a_column_a_predicate_names_is_not_renamed_or_removed() {
        let create = r#"
            class CreateTokens < ActiveRecord::Migration[8.1]
              def change
                create_table :tokens do |t|
                  t.bigint :user_id, null: false
                  t.datetime :revoked_at
                  t.string :label
                  t.index :user_id, unique: true, where: "\"revoked_at\" IS NULL", name: "live"
                end
              end
            end
        "#;
        for verb in ["rename_column :tokens, :revoked_at, :archived_at", "remove_column :tokens, :revoked_at"] {
            let mut schema = Schema::default();
            ingest_migration(create.as_bytes(), "1_create.rb", &mut schema).expect("create");
            let change = format!(
                "class Change < ActiveRecord::Migration[8.1]\n  def change\n    {verb}\n  end\nend\n"
            );
            let err = ingest_migration(change.as_bytes(), "2_change.rb", &mut schema).unwrap_err();
            let msg = err.to_string();
            assert!(msg.contains("tokens.revoked_at") && msg.contains("index `live`"), "{msg}");
            assert!(msg.contains("rails db:migrate"), "{msg}");
        }
        let schema = fold(&[
            create,
            "class Change < ActiveRecord::Migration[8.1]\n  def change\n    rename_column :tokens, :label, :title\n  end\nend\n",
        ]);
        assert_eq!(col_names(&schema, "tokens"), ["id", "user_id", "revoked_at", "title"]);

        // A quoted name is one identifier, spaces and `""` included; a
        // string literal's words are not names.
        assert!(predicate_names("(\"revoked at\" IS NULL)", "revoked at"));
        assert!(predicate_names("(\"say \"\"hi\"\"\" <> '')", "say \"hi\""));
        assert!(!predicate_names("(\"revoked at\" IS NULL)", "revoked"));
        assert!(!predicate_names("(state = 'revoked_at')", "revoked_at"));
        assert!(predicate_names("(REVOKED_AT IS NULL)", "revoked_at"));
    }

    /// An integer's `limit:` is its size in bytes: 5 to 8 is a `bigint`,
    /// in `t.integer`, `add_column` and `change_column` alike, and 4 or
    /// no limit stays `integer`.
    #[test]
    fn an_eight_byte_integer_is_a_bigint() {
        let schema = fold(&[
            r#"
            class CreateEntries < ActiveRecord::Migration[8.1]
              def change
                create_table :entries do |t|
                  t.integer :key_hash, limit: 8, null: false
                  t.integer :five, limit: 5
                  t.integer :seven, limit: 7
                  t.integer :byte_size, limit: 4, null: false
                  t.integer :position
                end
                add_column :entries, :channel_hash, :integer, limit: 8
                add_column :entries, :widened, :integer
                add_column :entries, :narrowed, :integer, limit: 8
              end
            end
            "#,
            r#"
            class ResizeEntries < ActiveRecord::Migration[8.1]
              def change
                change_column :entries, :widened, :integer, limit: 8
                change_column :entries, :narrowed, :integer, limit: 4
              end
            end
            "#,
        ]);
        let mut types: Vec<(&str, &ColumnType)> = schema.tables[&Symbol::from("entries")]
            .columns
            .iter()
            .map(|c| (c.name.as_str(), &c.col_type))
            .collect();
        types.sort_by_key(|(name, _)| *name);
        assert_eq!(
            types,
            [
                ("byte_size", &ColumnType::Integer),
                ("channel_hash", &ColumnType::BigInt),
                ("five", &ColumnType::BigInt),
                ("id", &ColumnType::BigInt),
                ("key_hash", &ColumnType::BigInt),
                ("narrowed", &ColumnType::Integer),
                ("position", &ColumnType::Integer),
                ("seven", &ColumnType::BigInt),
                ("widened", &ColumnType::BigInt),
            ]
        );
    }

    #[test]
    fn schema_rb_string_form_still_parses() {
        let schema = ingest_schema(
            br#"
            ActiveRecord::Schema[8.0].define(version: 1) do
              create_table "articles", force: :cascade do |t|
                t.string "title"
                t.datetime "created_at", null: false
              end
            end
            "#,
            "db/schema.rb",
        )
        .unwrap();
        assert_eq!(col_names(&schema, "articles"), ["id", "title", "created_at"]);
    }

    /// A migration whose SQL default survey mode dropped is not runnable: its steps would build a different schema.
    #[test]
    fn survey_marks_a_migration_it_dropped_part_of_not_renderable() {
        let source = "class CreateItems < ActiveRecord::Migration[8.1]\n  def change\n    create_table :record_items do |t|\n      t.string :token, default: -> { \"random()\" }, null: false\n    end\n  end\nend\n";
        crate::ingest::survey::activate();
        let mut fold = MigrationFold::default();
        let migration = record_migration(source.as_bytes(), "20261101000000_create_items.rb", &mut fold);
        let gaps = crate::ingest::survey::drain();
        assert!(!gaps.is_empty(), "the default is a recorded gap");
        assert!(migration.not_renderable.is_some(), "{:?}", migration.steps);
    }

    /// Strict ingest refuses a SQL default it cannot carry. Survey records
    /// that gap and keeps the column's name, type and nullability without
    /// the default, so the column's reader stays known.
    #[test]
    fn survey_keeps_a_column_whose_sql_default_is_refused() {
        let source = "ActiveRecord::Schema[8.1].define(version: 1) do\n  create_table :record_items do |t|\n    t.string :token, default: -> { \"random()\" }, null: false\n  end\nend\n";
        let strict = ingest_schema(source.as_bytes(), "db/schema.rb").expect_err("strict refuses").to_string();
        assert!(strict.contains("line 3: default for record_items.token"), "{strict}");
        crate::ingest::survey::activate();
        let schema = ingest_schema(source.as_bytes(), "db/schema.rb");
        let gaps: Vec<String> = crate::ingest::survey::drain().iter().map(|gap| gap.to_string()).collect();
        let schema = schema.expect("survey continues");
        assert_eq!(col_names(&schema, "record_items"), ["id", "token"]);
        let token = col(&schema, "record_items", "token");
        assert_eq!((&token.col_type, token.nullable), (&ColumnType::String { limit: None }, false));
        assert_eq!((token.default.as_deref(), token.default_expression.as_deref()), (None, None));
        assert_eq!(gaps, [strict]);
    }

    /// `now()` (lobsters' `story_texts.created_at`): a MySQL or PostgreSQL app's clock is CURRENT_TIMESTAMP, the one the
    /// emitted SQLite table applies; a SQLite app's DDL keeps the text as Rails' table does (an insert relying on it
    /// fails there, as in Rails); an app whose database is not known keeps the refusal.
    #[test]
    fn a_now_default_follows_the_app_s_database() {
        let source = "ActiveRecord::Schema[8.1].define(version: 1) do\n  create_table :story_texts do |t|\n    t.datetime :created_at, default: -> { \"now()\" }, null: false\n  end\nend\n";
        for (dialect, carried) in [(GeneratedExpressionDialect::OtherDatabase, "CURRENT_TIMESTAMP"), (GeneratedExpressionDialect::Sqlite, "now()")] {
            let schema = ingest_schema_with_generated_expression_dialect(source.as_bytes(), "db/schema.rb", dialect).expect("ingests");
            assert_eq!(col(&schema, "story_texts", "created_at").default_expression.as_deref(), Some(carried), "{dialect:?}");
        }
        let refused = ingest_schema_with_generated_expression_dialect(source.as_bytes(), "db/schema.rb", GeneratedExpressionDialect::Portable);
        assert!(refused.is_err(), "{refused:?}");
    }

    /// The migration fold too: a refused default no longer takes its
    /// table, or the rest of its migration, with it.
    #[test]
    fn survey_keeps_migration_columns_whose_sql_defaults_are_refused() {
        let source = "class CreateRecordItems < ActiveRecord::Migration[8.1]\n  def change\n    create_table :record_items do |t|\n      t.string :token, default: -> { \"random()\" }, null: false\n    end\n    add_column :record_items, :code, :string, default: -> { \"random()\" }\n    add_column :record_items, :label, :string\n  end\nend\n";
        let strict = ingest_migration(source.as_bytes(), "1_create.rb", &mut Schema::default()).expect_err("strict refuses");
        assert!(strict.to_string().contains("line 4: default for record_items.token"), "{strict}");
        crate::ingest::survey::activate();
        let mut schema = Schema::default();
        let folded = ingest_migration(source.as_bytes(), "1_create.rb", &mut schema);
        let gaps: Vec<String> = crate::ingest::survey::drain().iter().map(|gap| gap.to_string()).collect();
        folded.expect("survey continues");
        assert_eq!(col_names(&schema, "record_items"), ["id", "token", "code", "label"]);
        for name in ["token", "code"] {
            assert_eq!(col(&schema, "record_items", name).default_expression, None);
        }
        assert_eq!(gaps.len(), 2, "{gaps:?}");
        assert!(gaps[1].contains("line 6: default for record_items.code"), "{gaps:?}");
    }

    #[test]
    fn survey_continues_after_a_refused_changed_column_default() {
        for old in ["'old'", "-> { \"'old'\" }"] {
            let base = format!("ActiveRecord::Schema[8.1].define do\n create_table :record_items do |t|\n t.string :token, null: false, default: {old}\n t.integer :number, default: 3\n end\nend");
            for value in ["-> { \"random()\" }", "from: 'old', to: -> { \"random()\" }", "-> { computed_sql }", "SQL_DEFAULT"] {
                let source = format!("class ChangeDefaults < ActiveRecord::Migration[8.1]\n def change\n change_column_default :record_items, :token, {value}\n add_column :record_items, :middle, :string\n change_column_default :record_items, :number, to: -> {{ \"'7'\" }}\n add_column :record_items, :later, :string\n end\nend");
                let initial = ingest_schema(base.as_bytes(), "db/schema.rb").unwrap();
                let mut strict_schema = initial.clone();
                let strict = ingest_migration(source.as_bytes(), "1_change.rb", &mut strict_schema).expect_err("strict refuses").to_string();
                assert_eq!(col_names(&strict_schema, "record_items"), ["id", "token", "number"]);
                assert_eq!(col(&strict_schema, "record_items", "token"), col(&initial, "record_items", "token"));
                crate::ingest::survey::activate();
                let mut schema = initial;
                let folded = ingest_migration(source.as_bytes(), "1_change.rb", &mut schema);
                let gaps: Vec<String> = crate::ingest::survey::drain().iter().map(|gap| gap.to_string()).collect();
                folded.expect("survey continues after a refused changed default");
                assert_eq!(col_names(&schema, "record_items"), ["id", "token", "number", "middle", "later"]);
                assert!(!col(&schema, "record_items", "token").nullable);
                for name in ["token", "number"] {
                    assert_eq!((col(&schema, "record_items", name).default.as_deref(), col(&schema, "record_items", name).default_expression.as_deref()), (None, None));
                }
                assert_eq!(gaps.len(), 2, "{gaps:?}");
                assert_eq!(gaps[0], strict);
                assert!(gaps[1].contains("quoted SQL literal"), "{gaps:?}");
            }
        }
    }

    #[test]
    fn migration_boolean_default_changes_follow_creation_rules() {
        let base = b"ActiveRecord::Schema[8.1].define do\n create_table :flags do |t|\n t.boolean :enabled, null: false, default: true\n end\nend";
        for sql in ["abs(1)", "ABS(1)", "json_valid('{}')", "'1'"] {
            for value in [format!("-> {{ {sql:?} }}"), format!("from: true, to: -> {{ {sql:?} }}")] {
                let source = format!("class ChangeFlags < ActiveRecord::Migration[8.1]\n def change\n change_column_default :flags, :enabled, {value}\n add_column :flags, :later, :string\n end\nend");
                let initial = ingest_schema(base, "db/schema.rb").unwrap();
                crate::ingest::survey::activate();
                let mut schema = initial.clone();
                let result = ingest_migration(source.as_bytes(), "1_flags.rb", &mut schema);
                let gaps = crate::ingest::survey::drain();
                result.expect("survey continues");
                assert_eq!(gaps.len(), 1, "{sql}: {gaps:?}");
                assert_eq!(col_names(&schema, "flags"), ["id", "enabled", "later"]);
                let enabled = col(&schema, "flags", "enabled");
                assert_eq!((&enabled.col_type, enabled.nullable), (&ColumnType::Boolean, false));
                assert_eq!((&enabled.default, &enabled.default_expression), (&None, &None));
                let mut strict = initial.clone();
                let error = ingest_migration(source.as_bytes(), "1_flags.rb", &mut strict).expect_err("strict refuses");
                assert_eq!(error.to_string(), gaps[0].to_string());
                assert_eq!(strict, initial, "strict must not change the column");
            }
        }
        for value in ["false", "nil", "-> { \"CURRENT_TIMESTAMP\" }", "-> { \"CURRENT_DATE\" }", "-> { \"CURRENT_TIME\" }"] {
            let mut schema = ingest_schema(base, "db/schema.rb").unwrap();
            let source = format!("class ChangeFlags < ActiveRecord::Migration[8.1]\n def change\n change_column_default :flags, :enabled, {value}\n end\nend");
            ingest_migration(source.as_bytes(), "1_flags.rb", &mut schema).expect("creation-time controls remain allowed");
        }
    }

    #[test]
    fn migration_boolean_type_changes_refuse_inherited_function_defaults() {
        for sql in ["abs(1)", "json_valid('{}')", "'1'"] {
            let base = format!("ActiveRecord::Schema[8.1].define do\n create_table :flags do |t|\n t.string :enabled, null: false, default: -> {{ {sql:?} }}\n end\nend");
            for options in ["".to_string(), format!(", default: -> {{ {sql:?} }}")] {
                let source = format!("class ChangeFlags < ActiveRecord::Migration[8.1]\n def change\n change_column :flags, :enabled, :boolean{options}\n add_column :flags, :later, :string\n end\nend");
                let initial = ingest_schema(base.as_bytes(), "db/schema.rb").unwrap();
                crate::ingest::survey::activate();
                let mut schema = initial.clone();
                let result = ingest_migration(source.as_bytes(), "1_flags.rb", &mut schema);
                let gaps = crate::ingest::survey::drain();
                result.expect("survey continues");
                assert_eq!(gaps.len(), 1, "{sql}: {gaps:?}");
                assert_eq!(col_names(&schema, "flags"), ["id", "enabled", "later"]);
                let enabled = col(&schema, "flags", "enabled");
                assert_eq!((&enabled.col_type, enabled.nullable), (&ColumnType::Boolean, false));
                assert_eq!((&enabled.default, &enabled.default_expression), (&None, &None));
                let mut strict = initial.clone();
                ingest_migration(source.as_bytes(), "1_flags.rb", &mut strict).expect_err("strict refuses");
                assert_eq!(strict, initial, "strict must not change the column");
            }
            for change in ["change_column :flags, :enabled, :string", "change_column :flags, :enabled, :boolean, default: nil"] {
                let mut schema = ingest_schema(base.as_bytes(), "db/schema.rb").unwrap();
                let source = format!("class ChangeFlags < ActiveRecord::Migration[8.1]\n def change\n {change}\n end\nend");
                ingest_migration(source.as_bytes(), "1_flags.rb", &mut schema).expect("unchanged type and replaced defaults remain allowed");
            }
        }
    }
}
