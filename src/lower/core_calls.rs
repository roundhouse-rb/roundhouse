//! The core calls that are other core calls, and `<<` where its value is read, for the strict targets (#604, #602).
//!
//! Not in each emitter: an append is a statement on most targets, and only here is it known whether its value is read.

use crate::app::App;
use crate::build_target::BuildTarget;
use crate::emit::shared::core_calls::{APPEND_VALUE, READ_OR_NIL, is_scalar, is_text, literal_count};
use crate::expr::{Expr, ExprNode};
use crate::ident::Symbol;
use crate::ty::Ty;

pub(super) fn apply(app: &mut App, target: BuildTarget) {
    let typescript = matches!(target, BuildTarget::Typescript | BuildTarget::TypescriptWorker);
    if !typescript
        && !matches!(
            target,
            BuildTarget::Rust | BuildTarget::Go | BuildTarget::Python | BuildTarget::Crystal | BuildTarget::Elixir | BuildTarget::Kotlin | BuildTarget::Swift | BuildTarget::CSharp
        )
    {
        return;
    }
    let pass = Pass { target, typescript, crystal: target == BuildTarget::Crystal };
    pass.tails(app);
    super::for_each_emit_body(app, &mut |body| {
        pass.visit(body, true);
        pass.unread_append(body);
    });
}

struct Pass {
    target: BuildTarget,
    typescript: bool,
    crystal: bool,
}

impl Pass {
    /// An index read a method answers is its nil where it misses, unless a signature says the method has none.
    fn tails(&self, app: &mut App) {
        let signatures = &app.rbs_signatures;
        for model in &mut app.models {
            let declared = signatures.get(&model.name);
            for item in &mut model.body {
                if let crate::dialect::ModelBodyItem::Method { method, .. } = item {
                    self.method_tail(method, declared.and_then(|table| table.get(&method.name)));
                }
            }
        }
        for class in &mut app.library_classes {
            let declared = signatures.get(&class.name);
            for method in class.methods_mut() {
                self.method_tail(method, declared.and_then(|table| table.get(&method.name)));
            }
        }
    }

    fn method_tail(&self, method: &mut crate::dialect::MethodDef, declared: Option<&Ty>) {
        fn nilable(ty: &Ty) -> bool {
            matches!(ty, Ty::Union { variants } if variants.contains(&Ty::Nil))
        }
        let has_none = |ty: &Ty| matches!(ty, Ty::Fn(f) if !nilable(&f.ret));
        if !declared.is_some_and(has_none) {
            self.tail(&mut method.body);
        }
    }

    fn tail(&self, e: &mut Expr) {
        match &mut *e.node {
            ExprNode::Seq { exprs } => exprs.last_mut().into_iter().for_each(|last| self.tail(last)),
            ExprNode::If { then_branch, else_branch, .. } => {
                self.tail(then_branch);
                self.tail(else_branch);
            }
            ExprNode::Return { value } => self.tail(value),
            _ => self.read_or_nil(e),
        }
    }

    /// `def note; trail << :one; end`, whose answer a callback drops: written as the statement it was where the target
    /// can only answer an append to a local or an instance variable.
    fn unread_append(&self, e: &mut Expr) {
        match &mut *e.node {
            ExprNode::Seq { exprs } => exprs.last_mut().into_iter().for_each(|last| self.unread_append(last)),
            ExprNode::If { then_branch, else_branch, .. } => {
                self.unread_append(then_branch);
                self.unread_append(else_branch);
            }
            ExprNode::Send { recv: Some(root), method, args, .. } if method.as_str() == APPEND_VALUE && args.len() == 1 => {
                let named = matches!(&*root.node, ExprNode::Var { .. } | ExprNode::Ivar { .. });
                if !named && matches!(self.target, BuildTarget::Rust | BuildTarget::Go | BuildTarget::Elixir | BuildTarget::Swift) {
                    *method = Symbol::from("<<");
                }
            }
            _ => {}
        }
    }

    fn read_or_nil(&self, e: &mut Expr) {
        let ExprNode::Send { recv: Some(recv), method, args, block: None, .. } = &mut *e.node else { return };
        let [index] = args.as_slice() else { return };
        if method.as_str() != "[]" {
            return;
        }
        let misses_as_nil = match recv.ty.as_ref() {
            // Their own reads of a miss are nil already.
            _ if self.typescript || matches!(self.target, BuildTarget::Elixir | BuildTarget::Swift) => true,
            Some(Ty::Hash { .. }) if self.target == BuildTarget::Python => true,
            Some(Ty::Array { elem }) => !is_scalar(elem) || index.ty != Some(Ty::Int),
            Some(Ty::Hash { key, value }) => !is_scalar(value) || !(index.ty.as_ref() == Some(&**key) || is_text(key) && index.ty.as_ref().is_some_and(is_text)),
            _ => true,
        };
        if !misses_as_nil {
            *method = Symbol::from(READ_OR_NIL);
        }
    }

    /// `read`: whether anything reads the value `e` answers.
    fn visit(&self, e: &mut Expr, read: bool) {
        match &mut *e.node {
            ExprNode::Seq { exprs } => {
                if self.target == BuildTarget::Rust {
                    open_plain_begins(exprs);
                }
                let last = exprs.len().saturating_sub(1);
                for (i, child) in exprs.iter_mut().enumerate() {
                    self.visit(child, read && i == last);
                }
                *exprs = std::mem::take(exprs).into_iter().enumerate().flat_map(|(i, e)| if read && i == last { vec![e] } else { self.split_chain(e) }).collect();
                return;
            }
            ExprNode::If { cond, then_branch, else_branch } => {
                self.visit(cond, true);
                for branch in [then_branch, else_branch] {
                    self.visit(branch, read);
                    self.statement(branch, read);
                }
                return;
            }
            ExprNode::Case { scrutinee, arms } => {
                self.visit(scrutinee, true);
                for arm in arms {
                    self.visit(&mut arm.body, read);
                    self.statement(&mut arm.body, read);
                }
                return;
            }
            ExprNode::While { cond, body, .. } => {
                self.visit(cond, true);
                self.visit(body, false);
                self.statement(body, false);
                return;
            }
            ExprNode::BeginRescue { body, rescues, else_branch, ensure, .. } => {
                let body_read = read && else_branch.is_none();
                self.visit(body, body_read);
                rescues.iter_mut().for_each(|r| self.visit(&mut r.body, read));
                else_branch.iter_mut().for_each(|x| self.visit(x, read));
                ensure.iter_mut().for_each(|x| self.visit(x, false));
                return;
            }
            ExprNode::Let { value, body, .. } => {
                self.visit(value, true);
                self.visit(body, read);
                return;
            }
            ExprNode::Send { recv, method, args, block, .. } => {
                let method = method.clone();
                // The links of a chain of appends are taken apart with it.
                let appends = is_append(recv.as_ref(), method.as_str(), args);
                recv.iter_mut().for_each(|r| self.visit(r, !(appends && append_of(r))));
                args.iter_mut().for_each(|a| self.visit(a, true));
                if let Some(block) = block {
                    if let ExprNode::Lambda { body, .. } = &mut *block.node {
                        let value = reads_block_value(method.as_str());
                        self.visit(body, value);
                        self.statement(body, value);
                    } else {
                        self.visit(block, true);
                    }
                }
            }
            _ => e.node.for_each_child_mut(&mut |c| self.visit(c, true)),
        }
        self.rename(e);
        if read && append_of(e) {
            value_of_append(e);
        }
    }

    fn statement(&self, e: &mut Expr, read: bool) {
        if read || matches!(&*e.node, ExprNode::Seq { .. }) {
            return;
        }
        let ty = e.ty.clone();
        let span = e.span;
        let mut split = self.split_chain(std::mem::replace(e, Expr::new(span, ExprNode::Seq { exprs: vec![] })));
        *e = if split.len() == 1 { split.remove(0) } else { Expr { ty, ..Expr::new(span, ExprNode::Seq { exprs: split }) } };
    }

    /// A statement `xs << a << b` as one append per item.
    fn split_chain(&self, e: Expr) -> Vec<Expr> {
        let long = matches!(&*e.node, ExprNode::Send { recv: Some(r), .. } if append_of(&e) && append_of(r));
        if !long {
            return vec![e];
        }
        let (span, ty) = (e.span, e.ty.clone());
        let (root, items) = chain(e.clone());
        // Not read again for each item where reading it can run code.
        if !matches!(&*root.node, ExprNode::Var { .. } | ExprNode::Ivar { .. }) {
            return vec![e];
        }
        // JavaScript's `push` takes them all, but reads them all first.
        if self.typescript && !items[1..].iter().any(|item| may_read(item, &root)) {
            return vec![e];
        }
        let append = |item| {
            let node = ExprNode::Send { recv: Some(root.clone()), method: Symbol::from("<<"), args: vec![item], block: None, parenthesized: false };
            Expr { ty: ty.clone(), ..Expr::new(span, node) }
        };
        items.into_iter().map(append).collect()
    }

    /// `n.pow(m)` is `n ** m`, `xs * ","` is `xs.join(",")`, and `xs.sum { … }` is `xs.map { … }.sum`.
    fn rename(&self, e: &mut Expr) {
        let whole = e.ty.clone();
        let ExprNode::Send { recv: Some(recv), method, args, block, .. } = &mut *e.node else { return };
        match (method.as_str(), recv.ty.as_ref(), args.as_slice(), block.as_ref()) {
            ("nil?", _, [], None) => self.read_or_nil(recv),
            ("==" | "!=", _, [other], None) if matches!(&*other.node, ExprNode::Lit { value: crate::expr::Literal::Nil }) => self.read_or_nil(recv),
            // JavaScript's `xs[-1]` is a property nothing set.
            ("[]", Some(Ty::Array { .. }), [index], None) if self.typescript && index.ty == Some(Ty::Int) && !is_literal(index) => {
                *method = Symbol::from(READ_OR_NIL);
            }
            ("pow", Some(Ty::Int | Ty::Float), [_], None) => *method = Symbol::from("**"),
            ("entries", Some(Ty::Hash { .. }), [], None) => *method = Symbol::from("to_a"),
            // Not `to_a`, which answers the Array itself.
            ("entries", Some(Ty::Array { .. }), [], None) => *method = Symbol::from("dup"),
            ("*", Some(Ty::Array { .. }), [sep], None) if matches!(sep.ty, Some(Ty::Str)) => *method = Symbol::from("join"),
            ("sum", Some(Ty::Array { .. }), [], Some(b)) if !self.typescript && !self.crystal => {
                let ExprNode::Lambda { body, .. } = &*b.node else { return };
                let Some(value) = crate::emit::shared::core_calls::block_value(body).ty.clone() else { return };
                let mapped = Ty::Array { elem: std::sync::Arc::new(value) };
                let span = recv.span;
                let source = std::mem::replace(recv, Expr::new(span, ExprNode::Seq { exprs: vec![] }));
                let map = ExprNode::Send { recv: Some(source), method: Symbol::from("map"), args: vec![], block: block.take(), parenthesized: false };
                *recv = Expr { ty: Some(mapped), ..Expr::new(span, map) };
                e.ty = whole;
            }
            _ => {}
        }
    }
}

/// `begin; x = 1; end; x`: the statements stand for themselves, since a Rust block would end `x` where Ruby does not.
fn open_plain_begins(exprs: &mut Vec<Expr>) {
    let plain = |e: &Expr| matches!(&*e.node, ExprNode::BeginRescue { rescues, else_branch: None, ensure: None, .. } if rescues.is_empty());
    while let Some(at) = exprs.iter().rev().skip(1).rev().position(plain) {
        let begin = exprs.remove(at);
        let ExprNode::BeginRescue { body, .. } = *begin.node else { unreachable!("`plain` found a begin") };
        let inner = match *body.node {
            ExprNode::Seq { exprs } => exprs,
            node => vec![Expr { node: Box::new(node), ..body }],
        };
        exprs.splice(at..at, inner);
    }
}

fn is_literal(index: &Expr) -> bool {
    literal_count(index).is_some() || matches!(&*index.node, ExprNode::Lit { .. })
}

fn is_append(recv: Option<&Expr>, method: &str, args: &[Expr]) -> bool {
    let Some(ty) = recv.and_then(|r| r.ty.as_ref()) else { return false };
    match ty {
        Ty::Array { .. } => args.len() == 1 && matches!(method, "<<" | "push" | "append"),
        Ty::Str => args.len() == 1 && method == "<<",
        _ => false,
    }
}

fn append_of(e: &Expr) -> bool {
    matches!(&*e.node, ExprNode::Send { recv, method, args, block: None, .. } if is_append(recv.as_ref(), method.as_str(), args))
        // The view's own buffer: its emitters read the append by its hint.
        && e.hint().is_none()
}

/// `xs << a << b` as its root and the items.
fn chain(e: Expr) -> (Expr, Vec<Expr>) {
    if !append_of(&e) {
        return (e, Vec::new());
    }
    let ExprNode::Send { recv: Some(recv), mut args, .. } = *e.node else { unreachable!("append_of matched a send") };
    let (root, mut items) = chain(recv);
    items.append(&mut args);
    (root, items)
}

fn value_of_append(e: &mut Expr) {
    let (span, ty) = (e.span, e.ty.clone());
    let (root, items) = chain(std::mem::replace(e, Expr::new(span, ExprNode::Seq { exprs: vec![] })));
    let node = ExprNode::Send { recv: Some(root), method: Symbol::from(APPEND_VALUE), args: items, block: None, parenthesized: true };
    *e = Expr { ty, ..Expr::new(span, node) };
}

/// Whether reading `item` can read the Array `root` names.
fn may_read(item: &Expr, root: &Expr) -> bool {
    let here = match (&*item.node, &*root.node) {
        (ExprNode::Var { name, .. }, ExprNode::Var { name: root, .. }) => name == root,
        (ExprNode::Ivar { name }, ExprNode::Ivar { name: root }) => name == root,
        (ExprNode::Send { recv: None, .. } | ExprNode::SelfRef, ExprNode::Ivar { .. }) => true,
        _ => false,
    };
    let mut found = here;
    item.node.for_each_child(&mut |c| found |= may_read(c, root));
    found
}

/// The iterators whose block answers something the call reads. Any other block's last statement stays as written.
fn reads_block_value(method: &str) -> bool {
    matches!(
        method,
        "map" | "collect" | "flat_map" | "filter_map" | "select" | "filter" | "reject" | "find" | "detect" | "any?" | "all?" | "none?"
            | "sum" | "sort_by" | "min_by" | "max_by" | "group_by" | "partition" | "inject" | "reduce" | "sort" | "index_by" | "count"
    )
}
