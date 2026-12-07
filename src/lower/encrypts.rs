//! ActiveRecord `encrypts :attr, ...` — Rails 7.1–8.1 column-level encryption
//! at rest through `ActiveRecord::Encryption` (AES-256-GCM, PBKDF2-HMAC-SHA256).
//!
//! Claimed spellings: one or more literal symbol/string column names, with an
//! optional keyword hash using only literal values for `deterministic:`,
//! `downcase:`, `support_unencrypted_data:`, `compress:`, and
//! `compression_threshold:`. Any unrecognized option (`key_provider:`,
//! `encryptor:`, `compressor:`, `previous:`, `ignore_case:`, dynamic values),
//! or an attribute already claimed by JSON serialization, is left unclaimed so
//! `encrypts_diagnostics` reports it honestly.

use crate::det::HashSet;
use crate::dialect::{Model, ModelBodyItem};
use crate::expr::{Expr, ExprNode, Literal};
use crate::ident::Symbol;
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

/// Every `encrypts` column declaration in `model` that this pass models.
pub fn encrypts_decls(model: &Model) -> Vec<EncryptsDecl> {
    // An abstract parent's `encrypts` is not propagated into subclasses' schemas yet:
    // decline it so `encrypts_diagnostics` reports it honestly instead of silently dropping it.
    if super::model_to_library::markers::is_abstract_class(model) {
        return Vec::new();
    }
    // If the model defines its own `def self.encrypts`, do not hijack calls to it.
    if model.methods().any(|m| m.receiver == crate::dialect::MethodReceiver::Class && m.name.as_str() == "encrypts") {
        return Vec::new();
    }
    let json_cols = super::serialize::json_serialize_columns(model);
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
        let ExprNode::Send { recv: None, method, args, block: None, .. } = &*expr.node else {
            continue;
        };
        if method.as_str() != "encrypts" || args.is_empty() {
            continue;
        }
        let Some((columns, opts)) = parse_encrypts_args(args) else {
            continue;
        };
        // Decline if any column in this call overlaps JSON/coded serialization:
        // stacking serializers with encryption is not modeled yet.
        if columns.iter().any(|c| json_cols.contains(c) || coded_cols.contains(c) || has_json_cols.contains(c)) {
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

/// Whether `model`'s `encrypts` call at `span` is claimed by this pass.
pub fn claims(model: &Model, span: Span) -> bool {
    encrypts_decls(model).iter().any(|d| d.span == span)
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
        for decl in encrypts_decls(model) {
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
