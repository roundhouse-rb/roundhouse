//! Mail's own delivery API, as a mailer's code reaches it through the mail
//! it built (forem's `Deliverable` concern):
//!
//! ```ruby
//! message.delivery_method(DeliveryMethods::CustomerIo, options)
//! ```
//!
//! makes the mail deliver through `DeliveryMethods::CustomerIo.new(options).deliver!(mail)`.
//! The class arrives as a value (forem picks one of two in a local), which
//! the runtime cannot hold typed, so the call names it instead
//! (`__delivery_class(klass && klass.name, options)`), and each root mailer gets a
//! `__deliver_through(name, settings, mail)` that constructs the app's
//! class of that name: every app class with a one-argument `deliver!`,
//! which is what Mail calls on a delivery method.
//!
//! A built-in method by its Symbol (`delivery_method(:smtp, settings)`)
//! is the runtime's `Message#delivery_method` as written.

use crate::app::App;
use crate::dialect::MethodReceiver;
use crate::expr::{Expr, ExprNode, Literal};
use crate::ident::Symbol;
use crate::span::Span;

/// The app's delivery classes: a class (not a module) with an instance
/// `deliver!` of one required parameter.
fn delivery_classes(app: &App) -> Vec<String> {
    let mut out: Vec<String> = app
        .library_classes
        .iter()
        .filter(|lc| !lc.is_module && !lc.is_file_constants())
        .filter(|lc| {
            lc.methods.iter().any(|m| {
                m.receiver == MethodReceiver::Instance
                    && m.name.as_str() == "deliver!"
                    && m.params.len() == 1
                    && m.params[0].default.is_none()
                    && !m.params[0].keyword
                    && !m.params[0].rest
            })
        })
        .map(|lc| lc.name.0.as_str().to_string())
        .collect();
    out.sort();
    out.dedup();
    out
}

/// `recv.delivery_method(klass, options)` with a first argument that is no Symbol: Mail's choice of a delivery class.
fn chooses_class(e: &Expr, aliases: &[Symbol]) -> bool {
    let ExprNode::Send { recv: Some(recv), method, args, block: None, .. } = &*e.node else { return false };
    method.as_str() == "delivery_method"
        && (is_the_mail(recv) || matches!(&*recv.node, ExprNode::Var { name, .. } if aliases.contains(name)))
        && (1..=2).contains(&args.len())
        && !matches!(&*args[0].node, ExprNode::Lit { value: Literal::Sym { .. } | Literal::Nil })
}

/// A mailer's `message` or `mail` read: an app's own `delivery_method` on any other receiver keeps its name.
fn is_the_mail(recv: &Expr) -> bool {
    // Not only a bare `mail`: `mail(to: …)` answers the mail it builds too.
    let reads = |method: &Symbol, args: &[Expr]| method.as_str() == "mail" || (method.as_str() == "message" && args.is_empty());
    matches!(&*recv.node, ExprNode::Send { recv: None, method, args, block: None, .. } if reads(method, args))
        || matches!(&*recv.node, ExprNode::Send { recv: Some(r), method, args, block: None, .. }
            if reads(method, args) && matches!(&*r.node, ExprNode::SelfRef))
}

/// The locals a method binds to its mail (`m = message`), and to one of those in turn.
/// Not a local any assignment binds to something else: the names carry no binding point, so one would match after it.
fn mail_aliases(body: &Expr) -> Vec<Symbol> {
    let mut assigned: Vec<(Symbol, Expr)> = Vec::new();
    walk(body, &mut |e| {
        if let ExprNode::Assign { target: crate::expr::LValue::Var { name, .. }, value } = &*e.node {
            assigned.push((name.clone(), value.clone()));
        }
    });
    let mut out: Vec<Symbol> = Vec::new();
    loop {
        let before = out.len();
        for (name, _) in &assigned {
            if out.contains(name) {
                continue;
            }
            let every = assigned.iter().filter(|(n, _)| n == name).all(|(_, value)| {
                is_the_mail(value) || matches!(&*value.node, ExprNode::Var { name: from, .. } if out.contains(from))
            });
            if every {
                out.push(name.clone());
            }
        }
        if out.len() == before {
            return out;
        }
    }
}

/// `choice && choice.name`: a nil choice reads the mail's delivery, as `delivery_method(nil)` does.
fn name_or_nil(choice: Expr) -> Expr {
    let span = choice.span;
    let name_of = |recv: Expr| Expr::new(span, ExprNode::Send { recv: Some(recv), method: Symbol::from("name"), args: vec![], block: None, parenthesized: false });
    let and = |left: Expr, right: Expr| {
        Expr::new(span, ExprNode::BoolOp { op: crate::expr::BoolOpKind::And, surface: crate::expr::BoolOpSurface::Symbol, left, right })
    };
    if matches!(&*choice.node, ExprNode::Var { .. } | ExprNode::Ivar { .. } | ExprNode::Const { .. }) {
        return and(choice.clone(), name_of(choice));
    }
    // One local per site, as `&.` lowers: the choice is evaluated once.
    let temp = Symbol::from(format!("__delivery_choice{}", span.end));
    let read = Expr::new(span, ExprNode::Var { id: crate::ident::VarId(0), name: temp.clone() });
    let bound = Expr::new(span, ExprNode::Assign { target: crate::expr::LValue::Var { id: crate::ident::VarId(0), name: temp }, value: choice });
    and(bound, name_of(read))
}

fn walk_mut(e: &mut Expr, f: &mut dyn FnMut(&mut Expr)) {
    f(e);
    e.node.for_each_child_mut(&mut |c| walk_mut(c, f));
}

fn walk(e: &Expr, f: &mut dyn FnMut(&Expr)) {
    f(e);
    e.node.for_each_child(&mut |c| walk(c, f));
}

/// Each call that chooses a class, by span.
fn choosing_calls(app: &App) -> Vec<Span> {
    let mut out = Vec::new();
    for lc in &app.library_classes {
        for m in &lc.methods {
            let aliases = mail_aliases(&m.body);
            walk(&m.body, &mut |e| {
                if chooses_class(e, &aliases) {
                    out.push(e.span);
                }
            });
        }
    }
    out
}

pub(crate) fn expand(app: &mut App) {
    if choosing_calls(app).is_empty() {
        return;
    }
    for lc in app.library_classes.iter_mut() {
        for m in lc.methods.iter_mut() {
            let aliases = mail_aliases(&m.body);
            walk_mut(&mut m.body, &mut |e| {
                if !chooses_class(e, &aliases) {
                    return;
                }
                let ExprNode::Send { method, args, .. } = &mut *e.node else { return };
                *method = Symbol::from("__delivery_class");
                let klass = args[0].clone();
                let span = klass.span;
                args[0] = name_or_nil(klass);
                if args.len() == 1 {
                    args.push(Expr::new(span, ExprNode::Lit { value: Literal::Nil }));
                }
            });
        }
    }
    let classes = delivery_classes(app);
    let mailers = crate::lower::mailer_class_side::mailer_names(app);
    let mut arms = String::new();
    for name in &classes {
        arms.push_str(&format!("    when {name:?}\n      ::{name}.new(settings).deliver!(mail)\n"));
    }
    let body = if arms.is_empty() {
        "    raise ArgumentError, \"no delivery method #{name}\"\n".to_string()
    } else {
        format!("    case name\n{arms}    else\n      raise ArgumentError, \"no delivery method #{{name}}\"\n    end\n    nil\n")
    };
    let text = format!("class Generated\n  def __deliver_through(name, settings, mail)\n{body}  end\nend\n");
    let Ok(generated) =
        super::prism::scope(|| super::library_class::ingest_library_classes(text.as_bytes(), "<mail_delivery_classes>")).0
    else {
        return;
    };
    let Some(method) = generated.into_iter().flat_map(|c| c.methods).next() else { return };
    for lc in app.library_classes.iter_mut() {
        // A root mailer: its parent is no app or gem mailer (`Devise::Mailer`'s is its folded `parent_mailer`).
        let root = !lc.parent.as_ref().is_some_and(|p| mailers.contains(p.0.as_str().trim_start_matches("::")));
        if !root || !mailers.contains(lc.name.0.as_str()) {
            continue;
        }
        if lc.methods.iter().any(|m| m.receiver == MethodReceiver::Instance && m.name.as_str() == "__deliver_through") {
            continue;
        }
        let mut own = method.clone();
        own.enclosing_class = Some(lc.name.0.clone());
        lc.methods.push(own);
    }
}
