//! YAML fixture ingestion — `test/fixtures/<name>.yml`. The top-level
//! YAML is a mapping of label → field map. Field values are kept as
//! strings regardless of scalar type; emitters handle per-column-type
//! coercion and Rails's `article: one` fixture-reference shorthand.
//!
//! ERB. Rails renders every fixture file through ERB before YAML sees
//! it, and the tags hold arbitrary Ruby — so the file's data is not
//! knowable to the compiler. It doesn't have to be: the emitted
//! fixture loader IS Ruby (`<Plural>Fixtures._fixtures_load!`), so a
//! tag can ride through as an expression and evaluate where Rails
//! would have evaluated it. That's what `split_erb` does — lift the
//! tags out so the remainder is parseable YAML, ingest each tag's Ruby
//! into an `Expr`, and stitch the two back together.
//!
//! campfire's three ERB fixtures are the forcing function, and between
//! them they cover the whole surface: a statement tag binding a local
//! (`<% password_digest = BCrypt::Password.create("…") %>`), a value
//! tag reading it back (`<%= password_digest %>`), a relative time
//! (`<%= 1.hour.ago %>`), and a call into the app's own model
//! (`<%= User.generate_bot_token %>`).

mod yaml;

use std::path::Path;

use indexmap::IndexMap;

use crate::{App, Symbol};
use crate::dialect::{Fixture, FixtureFileBlob, FixtureValue};
use crate::expr::{Expr, ExprNode, Literal};
use crate::ident::ClassId;
use crate::schema::ColumnType;

use super::{IngestError, IngestResult};

/// Placeholder substituted for each `<%= … %>` tag so the remaining
/// text parses as YAML. Deliberately ugly, so it can never collide with
/// real fixture content, and substituted UNQUOTED: a bare
/// `__ROUNDHOUSE_ERB_0__` is a plain YAML scalar on its own
/// (`password_digest: <%= … %>`) and equally fine inside a quoted one
/// (`name: "hi <%= … %>"`), where adding quotes of our own would close
/// the string early and break the parse.
fn erb_slot(idx: usize) -> String {
    format!("{ERB_SLOT}{idx}__")
}

/// How every slot starts.
const ERB_SLOT: &str = "__ROUNDHOUSE_ERB_";

/// A fixture file with its ERB lifted out.
struct SplitErb {
    /// The source with statement tags removed and value tags replaced
    /// by quoted `__ROUNDHOUSE_ERB_<n>__` scalars.
    yaml: String,
    /// Ruby source of each `<% … %>` tag, in source order.
    statements: Vec<String>,
    /// Ruby source of each `<%= … %>` tag, indexed by slot number.
    values: Vec<String>,
}

/// Lift ERB tags out of a fixture file.
///
/// Three tag kinds, per ERB's own grammar: `<%# … %>` is a comment and
/// vanishes; `<%= … %>` is an output tag and becomes a slot; `<% … %>`
/// is a statement and is hoisted into `statements`. A trim marker
/// (`-%>`, `<%-`) affects surrounding whitespace only, which YAML here
/// does not care about, so it is simply stripped.
fn split_erb(source: &str) -> SplitErb {
    let mut out = SplitErb {
        yaml: String::with_capacity(source.len()),
        statements: Vec::new(),
        values: Vec::new(),
    };
    let bytes = source.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let Some(open) = source[i..].find("<%").map(|p| i + p) else {
            out.yaml.push_str(&source[i..]);
            break;
        };
        out.yaml.push_str(&source[i..open]);
        let Some(close) = source[open..].find("%>").map(|p| open + p) else {
            // Unterminated tag — nothing sane to do but keep the text
            // and let the YAML parser report where it breaks.
            out.yaml.push_str(&source[open..]);
            break;
        };
        let raw = &source[open + 2..close];
        let body = raw.trim_start_matches('-').trim_end_matches('-').trim();
        if let Some(rest) = body.strip_prefix('#') {
            let _ = rest; // comment tag: contributes nothing
        } else if let Some(expr) = body.strip_prefix('=') {
            out.yaml.push_str(&erb_slot(out.values.len()));
            out.values.push(expr.trim().to_string());
        } else if !body.is_empty() {
            out.statements.push(body.to_string());
        }
        i = close + 2;
    }
    out
}

/// `root` is the `test/fixtures` directory the file was found under.
/// It is what turns `<root>/push/subscriptions.yml` into the fixture-set
/// path `push/subscriptions` — the directory is a NAMESPACE, and only
/// the part below the root is part of the name. A `path` that is not
/// under `root` falls back to the file stem, which is the top-level
/// answer and what every flat fixture wants anyway.
pub fn ingest_fixture_file(source: &[u8], path: &Path, root: &Path) -> IngestResult<Fixture> {
    ingest(source, path, root, &|_, _| Vec::new())
}

/// [`ingest_fixture_file`] with the app's schema and models, which say
/// which fields are `hstore` columns: their values are read as Rails
/// casts them ([`hstore_value`]).
pub(super) fn ingest_app_fixture_file(source: &[u8], path: &Path, root: &Path, app: &App) -> IngestResult<Fixture> {
    ingest(source, path, root, &|class, set| hstore_columns(app, class, set))
}

/// `hstore_columns` answers the names of a set's `hstore` columns, given
/// its model class and its name.
fn ingest(
    source: &[u8],
    path: &Path,
    root: &Path,
    hstore_columns: &dyn Fn(&str, &str) -> Vec<Symbol>,
) -> IngestResult<Fixture> {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or_else(|| IngestError::Unsupported {
            file: path.display().to_string(),
            message: "fixture file has no stem".into(),
        })?;
    // `articles`, or `push/subscriptions` for a namespaced set.
    let rel = path
        .strip_prefix(root)
        .ok()
        .and_then(|r| r.with_extension("").to_str().map(str::to_string))
        .unwrap_or_else(|| stem.to_string());
    // Rails' fixture-set name: the path with `/` -> `_`. Both the
    // accessor a test calls and the table the rows land in.
    let name = rel.replace('/', "_");
    let file = path.display().to_string();

    let text = std::str::from_utf8(source).map_err(|e| IngestError::Parse {
        file: file.clone(),
        message: format!("fixture is not utf-8: {e}"),
    })?;
    let split = split_erb(text);

    // Statement tags run once, ahead of every insert. Each is ingested
    // on its own so a single unparseable tag names itself rather than
    // taking the file down with it.
    let mut preamble: Vec<Expr> = Vec::new();
    for (idx, src) in split.statements.iter().enumerate() {
        let tag_file = format!("{file} (ERB statement {idx})");
        preamble.push(super::expr::ingest_ruby_program(src, &tag_file)?);
    }

    // Value tags, ingested once each and cloned into every field that
    // references the slot. (Rails re-evaluates per occurrence, but a
    // slot appears exactly once by construction — the substitution is
    // positional.)
    let mut values: Vec<Expr> = Vec::new();
    for (idx, src) in split.values.iter().enumerate() {
        let tag_file = format!("{file} (ERB value {idx})");
        values.push(super::expr::ingest_ruby_program(src, &tag_file)?);
    }

    // Parse as YAML values, then resolve merge keys (`<<: *defaults`)
    // the way Psych does before Rails sees the rows. The top level is
    // label → field map; scalars are stringified at load time so the IR
    // stays format-simple, and round-trip tests catch precision loss.
    let mut doc =
        yaml::parse(&split.yaml).map_err(|e| IngestError::Parse {
            file: file.clone(),
            message: format!("yaml: {e}"),
        })?;
    resolve_merge_keys(&mut doc);
    let not_a_set = |what: String| IngestError::Unsupported {
        file: file.clone(),
        message: format!("not a fixture set: {what}, where Rails expects label → fields"),
    };
    let top = match doc {
        serde_yaml_ng::Value::Mapping(m) => m,
        // An empty file (or one that is all comments) is an empty set.
        serde_yaml_ng::Value::Null => serde_yaml_ng::Mapping::new(),
        other => return Err(not_a_set(format!("the top level is {}", yaml_kind(&other)))),
    };

    let class = top
        .get("_fixture")
        .and_then(|config| config.get("model_class"))
        .and_then(yaml_scalar_as_string)
        .unwrap_or_else(|| crate::naming::classify_path(&rel));
    let hstore = hstore_columns(&class, &name);
    let as_psych = if hstore.is_empty() {
        serde_yaml_ng::Value::Null
    } else {
        let mut doc = yaml::parse_as_psych(&with_literals_rendered(&split.yaml, &values)).map_err(|e| IngestError::Parse {
            file: file.clone(),
            message: format!("yaml: {e}"),
        })?;
        resolve_merge_keys(&mut doc);
        doc
    };

    let mut model_class: Option<Symbol> = None;
    let mut ignored: Vec<String> = Vec::new();
    let mut records: IndexMap<Symbol, IndexMap<Symbol, FixtureValue>> = IndexMap::new();
    let mut file_blobs: IndexMap<Symbol, FixtureFileBlob> = IndexMap::new();
    for (label, fields) in top {
        let label = yaml_scalar_as_string(&label).unwrap_or_default();
        // `_fixture:` is the file's configuration, not a row: the model
        // class when the path doesn't name it, and the labels that exist
        // only to be anchored and merged into others (Rails'
        // `ActiveRecord::FixtureSet::File#config_row`).
        if label == "_fixture" {
            if let Some(class) = fields.get("model_class").and_then(yaml_scalar_as_string) {
                model_class = Some(Symbol::from(class.as_str()));
            }
            match fields.get("ignore") {
                Some(serde_yaml_ng::Value::Sequence(seq)) => {
                    ignored.extend(seq.iter().filter_map(yaml_scalar_as_string))
                }
                Some(v) => ignored.extend(yaml_scalar_as_string(v)),
                None => {}
            }
            continue;
        }
        // `label: <%= ActiveStorage::FixtureSet.blob filename: "x.webp" %>`
        // — the tag renders the whole row (as JSON, which YAML reads as
        // a mapping), so the row is the call's arguments.
        if let serde_yaml_ng::Value::String(s) = &fields {
            if let SlotMatch::Whole(expr) = resolve_slot(s, &values) {
                if let Some(blob) = fixture_set_blob(&expr) {
                    records.insert(Symbol::from(label.as_str()), IndexMap::new());
                    file_blobs.insert(Symbol::from(label.as_str()), blob);
                    continue;
                }
            }
        }
        let fields = match fields {
            serde_yaml_ng::Value::Mapping(m) => m,
            serde_yaml_ng::Value::Null => serde_yaml_ng::Mapping::new(),
            other => {
                return Err(not_a_set(format!("`{label}` is {}", yaml_kind(&other))));
            }
        };
        let mut field_map: IndexMap<Symbol, FixtureValue> = IndexMap::new();
        for (k, v) in fields {
            let k = yaml_scalar_as_string(&k).unwrap_or_default();
            if hstore.iter().any(|column| column.as_str() == k) {
                let read = entry(&as_psych, &label).and_then(|row| entry(row, &k));
                match hstore_value(read, &file, &label, &k, &split.values, &values) {
                    Ok(value) => {
                        field_map.insert(Symbol::from(k.as_str()), value);
                    }
                    // A survey keeps the row without the field.
                    Err(gap) => super::survey::continue_or_fail(gap)?,
                }
                continue;
            }
            // A hash or array is a value for a JSON or serialized column:
            // Rails casts it through the column type on insert (JSON for
            // `json`, a YAML dump otherwise). JSON text serves both, since
            // YAML reads JSON. A key JSON can't hold is still reported.
            let s = yaml_scalar_as_string(&v)
                .or_else(|| match &v {
                    serde_yaml_ng::Value::Mapping(_) | serde_yaml_ng::Value::Sequence(_) => {
                        serde_json::to_string(&v).ok()
                    }
                    _ => None,
                })
                .ok_or_else(|| IngestError::Unsupported {
                    file: file.clone(),
                    message: format!("fixture field {label}.{k} is not a scalar"),
                })?;
            let value = match resolve_slot(&s, &values) {
                SlotMatch::None => FixtureValue::Scalar(s),
                SlotMatch::Whole(expr) => FixtureValue::Ruby(expr),
                // `body: "hi <%= name %>"` — the tag is one part of a
                // larger scalar, so the value is a string built at
                // runtime: ERB writes each tag's `to_s` into the text,
                // which is what interpolating it into a Ruby string does.
                SlotMatch::Embedded => {
                    let src = interpolated_source(&s, &split.values);
                    let tag_file = format!("{file} ({label}.{k} with ERB)");
                    FixtureValue::Ruby(super::expr::ingest_ruby_program(&src, &tag_file)?)
                }
            };
            field_map.insert(Symbol::from(k.as_str()), value);
        }
        records.insert(Symbol::from(label.as_str()), field_map);
    }
    // After merging, so a row that merges an ignored one still has its fields.
    for label in &ignored {
        records.shift_remove(&Symbol::from(label.as_str()));
        file_blobs.shift_remove(&Symbol::from(label.as_str()));
    }

    Ok(Fixture {
        name: Symbol::from(name.as_str()),
        path: Symbol::from(rel.as_str()),
        records,
        preamble,
        model_class,
        file_blobs,
    })
}

/// A mapping's value under a key [`yaml::parse`] reads as `key`, in what [`yaml::parse_as_psych`] reads.
fn entry<'a>(mapping: &'a serde_yaml_ng::Value, key: &str) -> Option<&'a serde_yaml_ng::Value> {
    let mapping = mapping.as_mapping()?;
    // The key as written first: `"yes"` is not the `true` a plain `yes` is.
    mapping.get(key).or_else(|| {
        let as_psych = yaml::psych_scalar(key.to_string());
        let found = mapping.iter().find(|(k, _)| **k == as_psych || yaml_scalar_as_string(k).unwrap_or_default() == key);
        found.map(|(_, value)| value)
    })
}

/// The source as ERB renders it where a tag's value is a literal: its text, for YAML to read where it stands. Any
/// other tag keeps its slot.
fn with_literals_rendered(source: &str, values: &[Expr]) -> String {
    let mut rendered = source.to_string();
    for (idx, value) in values.iter().enumerate() {
        let ExprNode::Lit { value } = &*single(value).node else { continue };
        let text = match value {
            Literal::Nil => String::new(),
            Literal::Bool { value } => value.to_string(),
            Literal::Int { value } => value.to_string(),
            Literal::Float { value } => super::schema::ruby_float(*value),
            Literal::Str { value } => value.clone(),
            Literal::Sym { value } => value.as_str().to_string(),
            Literal::Regex { .. } => continue,
        };
        rendered = rendered.replace(&erb_slot(idx), &text);
    }
    rendered
}

/// The `hstore` columns of the table a fixture set's rows go into.
fn hstore_columns(app: &App, class: &str, set: &str) -> Vec<Symbol> {
    let class = class.trim_start_matches("::");
    let model = app
        .models
        .iter()
        .find(|m| m.name.0.as_str().trim_start_matches("::") == class)
        .or_else(|| crate::lower::fixtures::resolve_sti_base_model(&ClassId(Symbol::from(class)), app));
    let table = model.map_or_else(|| Symbol::from(set), |m| m.table.0.clone());
    app.schema
        .tables
        .get(&table)
        .map(|t| t.columns.iter().filter(|c| c.col_type == ColumnType::Hstore).map(|c| c.name.clone()).collect())
        .unwrap_or_default()
}

/// A fixture's value for an `hstore` column. Rails inserts what the
/// column type's `serialize` answers: a mapping is hstore's text, each
/// key and value its `to_s`, a String is written as it is, and null is
/// NULL. What is none of these PostgreSQL refuses, so it is an error here.
///
/// A mapping stays a Ruby Hash the column's codec writes, because the
/// `to_s` of a Float or a nested Hash is for the running Ruby to answer,
/// and so is the text of an ERB tag ([`erb_source`]).
/// A String is an error when the codec could not read it back
/// ([`hstore_reads`](crate::lower::column_slot::hstore_reads)).
///
/// `None` is a value YAML no longer reads there once ERB is rendered.
fn hstore_value(
    value: Option<&serde_yaml_ng::Value>,
    file: &str,
    label: &str,
    column: &str,
    sources: &[String],
    exprs: &[Expr],
) -> IngestResult<FixtureValue> {
    use serde_yaml_ng::Value;
    let unsupported = |what: &str| IngestError::Unsupported {
        file: file.to_string(),
        message: format!("fixture field {label}.{column}: an hstore column holds a mapping, and this is {what}"),
    };
    let ruby = |source: &str| {
        super::expr::ingest_ruby_program(source, &format!("{file} ({label}.{column} as an hstore)")).map(FixtureValue::Ruby)
    };
    // Rails puts the label into a field that is a String, not into one in a mapping.
    let labelled = |text: &str| text.replace("$LABEL", label);
    let Some(value) = value else {
        return Err(unsupported("no field of the row, once ERB is rendered"));
    };
    match value {
        Value::Null => ruby("nil"),
        Value::Mapping(pairs) => {
            let source = hash_source(pairs, 0, sources, exprs).ok_or_else(|| {
                unsupported("one with a key or a value whose text is not known (a plain date, time, octal or Symbol to quote, an ERB tag, a key given twice)")
            })?;
            ruby(&source)
        }
        Value::String(text) if !text.contains(ERB_SLOT) => {
            let text = labelled(text);
            if crate::lower::column_slot::hstore_reads(&text) {
                Ok(FixtureValue::Scalar(text))
            } else {
                Err(unsupported(&format!("the text `{text}`, not as PostgreSQL prints an hstore (`\"a\"=>\"1\", \"b\"=>NULL`)")))
            }
        }
        Value::Tagged(tagged) if tagged.tag == yaml::READ_BY_PSYCH => Err(unsupported(&format!("`{}`", tagged.value.as_str().unwrap_or_default()))),
        Value::Tagged(tagged) => match tagged.value.as_str() {
            Some(text) if tagged.tag == yaml::ERB_PLAIN => {
                let rendered = interpolated_source(&labelled(text), sources);
                // The mapping a tag renders is JSON.
                let whole = matches!(resolve_slot(text, exprs), SlotMatch::Whole(_));
                ruby(&if whole { format!("RoundhouseJsonColumn.load({rendered})") } else { rendered })
            }
            Some(text) => match erb_source(&labelled(text), &tagged.tag, sources) {
                Some(source) => ruby(&source),
                None => Err(unsupported("a tagged value")),
            },
            None => Err(unsupported("a tagged value")),
        },
        Value::String(_) => Err(unsupported("a block or tagged scalar with an ERB tag")),
        Value::Sequence(_) => Err(unsupported("a sequence")),
        Value::Bool(_) | Value::Number(_) => Err(unsupported("a number or a boolean")),
    }
}

/// The Ruby Hash a mapping is. `None` where its text can't be known: a
/// key with ERB in it, and below the first level, whose text is
/// `Hash#to_s`, any ERB (YAML reads a tag's `5` as an Integer).
fn hash_source(pairs: &serde_yaml_ng::Mapping, depth: usize, sources: &[String], exprs: &[Expr]) -> Option<String> {
    // hstore has no NULL key, and keeps one of two keys written alike (`1` and `"1"`).
    let mut keys = Vec::new();
    let pairs = pairs
        .iter()
        .map(|(key, value)| {
            let text = match key {
                serde_yaml_ng::Value::Number(n) if n.is_f64() => n.as_f64().map(super::schema::ruby_float),
                _ => yaml_scalar_as_string(key),
            };
            if depth == 0 && (key.is_null() || keys.contains(&text)) {
                return None;
            }
            keys.push(text);
            Some(format!("{} => {}", value_source(key, depth + 1, &[], &[])?, value_source(value, depth, sources, exprs)?))
        })
        .collect::<Option<Vec<_>>>()?;
    Some(format!("{{ {} }}", pairs.join(", ")))
}

fn value_source(value: &serde_yaml_ng::Value, depth: usize, sources: &[String], exprs: &[Expr]) -> Option<String> {
    use serde_yaml_ng::Value;
    match value {
        Value::Null => Some("nil".to_string()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Number(n) if n.as_f64().is_some_and(f64::is_finite) => Some(n.to_string()),
        Value::String(text) if !text.contains(ERB_SLOT) => Some(interpolated_source(text, &[])),
        Value::Tagged(tagged) if depth == 0 => {
            let text = tagged.value.as_str()?;
            let plain = tagged.tag == yaml::ERB_PLAIN || tagged.tag == yaml::ERB_IN_FLOW;
            match resolve_slot(text, exprs) {
                // Rendered JSON is a nested value.
                SlotMatch::Whole(expr) if plain && crate::lower::fixture_to_library::renders_json(single(&expr)) => None,
                _ => erb_source(text, &tagged.tag, sources),
            }
        }
        Value::Sequence(items) => {
            let items = items.iter().map(|item| value_source(item, depth + 1, sources, exprs)).collect::<Option<Vec<_>>>()?;
            Some(format!("[{}]", items.join(", ")))
        }
        Value::Mapping(pairs) => hash_source(pairs, depth + 1, sources, exprs),
        _ => None,
    }
}

/// A scalar with ERB tags as the Ruby that answers what YAML reads there: the runtime's `fixture_scalar` reads the text,
/// or refuses one that where it stands would be no scalar, or another.
fn erb_source(text: &str, tag: &serde_yaml_ng::value::Tag, sources: &[String]) -> Option<String> {
    let read = |text: &str, breaks: &str, quoted: bool, (first, last): (bool, bool)| {
        format!("RoundhouseJsonColumn.fixture_scalar({text}, {breaks:?}, {quoted}, {first}, {last})")
    };
    // YAML folds a line separator beside a blank, which another tag may write: at the start and at the end of a tag's text.
    let folds = |idx: usize| {
        let blank = |c: Option<char>| matches!(c, Some(' ' | '\t'));
        text.split_once(&erb_slot(idx)).map_or((false, false), |(before, after)| {
            let tag_before = (0..sources.len()).any(|other| before.ends_with(&erb_slot(other)));
            (tag_before || blank(before.chars().next_back()), after.starts_with(ERB_SLOT) || blank(after.chars().next()))
        })
    };
    let quoted = |breaks: &str| {
        let sources: Vec<String> =
            sources.iter().enumerate().map(|(idx, source)| read(&format!("({source}).to_s"), breaks, true, folds(idx))).collect();
        interpolated_source(text, &sources)
    };
    if *tag == yaml::ERB_PLAIN {
        Some(read(&interpolated_source(text, sources), "\u{2028}\u{2029}", false, (true, true)))
    } else if *tag == yaml::ERB_IN_FLOW {
        Some(read(&interpolated_source(text, sources), ",[]{}", false, (true, true)))
    } else if *tag == yaml::ERB_IN_SINGLE {
        Some(quoted("'"))
    } else if *tag == yaml::ERB_IN_DOUBLE {
        Some(quoted("\"\\"))
    } else {
        None
    }
}

fn single(expr: &Expr) -> &Expr {
    match &*expr.node {
        ExprNode::Seq { exprs } if exprs.len() == 1 => &exprs[0],
        _ => expr,
    }
}

/// `ActiveStorage::FixtureSet.blob(filename: "…", **attributes)` with
/// literal arguments, as the row it describes. Rails' own definition
/// (activestorage/lib/active_storage/fixture_set.rb): build a blob with
/// that filename and a fresh key, `unfurl` the file under
/// `test/fixtures/files` (checksum, detected content type, byte size),
/// `assign_attributes(attributes)`, upload the bytes, and render the
/// row as JSON.
///
/// The attributes modeled are the ones a loader can pass through
/// unchanged: `service_name` and `content_type`. Anything else (a
/// `metadata:` hash, a computed filename) answers `None`, and the row
/// stays the ingest gap it was rather than loading without it.
fn fixture_set_blob(expr: &Expr) -> Option<FixtureFileBlob> {
    let expr = single(expr);
    let ExprNode::Send { recv: Some(recv), method, args, block: None, .. } = &*expr.node else {
        return None;
    };
    let ExprNode::Const { path } = &*recv.node else { return None };
    let path: Vec<&str> = path.iter().map(|s| s.as_str()).collect();
    if method.as_str() != "blob"
        || !matches!(path.as_slice(), ["ActiveStorage", "FixtureSet"] | ["", "ActiveStorage", "FixtureSet"])
        || args.len() != 1
    {
        return None;
    }
    let ExprNode::Hash { entries, .. } = &*args[0].node else { return None };
    let mut blob = FixtureFileBlob { filename: String::new(), service_name: None, content_type: None };
    let mut has_filename = false;
    for (k, v) in entries {
        let ExprNode::Lit { value: Literal::Sym { value: key } } = &*k.node else { return None };
        let value = match &*v.node {
            ExprNode::Lit { value: Literal::Str { value } } => value.clone(),
            ExprNode::Lit { value: Literal::Sym { value } } => value.as_str().to_string(),
            _ => return None,
        };
        match key.as_str() {
            "filename" => {
                has_filename = true;
                blob.filename = value;
            }
            "service_name" => blob.service_name = Some(value),
            "content_type" => blob.content_type = Some(value),
            _ => return None,
        }
    }
    // A path that leaves `test/fixtures/files` is not a file fixture.
    if !has_filename
        || blob.filename.is_empty()
        || blob.filename.split('/').any(|seg| seg == ".." || seg.is_empty())
    {
        return None;
    }
    Some(blob)
}

enum SlotMatch {
    /// Plain scalar, no ERB.
    None,
    /// The scalar is exactly one slot.
    Whole(Expr),
    /// The scalar contains a slot alongside other text.
    Embedded,
}

/// A scalar holding ERB slots among other text, as the source of a Ruby
/// string that interpolates each slot's expression.
fn interpolated_source(s: &str, values: &[String]) -> String {
    let mut lit = String::with_capacity(s.len() + 2);
    for c in s.chars() {
        match c {
            '\\' => lit.push_str("\\\\"),
            '"' => lit.push_str("\\\""),
            '#' => lit.push_str("\\#"),
            '\n' => lit.push_str("\\n"),
            _ => lit.push(c),
        }
    }
    // Highest slot first, so `_1_` can't match inside `_12_`'s name.
    for (idx, src) in values.iter().enumerate().rev() {
        lit = lit.replace(&erb_slot(idx), &format!("#{{({src})}}"));
    }
    format!("\"{lit}\"")
}

fn resolve_slot(s: &str, values: &[Expr]) -> SlotMatch {
    for (idx, expr) in values.iter().enumerate() {
        let slot = erb_slot(idx);
        if s == slot {
            return SlotMatch::Whole(expr.clone());
        }
        if s.contains(&slot) {
            return SlotMatch::Embedded;
        }
    }
    SlotMatch::None
}

/// Resolve YAML merge keys, innermost first: an anchor is copied where
/// it is aliased, so in a chain (`c` merges `b`, which merges `a`) the
/// copy of `b` under `c`'s `<<` still carries its own `<<`, and has to
/// be resolved before `c` takes its fields. A key set after the `<<`
/// wins over a merged one, a merged one over a key set before it, and
/// within `<<: [*a, *b]` the earlier mapping wins, as in Psych.
fn resolve_merge_keys(v: &mut serde_yaml_ng::Value) {
    match v {
        serde_yaml_ng::Value::Mapping(m) => {
            for (key, mut child) in std::mem::take(m) {
                resolve_merge_keys(&mut child);
                match child {
                    serde_yaml_ng::Value::Mapping(source) if key.as_str() == Some("<<") => m.extend(source),
                    serde_yaml_ng::Value::Sequence(sources)
                        if key.as_str() == Some("<<") && sources.iter().all(serde_yaml_ng::Value::is_mapping) =>
                    {
                        let mut merged = serde_yaml_ng::Mapping::new();
                        for source in sources.iter().rev().filter_map(serde_yaml_ng::Value::as_mapping) {
                            merged.extend(source.clone());
                        }
                        m.extend(merged);
                    }
                    child => {
                        m.insert(yaml::unmarked_key(key), child);
                    }
                }
            }
        }
        serde_yaml_ng::Value::Sequence(seq) => seq.iter_mut().for_each(resolve_merge_keys),
        serde_yaml_ng::Value::Tagged(t) => resolve_merge_keys(&mut t.value),
        _ => {}
    }
}

fn yaml_kind(v: &serde_yaml_ng::Value) -> &'static str {
    match v {
        serde_yaml_ng::Value::Sequence(_) => "a sequence",
        serde_yaml_ng::Value::Mapping(_) => "a mapping",
        serde_yaml_ng::Value::Tagged(_) => "a tagged value",
        _ => "a scalar",
    }
}

fn yaml_scalar_as_string(v: &serde_yaml_ng::Value) -> Option<String> {
    match v {
        serde_yaml_ng::Value::String(s) => Some(s.clone()),
        serde_yaml_ng::Value::Number(n) => Some(n.to_string()),
        serde_yaml_ng::Value::Bool(b) => Some(b.to_string()),
        serde_yaml_ng::Value::Null => Some(String::new()),
        // Nested maps/sequences aren't used in the fixtures we handle;
        // return None so the caller can error cleanly.
        serde_yaml_ng::Value::Mapping(_) | serde_yaml_ng::Value::Sequence(_) => None,
        serde_yaml_ng::Value::Tagged(t) => yaml_scalar_as_string(&t.value),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `options:` as the fixture gives it, in an app whose `lamps.options` is an hstore column.
    fn options(value: &str) -> Result<FixtureValue, String> {
        let tree: std::collections::HashMap<std::path::PathBuf, Vec<u8>> = [
            ("db/schema.rb", "ActiveRecord::Schema.define do\n  create_table \"lamps\" do |t|\n    t.hstore \"options\"\n  end\nend\n".to_string()),
            ("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n".to_string()),
            ("app/models/lamp.rb", "class Lamp < ApplicationRecord\nend\n".to_string()),
            ("test/fixtures/lamps.yml", format!("one:\n  options: {value}\n")),
        ]
        .into_iter()
        .map(|(path, text)| (std::path::PathBuf::from(path), text.into_bytes()))
        .collect();
        let app = crate::ingest::ingest_app_from_tree(tree).map_err(|e| e.to_string())?;
        Ok(app.fixtures[0].records[&Symbol::from("one")][&Symbol::from("options")].clone())
    }

    #[test]
    fn a_text_hstore_fixture_value_is_stored_as_written() {
        for (value, text) in [("\"\"", ""), (r#"'"a"=>"1"'"#, r#""a"=>"1""#), (r#"'"a"=>"$LABEL"'"#, r#""a"=>"one""#), ("'<%= \"\" %>'", "")] {
            assert_eq!(options(value), Ok(FixtureValue::Scalar(text.to_string())), "{value}");
        }
    }

    #[test]
    fn an_hstore_fixture_mapping_or_null_is_ruby() {
        for value in ["~", "nUlL", "{ <%= :a %>: 1 }", "", "<%= \"\" %>", "{ a: nUlL }", "{ a: 1e3, b: 0o7 }", "{ a: '<%= { b: 1 }.to_json %>' }", "{ a: x<%= 1 + 1 %> }", "{}", "{ a: 1, b: yes, on: 10cm, c: 1.50 }", "<%= '{\"a\":1}' %>", "{ a: <%= Token.generate(1) %> }", "{ a: '10:30' }", "{ a: { b: 1 } }", "{ a: [1, 2] }", "{ a: 1.5 }", "{ a: <%= 1e15 %>, b: <%= 1e-7 %>, c: -1.5e+20 }", "{ a: <%= 1 + 1 %> }", "<%= { a: 1 }.to_json %>"] {
            assert!(matches!(options(value), Ok(FixtureValue::Ruby(_))), "{value}: {:?}", options(value));
        }
    }

    /// PostgreSQL refuses what Rails writes for these, or their text is only known once YAML reads it.
    #[test]
    fn a_fixture_value_no_hstore_holds_is_an_error() {
        for value in ["[1, 2]", "3", "true", "{ a: [<%= 1 + 1 %>] }", "{ a: <%= { b: 1 }.to_json %> }", "{ <%= :a.to_s %>: 1 }",
            "a=>1", "{ a: 10:30 }", "{ a: 012 }", "{ a: 1_000 }", "{ a: 1.0e+3 }", "{ nUlL: 1 }", "{ 1: a, '1': b }", "{ 1.0e+15: a, '1.0e+15': b }",
            "{ a: <%= \"012\" %> }", "{ a: <%= :\":b\" %> }", "{ a: <%= 10 %>:30 }", "\"<%= 'a=>1' %>\"", "<%= 5 %>", "|\n    <%= 1 + 1 %>", "{ a: 2024-01-01 }", "{ a: :b }", "{ 0x1F: a }", "{ a: [10:30] }"] {
            let error = options(value).expect_err(value);
            assert!(error.contains("lamps.yml") && error.contains("one.options: an hstore column holds a mapping"), "{value}: {error}");
        }
    }
}
