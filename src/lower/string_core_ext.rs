//! String core-ext grounding, one table.
//!
//! `(name, receiver shape, arity, runtime receiver, runtime name)` for
//! `humanize`, `titleize`/`titlecase`, `upcase_first`,
//! `downcase_first`, `underscore`, `demodulize`,
//! `singularize`, `camelize`/`camelcase`, `classify`, `dasherize`,
//! `deconstantize`, `foreign_key`, `remove`, `strip_heredoc`,
//! `ordinalize`, and `parameterize`. The bodies stay in
//! `runtime/ruby/active_support_inflections.rb` and
//! `runtime/ruby/inflector_ext.rb` (`Inflector.parameterize`); this
//! pass only rewrites the call. `tableize` has no runtime body, so
//! analysis refuses it (`String extension`) instead of typing it as a
//! String.
//!
//! `parameterize` stays on model and library class `def` bodies and
//! unknown model-body expressions. The fused view walk does not apply that row, which is
//! what the old pass did.

use crate::app::App;
use crate::expr::{Expr, ExprNode, Literal};
use crate::ident::Symbol;
use crate::ty::Ty;

/// Receiver the analyzer must have stamped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReceiverShape {
    /// Exactly `Ty::Str`. `parameterize` does not accept `String | nil`.
    String,
    /// `Ty::Str`, or a union of only `Str` and `Nil` that contains `Str`.
    StringOrNil,
    /// Exactly `Ty::Int`.
    Int,
}

impl ReceiverShape {
    fn matches(self, ty: Option<&Ty>) -> bool {
        match self {
            ReceiverShape::String => matches!(ty, Some(Ty::Str)),
            ReceiverShape::Int => matches!(ty, Some(Ty::Int)),
            ReceiverShape::StringOrNil => match ty {
                Some(Ty::Str) => true,
                Some(Ty::Union { variants }) => {
                    variants.iter().any(|v| matches!(v, Ty::Str))
                        && variants.iter().all(|v| matches!(v, Ty::Str | Ty::Nil))
                }
                _ => false,
            },
        }
    }
}

/// Where a row is grounded. The fused hook walk, the fused view walk,
/// and the controller retype share `Fused`. `parameterize` is
/// `ModelBodies` only, so a view keeps the call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Site {
    Fused,
    ModelBodies,
}

/// One string core-ext method.
struct StringCoreExt {
    name: &'static str,
    receiver: ReceiverShape,
    arity: usize,
    runtime_receiver: &'static [&'static str],
    runtime_name: &'static str,
    site: Site,
    /// Inflection rows stamp `Ty::Str`. `parameterize` left the analyzer's type.
    stamp_string: bool,
    /// Where a Regexp argument goes instead: a ruby-family runtime, as no strict target replaces by Regexp.
    on_regexp: Option<(&'static [&'static str], &'static str)>,
}

/// The string family. Names are not repeated in the rewrite.
const STRING_CORE_EXT: &[StringCoreExt] = &[
    StringCoreExt {
        name: "humanize",
        receiver: ReceiverShape::StringOrNil,
        arity: 0,
        runtime_receiver: &["ActiveSupport"],
        runtime_name: "humanize",
        site: Site::Fused,
        stamp_string: true,
        on_regexp: None,
    },
    StringCoreExt {
        name: "titleize",
        receiver: ReceiverShape::StringOrNil,
        arity: 0,
        runtime_receiver: &["ActiveSupport"],
        runtime_name: "titleize",
        site: Site::Fused,
        stamp_string: true,
        on_regexp: None,
    },
    StringCoreExt {
        name: "underscore",
        receiver: ReceiverShape::StringOrNil,
        arity: 0,
        runtime_receiver: &["ActiveSupport"],
        runtime_name: "underscore",
        site: Site::Fused,
        stamp_string: true,
        on_regexp: None,
    },
    StringCoreExt {
        name: "demodulize",
        receiver: ReceiverShape::StringOrNil,
        arity: 0,
        runtime_receiver: &["ActiveSupport"],
        runtime_name: "demodulize",
        site: Site::Fused,
        stamp_string: true,
        on_regexp: None,
    },
    StringCoreExt {
        name: "singularize",
        receiver: ReceiverShape::StringOrNil,
        arity: 0,
        runtime_receiver: &["ActiveSupport"],
        runtime_name: "singularize",
        site: Site::Fused,
        stamp_string: true,
        on_regexp: None,
    },
    StringCoreExt {
        name: "upcase_first",
        receiver: ReceiverShape::StringOrNil,
        arity: 0,
        runtime_receiver: &["ActiveSupport"],
        runtime_name: "upcase_first",
        site: Site::Fused,
        stamp_string: true,
        on_regexp: None,
    },
    StringCoreExt {
        name: "downcase_first",
        receiver: ReceiverShape::StringOrNil,
        arity: 0,
        runtime_receiver: &["ActiveSupport"],
        runtime_name: "downcase_first",
        site: Site::Fused,
        stamp_string: true,
        on_regexp: None,
    },
    // Rails' alias of `titleize`, its own runtime method so a nil
    // receiver's error names `titlecase`, as Rails' does.
    StringCoreExt {
        name: "titlecase",
        receiver: ReceiverShape::StringOrNil,
        arity: 0,
        runtime_receiver: &["ActiveSupport"],
        runtime_name: "titlecase",
        site: Site::Fused,
        stamp_string: true,
        on_regexp: None,
    },
    // The String methods over the `ActiveSupport::Inflector` bodies: nil
    // raises in the runtime, as it does in Rails.
    StringCoreExt {
        name: "camelize",
        receiver: ReceiverShape::StringOrNil,
        arity: 0,
        runtime_receiver: &["ActiveSupport"],
        runtime_name: "camelize",
        site: Site::Fused,
        stamp_string: true,
        on_regexp: None,
    },
    // Rails' alias of `camelize`, its own runtime method for the same
    // reason as `titlecase`.
    StringCoreExt {
        name: "camelcase",
        receiver: ReceiverShape::StringOrNil,
        arity: 0,
        runtime_receiver: &["ActiveSupport"],
        runtime_name: "camelcase",
        site: Site::Fused,
        stamp_string: true,
        on_regexp: None,
    },
    StringCoreExt {
        name: "classify",
        receiver: ReceiverShape::StringOrNil,
        arity: 0,
        runtime_receiver: &["ActiveSupport"],
        runtime_name: "classify",
        site: Site::Fused,
        stamp_string: true,
        on_regexp: None,
    },
    StringCoreExt {
        name: "dasherize",
        receiver: ReceiverShape::StringOrNil,
        arity: 0,
        runtime_receiver: &["ActiveSupport"],
        runtime_name: "dasherize",
        site: Site::Fused,
        stamp_string: true,
        on_regexp: None,
    },
    StringCoreExt {
        name: "deconstantize",
        receiver: ReceiverShape::StringOrNil,
        arity: 0,
        runtime_receiver: &["ActiveSupport"],
        runtime_name: "deconstantize",
        site: Site::Fused,
        stamp_string: true,
        on_regexp: None,
    },
    StringCoreExt {
        name: "foreign_key",
        receiver: ReceiverShape::StringOrNil,
        arity: 0,
        runtime_receiver: &["ActiveSupport"],
        runtime_name: "foreign_key",
        site: Site::Fused,
        stamp_string: true,
        on_regexp: None,
    },
    // ActiveSupport's `String#remove` takes one or more patterns; the
    // runtime helper takes one. Multi-arg calls stay dynamic.
    StringCoreExt {
        name: "remove",
        receiver: ReceiverShape::StringOrNil,
        arity: 1,
        runtime_receiver: &["ActiveSupport"],
        runtime_name: "remove",
        site: Site::Fused,
        stamp_string: true,
        on_regexp: Some((&["Inflector"], "remove_matches")),
    },
    StringCoreExt {
        name: "strip_heredoc",
        receiver: ReceiverShape::StringOrNil,
        arity: 0,
        runtime_receiver: &["ActiveSupport"],
        runtime_name: "strip_heredoc",
        site: Site::Fused,
        stamp_string: true,
        on_regexp: None,
    },
    StringCoreExt {
        name: "ordinalize",
        receiver: ReceiverShape::Int,
        arity: 0,
        runtime_receiver: &["ActiveSupport", "Inflector"],
        runtime_name: "ordinalize",
        site: Site::Fused,
        stamp_string: true,
        on_regexp: None,
    },
    // Zero-arg `String#parameterize` → `Inflector.parameterize(recv)`.
    // Untyped receivers stay verbatim.
    StringCoreExt {
        name: "parameterize",
        receiver: ReceiverShape::String,
        arity: 0,
        runtime_receiver: &["Inflector"],
        runtime_name: "parameterize",
        site: Site::ModelBodies,
        stamp_string: false,
        on_regexp: None,
    },
];

/// The no-argument rows that name nothing but an inflection. Not `classify` or `foreign_key`: a reflection answers those
/// too, so a receiver of no settled type may be one.
pub(crate) const INFLECTION_ONLY_NAMES: &[&str] = &[
    "humanize", "titleize", "titlecase", "underscore", "demodulize", "singularize", "upcase_first", "downcase_first",
    "camelize", "camelcase", "dasherize", "deconstantize", "strip_heredoc",
];

/// Model methods and unknown model-body expressions. A block-form
/// callback spliced from a concern is still `Unknown` here (lobsters'
/// `after_initialize` / `TypeID.new(self.class.to_s.parameterize)`).
pub fn apply_parameterize_grounding(app: &mut App) {
    // Not the models alone: a library class's method is a body too (mission_control's
    // `IdentifiedByName#id`, `name.parameterize`, which raised NoMethodError as lobsters' Spinel build booted).
    for class in &mut app.library_classes {
        for method in class.methods_mut() {
            walk(&mut method.body, Site::ModelBodies);
        }
    }
    for model in &mut app.models {
        for item in &mut model.body {
            match item {
                crate::dialect::ModelBodyItem::Method { method, .. } => {
                    walk(&mut method.body, Site::ModelBodies);
                }
                crate::dialect::ModelBodyItem::Unknown { expr, .. } => {
                    walk(expr, Site::ModelBodies);
                }
                _ => {}
            }
        }
    }
}

/// The same grounding over a body a later pass retyped. The controller
/// lowering runs it after the typed-params rewrite turns `helper[:field]`
/// (untyped) into `helper.field` (String).
pub(crate) fn ground_in_place(expr: &mut Expr) -> bool {
    let mut changed = false;
    walk_flag(expr, Site::Fused, &mut changed);
    changed
}

fn walk(expr: &mut Expr, site: Site) {
    let mut changed = false;
    walk_flag(expr, site, &mut changed);
}

fn walk_flag(expr: &mut Expr, site: Site, changed: &mut bool) {
    expr.node
        .for_each_child_mut(&mut |child| walk_flag(child, site, changed));
    *changed |= rewrite_node(expr, site);
}

/// Fused hook and view walks. Both see the `Site::Fused` rows.
pub(crate) fn rewrite_fused_node(expr: &mut Expr) -> bool {
    rewrite_node(expr, Site::Fused)
}

/// ActiveSupport's underscore-style aliases of a String's own predicates.
/// Known Strings use the core method directly. Spinel also installs these
/// aliases on String for calls that retain the original method name.
pub(crate) const STRING_ALIASES: &[(&str, &str)] = &[("starts_with?", "start_with?"), ("ends_with?", "end_with?")];

fn only_reads(e: &Expr) -> bool {
    let mut children = true;
    e.node.for_each_child(&mut |child| children &= only_reads(child));
    children
        && matches!(
            &*e.node,
            ExprNode::Lit { .. } | ExprNode::Var { .. } | ExprNode::Ivar { .. } | ExprNode::Const { .. } | ExprNode::SelfRef
                | ExprNode::Hash { .. } | ExprNode::Array { .. }
        )
}

/// `given.with_defaults(b: 2)` as `{ b: 2 }.merge(given)`, which is what Rails does and Spinel has.
fn rewrite_with_defaults(expr: &mut Expr) -> bool {
    let ExprNode::Send { recv: Some(receiver), method, args, block: None, .. } = &mut *expr.node else { return false };
    let [defaults] = args.as_mut_slice() else { return false };
    let is_hash = |e: &Expr| matches!(e.ty, Some(Ty::Hash { .. }));
    // Not where either runs code: the defaults now come first.
    if method.as_str() != "with_defaults" || !is_hash(receiver) || !is_hash(defaults) || !only_reads(receiver) || !only_reads(defaults) {
        return false;
    }
    *method = Symbol::from("merge");
    std::mem::swap(receiver, defaults);
    if let ExprNode::Hash { kwargs, .. } = &mut *receiver.node {
        *kwargs = false;
    }
    true
}

fn rewrite_alias(expr: &mut Expr) -> bool {
    let ExprNode::Send { recv: Some(receiver), method, block: None, .. } = &mut *expr.node else {
        return false;
    };
    let Some((_, core)) = STRING_ALIASES.iter().find(|(alias, _)| *alias == method.as_str()) else {
        return false;
    };
    if !ReceiverShape::StringOrNil.matches(receiver.ty.as_ref()) {
        return false;
    }
    *method = Symbol::from(*core);
    true
}

/// `parameterize(separator: "_")`, `humanize(capitalize: false)`, `titleize(keep_id_suffix: true)`: the options in the
/// runtime's order, Rails' defaults for the ones not given.
fn rewrite_with_keywords(expr: &mut Expr) -> bool {
    let span = expr.span;
    let ExprNode::Send { recv: Some(receiver), method, args, block: None, .. } = &*expr.node else { return false };
    let (target, options): (&str, &[(&str, Literal)]) = match method.as_str() {
        "parameterize" => ("parameterize_with", &[("separator", Literal::Str { value: "-".to_string() }), ("preserve_case", Literal::Bool { value: false })]),
        "humanize" => ("humanize_with", &[("capitalize", Literal::Bool { value: true }), ("keep_id_suffix", Literal::Bool { value: false })]),
        "titleize" | "titlecase" => ("titleize_with", &[("keep_id_suffix", Literal::Bool { value: false })]),
        _ => return false,
    };
    let [given] = args.as_slice() else { return false };
    // Not a Hash in braces, which these methods refuse.
    let ExprNode::Hash { entries, kwargs: true } = &*given.node else { return false };
    // Two that are not literals: given in another order, they would be read in the runtime's.
    let reordered = entries.len() > 1 && !entries.iter().all(|(_, v)| matches!(&*v.node, ExprNode::Lit { .. }));
    if !ReceiverShape::String.matches(receiver.ty.as_ref()) || entries.is_empty() || reordered {
        return false;
    }
    let mut values: Vec<Expr> = Vec::new();
    for (name, default) in options {
        // The last of two, as Ruby reads them.
        let written = entries.iter().rev().find(|(k, _)| matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == *name));
        let value = match written {
            Some((_, value)) => value.clone(),
            None => Expr::new(span, ExprNode::Lit { value: default.clone() }),
        };
        let wanted = match default {
            Literal::Bool { .. } => matches!(&*value.node, ExprNode::Lit { value: Literal::Bool { .. } }) || value.ty == Some(Ty::Bool),
            _ => matches!(&*value.node, ExprNode::Lit { value: Literal::Str { .. } }) || value.ty == Some(Ty::Str),
        };
        if !wanted {
            return false;
        }
        values.push(value);
    }
    // `locale:`, or a key that is no option's.
    if entries.iter().any(|(k, _)| !matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if options.iter().any(|(name, _)| *name == value.as_str()))) {
        return false;
    }
    let args = std::iter::once(receiver.clone()).chain(values).collect();
    *expr.node = ExprNode::Send {
        recv: Some(Expr::new(span, ExprNode::Const { path: vec![Symbol::from("Inflector")] })),
        method: Symbol::from(target),
        args,
        block: None,
        parenthesized: true,
    };
    expr.ty = Some(Ty::Str);
    true
}

/// `"Name".camelize(:lower)`, `foreign_key(false)` and `remove(a, b)`: the forms past a row's one arity.
fn rewrite_with_options(expr: &mut Expr) -> bool {
    let span = expr.span;
    let ExprNode::Send { recv: Some(receiver), method, args, block: None, .. } = &mut *expr.node else {
        return false;
    };
    // Not a nilable receiver: these runtime bodies would answer "" where Rails raises.
    if !ReceiverShape::String.matches(receiver.ty.as_ref()) {
        return false;
    }
    let lit = |value: bool| Expr::new(span, ExprNode::Lit { value: Literal::Bool { value } });
    let (name, option) = match (method.as_str(), args.as_slice()) {
        ("camelize" | "camelcase", [a]) => match &*a.node {
            ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "lower" => ("camelize", lit(false)),
            ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "upper" => ("camelize", lit(true)),
            _ => return false,
        },
        ("foreign_key", [a]) if matches!(a.ty, Some(Ty::Bool)) => ("foreign_key", a.clone()),
        ("remove", [_, _, ..])
            // Patterns written out: nested, a later argument would be read after the first removal.
            if args.iter().all(|a| matches!(&*a.node, ExprNode::Lit { .. }))
                && args.iter().all(|a| matches!(&a.ty, Some(Ty::Str)) || matches!(&a.ty, Some(Ty::Class { id, .. }) if id.0.as_str() == "Regexp")) =>
        {
            let mut removed = receiver.clone();
            for pattern in args.drain(..) {
                removed = Expr::new(
                    span,
                    ExprNode::Send { recv: Some(removed), method: method.clone(), args: vec![pattern], block: None, parenthesized: true },
                );
                rewrite_node(&mut removed, Site::Fused);
            }
            *expr = removed;
            return true;
        }
        _ => return false,
    };
    let path = ["ActiveSupport", "Inflector"].into_iter().map(Symbol::from).collect();
    let args = vec![receiver.clone(), option];
    *expr.node = ExprNode::Send {
        recv: Some(Expr::new(span, ExprNode::Const { path })),
        method: Symbol::from(name),
        args,
        block: None,
        parenthesized: true,
    };
    expr.ty = Some(Ty::Str);
    true
}

fn rewrite_node(expr: &mut Expr, site: Site) -> bool {
    if rewrite_with_keywords(expr) || site == Site::Fused && (rewrite_alias(expr) || rewrite_with_options(expr) || rewrite_with_defaults(expr)) {
        return true;
    }
    let Some(matched) = match_rule(expr, site) else {
        return false;
    };
    *expr.node = ExprNode::Send {
        recv: Some(Expr::new(expr.span, ExprNode::Const { path: matched.path })),
        method: matched.method,
        args: matched.args,
        block: None,
        parenthesized: true,
    };
    if matched.stamp_string {
        expr.ty = Some(Ty::Str);
    }
    true
}

struct Matched {
    path: Vec<Symbol>,
    method: Symbol,
    args: Vec<Expr>,
    stamp_string: bool,
}

/// The method of a call that lowers to a ruby-family-only runtime body because it passes a Regexp (`on_regexp`).
pub(crate) fn regexp_call_on_ruby_family_only(expr: &Expr) -> Option<&'static str> {
    let ExprNode::Send { recv: Some(receiver), method, args, block: None, .. } = &*expr.node else { return None };
    // `diagnose` runs after this pass on an emit, where the call already names the runtime body.
    if let ExprNode::Const { path } = &*receiver.node
        && let Some(rule) = STRING_CORE_EXT.iter().find(|rule| {
            rule.on_regexp.is_some_and(|(to, name)| name == method.as_str() && path.iter().map(Symbol::as_str).eq(to.iter().copied()))
        })
    {
        return Some(rule.name);
    }
    let rule = STRING_CORE_EXT.iter().find(|rule| {
        rule.name == method.as_str() && rule.on_regexp.is_some() && args.len() == rule.arity && rule.receiver.matches(receiver.ty.as_ref())
    })?;
    args.iter().any(|a| matches!(&a.ty, Some(Ty::Class { id, .. }) if id.0.as_str() == "Regexp")).then_some(rule.name)
}

/// Whether [`ground_in_place`] grounds `expr` (a call) once its
/// receiver is typed `String`: one of the String rows, at its arity.
pub(crate) fn grounds_on_a_string(expr: &Expr) -> bool {
    let mut typed = expr.clone();
    let ExprNode::Send { recv: Some(receiver), .. } = &mut *typed.node else {
        return false;
    };
    receiver.ty = Some(Ty::Str);
    match_rule(&typed, Site::Fused).is_some()
}

fn match_rule(expr: &Expr, site: Site) -> Option<Matched> {
    let ExprNode::Send {
        recv: Some(receiver),
        method,
        args,
        block: None,
        ..
    } = &*expr.node
    else {
        return None;
    };
    let name = method.as_str();
    let rule = STRING_CORE_EXT
        .iter()
        // A row of the models' walk holds in a view and a controller too; theirs waits there for its receiver's type.
        .find(|rule| rule.name == name && (rule.site == site || rule.site == Site::ModelBodies))?;
    if args.len() != rule.arity || !rule.receiver.matches(receiver.ty.as_ref()) {
        return None;
    }
    let mut grounded = Vec::with_capacity(1 + args.len());
    grounded.push(receiver.clone());
    grounded.extend(args.iter().cloned());
    let regexp_arg = args.iter().any(|a| matches!(&a.ty, Some(Ty::Class { id, .. }) if id.0.as_str() == "Regexp"));
    let (runtime_receiver, runtime_name) = match rule.on_regexp {
        Some(target) if regexp_arg => target,
        _ => (rule.runtime_receiver, rule.runtime_name),
    };
    let method = if runtime_name == name {
        method.clone()
    } else {
        Symbol::from(runtime_name)
    };
    Some(Matched {
        path: runtime_receiver
            .iter()
            .copied()
            .map(Symbol::from)
            .collect(),
        method,
        args: grounded,
        stamp_string: rule.stamp_string,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const NAMES: &[&str] = &[
        "humanize",
        "titleize",
        "underscore",
        "demodulize",
        "singularize",
        "titlecase",
        "upcase_first",
        "downcase_first",
        "camelize",
        "camelcase",
        "classify",
        "dasherize",
        "deconstantize",
        "foreign_key",
        "remove",
        "strip_heredoc",
        "ordinalize",
        "parameterize",
    ];

    #[test]
    fn names_are_the_string_family_once() {
        let mut seen = std::collections::BTreeSet::new();
        for rule in STRING_CORE_EXT {
            assert!(seen.insert(rule.name), "duplicate row {}", rule.name);
            assert!(!rule.runtime_name.is_empty(), "{}", rule.name);
            assert!(!rule.runtime_receiver.is_empty(), "{}", rule.name);
        }
        assert_eq!(seen, NAMES.iter().copied().collect());
    }

    #[test]
    fn the_rewrite_does_not_hardcode_a_name() {
        let src = include_str!("string_core_ext.rs");
        let body = src
            .split_once("fn match_rule")
            .expect("match_rule")
            .1
            .split_once("\n#[cfg(test)]")
            .expect("tests")
            .0;
        let fused = include_str!("fused.rs");
        for name in NAMES {
            let needle = format!("\"{name}\"");
            assert!(!body.contains(&needle), "{name} is hardcoded in match_rule");
            assert!(!fused.contains(&needle), "fused hardcodes {name}");
        }
        assert!(
            !std::path::Path::new(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/src/lower/parameterize.rs"
            ))
            .exists()
        );
        assert!(
            !std::path::Path::new(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/src/lower/string_inflections.rs"
            ))
            .exists()
        );
    }

    fn call(receiver_ty: Option<Ty>, method: &str, arity: usize) -> Expr {
        let span = crate::span::Span::synthetic();
        let mut receiver = Expr::new(
            span,
            ExprNode::Lit {
                value: crate::expr::Literal::Str { value: "x".into() },
            },
        );
        receiver.ty = receiver_ty.clone();
        let args = (0..arity)
            .map(|_| {
                Expr::new(
                    span,
                    ExprNode::Lit {
                        value: crate::expr::Literal::Str { value: "-".into() },
                    },
                )
            })
            .collect();
        let mut expr = Expr::new(
            span,
            ExprNode::Send {
                recv: Some(receiver),
                method: Symbol::from(method),
                args,
                block: None,
                parenthesized: false,
            },
        );
        expr.ty = receiver_ty;
        expr
    }

    fn const_path(expr: &Expr) -> Option<Vec<String>> {
        let ExprNode::Send {
            recv: Some(recv), ..
        } = &*expr.node
        else {
            return None;
        };
        let ExprNode::Const { path } = &*recv.node else {
            return None;
        };
        Some(path.iter().map(|s| s.as_str().to_string()).collect())
    }

    #[test]
    fn rows_ground_on_their_walk_only() {
        let mut humanize = call(Some(Ty::Str), "humanize", 0);
        assert!(rewrite_node(&mut humanize, Site::Fused));
        assert_eq!(
            const_path(&humanize).as_deref(),
            Some(&["ActiveSupport".to_string()][..])
        );
        assert_eq!(humanize.ty, Some(Ty::Str));

        let mut nullable = call(
            Some(Ty::Union {
                variants: vec![Ty::Str, Ty::Nil].into(),
            }),
            "humanize",
            0,
        );
        assert!(rewrite_node(&mut nullable, Site::Fused));

        let mut ordinal = call(Some(Ty::Int), "ordinalize", 0);
        assert!(rewrite_node(&mut ordinal, Site::Fused));
        assert_eq!(
            const_path(&ordinal).as_deref(),
            Some(&["ActiveSupport".to_string(), "Inflector".to_string()][..])
        );

        // An alias keeps its own name, so the runtime's nil error can name it.
        let mut camelcase = call(Some(Ty::Str), "camelcase", 0);
        assert!(rewrite_node(&mut camelcase, Site::Fused));
        assert_eq!(
            const_path(&camelcase).as_deref(),
            Some(&["ActiveSupport".to_string()][..])
        );
        assert!(
            matches!(&*camelcase.node, ExprNode::Send { method, .. } if method.as_str() == "camelcase")
        );
        let mut titlecase = call(Some(Ty::Str), "titlecase", 0);
        assert!(rewrite_node(&mut titlecase, Site::Fused));
        assert!(
            matches!(&*titlecase.node, ExprNode::Send { method, .. } if method.as_str() == "titlecase")
        );
        assert_eq!(
            const_path(&titlecase).as_deref(),
            Some(&["ActiveSupport".to_string()][..])
        );

        // A nullable receiver grounds too: the runtime raises on nil, as Rails does.
        let mut nullable_classify = call(
            Some(Ty::Union {
                variants: vec![Ty::Str, Ty::Nil].into(),
            }),
            "classify",
            0,
        );
        assert!(rewrite_node(&mut nullable_classify, Site::Fused));
        assert_eq!(nullable_classify.ty, Some(Ty::Str));

        let mut remove = call(Some(Ty::Str), "remove", 1);
        assert!(rewrite_node(&mut remove, Site::Fused));
        let mut multi = call(Some(Ty::Str), "remove", 2);
        assert!(!rewrite_node(&mut multi, Site::Fused));

        let mut parameterize = call(Some(Ty::Str), "parameterize", 0);
        let original_ty = parameterize.ty.clone();
        assert!(rewrite_node(&mut parameterize.clone(), Site::Fused), "a view's grounds too");
        assert!(rewrite_node(&mut parameterize, Site::ModelBodies));
        assert_eq!(
            const_path(&parameterize).as_deref(),
            Some(&["Inflector".to_string()][..])
        );
        assert_eq!(parameterize.ty, original_ty);

        let mut union = call(
            Some(Ty::Union {
                variants: vec![Ty::Str, Ty::Nil].into(),
            }),
            "parameterize",
            0,
        );
        assert!(!rewrite_node(&mut union, Site::ModelBodies));
    }

    #[test]
    fn views_ground_parameterize_and_humanize() {
        use std::path::PathBuf;

        let files: crate::vfs::FileTree = [
            (
                "db/schema.rb",
                "ActiveRecord::Schema.define do\n  create_table \"stories\", force: :cascade do |t|\n    t.string \"title\"\n  end\nend\n",
            ),
            ("config/routes.rb", "Rails.application.routes.draw do\nend\n"),
            (
                "app/models/story.rb",
                "class Story < ApplicationRecord\n  def title_as_url\n    \"Hello World\".parameterize\n  end\n  scope :slugged, -> { where(title: \"Hello World\".parameterize) }\nend\n",
            ),
            (
                "app/views/stories/show.html.erb",
                "<p><%= \"Hello World\".parameterize %></p>\n<p><%= \"Hello World\".humanize %></p>\n<p><%= \"gear_boxes\".classify %></p>\n",
            ),
        ]
        .into_iter()
        .map(|(path, source)| (PathBuf::from(path), source.as_bytes().to_vec()))
        .collect();
        let mut app = crate::ingest::ingest_app_from_tree(files).expect("ingest");
        crate::session::analyze_and_lower(&mut app);
        let emitted = crate::emit::ruby::emit_spinel(&app);
        let file = |suffix: &str| {
            emitted
                .iter()
                .find(|f| f.path.ends_with(suffix))
                .unwrap_or_else(|| {
                    panic!(
                        "no {suffix} in {:?}",
                        emitted.iter().map(|f| f.path.clone()).collect::<Vec<_>>()
                    )
                })
                .content
                .as_str()
        };
        let model = file("app/models/story.rb");
        assert!(
            model.contains("Inflector.parameterize(\"Hello World\")"),
            "model method grounds parameterize:\n{model}"
        );
        assert!(
            !model.contains("\"Hello World\".parameterize"),
            "a scope grounds parameterize:\n{model}"
        );
        let view = file("app/views/stories/show.rb");
        assert!(
            view.contains("Inflector.parameterize(\"Hello World\")"),
            "views ground parameterize:\n{view}"
        );
        assert!(
            view.contains("ActiveSupport.humanize(\"Hello World\")"),
            "views still ground humanize:\n{view}"
        );
        assert!(
            view.contains("ActiveSupport.classify(\"gear_boxes\")"),
            "views ground classify too:\n{view}"
        );
    }
}
