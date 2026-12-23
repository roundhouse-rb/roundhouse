//! ActiveSupport's methods on `Array`, `String`, `Hash` and `Integer` that no emitted tree defines, as calls of
//! `runtime/ruby/active_support_ext.rb` with the receiver as the first argument.
//!
//! `check` passed these calls and the program raised `NoMethodError`: no tree reopens the class, and Spinel
//! cannot dispatch a method an app defines on one. Only a receiver of the exact type is rewritten.

use crate::expr::{Expr, ExprNode, Literal};
use crate::ident::{Symbol, VarId};
use crate::ty::Ty;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Receiver {
    Array,
    /// An Array, or a Relation, which Rails has delegate the call to its records.
    Records,
    String,
    Integer,
}

impl Receiver {
    fn matches(self, ty: Option<&Ty>) -> bool {
        match self {
            Receiver::Array => matches!(ty, Some(Ty::Array { .. })),
            Receiver::Records => matches!(ty, Some(Ty::Array { .. } | Ty::Relation { .. })),
            Receiver::String => matches!(ty, Some(Ty::Str)),
            Receiver::Integer => matches!(ty, Some(Ty::Int)),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Block {
    Never,
    Optional,
    Required,
}

struct Call {
    receiver: Receiver,
    name: &'static str,
    args: std::ops::RangeInclusive<usize>,
    block: Block,
    runtime_name: &'static str,
}

const fn call(receiver: Receiver, name: &'static str, args: std::ops::RangeInclusive<usize>, block: Block, runtime_name: &'static str) -> Call {
    Call { receiver, name, args, block, runtime_name }
}

const CALLS: &[Call] = &[
    call(Receiver::Array, "from", 1..=1, Block::Never, "array_from"),
    call(Receiver::Array, "to", 1..=1, Block::Never, "array_to"),
    call(Receiver::Records, "in_groups", 1..=2, Block::Optional, "in_groups"),
    call(Receiver::Records, "in_groups_of", 1..=2, Block::Optional, "in_groups_of"),
    call(Receiver::Records, "split", 0..=1, Block::Never, "array_split"),
    call(Receiver::Records, "split", 0..=0, Block::Required, "array_split_by"),
    call(Receiver::Array, "extract!", 0..=0, Block::Required, "array_extract!"),
    call(Receiver::String, "from", 1..=1, Block::Never, "string_from"),
    call(Receiver::String, "to", 1..=1, Block::Never, "string_to"),
    call(Receiver::String, "indent", 1..=3, Block::Never, "indent"),
    call(Receiver::Integer, "ordinal", 0..=0, Block::Never, "ordinal"),
    call(Receiver::Integer, "multiple_of?", 1..=1, Block::Never, "multiple_of?"),
];

pub(crate) fn rewrite_node(expr: &mut Expr) -> bool {
    ground_call(expr) || ground_string_at(expr) || ground_hash_slice_bang(expr) || ground_by_key(expr) || ground_pick(expr) || ground_overlaps(expr)
}

/// `rows.pick(:a, :b)` and `rows.pluck(:a, :b)` on an Array the program holds. A query's are SQL.
fn ground_pick(expr: &mut Expr) -> bool {
    let (span, support) = (expr.span, active_support(expr));
    let ExprNode::Send { recv: recv @ Some(_), method, args, block: None, parenthesized } = &mut *expr.node else { return false };
    if !recv.as_ref().is_some_and(|r| is_in_memory_array(r) && array_answer(r, method, args, false).is_some()) || !matches!(method.as_str(), "pick" | "pluck") {
        return false;
    }
    let receiver = recv.replace(support).expect("matched Some");
    if method.as_str() == "pick" {
        let keys = Expr::new(span, ExprNode::Array { elements: std::mem::take(args), style: Default::default() });
        args.push(keys);
    }
    args.insert(0, receiver);
    *parenthesized = true;
    true
}

/// `Range#overlaps?`, Rails' older name for Ruby's own `overlap?`.
fn ground_overlaps(expr: &mut Expr) -> bool {
    let ExprNode::Send { recv: Some(recv), method, args, block: None, .. } = &mut *expr.node else { return false };
    if method.as_str() != "overlaps?" || args.len() != 1 || !matches!(recv.ty.as_ref(), Some(Ty::Class { id, .. }) if id.0.as_str() == "Range") {
        return false;
    }
    *method = Symbol::from("overlap?");
    true
}

fn active_support(expr: &Expr) -> Expr {
    Expr::new(expr.span, ExprNode::Const { path: vec![Symbol::from("ActiveSupport")] })
}

fn plain(args: &[Expr]) -> bool {
    !args.iter().any(|a| matches!(&*a.node, ExprNode::Splat { .. } | ExprNode::KeywordSplat { .. } | ExprNode::Hash { kwargs: true, .. }))
}

fn ground_call(expr: &mut Expr) -> bool {
    let support = active_support(expr);
    let ExprNode::Send { recv: recv @ Some(_), method, args, block, parenthesized } = &mut *expr.node else { return false };
    let ty = recv.as_ref().and_then(|r| r.ty.as_ref());
    let Some(call) = CALLS.iter().find(|c| {
        c.name == method.as_str()
            && c.receiver.matches(ty)
            && c.args.contains(&args.len())
            && match c.block {
                Block::Never => block.is_none(),
                Block::Optional => true,
                Block::Required => block.is_some(),
            }
    }) else {
        return false;
    };
    if !plain(args) {
        return false;
    }
    if call.receiver == Receiver::Array && !recv.as_ref().is_some_and(|r| array_answer(r, method, args, block.is_some()).is_some()) {
        return false;
    }
    let receiver = recv.replace(support).expect("matched Some");
    args.insert(0, receiver);
    *method = Symbol::from(call.runtime_name);
    *parenthesized = true;
    true
}

/// `String#at` is `self[position]`, whatever the position is.
fn ground_string_at(expr: &mut Expr) -> bool {
    let ExprNode::Send { recv: Some(recv), method, args, block: None, .. } = &mut *expr.node else { return false };
    if method.as_str() != "at" || args.len() != 1 || !plain(args) || !matches!(recv.ty.as_ref(), Some(Ty::Str)) {
        return false;
    }
    *method = Symbol::from("[]");
    true
}

/// `Hash#slice!(*keys)`: the keys as one list. `String#slice!` is Ruby's own.
fn ground_hash_slice_bang(expr: &mut Expr) -> bool {
    let (span, support) = (expr.span, active_support(expr));
    let ExprNode::Send { recv: recv @ Some(_), method, args, block: None, parenthesized } = &mut *expr.node else { return false };
    if method.as_str() != "slice!" || !matches!(recv.as_ref().and_then(|r| r.ty.as_ref()), Some(Ty::Hash { .. })) {
        return false;
    }
    let receiver = recv.replace(support).expect("matched Some");
    let keys = Expr::new(span, ExprNode::Array { elements: std::mem::take(args), style: Default::default() });
    *args = vec![receiver, keys];
    *method = Symbol::from("hash_slice!");
    *parenthesized = true;
    true
}

/// `list.minimum(:price)` → `list.map { |e| e.price }.min`, and `in_order_of` with the same block.
fn ground_by_key(expr: &mut Expr) -> bool {
    let (span, support) = (expr.span, active_support(expr));
    let ExprNode::Send { recv: Some(recv), method, args, block: None, .. } = &*expr.node else { return false };
    if array_answer(recv, method, args, false).is_none() {
        return false;
    }
    let key = match args.first().map(|k| &*k.node) {
        Some(ExprNode::Lit { value: Literal::Sym { value } }) => value.clone(),
        _ => return false,
    };
    let element = Symbol::from("__core_ext_elem");
    let read = Expr::new(span, ExprNode::Var { id: VarId(0), name: element.clone() });
    let send = |recv: Expr, method: &str, args: Vec<Expr>, block: Option<Expr>| {
        let parenthesized = !args.is_empty();
        Expr::new(span, ExprNode::Send { recv: Some(recv), method: Symbol::from(method), args, block, parenthesized })
    };
    let block = Expr::new(span, ExprNode::Lambda {
        params: vec![element], rest_param: None, extra_params: Vec::new(), block_param: None, block_locals: Vec::new(),
        body: send(read, key.as_str(), Vec::new(), None), block_style: Default::default(),
    });
    let mut grounded = match (method.as_str(), args.as_slice()) {
        ("minimum" | "maximum", [_]) => {
            let mut values = send(recv.clone(), "map", Vec::new(), Some(block));
            values.ty = Some(Ty::Array { elem: std::sync::Arc::new(Ty::Untyped) });
            send(values, if method.as_str() == "minimum" { "min" } else { "max" }, Vec::new(), None)
        }
        ("in_order_of", [_, series]) if plain(args) => {
            let filter = Expr::new(span, ExprNode::Lit { value: Literal::Bool { value: true } });
            send(support, "in_order_of", vec![recv.clone(), series.clone(), filter], Some(block))
        }
        ("in_order_of", [_, series, options]) => {
            let Some(filter) = filter_option(options) else { return false };
            send(support, "in_order_of", vec![recv.clone(), series.clone(), filter], Some(block))
        }
        _ => return false,
    };
    grounded.ty = expr.ty.clone();
    *expr = grounded;
    true
}

/// The type of a call on an Array that this pass or `array_ordinal` rewrites, for the analyzer. Not typed by name in
/// its Array table: a call left as written has no runtime, and a type there would take its error away.
pub(crate) fn array_answer(recv: &Expr, method: &Symbol, args: &[Expr], has_block: bool) -> Option<Ty> {
    if let Some(Ty::Tuple { elems }) = &recv.ty {
        let back = match method.as_str() {
            "second_to_last" => 2,
            "third_to_last" => 3,
            _ => return None,
        };
        return elems.len().checked_sub(back).filter(|_| args.is_empty() && !has_block).map(|index| elems[index].clone());
    }
    let Some(Ty::Array { elem }) = &recv.ty else { return None };
    let same = || Ty::Array { elem: elem.clone() };
    let by_symbol = || matches!(args.first().map(|k| &*k.node), Some(ExprNode::Lit { value: Literal::Sym { .. } }));
    match (method.as_str(), args) {
        // An Integer is no `from(subquery)`, so the scope chain it may be called on does not matter.
        ("from" | "to", [position]) if !has_block && (matches!(position.ty, Some(Ty::Int)) || is_in_memory_array(recv)) => Some(same()),
        _ if !is_in_memory_array(recv) => None,
        ("pick", [_, ..]) if !has_block && plain(args) => Some(Ty::Untyped),
        ("pluck", [_, _, ..]) if !has_block && plain(args) => {
            Some(Ty::Array { elem: std::sync::Arc::new(Ty::Array { elem: std::sync::Arc::new(Ty::Untyped) }) })
        }
        ("extract!", []) if has_block => Some(same()),
        ("minimum" | "maximum", [_]) if !has_block && by_symbol() => Some(Ty::Untyped),
        ("in_order_of", [_, _]) if !has_block && by_symbol() && plain(args) => Some(same()),
        ("in_order_of", [_, _, options]) if !has_block && by_symbol() && filter_option(options).is_some() => Some(same()),
        ("second_to_last" | "third_to_last" | "forty_two", []) if !has_block => {
            Some(Ty::Union { variants: vec![(**elem).clone(), Ty::Nil].into() })
        }
        _ => None,
    }
}

/// An Array the program holds, not a query typed as one: a scope chain has the type `Array[Model]`, and rewriting
/// its `minimum` would take the call from the SQL lowering. An Array of anything but records is never a query.
fn is_in_memory_array(expr: &Expr) -> bool {
    let Some(Ty::Array { elem }) = &expr.ty else { return false };
    if !may_be_records(elem) {
        return true;
    }
    match &*expr.node {
        ExprNode::Array { .. } => true,
        ExprNode::Send { method, block: Some(_), .. } => {
            matches!(method.as_str(), "select" | "filter" | "find_all" | "reject" | "sort_by" | "map" | "flat_map" | "filter_map")
        }
        ExprNode::Send { method, block: None, .. } => matches!(method.as_str(), "to_a" | "to_ary" | "sort" | "compact" | "flatten"),
        _ => false,
    }
}

fn may_be_records(elem: &Ty) -> bool {
    match elem {
        Ty::Class { .. } | Ty::Untyped | Ty::Var { .. } => true,
        Ty::Union { variants } => variants.iter().any(may_be_records),
        _ => false,
    }
}

/// The value of a lone `filter:` keyword.
fn filter_option(arg: &Expr) -> Option<Expr> {
    let ExprNode::Hash { entries, kwargs: true, .. } = &*arg.node else { return None };
    let [(key, value)] = entries.as_slice() else { return None };
    matches!(&*key.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "filter").then(|| value.clone())
}
