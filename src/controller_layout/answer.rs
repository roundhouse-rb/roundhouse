//! What a `layout :method` answers in one action: the method read with `action_name`, `controller_name` and
//! `controller_path` for what they are there. Anything else it asks (`request`, an ivar, another method) is no answer.

use crate::expr::{BoolOpKind, Expr, ExprNode, Literal, Pattern};

#[derive(Clone)]
enum Value {
    One(Literal),
    List(Vec<Literal>),
}

/// A value a statement has, or one the method returns there.
enum Run {
    On(Value),
    Returned(Value),
}

struct In<'a> {
    action: &'a str,
    controller_path: &'a str,
}

pub(super) fn of(body: &Expr, action: &str, controller_path: &str) -> Option<Literal> {
    let (Run::On(value) | Run::Returned(value)) = (In { action, controller_path }).run(body)?;
    match value {
        Value::One(answer @ (Literal::Str { .. } | Literal::Nil | Literal::Bool { value: false })) => Some(answer),
        _ => None,
    }
}

fn truthy(value: &Value) -> bool {
    !matches!(value, Value::One(Literal::Nil | Literal::Bool { value: false }))
}

fn bool_of(value: bool) -> Option<Run> {
    Some(Run::On(Value::One(Literal::Bool { value })))
}

impl In<'_> {
    fn run(&self, e: &Expr) -> Option<Run> {
        match &*e.node {
            ExprNode::Lit { value } => Some(Run::On(Value::One(value.clone()))),
            ExprNode::Array { elements, .. } => {
                let items: Option<Vec<Literal>> = elements
                    .iter()
                    .map(|item| match self.value(item)? {
                        Value::One(one) => Some(one),
                        Value::List(_) => None,
                    })
                    .collect();
                Some(Run::On(Value::List(items?)))
            }
            ExprNode::Seq { exprs } => {
                let mut last = Value::One(Literal::Nil);
                for statement in exprs {
                    match self.run(statement)? {
                        Run::On(value) => last = value,
                        returned => return Some(returned),
                    }
                }
                Some(Run::On(last))
            }
            ExprNode::Return { value } => Some(Run::Returned(self.value(value)?)),
            ExprNode::If { cond, then_branch, else_branch } => {
                let cond = self.value(cond)?;
                self.run(if truthy(&cond) { then_branch } else { else_branch })
            }
            ExprNode::BoolOp { op, left, right, .. } => {
                let left = self.value(left)?;
                match (op, truthy(&left)) {
                    (BoolOpKind::And, false) | (BoolOpKind::Or, true) => Some(Run::On(left)),
                    _ => self.run(right),
                }
            }
            ExprNode::Case { scrutinee, arms } => {
                let Value::One(asked) = self.value(scrutinee)? else { return None };
                for arm in arms {
                    let taken = match (&arm.pattern, &arm.guard) {
                        (Pattern::Wildcard, None) => true,
                        (Pattern::Lit { value: Literal::Regex { .. } }, _) => return None,
                        (Pattern::Lit { value }, None) => *value == asked,
                        _ => return None,
                    };
                    if taken {
                        return self.run(&arm.body);
                    }
                }
                Some(Run::On(Value::One(Literal::Nil)))
            }
            ExprNode::Send { recv, method, args, block: None, .. } => self.send(recv.as_ref(), method.as_str(), args),
            _ => None,
        }
    }

    fn value(&self, e: &Expr) -> Option<Value> {
        match self.run(e)? {
            Run::On(value) => Some(value),
            // Not read further: the statement it stands in is never finished.
            Run::Returned(_) => None,
        }
    }

    fn send(&self, recv: Option<&Expr>, method: &str, args: &[Expr]) -> Option<Run> {
        let Some(recv) = recv.filter(|r| !matches!(&*r.node, ExprNode::SelfRef)) else {
            let name = match method {
                "action_name" => self.action,
                "controller_path" => self.controller_path,
                "controller_name" => self.controller_path.rsplit('/').next()?,
                _ => return None,
            };
            return args.is_empty().then(|| Run::On(Value::One(Literal::Str { value: name.to_string() })));
        };
        let on = self.value(recv)?;
        let args: Vec<Value> = args.iter().map(|arg| self.value(arg)).collect::<Option<_>>()?;
        match (method, on, args.as_slice()) {
            ("!", on, []) => bool_of(!truthy(&on)),
            ("==", Value::One(a), [Value::One(b)]) => bool_of(a == *b),
            ("!=", Value::One(a), [Value::One(b)]) => bool_of(a != *b),
            ("include?", Value::List(items), [Value::One(one)]) => bool_of(items.contains(one)),
            ("in?", Value::One(one), [Value::List(items)]) => bool_of(items.contains(&one)),
            ("to_sym", Value::One(Literal::Str { value }), []) => Some(Run::On(Value::One(Literal::Sym { value: value.as_str().into() }))),
            ("to_s", one @ Value::One(Literal::Str { .. }), []) => Some(Run::On(one)),
            ("freeze", on, []) => Some(Run::On(on)),
            _ => None,
        }
    }
}
