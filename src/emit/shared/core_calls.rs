//! What Ruby's core Array, Hash, String and Integer calls mean, for the targets whose own method of that name means
//! something else or does not exist (#604, #602).
//!
//! [`classify`] names the call from its receiver's type. [`support`] says what a target does with it: writes it as the
//! emitter always has (`Native`), through its own `core_calls` table (`Rendered`), or not at all (`Refused`), which
//! `project::report_core_calls` turns into an error of the emit rather than a call that answers another value.

use crate::build_target::BuildTarget;
use crate::expr::{Expr, ExprNode, Literal};
use crate::ident::Symbol;
use crate::ty::Ty;

/// The name `lower::append_value` gives `xs << a << b` where its value is read: `xs`, with the items as arguments.
pub const APPEND_VALUE: &str = "__append_value";

/// The name `lower::core_calls` gives `xs[i]` and `h[k]` where a miss is read as nil. A strict target's own index read
/// answers the bare element, and raises or answers a zero for a miss.
pub const READ_OR_NIL: &str = "__read_or_nil";

pub struct Block<'a> {
    pub params: &'a [Symbol],
    pub body: &'a Expr,
}

pub enum Pattern<'a> {
    Str(&'a Expr),
    Regex(&'a Expr),
}

/// A piece of a replacement String: `\1`, `\0` and `\k<name>` read the match, anything else is text.
#[derive(Clone, Debug, PartialEq)]
pub enum Piece {
    Text(String),
    Group(usize),
    Name(String),
}

pub enum Replacement<'a> {
    Pieces(Vec<Piece>),
    /// Not known here: written as text.
    Value(&'a Expr),
}

pub struct Replace<'a> {
    pub pattern: Pattern<'a>,
    pub with: Replacement<'a>,
    pub all: bool,
}

pub enum CoreCall<'a> {
    Append { root: &'a Expr, items: &'a [Expr], elem: Option<&'a Ty> },
    ReadOrNil { elem: &'a Ty, index: &'a Expr, hash: bool },
    Sort { elem: &'a Ty },
    SortWith { elem: &'a Ty, block: Block<'a> },
    SortBy { elem: &'a Ty, block: Block<'a> },
    Join { list: &'a Expr, elem: &'a Ty, sep: Option<&'a Expr> },
    Repeat { elem: Option<&'a Ty>, times: &'a Expr },
    Replace(Replace<'a>),
    Compare { ty: &'a Ty, other: &'a Expr },
    Power { float: bool, exponent: &'a Expr },
    ModPow,
    Compact,
    Sum { elem: &'a Ty },
    Extreme { max: bool, elem: &'a Ty, present: bool },
    Take { elem: &'a Ty, count: &'a Expr },
    TakeLast { elem: &'a Ty, count: &'a Expr },
    Drop { elem: &'a Ty, count: &'a Expr },
    Filter { elem: &'a Ty, keep: bool, block: Block<'a> },
    HashMap { hash: &'a Expr, key: &'a Ty, value: &'a Ty, block: Block<'a> },
    Concat { elem: &'a Ty, other: &'a Expr },
    Difference { elem: &'a Ty, other: &'a Expr },
    Intersect { elem: &'a Ty, other: &'a Expr },
    Union { elem: &'a Ty, other: &'a Expr },
    Abs { ty: &'a Ty },
    /// A block no target's table takes: several statements, a `next`, or parameters it would have to take apart.
    OddBlock { method: &'static str },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Support {
    Native,
    Rendered,
    Refused(&'static str),
}

fn literal_str(e: &Expr) -> Option<&str> {
    match &*e.node {
        ExprNode::Lit { value: Literal::Str { value } } => Some(value),
        _ => None,
    }
}

fn is_spaceship(e: &Expr) -> bool {
    matches!(&*e.node, ExprNode::Send { recv: Some(_), method, .. } if method.as_str() == "<=>")
}

/// `n` where the count is a literal no target needs to check.
pub fn literal_count(e: &Expr) -> Option<i64> {
    match &*e.node {
        ExprNode::Lit { value: Literal::Int { value } } if *value >= 0 => Some(*value),
        _ => None,
    }
}

pub fn block_value(body: &Expr) -> &Expr {
    match &*body.node {
        ExprNode::Seq { exprs } if !exprs.is_empty() => block_value(&exprs[exprs.len() - 1]),
        _ => body,
    }
}

/// The block as one expression of exactly `arity` plain parameters.
fn plain_block(block: &Expr, arity: usize) -> Option<Block<'_>> {
    fn jumps_or_binds(e: &Expr) -> bool {
        let here = matches!(
            &*e.node,
            ExprNode::Return { .. } | ExprNode::Next { .. } | ExprNode::Break { .. } | ExprNode::Assign { .. }
                | ExprNode::OpAssign { .. } | ExprNode::Yield { .. } | ExprNode::BeginRescue { .. } | ExprNode::While { .. }
        );
        let mut found = here || matches!(&*e.node, ExprNode::Seq { exprs } if exprs.len() != 1);
        e.node.for_each_child(&mut |c| found |= jumps_or_binds(c));
        found
    }
    let ExprNode::Lambda { params, rest_param, extra_params, block_param, body, .. } = &*block.node else { return None };
    let plain = params.len() == arity && rest_param.is_none() && extra_params.is_empty() && block_param.is_none();
    let body = match &*body.node {
        ExprNode::Seq { exprs } if exprs.len() == 1 => &exprs[0],
        _ => body,
    };
    (plain && !jumps_or_binds(body)).then_some(Block { params, body })
}

/// A replacement's pieces as Ruby reads them, or None for `` \` `` and `\'`, the text around the match.
pub fn replacement_pieces(text: &str) -> Option<Vec<Piece>> {
    let mut out: Vec<Piece> = Vec::new();
    let mut plain = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        let piece = match (c, chars.peek().copied()) {
            ('\\', Some(d @ '0'..='9')) => Piece::Group(d as usize - '0' as usize),
            ('\\', Some('&')) => Piece::Group(0),
            ('\\', Some('`' | '\'')) => return None,
            ('\\', Some('\\')) => {
                chars.next();
                plain.push('\\');
                continue;
            }
            ('\\', Some('k')) => {
                let rest: String = chars.clone().skip(1).collect();
                let Some(name) = rest.strip_prefix('<').and_then(|r| r.split_once('>')).map(|(n, _)| n.to_string()) else {
                    plain.push('\\');
                    continue;
                };
                for _ in 0..name.chars().count() + 2 {
                    chars.next();
                }
                Piece::Name(name)
            }
            _ => {
                plain.push(c);
                continue;
            }
        };
        chars.next();
        if !plain.is_empty() {
            out.push(Piece::Text(std::mem::take(&mut plain)));
        }
        out.push(piece);
    }
    if !plain.is_empty() {
        out.push(Piece::Text(plain));
    }
    Some(out)
}

/// How many groups a regexp literal captures; None for a pattern whose text is not known here.
fn captures(pattern: &Expr) -> Option<usize> {
    let ExprNode::Lit { value: Literal::Regex { pattern, .. } } = &*pattern.node else { return None };
    let bytes = pattern.as_bytes();
    let (mut count, mut in_class, mut i) = (0, false, 0);
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 1,
            b'[' => in_class = true,
            b']' => in_class = false,
            b'(' if !in_class => {
                let named = bytes[i..].starts_with(b"(?<") && !matches!(bytes.get(i + 3), Some(b'=' | b'!'));
                if bytes.get(i + 1) != Some(&b'?') || named {
                    count += 1;
                }
            }
            _ => {}
        }
        i += 1;
    }
    Some(count)
}

impl Replace<'_> {
    /// The replacement as plain text, where it reads nothing of a match whose text is not known here.
    pub fn text(&self) -> Option<String> {
        let Replacement::Pieces(pieces) = &self.with else { return None };
        let mut out = String::new();
        for piece in pieces {
            match (piece, &self.pattern) {
                (Piece::Text(text), _) => out.push_str(text),
                (Piece::Group(0), Pattern::Str(needle)) => out.push_str(literal_str(needle)?),
                (Piece::Group(_), Pattern::Str(_)) => {}
                _ => return None,
            }
        }
        Some(out)
    }

    /// The replacement in a target's template language. A group the pattern does not have is Ruby's "".
    pub fn template(&self, text: impl Fn(&str) -> String, group: impl Fn(usize, bool) -> String, name: impl Fn(&str) -> String) -> Option<String> {
        let (Replacement::Pieces(pieces), Pattern::Regex(pattern)) = (&self.with, &self.pattern) else { return None };
        let most = captures(pattern).unwrap_or(9);
        let mut out = String::new();
        for (i, piece) in pieces.iter().enumerate() {
            match piece {
                Piece::Text(t) => out.push_str(&text(t)),
                Piece::Group(n) if *n <= most => {
                    let digit_next = matches!(pieces.get(i + 1), Some(Piece::Text(t)) if t.starts_with(|c: char| c.is_ascii_digit()));
                    out.push_str(&group(*n, digit_next));
                }
                Piece::Group(_) => {}
                Piece::Name(n) => out.push_str(&name(n)),
            }
        }
        Some(out)
    }
}

pub fn is_scalar(ty: &Ty) -> bool {
    matches!(ty, Ty::Int | Ty::Float | Ty::Str | Ty::Sym | Ty::Bool)
}

pub fn is_text(ty: &Ty) -> bool {
    matches!(ty, Ty::Str | Ty::Sym)
}

pub fn without_nil(ty: &Ty) -> &Ty {
    match ty {
        Ty::Union { variants } => {
            let mut present = variants.iter().filter(|v| !matches!(v, Ty::Nil));
            match (present.next(), present.next()) {
                (Some(one), None) => one,
                _ => ty,
            }
        }
        _ => ty,
    }
}

pub fn is_empty_literal(e: &Expr) -> bool {
    matches!(&*e.node, ExprNode::Array { elements, .. } if elements.is_empty())
}

fn array_elem(e: &Expr) -> Option<&Ty> {
    match e.ty.as_ref() {
        Some(Ty::Array { elem }) => Some(elem),
        _ => None,
    }
}

fn classify_replace<'a>(method: &str, args: &'a [Expr]) -> Option<CoreCall<'a>> {
    let [pattern, with] = args else { return None };
    let pattern = if crate::emit::shared::regex_literal::is_regexp_pattern(pattern) {
        Pattern::Regex(pattern)
    } else if literal_str(pattern).is_some() || matches!(pattern.ty, Some(Ty::Str)) {
        Pattern::Str(pattern)
    } else {
        return None;
    };
    let with = match literal_str(with) {
        Some(text) => match replacement_pieces(text) {
            Some(pieces) => Replacement::Pieces(pieces),
            None => return Some(CoreCall::OddBlock { method: "String#gsub with the text around the match" }),
        },
        None if matches!(with.ty, Some(Ty::Str)) => Replacement::Value(with),
        None => return None,
    };
    Some(CoreCall::Replace(Replace { pattern, with, all: method == "gsub" }))
}

pub fn classify(e: &Expr) -> Option<CoreCall<'_>> {
    let ExprNode::Send { recv: Some(recv), method, args, block, .. } = &*e.node else { return None };
    let method = method.as_str();
    let block = block.as_ref();
    let one = match args.as_slice() {
        [arg] if block.is_none() => Some(arg),
        _ => None,
    };
    let bare = args.is_empty() && block.is_none();
    let int = |arg: &Expr| matches!(arg.ty, Some(Ty::Int));
    if method == APPEND_VALUE {
        return Some(CoreCall::Append { root: recv, items: args, elem: array_elem(recv) });
    }
    if method == READ_OR_NIL {
        let (elem, hash) = match recv.ty.as_ref()? {
            Ty::Array { elem } => (elem, false),
            Ty::Hash { value, .. } => (value, true),
            _ => return None,
        };
        return Some(CoreCall::ReadOrNil { elem, index: one?, hash });
    }
    match recv.ty.as_ref()? {
        Ty::Array { elem } => {
            let compacted = matches!(&*recv.node, ExprNode::Send { method, args, .. } if method.as_str() == "compact" && args.is_empty());
            let elem = if compacted { without_nil(elem) } else { &**elem };
            if let Some(block) = block.filter(|_| args.is_empty()) {
                let (arity, odd) = match method {
                    "sort" => (2, "Array#sort with a block"),
                    "sort_by" => (1, "Array#sort_by"),
                    "select" | "filter" | "find_all" => (1, "Array#select"),
                    "reject" => (1, "Array#reject"),
                    _ => return None,
                };
                let Some(block) = plain_block(block, arity) else { return Some(CoreCall::OddBlock { method: odd }) };
                return Some(match method {
                    "sort" => CoreCall::SortWith { elem, block },
                    "sort_by" => CoreCall::SortBy { elem, block },
                    _ => CoreCall::Filter { elem, keep: method != "reject", block },
                });
            }
            if bare {
                return match method {
                    "sort" => Some(CoreCall::Sort { elem }),
                    "join" => Some(CoreCall::Join { list: recv, elem, sep: None }),
                    "compact" => Some(CoreCall::Compact),
                    "sum" => Some(CoreCall::Sum { elem }),
                    "max" | "min" => {
                        Some(CoreCall::Extreme { max: method == "max", elem, present: !matches!(e.ty, Some(Ty::Union { .. }) | None) })
                    }
                    _ => None,
                };
            }
            let arg = one?;
            let other_array = array_elem(arg).is_some();
            // An empty literal has no element type of its own.
            let elem = if is_empty_literal(recv) { array_elem(arg).unwrap_or(elem) } else { elem };
            match method {
                "join" if matches!(arg.ty, Some(Ty::Str)) => Some(CoreCall::Join { list: recv, elem, sep: Some(arg) }),
                "*" if int(arg) => Some(CoreCall::Repeat { elem: Some(elem), times: arg }),
                "first" | "take" if int(arg) => Some(CoreCall::Take { elem, count: arg }),
                "last" if int(arg) => Some(CoreCall::TakeLast { elem, count: arg }),
                "drop" if int(arg) => Some(CoreCall::Drop { elem, count: arg }),
                "+" if other_array => Some(CoreCall::Concat { elem, other: arg }),
                "-" if other_array => Some(CoreCall::Difference { elem, other: arg }),
                "&" if other_array => Some(CoreCall::Intersect { elem, other: arg }),
                "|" if other_array => Some(CoreCall::Union { elem, other: arg }),
                _ => None,
            }
        }
        Ty::Hash { key, value } => match method {
            "map" | "collect" if args.is_empty() => {
                let Some(block) = plain_block(block?, 2) else { return Some(CoreCall::OddBlock { method: "Hash#map" }) };
                Some(CoreCall::HashMap { hash: recv, key, value, block })
            }
            _ => None,
        },
        ty @ (Ty::Str | Ty::Sym) => match method {
            "*" if one.is_some_and(int) => Some(CoreCall::Repeat { elem: None, times: one? }),
            "gsub" | "sub" if block.is_none() => classify_replace(method, args),
            "gsub" | "sub" => Some(CoreCall::OddBlock { method: "String#gsub with a block" }),
            "<=>" if one?.ty.as_ref() == Some(ty) => Some(CoreCall::Compare { ty, other: one? }),
            _ => None,
        },
        ty @ (Ty::Int | Ty::Float) => match method {
            "abs" if bare => Some(CoreCall::Abs { ty }),
            "pow" if args.len() == 2 => Some(CoreCall::ModPow),
            "**" if one?.ty.as_ref().is_some_and(|t| matches!(t, Ty::Int | Ty::Float)) => {
                Some(CoreCall::Power { float: matches!(ty, Ty::Float) || matches!(one?.ty, Some(Ty::Float)), exponent: one? })
            }
            "<=>" if one?.ty.as_ref().is_some_and(|t| matches!(t, Ty::Int | Ty::Float)) => {
                let float = matches!(ty, Ty::Float) || matches!(one?.ty, Some(Ty::Float));
                Some(CoreCall::Compare { ty: if float { &Ty::Float } else { ty }, other: one? })
            }
            _ => None,
        },
        _ => None,
    }
}

fn assigns(e: &Expr) -> bool {
    let mut found = matches!(&*e.node, ExprNode::Assign { .. } | ExprNode::OpAssign { .. });
    e.node.for_each_child(&mut |c| found |= assigns(c));
    found
}

fn mentions(e: &Expr, root: &Expr) -> bool {
    let mut found = match (&*e.node, &*root.node) {
        (ExprNode::Var { name, .. }, ExprNode::Var { name: root, .. }) | (ExprNode::Ivar { name }, ExprNode::Ivar { name: root }) => name == root,
        _ => false,
    };
    e.node.for_each_child(&mut |c| found |= mentions(c, root));
    found
}

impl CoreCall<'_> {
    pub fn construct(&self) -> &'static str {
        match self {
            CoreCall::Append { elem: Some(_), .. } => "Array#<< read as a value",
            CoreCall::Append { .. } => "String#<< read as a value",
            CoreCall::ReadOrNil { .. } => "[]",
            CoreCall::Sort { .. } => "Array#sort",
            CoreCall::SortWith { .. } => "Array#sort with a block",
            CoreCall::SortBy { .. } => "Array#sort_by",
            CoreCall::Join { .. } => "Array#join",
            CoreCall::Repeat { elem: Some(_), .. } => "Array#*",
            CoreCall::Repeat { .. } => "String#*",
            CoreCall::Replace(r) if r.all => "String#gsub",
            CoreCall::Replace(_) => "String#sub",
            CoreCall::Compare { .. } => "<=>",
            CoreCall::Power { .. } => "Integer#**",
            CoreCall::ModPow => "Integer#pow with a modulus",
            CoreCall::Compact => "Array#compact",
            CoreCall::Sum { .. } => "Array#sum",
            CoreCall::Extreme { max: true, .. } => "Array#max",
            CoreCall::Extreme { .. } => "Array#min",
            CoreCall::Take { .. } => "Array#first(n)",
            CoreCall::TakeLast { .. } => "Array#last(n)",
            CoreCall::Drop { .. } => "Array#drop",
            CoreCall::Filter { keep: true, .. } => "Array#select",
            CoreCall::Filter { .. } => "Array#reject",
            CoreCall::HashMap { .. } => "Hash#map",
            CoreCall::Concat { .. } => "Array#+",
            CoreCall::Difference { .. } => "Array#-",
            CoreCall::Intersect { .. } => "Array#&",
            CoreCall::Union { .. } => "Array#|",
            CoreCall::Abs { .. } => "Integer#abs",
            CoreCall::OddBlock { method } => method,
        }
    }
}

const NO_ANSWER: &str = "this target has no translation for it, and its own method of that name answers something else or does not exist";
const APPEND_ITEM: &str = "an item assigns a local, or reads the String the items before it are being added to";
const NOT_ORDERED: &str = "the elements' order is known here only for Integer, Float, String and Symbol";
const ODD_BLOCK: &str = "a block of several statements, a jump, or other parameters has no translation here";
const BLOCK_VALUE: &str = "the block's value is not known to be of the one type this target's own method takes";
const UNORDERED_HASH: &str = "this target's Hash does not keep its insertion order, so the entries would come in another";
const ELEMENT_TEXT: &str = "this target does not write such an element as Ruby's to_s does";
const ELEMENT_TYPES: &str = "the two Arrays are not known to hold one plain type of element";
const ROOT: &str = "the receiver is not a local or an instance variable, and this target would append to a copy of it";

/// What `target` does with `call`.
pub fn support(target: BuildTarget, call: &CoreCall) -> Support {
    use BuildTarget as T;
    use Support::{Native, Refused, Rendered};
    let ts = matches!(target, T::Typescript | T::TypescriptWorker);
    let typed = matches!(target, T::Rust | T::Go | T::Kotlin | T::CSharp);
    if !ts && !typed && !matches!(target, T::Python | T::Elixir | T::Crystal | T::Swift) {
        return Native;
    }
    let swift = matches!(target, T::Swift);
    let rendered_if = |ok: bool, why: &'static str| if ok { Rendered } else { Refused(why) };
    let native_if = |ok: bool, why: &'static str| if ok { Native } else { Refused(why) };
    let ordered = |ty: &Ty| matches!(ty, Ty::Int | Ty::Float | Ty::Str | Ty::Sym);
    let same = |elem: &Ty, other: &Expr| is_empty_literal(other) || array_elem(other) == Some(elem);
    match call {
        CoreCall::Append { root, elem, items } => {
            let named = matches!(&*root.node, ExprNode::Var { .. } | ExprNode::Ivar { .. });
            // One expression per chain, which no target can assign a local inside of or read the half-built String in.
            let rereads = elem.is_none() && items.iter().skip(1).any(|item| mentions(item, root));
            if items.iter().any(assigns) || rereads {
                return Refused(APPEND_ITEM);
            }
            match (target, elem) {
                (T::Swift, _) => Refused(NO_ANSWER),
                (_, None) => rendered_if(named && matches!(&*root.node, ExprNode::Var { .. }), ROOT),
                (T::Rust | T::Go | T::Elixir, _) => rendered_if(named && (target != T::Elixir || matches!(&*root.node, ExprNode::Var { .. })), ROOT),
                _ => Rendered,
            }
        }
        CoreCall::ReadOrNil { .. } => Rendered,
        CoreCall::Sort { elem } => match target {
            T::Python | T::Crystal => Native,
            T::Swift => Refused(NO_ANSWER),
            _ if ts => native_if(ordered(elem), NOT_ORDERED),
            _ => rendered_if(ordered(elem), NOT_ORDERED),
        },
        CoreCall::SortWith { block, .. } => {
            let value = block_value(block.body).ty.as_ref();
            match target {
                T::Crystal if is_spaceship(block_value(block.body)) => Native,
                T::Swift => Refused(NO_ANSWER),
                _ if ts => Native,
                _ => rendered_if(matches!(value, Some(Ty::Int)) || !typed && value.is_some_and(|t| matches!(without_nil(t), Ty::Int)), BLOCK_VALUE),
            }
        }
        CoreCall::SortBy { block, .. } => {
            let key = block_value(block.body).ty.as_ref();
            match target {
                T::Crystal => Native,
                T::Swift => Refused(NO_ANSWER),
                _ if ts => native_if(!matches!(key, Some(Ty::Array { .. } | Ty::Tuple { .. })), NOT_ORDERED),
                T::Elixir => native_if(!matches!(key, Some(Ty::Time | Ty::Date | Ty::Class { .. })), NOT_ORDERED),
                _ => rendered_if(key.is_some_and(ordered), NOT_ORDERED),
            }
        }
        CoreCall::Join { list, elem, .. } => {
            let mapped = matches!(&*list.node, ExprNode::Send { method, .. } if matches!(method.as_str(), "map" | "collect"));
            let nilable = without_nil(elem) != *elem;
            match without_nil(elem) {
                Ty::Array { .. } | Ty::Hash { .. } | Ty::Tuple { .. } => Refused(ELEMENT_TEXT),
                Ty::Float if ts || swift || matches!(target, T::Rust | T::Go | T::CSharp) => Refused(ELEMENT_TEXT),
                Ty::Int | Ty::Bool if swift => Refused(ELEMENT_TEXT),
                Ty::Bool if target == T::CSharp => rendered_if(!nilable, ELEMENT_TEXT),
                inner if nilable && is_scalar(inner) => match target {
                    T::Rust if mapped && matches!(inner, Ty::Str) => Native,
                    // Go's own String holds no nil: `[]string{nil}` does not build.
                    T::Go => native_if(!is_text(inner) || !matches!(&*list.node, ExprNode::Array { .. }), ELEMENT_TEXT),
                    T::Rust | T::Swift => Refused(ELEMENT_TEXT),
                    T::Kotlin => Rendered,
                    _ => Native,
                },
                _ => Native,
            }
        }
        CoreCall::Repeat { elem, times } => match target {
            T::Crystal => Native,
            T::Swift => Refused(NO_ANSWER),
            _ if ts => Native,
            T::Elixir if elem.is_none() => Native,
            T::Python if literal_count(times).is_some() => Native,
            _ => Rendered,
        },
        CoreCall::Replace(call) => support_replace(target, ts, call),
        CoreCall::Compare { ty, .. } => match target {
            T::Swift => Refused(NO_ANSWER),
            _ if ts => if is_text(ty) { Rendered } else { Native },
            _ if typed => rendered_if(!matches!(ty, Ty::Float), "a Float compared with a NaN is nil, which this target's Integer cannot hold"),
            _ => Rendered,
        },
        CoreCall::Power { float, exponent } => {
            let negative = matches!(&*exponent.node, ExprNode::Lit { value: Literal::Int { value } } if *value < 0);
            match target {
                _ if negative && !float => Refused("an Integer to a negative power is a Rational, which no strict target has"),
                T::Swift => Refused(NO_ANSWER),
                T::Python | T::Crystal => Native,
                _ if ts => Native,
                T::Elixir if *float => Native,
                _ => Rendered,
            }
        }
        // TypeScript's own table refuses it.
        CoreCall::ModPow => match target {
            _ if ts => Native,
            T::Python => Rendered,
            _ => Refused(NO_ANSWER),
        },
        CoreCall::Compact => match target {
            T::Crystal => Native,
            _ if ts => Native,
            T::Python | T::Elixir | T::Kotlin => Rendered,
            _ => Refused(NO_ANSWER),
        },
        CoreCall::Sum { elem } => match (target, *elem) {
            (T::Swift, _) => Refused(NO_ANSWER),
            (T::Crystal, Ty::Int) => Native,
            (_, Ty::Int) if ts => Native,
            (_, Ty::Untyped | Ty::Var { .. }) if ts => Native,
            (_, Ty::Int | Ty::Float) => Rendered,
            _ => Refused("the elements are not known to be all Integers or all Floats"),
        },
        CoreCall::Extreme { elem, present, .. } => match target {
            T::Swift => Refused(NO_ANSWER),
            // Its own table refuses the elements it has no order for.
            _ if ts => Native,
            T::Crystal => if *present { Native } else { Rendered },
            _ => rendered_if(ordered(elem), NOT_ORDERED),
        },
        CoreCall::Take { count, .. } | CoreCall::TakeLast { count, .. } | CoreCall::Drop { count, .. } => match target {
            T::Crystal if matches!(call, CoreCall::TakeLast { .. }) => Native,
            T::Swift => Refused(NO_ANSWER),
            _ if ts && literal_count(count).is_some() => Native,
            _ => Rendered,
        },
        CoreCall::Filter { block, .. } => {
            let value = block_value(block.body).ty.as_ref();
            match target {
                T::Swift => Refused(NO_ANSWER),
                T::Python => {
                    // Python takes 0, "" and [] for false.
                    let falsy = value.is_some_and(|t| matches!(without_nil(t), Ty::Int | Ty::Float | Ty::Str | Ty::Array { .. } | Ty::Hash { .. }));
                    native_if(!falsy, BLOCK_VALUE)
                }
                T::Rust | T::Kotlin | T::CSharp => rendered_if(matches!(value, Some(Ty::Bool)), BLOCK_VALUE),
                T::Crystal => Rendered,
                _ => Native,
            }
        }
        CoreCall::HashMap { hash, key, value, .. } => match target {
            T::Crystal => Native,
            // A literal is a `Map<String, Any?>` there.
            T::Kotlin if matches!(&*hash.node, ExprNode::Hash { .. }) => rendered_if(is_text(key), ELEMENT_TYPES),
            T::Kotlin => Native,
            T::Python => Rendered,
            // JavaScript puts an Integer-like key first.
            _ if ts => rendered_if(is_text(key), UNORDERED_HASH),
            T::CSharp => rendered_if(is_text(key) && is_scalar(value), ELEMENT_TYPES),
            _ => Refused(UNORDERED_HASH),
        },
        CoreCall::Concat { elem, other } => {
            if typed { rendered_if(same(elem, other), ELEMENT_TYPES) } else { Native }
        }
        CoreCall::Difference { elem, other } | CoreCall::Intersect { elem, other } | CoreCall::Union { elem, other } => {
            match target {
                T::Swift => Refused(NO_ANSWER),
                // JavaScript compares two Arrays by identity.
                _ if ts => native_if(!matches!(elem, Ty::Array { .. } | Ty::Hash { .. }), ELEMENT_TYPES),
                T::Python | T::Crystal => Native,
                T::Elixir => Rendered,
                _ => rendered_if(is_scalar(elem) && same(elem, other), ELEMENT_TYPES),
            }
        }
        CoreCall::Abs { ty } => match target {
            T::Swift => Refused(NO_ANSWER),
            T::Python | T::Go | T::Elixir | T::Crystal => Rendered,
            T::Rust if matches!(ty, Ty::Float) => Rendered,
            _ => Native,
        },
        CoreCall::OddBlock { method } => {
            let native = match *method {
                "Array#sort with a block" => ts || target == T::Crystal,
                "Array#sort_by" => ts || matches!(target, T::Crystal | T::Elixir),
                "Array#select" | "Array#reject" => ts || matches!(target, T::Crystal | T::Elixir | T::Go | T::Python),
                "Hash#map" => matches!(target, T::Crystal | T::Kotlin),
                // Go refuses any block it does not know itself.
                "String#gsub with a block" => ts || matches!(target, T::Crystal | T::Go),
                _ => false,
            };
            native_if(native, ODD_BLOCK)
        }
    }
}

fn support_replace(target: BuildTarget, ts: bool, call: &Replace) -> Support {
    use BuildTarget as T;
    use Support::{Native, Refused, Rendered};
    const UNREADABLE: &str = "the replacement reads the match of a pattern whose text is not known here";
    let needle = matches!(call.pattern, Pattern::Str(_));
    let literal_pattern = match call.pattern {
        Pattern::Str(p) | Pattern::Regex(p) => matches!(&*p.node, ExprNode::Lit { .. }),
    };
    let plain = match &call.with {
        Replacement::Pieces(pieces) => match pieces.as_slice() {
            [] => Some(""),
            [Piece::Text(text)] if !text.contains('\\') => Some(text.as_str()),
            _ => None,
        },
        Replacement::Value(_) => None,
    };
    if needle && matches!(call.with, Replacement::Pieces(_)) && call.text().is_none() {
        return Refused(UNREADABLE);
    }
    let named = matches!(&call.with, Replacement::Pieces(pieces) if pieces.iter().any(|p| matches!(p, Piece::Name(_))));
    if named && matches!(target, T::Python | T::Elixir) {
        return Refused("this target's replacement has no group by name");
    }
    let native = match target {
        _ if ts => plain.is_some_and(|t| !t.contains('$')),
        T::Python => !needle && plain.is_some(),
        T::Rust => call.all && plain.is_some() && (literal_pattern || !needle),
        T::Go => call.all && plain.is_some_and(|t| needle || !t.contains('$')),
        T::Kotlin | T::CSharp | T::Elixir => call.all && plain.is_some(),
        T::Crystal => plain.is_some() || matches!(call.with, Replacement::Value(_)),
        _ => {
            let empty = matches!(call.pattern, Pattern::Str(p) if literal_str(p) == Some(""));
            let safe = call.all && !empty && plain.is_some_and(|t| needle || !t.contains('$'));
            return if safe { Native } else { Refused("NSRegularExpression reads this replacement as a template, or this target has no such method") };
        }
    };
    if native { Native } else { Rendered }
}

/// The call `e` is, where `target` writes it through its own table.
pub fn rendered(target: BuildTarget, e: &Expr) -> Option<CoreCall<'_>> {
    classify(e).filter(|call| support(target, call) == Support::Rendered)
}

/// The construct and the reason, where `target` has no translation for the call `e` is.
pub fn refused(target: BuildTarget, e: &Expr) -> Option<(&'static str, &'static str)> {
    let call = classify(e)?;
    match support(target, &call) {
        Support::Refused(why) => Some((call.construct(), why)),
        _ => None,
    }
}

/// Whether a target's own text of `e` needs parentheses to be a receiver.
pub fn is_compound(e: &Expr) -> bool {
    match &*e.node {
        ExprNode::Send { recv: Some(_), method, args, block: None, .. } => {
            args.len() == 1 && matches!(method.as_str(), "+" | "-" | "*" | "/" | "%" | "**" | "&" | "|" | "^" | "<<" | ">>" | "==" | "!=" | "<" | ">" | "<=" | ">=")
                || args.is_empty() && method.as_str() == "-@"
        }
        ExprNode::Lit { value: Literal::Int { value } } => *value < 0,
        ExprNode::Lit { value: Literal::Float { value } } => value.is_sign_negative(),
        ExprNode::BoolOp { .. } | ExprNode::If { .. } | ExprNode::Let { .. } | ExprNode::Range { .. } => true,
        _ => false,
    }
}

/// `text`, the target's own of the receiver `e`, in parentheses where `e` is an infix call: `(a + b).size` is not `a + b.size`.
pub fn infix_receiver(e: &Expr, text: String) -> String {
    let infix = matches!(&*e.node, ExprNode::Send { args, .. } if args.len() == 1) && is_compound(e);
    if infix && !text.starts_with('(') { format!("({text})") } else { text }
}
