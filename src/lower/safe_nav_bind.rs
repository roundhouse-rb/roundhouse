//! Not in each emitter: `(t = a.b) && t.c` needs an assignment that is a value, which no strict target but TypeScript has as Ruby does (#938).

use crate::app::App;
use crate::build_target::BuildTarget;
use crate::diagnostic::{Diagnostic, Severity};
use crate::expr::{Expr, ExprNode, LValue, Literal, is_safe_navigation};
use crate::ident::{Symbol, VarId};
use crate::span::Span;
use crate::ty::Ty;

pub(super) fn apply(app: &mut App, target: BuildTarget) -> Vec<Diagnostic> {
    let mut pass = Pass { target, refused: Vec::new() };
    if matches!(
        target,
        BuildTarget::Rust | BuildTarget::Go | BuildTarget::Python | BuildTarget::Crystal | BuildTarget::Elixir | BuildTarget::Kotlin | BuildTarget::Swift | BuildTarget::CSharp
    ) {
        super::for_each_hook_body(app, &mut |body| pass.statement(body, true));
        // Not errors: analysis reports a template no request reaches as warnings too.
        for view in app.views.iter_mut().filter(|v| app.unreachable_views.contains(&v.name)) {
            let reported = pass.refused.len();
            pass.value(&mut view.body);
            pass.refused[reported..].iter_mut().for_each(|d| d.severity = Severity::Warning);
        }
        super::for_each_emit_body(app, &mut |body| pass.value(body));
    }
    pass.refused
}

struct Pass {
    target: BuildTarget,
    refused: Vec<Diagnostic>,
}

struct SafeNav {
    bound: Option<(Symbol, Expr)>,
    read: Option<Expr>,
    call: Expr,
}

impl Pass {
    fn statement(&mut self, e: &mut Expr, answers: bool) {
        match &mut *e.node {
            ExprNode::Seq { exprs } => {
                let last = exprs.len().saturating_sub(1);
                let mut out = Vec::with_capacity(exprs.len());
                for (i, mut child) in exprs.drain(..).enumerate() {
                    let was_seq = matches!(&*child.node, ExprNode::Seq { .. });
                    self.statement(&mut child, answers && i == last);
                    match &mut *child.node {
                        ExprNode::Seq { exprs } if !was_seq => out.append(exprs),
                        _ => out.push(child),
                    }
                }
                *exprs = out;
            }
            ExprNode::While { body, .. } => self.statement(body, false),
            ExprNode::BeginRescue { body, rescues, else_branch, ensure, .. } => {
                self.statement(body, answers && else_branch.is_none());
                rescues.iter_mut().for_each(|r| self.statement(&mut r.body, answers));
                else_branch.iter_mut().for_each(|x| self.statement(x, answers));
                ensure.iter_mut().for_each(|x| self.statement(x, false));
            }
            _ => match safe_nav(e) {
                Some(nav) if !answers || written(&nav.call).is_some_and(|value| value.is_none_or(is_repeatable)) => {
                    *e = self.guard_statement(nav, answers, e.span)
                }
                Some(_) => {}
                None => {
                    if let ExprNode::If { then_branch, else_branch, .. } = &mut *e.node {
                        self.statement(then_branch, answers);
                        self.statement(else_branch, answers);
                    }
                }
            },
        }
    }

    // Not a `Let`: a write or a block is a statement on some targets and never a value.
    fn guard_statement(&mut self, nav: SafeNav, answers: bool, span: Span) -> Expr {
        if nav.bound.is_none() && nav.read.is_none() {
            return nav.call;
        }
        let mut call = nav.call;
        self.check_write(&call);
        nav.bound.iter().map(|(_, value)| value).chain(&nav.read).for_each(|value| self.check_index(value));
        let mut exprs = Vec::new();
        let read = match nav.bound {
            Some((temp, value)) => {
                let held = value.ty.clone().unwrap_or(Ty::Untyped);
                self.check_receiver(&held, span);
                retype(&mut call, &temp, &present_ty(&held));
                let ty = value.ty.clone();
                exprs.push(Expr { ty, ..Expr::new(span, ExprNode::Assign { target: LValue::Var { id: VarId(0), name: temp.clone() }, value }) });
                var(&temp, with_nil(held), span)
            }
            None => {
                let read = nav.read.expect("a receiver is bound or read");
                self.check_receiver(read.ty.as_ref().unwrap_or(&Ty::Untyped), span);
                read
            }
        };
        let answer = written(&call).flatten().filter(|_| answers).cloned();
        let ty = with_nil(answer.as_ref().unwrap_or(&call).ty.clone().unwrap_or(Ty::Untyped));
        let when_present = |then_branch: Expr| {
            let present = send(send(read.clone(), "nil?"), "!");
            Expr { ty: Some(ty.clone()), ..Expr::new(span, ExprNode::If { cond: present, then_branch, else_branch: nil() }) }
        };
        exprs.push(when_present(call));
        // Not the last of the same branch: Python has no expression that writes and then answers.
        exprs.extend(answer.map(when_present));
        if exprs.len() == 1 {
            return exprs.remove(0);
        }
        Expr { ty: Some(ty), ..Expr::new(span, ExprNode::Seq { exprs }) }
    }

    fn value(&mut self, e: &mut Expr) {
        if let ExprNode::If { cond, .. } | ExprNode::While { cond, .. } = &mut *e.node {
            self.test(cond);
        }
        if let Some(nav) = safe_nav(e) {
            let ty = e.ty.clone().or_else(|| nav.call.ty.clone());
            *e = self.guard(nav, nil(), with_nil(ty.unwrap_or(Ty::Untyped)), e.span);
        }
        e.node.for_each_child_mut(&mut |c| self.value(c));
    }

    // Not the optional itself: some targets have no truthiness for one.
    fn test(&mut self, e: &mut Expr) {
        if let Some(nav) = safe_nav(e) {
            let span = e.span;
            let never = lit(Literal::Bool { value: false }, Ty::Bool);
            if nav.call.ty == Some(Ty::Bool) {
                *e = self.guard(nav, never, Ty::Bool, span);
                return;
            }
            let ty = with_nil(e.ty.clone().or_else(|| nav.call.ty.clone()).unwrap_or(Ty::Untyped));
            let present = present_ty(&ty);
            if present == Ty::Bool {
                let held = Symbol::from(format!("{}_test", nav.name(span)));
                let answer = self.guard(nav, nil(), ty, span);
                *e = guarded(&held, answer, var(&held, Ty::Bool, span), never, Ty::Bool, span);
            } else if crate::analyze::never_falsy(&present) {
                *e = send(send(self.guard(nav, nil(), ty, span), "nil?"), "!");
            }
            return;
        }
        match &mut *e.node {
            ExprNode::BoolOp { left, right, .. } => {
                self.test(left);
                self.test(right);
            }
            ExprNode::Send { recv: Some(recv), method, args, .. } if method.as_str() == "!" && args.is_empty() => self.test(recv),
            _ => {}
        }
    }

    fn guard(&mut self, nav: SafeNav, absent: Expr, ty: Ty, span: Span) -> Expr {
        if (nav.bound.is_some() || nav.read.is_some()) && written(&nav.call).is_some() {
            self.refuse(span, "an assignment through `&.` is a statement here, and its value is read");
            return nil();
        }
        let name = nav.name(span);
        let mut call = nav.call;
        if nav.bound.is_some() || nav.read.is_some() {
            self.check_index(&call);
        }
        let value = match (nav.bound, nav.read) {
            (Some((_, value)), _) => value,
            (None, Some(read)) => {
                if let ExprNode::Send { recv: Some(recv), .. } = &mut *call.node {
                    *recv = var(&name, Ty::Untyped, span);
                }
                read
            }
            (None, None) => return call,
        };
        self.check_receiver(value.ty.as_ref().unwrap_or(&Ty::Untyped), span);
        self.check_index(&value);
        guarded(&name, value, call, absent, ty, span)
    }

    fn check_receiver(&mut self, ty: &Ty, span: Span) {
        // Not Python, Crystal or Elixir, which ask the value itself.
        let typed = matches!(self.target, BuildTarget::Rust | BuildTarget::Go | BuildTarget::Kotlin | BuildTarget::Swift | BuildTarget::CSharp);
        if typed && matches!(present_ty(ty), Ty::Untyped | Ty::Var { .. }) {
            self.refuse(span, "the receiver's type is not known, so this target has no call to write");
        }
    }

    fn check_index(&mut self, e: &Expr) {
        if self.target == BuildTarget::Rust
            && matches!(&*e.node, ExprNode::Send { recv: Some(r), method, args, .. }
                if method.as_str() == "[]" && args.len() == 1 && !matches!(&*args[0].node, ExprNode::Range { .. }) && matches!(r.ty.as_ref().map(present_ty), Some(Ty::Array { .. })))
        {
            self.refuse(e.span, "an Array's `[]` answers the bare element on this target, with no nil past its end");
        }
    }

    fn check_write(&mut self, call: &Expr) {
        // Not refused for a call that saves: the row is written whichever copy is asked.
        if written(call).is_none() {
            return;
        }
        match self.target {
            BuildTarget::Rust | BuildTarget::Elixir => {
                self.refuse(call.span, "the receiver is a copy on this target, and the assignment would be lost with it")
            }
            BuildTarget::Go => self.refuse(call.span, "a nullable column is a pointer on this target, which takes no assigned value"),
            _ => {}
        }
    }

    fn refuse(&mut self, span: Span, detail: &str) {
        self.refused.push(Diagnostic::unsupported(span, Some(Symbol::from(self.target.as_str())), "safe navigation", detail));
    }
}

impl SafeNav {
    fn name(&self, span: Span) -> Symbol {
        match &self.bound {
            Some((temp, _)) => temp.clone(),
            None => Symbol::from(format!("{}_read{}", crate::expr::SAFE_NAV_TEMP, span.end)),
        }
    }
}

// Not the `&&` alone: ingest writes `a&.b ||= v` as `a.nil? ? nil : (a.b ||= v)`.
fn safe_nav(e: &Expr) -> Option<SafeNav> {
    let (left, call) = match &*e.node {
        ExprNode::BoolOp { op, surface, left, right } if is_safe_navigation(*op, *surface, left) => (left, right),
        ExprNode::If { cond, then_branch, else_branch } if is_nil(then_branch) && matches!(&*else_branch.node, ExprNode::OpAssign { .. }) => {
            let ExprNode::Send { recv: Some(recv), method, args, .. } = &*cond.node else { return None };
            // Not any `x.nil? ? nil : (n += 1)`, whose assignment goes through nothing.
            let ExprNode::OpAssign { target: LValue::Attr { recv: through, .. } | LValue::Index { recv: through, .. }, .. } = &*else_branch.node else {
                return None;
            };
            let read = match &*recv.node {
                ExprNode::Assign { target: LValue::Var { id, name }, .. } => ExprNode::Var { id: *id, name: name.clone() },
                node => node.clone(),
            };
            if method.as_str() != "nil?" || !args.is_empty() || !same_read(&read, &through.node) {
                return None;
            }
            (recv, else_branch)
        }
        _ => return None,
    };
    let (bound, value) = match &*left.node {
        ExprNode::Assign { target: LValue::Var { name, .. }, value } => (Some(name.clone()), value),
        _ => (None, left),
    };
    if !may_be_nil(value.ty.as_ref()) || matches!(&*value.node, ExprNode::Lit { value } if *value != Literal::Nil) {
        if bound.is_none() {
            return Some(SafeNav { bound: None, read: None, call: call.clone() });
        }
        let mut call = call.clone();
        if let ExprNode::Send { recv: Some(recv), .. } = &mut *call.node
            && matches!(&*recv.node, ExprNode::Var { name, .. } if Some(name) == bound.as_ref())
        {
            *recv = value.clone();
            return Some(SafeNav { bound: None, read: None, call });
        }
    }
    Some(match bound {
        Some(name) => SafeNav { bound: Some((name, value.clone())), read: None, call: call.clone() },
        None => SafeNav { bound: None, read: Some(value.clone()), call: call.clone() },
    })
}

fn same_read(one: &ExprNode, other: &ExprNode) -> bool {
    match (one, other) {
        (ExprNode::Var { name: a, .. }, ExprNode::Var { name: b, .. }) | (ExprNode::Ivar { name: a }, ExprNode::Ivar { name: b }) => a == b,
        (ExprNode::SelfRef, ExprNode::SelfRef) => true,
        (ExprNode::Const { path: a }, ExprNode::Const { path: b }) => a == b,
        _ => false,
    }
}

fn written(call: &Expr) -> Option<Option<&Expr>> {
    match &*call.node {
        ExprNode::OpAssign { .. } => Some(None),
        ExprNode::Assign { target: LValue::Attr { .. } | LValue::Index { .. }, value } => Some(Some(value)),
        ExprNode::Send { recv: Some(_), method, args, .. } if is_writer(method.as_str()) => Some(args.last()),
        _ => None,
    }
}

fn is_writer(method: &str) -> bool {
    method.strip_suffix('=').is_some_and(|name| name == "[]" || name.ends_with(|c: char| c.is_alphanumeric() || c == '_'))
}

fn is_repeatable(e: &Expr) -> bool {
    matches!(&*e.node, ExprNode::Lit { .. } | ExprNode::Var { .. })
}

fn guarded(name: &Symbol, value: Expr, mut call: Expr, absent: Expr, ty: Ty, span: Span) -> Expr {
    let held = value.ty.clone().unwrap_or(Ty::Untyped);
    retype(&mut call, name, &present_ty(&held));
    let cond = send(var(name, with_nil(held), span), "nil?");
    let body = Expr { ty: Some(ty.clone()), ..Expr::new(span, ExprNode::If { cond, then_branch: absent, else_branch: call }) };
    Expr { ty: Some(ty), ..Expr::new(span, ExprNode::Let { id: VarId(0), name: name.clone(), value, body }) }
}

fn retype(e: &mut Expr, name: &Symbol, present: &Ty) {
    if matches!(&*e.node, ExprNode::Var { name: read, .. } if read == name) {
        e.ty = Some(present.clone());
    }
    e.node.for_each_child_mut(&mut |c| retype(c, name, present));
}

fn may_be_nil(ty: Option<&Ty>) -> bool {
    match ty {
        None | Some(Ty::Nil | Ty::Untyped | Ty::Var { .. }) => true,
        Some(Ty::Class { id, .. }) => matches!(id.0.as_str(), "Object" | "BasicObject" | "Kernel" | "NilClass"),
        Some(Ty::Union { variants }) => variants.iter().any(|v| may_be_nil(Some(v))),
        Some(_) => false,
    }
}

fn with_nil(ty: Ty) -> Ty {
    match ty {
        Ty::Nil | Ty::Untyped | Ty::Var { .. } | Ty::Bottom => ty,
        Ty::Union { ref variants } if variants.contains(&Ty::Nil) => ty,
        Ty::Union { variants } => Ty::Union { variants: variants.iter().cloned().chain([Ty::Nil]).collect::<Vec<_>>().into() },
        ty => Ty::Union { variants: vec![ty, Ty::Nil].into() },
    }
}

fn present_ty(ty: &Ty) -> Ty {
    let Ty::Union { variants } = ty else { return ty.clone() };
    let present: Vec<Ty> = variants.iter().filter(|v| !matches!(v, Ty::Nil)).cloned().collect();
    match present.as_slice() {
        [one] => one.clone(),
        _ => Ty::Union { variants: present.into() },
    }
}

fn is_nil(e: &Expr) -> bool {
    matches!(&*e.node, ExprNode::Lit { value: Literal::Nil })
}

fn var(name: &Symbol, ty: Ty, span: Span) -> Expr {
    Expr { ty: Some(ty), ..Expr::new(span, ExprNode::Var { id: VarId(0), name: name.clone() }) }
}

fn lit(value: Literal, ty: Ty) -> Expr {
    Expr { ty: Some(ty), ..Expr::new(Span::synthetic(), ExprNode::Lit { value }) }
}

fn nil() -> Expr {
    lit(Literal::Nil, Ty::Nil)
}

fn send(recv: Expr, method: &str) -> Expr {
    let node = ExprNode::Send { recv: Some(recv), method: Symbol::from(method), args: vec![], block: None, parenthesized: false };
    Expr { ty: Some(Ty::Bool), ..Expr::new(Span::synthetic(), node) }
}
