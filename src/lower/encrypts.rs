//! ActiveRecord `encrypts :attr, ...` — Rails 7.1–8.1 column-level encryption
//! at rest through `ActiveRecord::Encryption` (AES-256-GCM, PBKDF2-HMAC-SHA256).
//!
//! Claimed spellings: one or more literal symbol/string column names backed by
//! `string` or `text` columns, with an optional keyword hash using only literal
//! values for `deterministic:`, `downcase:`, `support_unencrypted_data:`,
//! `compress:`, and `compression_threshold:`. Any unrecognized option
//! (`key_provider:`, `encryptor:`, `compressor:`, `previous:`, `ignore_case:`,
//! dynamic values), non-string/text column (`json`, `jsonb`, `date`, `datetime`,
//! `time`, `interval`, etc.), inherited app-defined `encrypts`, or attribute
//! already claimed by JSON serialization or enums is left unclaimed so
//! `encrypts_diagnostics` reports it honestly.

use crate::det::HashSet;
use crate::dialect::{MethodReceiver, Model, ModelBodyItem};
use crate::expr::{Expr, ExprNode, Literal};
use crate::ident::{ClassId, Symbol};
use crate::schema::{Column, ColumnType, Schema};
use crate::span::Span;

/// One `encrypts` column declaration lowered through `ActiveRecord::Encryption`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EncryptedOpts {
    pub deterministic: bool,
    pub downcase: bool,
    pub support_unencrypted_data: Option<bool>,
    pub compress: bool,
    pub compression_threshold: i64,
}

impl Default for EncryptedOpts {
    fn default() -> Self {
        Self {
            deterministic: false,
            downcase: false,
            support_unencrypted_data: None,
            compress: true,
            compression_threshold: -1,
        }
    }
}

/// A parsed `encrypts` declaration for a single column.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EncryptsDecl {
    pub span: Span,
    pub column: Symbol,
    pub opts: EncryptedOpts,
}

/// Whether `col` can safely store an `ActiveRecord::Encryption` JSON ciphertext
/// envelope. Native JSON/JSONB, temporal (`date`, `datetime`, `time`, `interval`),
/// numeric/boolean/binary/uuid/array/generated columns are refused so they are
/// never silently written in plaintext.
pub(crate) fn is_encryptable_column(col: &Column) -> bool {
    matches!(col.col_type, ColumnType::String { .. } | ColumnType::Text)
        && !col.array
        && col.generated.is_none()
}

/// Stamps [`Model::declined_encrypts`] at the end of ingest for calls that must
/// not be lowered as framework ActiveRecord encryption:
/// - when an extension owns `encrypts`
/// - when an ancestor class or an ancestor's extended module defines `encrypts`
/// - when `app_extension_calls` already marked the call for class-body replay
/// - when any column named by the call is absent from the model's table or is
///   not an encryptable `string`/`text` column
pub fn stamp_declined_encrypts(app: &mut crate::App) {
    let has_extension = app.extensions.attribute_macro("encrypts").is_some();
    let methods = crate::analyze::SourceMethodIndex::new(app);
    let resolver = app.const_resolver.for_sources(&app.sources);

    let mut known_classes: HashSet<String> = HashSet::default();
    let mut model_by_name: crate::det::HashMap<String, usize> = Default::default();
    for (i, m) in app.models.iter().enumerate() {
        let name = m.name.0.as_str().to_string();
        known_classes.insert(name.clone());
        model_by_name.entry(name).or_insert(i);
    }
    let mut lib_by_name: crate::det::HashMap<String, Vec<usize>> = Default::default();
    for (i, lc) in app.library_classes.iter().enumerate() {
        let name = lc.name.0.as_str().to_string();
        known_classes.insert(name.clone());
        lib_by_name.entry(name).or_default().push(i);
    }

    let declined_per_model: Vec<Vec<Span>> = app
        .models
        .iter()
        .map(|model| {
            let ancestor_defines = has_extension
                || ancestor_defines_encrypts(
                    app,
                    model,
                    &methods,
                    &resolver,
                    &known_classes,
                    &model_by_name,
                    &lib_by_name,
                );
            let table = app.schema.tables.get(&model.table.0);
            let mut declined = Vec::new();
            for item in &model.body {
                let ModelBodyItem::Unknown { expr, .. } = item else { continue };
                let ExprNode::Send { recv: None, method, args, block: None, .. } = &*expr.node else {
                    continue;
                };
                if method.as_str() != "encrypts" || args.is_empty() {
                    continue;
                }
                if ancestor_defines
                    || expr.decisions & (crate::expr::REPLAYED_CLASS_BODY | crate::expr::INHERITED_VISIBILITY) != 0
                {
                    declined.push(expr.span);
                    continue;
                }
                if let Some((columns, _)) = parse_encrypts_args(args) {
                    let all_encryptable = table.is_some_and(|t| {
                        columns.iter().all(|col_name| {
                            t.columns.iter().find(|c| c.name == *col_name).is_some_and(is_encryptable_column)
                        })
                    });
                    if !all_encryptable {
                        declined.push(expr.span);
                    }
                }
            }
            declined
        })
        .collect();

    for (model, declined) in app.models.iter_mut().zip(declined_per_model) {
        model.declined_encrypts = declined;
    }
}

/// On the cloned schema used by `model_to_library`, allow NOT NULL encrypted
/// columns to hold `nil` in memory before assignment (without altering DDL on
/// `app.schema`). Reading an unassigned NOT NULL encrypted column then returns
/// `nil` instead of trying to decrypt `""`, presence validations read `nil`,
/// and saving without assigning binds SQL `NULL` so the DB NOT NULL constraint
/// applies cleanly.
pub(crate) fn allow_unset_encrypted_columns(models: &[Model], schema: &mut Schema) {
    for (name, table) in schema.tables.iter_mut() {
        let backing: Vec<&Model> = models.iter().filter(|m| m.table.0 == *name).collect();
        if backing.is_empty() {
            continue;
        }
        for column in table.columns.iter_mut() {
            if column.nullable || column.primary_key || !is_encryptable_column(column) {
                continue;
            }
            if backing.iter().any(|m| encrypts_decls(m).iter().any(|d| d.column == column.name)) {
                column.nullable = true;
            }
        }
    }
}

/// Every valid `encrypts` declaration in `model` in source order (before
/// per-column deduplication).
fn raw_encrypts_decls(model: &Model) -> Vec<EncryptsDecl> {
    // An abstract parent's `encrypts` is not propagated into subclasses' schemas yet:
    // decline it so `encrypts_diagnostics` reports it honestly instead of silently dropping it.
    if super::model_to_library::markers::is_abstract_class(model) {
        return Vec::new();
    }
    // If the model defines its own `def self.encrypts`, do not hijack calls to it.
    if model.methods().any(|m| m.receiver == MethodReceiver::Class && m.name.as_str() == "encrypts") {
        return Vec::new();
    }
    let json_cols = super::serialize::json_serialize_columns(model);
    let json_store_cols = super::serialize::json_store_columns(model);
    let coded_cols: HashSet<Symbol> = super::serialize::coded_serialize_decls(model)
        .into_iter()
        .map(|d| d.column)
        .collect();
    let has_json_cols: HashSet<Symbol> = super::has_json::has_json_decls(&model.body)
        .into_iter()
        .map(|d| d.column)
        .collect();

    let mut out = Vec::new();
    for item in &model.body {
        let ModelBodyItem::Unknown { expr, .. } = item else { continue };
        if expr.decisions & (crate::expr::REPLAYED_CLASS_BODY | crate::expr::INHERITED_VISIBILITY) != 0
            || model.declined_encrypts.contains(&expr.span)
        {
            continue;
        }
        let ExprNode::Send { recv: None, method, args, block: None, .. } = &*expr.node else {
            continue;
        };
        if method.as_str() != "encrypts" || args.is_empty() {
            continue;
        }
        let Some((columns, opts)) = parse_encrypts_args(args) else {
            continue;
        };
        // Decline if any column in this call overlaps JSON/coded serialization
        // or enums: stacking serializers/enums with encryption is not modeled yet.
        if columns.iter().any(|c| {
            json_cols.contains(c)
                || json_store_cols.contains(c)
                || coded_cols.contains(c)
                || has_json_cols.contains(c)
                || model.enums.contains_key(c)
        }) {
            continue;
        }
        for column in columns {
            out.push(EncryptsDecl {
                span: expr.span,
                column,
                opts,
            });
        }
    }
    out
}

/// Every effective `encrypts` column declaration in `model` that this pass models.
/// Repeated declarations for the same column resolve last-declaration-wins so
/// assignment, hydration, deterministic queries, and validations all agree on
/// one option set.
pub fn encrypts_decls(model: &Model) -> Vec<EncryptsDecl> {
    let raw = raw_encrypts_decls(model);
    let mut out: Vec<EncryptsDecl> = Vec::with_capacity(raw.len());
    for decl in raw {
        if let Some(existing) = out.iter_mut().find(|d| d.column == decl.column) {
            *existing = decl;
        } else {
            out.push(decl);
        }
    }
    out
}

/// Whether `model`'s `encrypts` call at `span` is claimed by this pass.
pub fn claims(model: &Model, span: Span) -> bool {
    raw_encrypts_decls(model).iter().any(|d| d.span == span)
}

/// Column names claimed by [`encrypts_decls`].
pub fn encrypted_columns(model: &Model) -> HashSet<Symbol> {
    encrypts_decls(model).into_iter().map(|d| d.column).collect()
}

/// Deterministic `encrypts` declarations on `model` (eligible for `where` value encryption).
pub fn deterministic_encrypts_decls(model: &Model) -> Vec<EncryptsDecl> {
    encrypts_decls(model)
        .into_iter()
        .filter(|d| d.opts.deterministic)
        .collect()
}

/// On targets without `runtime/active_record_encryption.rb` (every target outside
/// the Ruby family and Spinel), refuse each modeled `encrypts` call so columns
/// are never silently written in plaintext.
pub(crate) fn refuse_non_ruby(app: &crate::App, target: &str) -> Vec<crate::diagnostic::Diagnostic> {
    let mut seen = HashSet::default();
    let mut out = Vec::new();
    for model in &app.models {
        for decl in raw_encrypts_decls(model) {
            if !seen.insert(decl.span) {
                continue;
            }
            out.push(crate::diagnostic::Diagnostic::unsupported(
                decl.span,
                Some(Symbol::from(target)),
                "encrypts",
                format!(
                    "`encrypts :{}` in the body of `{}` is encrypted only on the Ruby family and Spinel",
                    decl.column.as_str(),
                    model.name.0.as_str()
                ),
            ));
        }
    }
    out
}

fn ancestor_defines_encrypts(
    app: &crate::App,
    model: &Model,
    methods: &crate::analyze::SourceMethodIndex<'_>,
    resolver: &crate::analyze::ConstResolver,
    known_classes: &HashSet<String>,
    model_by_name: &crate::det::HashMap<String, usize>,
    lib_by_name: &crate::det::HashMap<String, Vec<usize>>,
) -> bool {
    let Some(first_parent) = &model.parent else {
        return false;
    };
    let mut current = resolve_class_name(model.name.0.as_str(), first_parent.0.as_str(), known_classes)
        .unwrap_or_else(|| first_parent.0.as_str().trim_start_matches("::").to_string());
    let mut visited: HashSet<String> = HashSet::default();

    loop {
        if !visited.insert(current.clone()) {
            return false;
        }
        let current_id = ClassId(Symbol::from(current.as_str()));
        if methods.class_method(&current_id, "encrypts") {
            return true;
        }
        if let Some(&idx) = model_by_name.get(&current) {
            let ancestor = &app.models[idx];
            if body_extends_encrypts(
                ancestor.name.0.as_str(),
                ancestor.body.iter().filter_map(|item| match item {
                    ModelBodyItem::Unknown { expr, .. } => Some(expr),
                    _ => None,
                }),
                methods,
                resolver,
                known_classes,
            ) {
                return true;
            }
            if let Some(next_parent) = &ancestor.parent {
                current = resolve_class_name(ancestor.name.0.as_str(), next_parent.0.as_str(), known_classes)
                    .unwrap_or_else(|| next_parent.0.as_str().trim_start_matches("::").to_string());
                continue;
            }
            return false;
        }
        if let Some(indices) = lib_by_name.get(&current) {
            let mut next: Option<String> = None;
            for &idx in indices {
                let lc = &app.library_classes[idx];
                if body_extends_encrypts(
                    lc.name.0.as_str(),
                    lc.unknown_calls.iter(),
                    methods,
                    resolver,
                    known_classes,
                ) {
                    return true;
                }
                if next.is_none()
                    && let Some(p) = &lc.parent
                {
                    next = Some(
                        resolve_class_name(lc.name.0.as_str(), p.0.as_str(), known_classes)
                            .unwrap_or_else(|| p.0.as_str().trim_start_matches("::").to_string()),
                    );
                }
            }
            if let Some(next_parent) = next {
                current = next_parent;
                continue;
            }
        }
        return false;
    }
}

fn body_extends_encrypts<'a>(
    owner: &str,
    exprs: impl Iterator<Item = &'a Expr>,
    methods: &crate::analyze::SourceMethodIndex<'_>,
    resolver: &crate::analyze::ConstResolver,
    known_classes: &HashSet<String>,
) -> bool {
    for expr in exprs {
        let ExprNode::Send { recv, method, args, block: None, .. } = &*expr.node else {
            continue;
        };
        if method.as_str() != "extend"
            || !recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef))
        {
            continue;
        }
        for arg in args {
            let ExprNode::Const { path } = &*arg.node else { continue };
            let resolved = resolver
                .namespace(arg.span, path)
                .cloned()
                .or_else(|| {
                    let joined = path_string(path);
                    resolve_class_name(owner, &joined, known_classes).map(|n| ClassId(Symbol::from(n.as_str())))
                });
            if let Some(mod_id) = resolved
                && methods.instance_method(&mod_id, "encrypts")
            {
                return true;
            }
        }
    }
    false
}

fn path_string(path: &[Symbol]) -> String {
    let rooted = path.first().is_some_and(|s| s.as_str().is_empty());
    let parts: Vec<&str> = path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect();
    if rooted {
        format!("::{}", parts.join("::"))
    } else {
        parts.join("::")
    }
}

fn resolve_class_name(owner: &str, written: &str, known: &HashSet<String>) -> Option<String> {
    let rooted = written.starts_with("::");
    let trimmed = written.trim_start_matches("::");
    if !rooted {
        let mut scope = owner;
        loop {
            let candidate = format!("{scope}::{trimmed}");
            if known.contains(&candidate) {
                return Some(candidate);
            }
            match scope.rfind("::") {
                Some(at) => scope = &scope[..at],
                None => break,
            }
        }
    }
    known.contains(trimmed).then(|| trimmed.to_string())
}

fn parse_encrypts_args(args: &[Expr]) -> Option<(Vec<Symbol>, EncryptedOpts)> {
    let (col_args, opts) = match args.last() {
        Some(last) if matches!(&*last.node, ExprNode::Hash { .. }) => {
            (&args[..args.len() - 1], parse_options(last)?)
        }
        _ => (args, EncryptedOpts::default()),
    };
    if col_args.is_empty() {
        return None;
    }
    let mut columns = Vec::with_capacity(col_args.len());
    for arg in col_args {
        columns.push(sym_or_str_lit(arg)?);
    }
    Some((columns, opts))
}

fn parse_options(expr: &Expr) -> Option<EncryptedOpts> {
    let ExprNode::Hash { entries, .. } = &*expr.node else {
        return None;
    };
    let mut opts = EncryptedOpts::default();
    for (key, value) in entries {
        let ExprNode::Lit { value: Literal::Sym { value: k } } = &*key.node else {
            return None;
        };
        match k.as_str() {
            "deterministic" => {
                let ExprNode::Lit { value: Literal::Bool { value: b } } = &*value.node else {
                    return None;
                };
                opts.deterministic = *b;
            }
            "downcase" => {
                let ExprNode::Lit { value: Literal::Bool { value: b } } = &*value.node else {
                    return None;
                };
                opts.downcase = *b;
            }
            "support_unencrypted_data" => match &*value.node {
                ExprNode::Lit { value: Literal::Bool { value: b } } => {
                    opts.support_unencrypted_data = Some(*b);
                }
                ExprNode::Lit { value: Literal::Nil } => {
                    opts.support_unencrypted_data = None;
                }
                _ => return None,
            },
            "compress" => {
                let ExprNode::Lit { value: Literal::Bool { value: b } } = &*value.node else {
                    return None;
                };
                opts.compress = *b;
            }
            "compression_threshold" => {
                let ExprNode::Lit { value: Literal::Int { value: n } } = &*value.node else {
                    return None;
                };
                if *n < 0 {
                    return None;
                }
                opts.compression_threshold = *n;
            }
            _ => return None,
        }
    }
    Some(opts)
}

fn sym_or_str_lit(expr: &Expr) -> Option<Symbol> {
    match &*expr.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.clone()),
        ExprNode::Lit { value: Literal::Str { value } } => Some(Symbol::from(value.as_str())),
        _ => None,
    }
}
