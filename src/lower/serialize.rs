//! ActiveRecord `serialize :attr, coder: JSON` — schema-less JSON in a
//! column (text/string/json), decoded at the public accessor boundary
//! through [`RoundhouseJsonColumn`](crate) the same way a schema `t.json` column is.
//!
//! `store :attr, coder: JSON` (no accessors) is the same column through
//! Rails' indifferent coder: `load_store` / `dump_store`.
//!
//! Claimed spellings: `coder: JSON`, positional `JSON`, and toplevel
//! `::JSON` (Const path `["", "JSON"]`). Bare YAML `serialize :prefs`,
//! Array/Hash positional classes stay unclaimed. A custom coder class (`coder: Arguments`) is
//! [`coded_serialize_decls`]'s, through the same held value with the class's `load` and `dump`, as are
//! `coder: YAML` and a `type: Array`/`type: Hash` over YAML or JSON, through the runtime's coders.

use crate::det::HashSet;

use crate::dialect::{Model, ModelBodyItem};
use crate::expr::{ExprNode, Literal, LValue};
use crate::ident::Symbol;
use crate::span::Span;

/// A `serialize` declaration this pass fully expands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SerializeDecl {
    pub span: Span,
    pub column: Symbol,
    /// `store :col, coder: JSON`: Rails' `IndifferentCoder` over the JSON coder, a Hash read by a String or a
    /// Symbol, `{}` for nil.
    pub store: bool,
}

/// `serialize :col, coder: Coder` (with `default:` or not), a coder class of the program's or a gem's: the column's
/// text read through `Coder.load` and written through `Coder.dump`, as Rails' `ColumnSerializer` does. Also the
/// stdlib's `coder: YAML` (or `Psych`), and `coder: JSON` with `type: Array`/`type: Hash`, each through a coder of the
/// runtime's (`RoundhouseJsonColumn::YamlCoder` and its siblings), which `coder` then names. Not a bare JSON (that is
/// [`serialize_decls`]'s), a `type:` over an app's coder, or a coder written any other way.
#[derive(Clone, Debug)]
pub struct CodedSerializeDecl {
    pub span: Span,
    pub column: Symbol,
    pub coder: Vec<Symbol>,
    pub default: Option<crate::expr::Expr>,
}

pub fn coded_serialize_decls(model: &Model) -> Vec<CodedSerializeDecl> {
    let json_shadowed = bare_shadowed(model, "JSON");
    let mut out = Vec::new();
    for item in &model.body {
        let ModelBodyItem::Unknown { expr, .. } = item else { continue };
        let ExprNode::Send { recv: None, method, args, block: None, .. } = &*expr.node else { continue };
        if method.as_str() != "serialize" {
            continue;
        }
        let Some((first, rest)) = args.split_first() else { continue };
        let (Some(column), [options]) = (sym_lit(first), rest) else { continue };
        let ExprNode::Hash { entries, .. } = &*options.node else { continue };
        let mut coder = None;
        let mut json = false;
        let mut default = None;
        let mut object_class = None;
        let mut other = false;
        for (key, value) in entries {
            match &*key.node {
                ExprNode::Lit { value: Literal::Sym { value: k } } if k.as_str() == "coder" => match &*value.node {
                    ExprNode::Const { path } => {
                        json = is_json_const(value, json_shadowed);
                        coder = Some(path.clone());
                    }
                    _ => other = true,
                },
                ExprNode::Lit { value: Literal::Sym { value: k } } if k.as_str() == "default" => default = Some(value.clone()),
                ExprNode::Lit { value: Literal::Sym { value: k } } if k.as_str() == "type" => match object_class_of(value, model) {
                    Some(class) => object_class = Some(class),
                    None => other = true,
                },
                _ => other = true,
            }
        }
        let Some(coder) = coder.filter(|_| !other) else { continue };
        // (the stdlib's YAML or Psych, from the top, or bare where the model's nesting does not shadow the name, as
        // `YAML = Args` in its body does; an app's own `MyCoders::YAML` is a coder class)
        let top: Vec<&str> = coder.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect();
        let rooted = coder.first().is_some_and(|s| s.as_str().is_empty());
        let stdlib_yaml = matches!(top.as_slice(), [name @ ("YAML" | "Psych")] if rooted || !bare_shadowed(model, name))
            && !model.singleton_coders.contains(&coder);
        if stdlib_yaml || json {
            // The stdlib's coder, through the runtime's: Rails' `YAMLColumn`, or its `ColumnSerializer` over JSON with
            // a `type:` (a bare `coder: JSON` is [`serialize_decls`]'s). Without a `default:`, which is not modelled
            // over these.
            let Some(runtime) = builtin_coder(stdlib_yaml, object_class) else { continue };
            if default.is_some() {
                continue;
            }
            let coder = vec![Symbol::from("RoundhouseJsonColumn"), Symbol::from(runtime)];
            out.push(CodedSerializeDecl { span: expr.span, column, coder, default: None });
            continue;
        }
        // (a stdlib name the model shadows is the model's constant, an app's coder class if it is one)
        if object_class.is_some() || (rooted && matches!(top.as_slice(), ["YAML" | "Psych" | "JSON"])) {
            continue;
        }
        if matches!(top.as_slice(), [name @ ("YAML" | "Psych" | "JSON")] if !bare_shadowed(model, name)) {
            continue;
        }
        // Not a Proc default that reads its self: Rails calls it with the class as self, the reader here has the record.
        if default.as_ref().is_some_and(|d| proc_reads_self(d)) {
            continue;
        }
        // Not any other expression (a constant, a call): Rails evaluates it once, at the declaration, and the reader
        // here would evaluate it on every read, or pass a constant's Proc to the coder uncalled.
        if default.as_ref().is_some_and(|d| proc_lambda(d).is_none() && !is_literal_value(d)) {
            continue;
        }
        // Only a coder class whose own `load` and `dump` the program defines: one without them Rails builds with
        // `new(attr_name, type)`, and a gem's is not seen here.
        if !model.singleton_coders.contains(&coder) {
            continue;
        }
        out.push(CodedSerializeDecl { span: expr.span, column, coder, default });
    }
    out
}

/// Whether a model reads a column through one of the runtime's coders (`RoundhouseJsonColumn::YamlCoder` and its
/// siblings): Spinel's tree ships `runtime/serialize_coders.rb`, and Psych with it, only then.
pub fn uses_runtime_coder(app: &crate::App) -> bool {
    app.models.iter().any(|m| coded_serialize_decls(m).iter().any(|d| d.coder.first().is_some_and(|s| s.as_str() == "RoundhouseJsonColumn")))
}

/// `type: Array` or `type: Hash` (bare or from the top): the object class Rails' `ColumnSerializer` reads NULL as and
/// checks each value against. Any other class is not modelled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ObjectClass {
    Array,
    Hash,
}

/// Bare `Array` or `Hash` only where the model's nesting does not shadow the name (`Array = Hash` in its body makes
/// `type: Array` a Hash): a shadowed one is not modelled.
fn object_class_of(expr: &crate::expr::Expr, model: &Model) -> Option<ObjectClass> {
    let ExprNode::Const { path } = &*expr.node else { return None };
    let names: Vec<&str> = path.iter().map(|s| s.as_str()).collect();
    let (name, rooted) = match names.as_slice() {
        [name] => (*name, false),
        ["", name] => (*name, true),
        _ => return None,
    };
    if !rooted && bare_shadowed(model, name) {
        return None;
    }
    match name {
        "Array" => Some(ObjectClass::Array),
        "Hash" => Some(ObjectClass::Hash),
        _ => None,
    }
}

/// The runtime coder in `RoundhouseJsonColumn` for a stdlib coder and object class. A JSON coder without a `type:` is
/// not one of these.
fn builtin_coder(yaml: bool, object_class: Option<ObjectClass>) -> Option<&'static str> {
    match (yaml, object_class) {
        (true, None) => Some("YamlCoder"),
        (true, Some(ObjectClass::Array)) => Some("YamlArrayCoder"),
        (true, Some(ObjectClass::Hash)) => Some("YamlHashCoder"),
        (false, Some(ObjectClass::Array)) => Some("JsonArrayCoder"),
        (false, Some(ObjectClass::Hash)) => Some("JsonHashCoder"),
        (false, None) => None,
    }
}

/// A coded `serialize` on a target whose runtime has no `RoundhouseJsonColumn` (every one but the ruby family): the
/// column would read its stored text, so each declaration is an error there.
pub(crate) fn refuse_coded(app: &crate::App, target: &str) -> Vec<crate::diagnostic::Diagnostic> {
    app.models
        .iter()
        .flat_map(|model| {
            coded_serialize_decls(model).into_iter().map(move |decl| {
                crate::diagnostic::Diagnostic::unsupported(
                    decl.span,
                    Some(Symbol::from(target)),
                    "serialize",
                    format!(
                        "`serialize :{}` through a coder class in the body of `{}` is read and written through the coder only on the Ruby family",
                        decl.column.as_str(),
                        model.name.0.as_str()
                    ),
                )
            })
        })
        .collect()
}

/// Every claimed JSON `serialize` in a model body.
pub fn serialize_decls(model: &Model) -> Vec<SerializeDecl> {
    let json_shadowed = bare_shadowed(model, "JSON");
    let mut out = Vec::new();
    for item in &model.body {
        let ModelBodyItem::Unknown { expr, .. } = item else { continue };
        let ExprNode::Send { recv: None, method, args, block: None, .. } = &*expr.node else {
            continue;
        };
        let store = match method.as_str() {
            "serialize" => false,
            // Not the positional coder: `store :col, JSON` is not one of its signatures. Accessors define readers this does not.
            "store" => true,
            _ => continue,
        };
        let Some(column) = args.first().and_then(sym_lit) else { continue };
        let coder = if store { matches!(&args[1..], [hash] if is_coder_json_hash(hash, json_shadowed)) } else { is_json_coder_args(&args[1..], json_shadowed) };
        if !coder {
            continue;
        }
        out.push(SerializeDecl {
            span: expr.span,
            column,
            store,
        });
    }
    out
}

/// Column names claimed by [`serialize_decls`].
pub fn json_serialize_columns(model: &Model) -> HashSet<Symbol> {
    serialize_decls(model).into_iter().map(|d| d.column).collect()
}

/// The ones of them a `store` declares.
pub fn json_store_columns(model: &Model) -> HashSet<Symbol> {
    serialize_decls(model).into_iter().filter(|d| d.store).map(|d| d.column).collect()
}

/// The stdlib constants `serialize` reads by name, as a coder (`JSON`, `YAML`, `Psych`) or a `type:` (`Array`, `Hash`):
/// a constant of the same name in a model's nesting shadows each bare.
pub const SHADOWABLE: &[&str] = &["JSON", "YAML", "Psych", "Array", "Hash"];

/// Whether bare `name` (one of [`SHADOWABLE`]) in `model`'s body names a constant of the model's nesting rather than
/// the stdlib's.
fn bare_shadowed(model: &Model, name: &str) -> bool {
    model.lexical_shadows.iter().any(|s| s.as_str() == name) || body_defines_const(&model.body, model.name.0.as_str(), name)
}

/// Those of [`SHADOWABLE`] a constant path declared in `owner`'s body shadows.
pub(crate) fn bare_names_shadowed(path: &[Symbol], owner: &str) -> Vec<Symbol> {
    SHADOWABLE.iter().filter(|name| const_path_shadows_bare(path, owner, name)).map(|name| Symbol::from(*name)).collect()
}

/// Whether a constant path written in `owner`'s body shadows bare `name`.
///
/// Bare `JSON`, owner-qualified `Owner::JSON` / `A::B::JSON` when `owner`
/// is `A::B`, and absolute `::JSON` all affect bare lookup. Unrelated
/// `Foo::JSON` does not.
pub(crate) fn const_path_shadows_bare(path: &[Symbol], owner: &str, name: &str) -> bool {
    match path {
        [only] if only.as_str() == name => true,
        [root, only] if only.as_str() == name && root.as_str().is_empty() => true,
        _ => {
            let Some(last) = path.last() else { return false };
            if last.as_str() != name {
                return false;
            }
            let owner_parts: Vec<&str> = owner.split("::").filter(|p| !p.is_empty()).collect();
            path.len() == owner_parts.len() + 1
                && path[..owner_parts.len()]
                    .iter()
                    .zip(owner_parts.iter())
                    .all(|(seg, part)| seg.as_str() == *part)
        }
    }
}

/// `JSON = …` / `JSON ||= …` in the model body shadow bare `JSON` / `coder: JSON`, and the same of each of
/// [`SHADOWABLE`]. (A nested `class JSON` / `module JSON` is [`Model::lexical_shadows`]'.)
fn body_defines_const(body: &[ModelBodyItem], owner: &str, name: &str) -> bool {
    body.iter().any(|item| {
        let ModelBodyItem::Unknown { expr, .. } = item else {
            return false;
        };
        match &*expr.node {
            ExprNode::Assign {
                target: LValue::Const { path },
                ..
            }
            | ExprNode::OpAssign {
                target: LValue::Const { path },
                ..
            } => const_path_shadows_bare(path, owner, name),
            _ => false,
        }
    })
}

fn is_json_coder_args(args: &[crate::expr::Expr], json_shadowed: bool) -> bool {
    match args {
        [only] => is_json_const(only, json_shadowed) || is_coder_json_hash(only, json_shadowed),
        _ => false,
    }
}

fn is_coder_json_hash(expr: &crate::expr::Expr, json_shadowed: bool) -> bool {
    let ExprNode::Hash { entries, .. } = &*expr.node else {
        return false;
    };
    if entries.len() != 1 {
        return false;
    }
    let (key, value) = &entries[0];
    matches!(&*key.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "coder")
        && is_json_const(value, json_shadowed)
}

fn is_json_const(expr: &crate::expr::Expr, json_shadowed: bool) -> bool {
    let ExprNode::Const { path } = &*expr.node else {
        return false;
    };
    // Absolute `::JSON` always names the stdlib coder.
    if matches!(
        path.as_slice(),
        [root, name] if root.as_str().is_empty() && name.as_str() == "JSON"
    ) {
        return true;
    }
    // Bare `JSON` only when the model body does not define a shadowing JSON.
    !json_shadowed && matches!(path.as_slice(), [name] if name.as_str() == "JSON")
}

fn sym_lit(expr: &crate::expr::Expr) -> Option<Symbol> {
    match &*expr.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.clone()),
        ExprNode::Lit { value: Literal::Str { value } } => Some(Symbol::from(value.as_str())),
        _ => None,
    }
}

/// A literal, or an Array or Hash of them: a value evaluated anew is the same value.
fn is_literal_value(e: &crate::expr::Expr) -> bool {
    match &*e.node {
        ExprNode::Lit { .. } => true,
        ExprNode::Array { elements, .. } => elements.iter().all(is_literal_value),
        ExprNode::Hash { entries, .. } => entries.iter().all(|(k, v)| is_literal_value(k) && is_literal_value(v)),
        _ => false,
    }
}

/// Stamps each model's [`crate::dialect::Model::singleton_coders`]: the `serialize … coder:` paths that name, as Ruby
/// resolves them from the model's namespace, exactly one class or module of the program with its own `load` and
/// `dump`.
pub fn stamp_singleton_coders(app: &mut crate::App) {
    let has_own = |name: &str| {
        app.library_classes.iter().filter(|c| c.name.0.as_str() == name).any(|c| {
            ["load", "dump"].iter().all(|m| {
                c.methods.iter().any(|d| d.name.as_str() == *m && matches!(d.receiver, crate::dialect::MethodReceiver::Class))
            })
        })
    };
    let known = |name: &str| {
        app.library_classes.iter().any(|c| c.name.0.as_str() == name) || app.models.iter().any(|m| m.name.0.as_str() == name)
    };
    let stamps: Vec<Vec<Vec<Symbol>>> = app
        .models
        .iter()
        .map(|model| {
            let mut found = Vec::new();
            for coder in coder_paths(model) {
                let written: Vec<&str> = coder.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect();
                let rooted = coder.first().is_some_and(|s| s.as_str().is_empty());
                let nesting: Vec<&str> = model.name.0.as_str().split("::").collect();
                let candidates: Vec<String> = if rooted {
                    vec![written.join("::")]
                } else {
                    (0..=nesting.len()).rev().map(|k| nesting[..k].iter().chain(written.iter()).copied().collect::<Vec<_>>().join("::")).collect()
                };
                let present: Vec<&String> = candidates.iter().filter(|c| known(c)).collect();
                if let [only] = present.as_slice()
                    && has_own(only)
                {
                    // (and as later passes may write it, qualified from the model's namespace)
                    let resolved: Vec<Symbol> = only.split("::").map(Symbol::from).collect();
                    if resolved != coder {
                        found.push(resolved);
                    }
                    found.push(coder);
                }
            }
            found
        })
        .collect();
    for (model, found) in app.models.iter_mut().zip(stamps) {
        model.singleton_coders = found;
    }
}

/// The constant path of each `serialize :col, coder: Const` in the body.
fn coder_paths(model: &Model) -> Vec<Vec<Symbol>> {
    let mut out = Vec::new();
    for item in &model.body {
        let ModelBodyItem::Unknown { expr, .. } = item else { continue };
        let ExprNode::Send { recv: None, method, args, .. } = &*expr.node else { continue };
        if method.as_str() != "serialize" {
            continue;
        }
        for arg in args {
            let ExprNode::Hash { entries, .. } = &*arg.node else { continue };
            for (key, value) in entries {
                if let (ExprNode::Lit { value: Literal::Sym { value: k } }, ExprNode::Const { path }) = (&*key.node, &*value.node)
                    && k.as_str() == "coder"
                {
                    out.push(path.clone());
                }
            }
        }
    }
    out
}

/// The Lambda of a Proc default: `-> { … }`, `proc { … }` or `lambda { … }`.
pub(crate) fn proc_lambda(e: &crate::expr::Expr) -> Option<&crate::expr::Expr> {
    match &*e.node {
        ExprNode::Lambda { .. } => Some(e),
        ExprNode::Send { recv: None, method, args, block: Some(block), .. }
            if args.is_empty() && matches!(method.as_str(), "proc" | "lambda") && matches!(&*block.node, ExprNode::Lambda { .. }) =>
        {
            Some(block)
        }
        _ => None,
    }
}

/// Does a Proc default read its self, in its body or a parameter's default?
fn proc_reads_self(e: &crate::expr::Expr) -> bool {
    let Some(lambda) = proc_lambda(e) else { return false };
    let ExprNode::Lambda { body, extra_params, .. } = &*lambda.node else { return false };
    reads_self(body) || extra_params.iter().filter_map(|p| p.default.as_ref()).any(reads_self)
}

/// Does the expression call a method without a receiver, or read or write `self`'s state (`self`, an ivar)?
fn reads_self(e: &crate::expr::Expr) -> bool {
    let writes_ivar = |target: &LValue| matches!(target, LValue::Ivar { .. });
    let here = match &*e.node {
        ExprNode::Send { recv: None, .. } | ExprNode::MethodRef { recv: None, .. } | ExprNode::SelfRef | ExprNode::Ivar { .. } => true,
        ExprNode::Assign { target, .. } | ExprNode::OpAssign { target, .. } => writes_ivar(target),
        _ => false,
    };
    let mut found = here;
    e.node.for_each_child(&mut |c| found = found || reads_self(c));
    found
}
