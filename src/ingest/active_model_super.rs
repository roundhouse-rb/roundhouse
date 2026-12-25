// Not left as `super(**kwargs)`: past ActiveModel::Model's initialize there is only Object's, which takes no keywords, and that initialize is assigning each key through its writer.
use crate::app::App;
use crate::dialect::{MethodReceiver, ModelBodyItem};
use crate::expr::{Expr, ExprNode, Literal};
use crate::ident::Symbol;

pub(super) fn rewrite(app: &mut App) {
    for model in &mut app.models {
        if model.parent.is_some() {
            continue;
        }
        if !includes_active_model(model) {
            continue;
        }
        let mut writers: Vec<String> = Vec::new();
        for item in &model.body {
            match item {
                ModelBodyItem::Unknown { expr, .. } => {
                    if let ExprNode::Send { recv: None, method, args, .. } = &*expr.node {
                        if matches!(method.as_str(), "attr_accessor" | "attr_writer") {
                            for a in args {
                                match &*a.node {
                                    ExprNode::Lit { value: Literal::Sym { value } } => {
                                        writers.push(value.as_str().to_string());
                                    }
                                    ExprNode::Lit { value: Literal::Str { value } } => {
                                        writers.push(value.clone());
                                    }
                                    _ => {}
                                }
                            }
                        } else if method.as_str() == "attribute"
                            && let Some(first) = args.first()
                        {
                            match &*first.node {
                                ExprNode::Lit { value: Literal::Sym { value } } => {
                                    writers.push(value.as_str().to_string());
                                }
                                ExprNode::Lit { value: Literal::Str { value } } => {
                                    writers.push(value.clone());
                                }
                                _ => {}
                            }
                        }
                    }
                }
                ModelBodyItem::Method { method, .. } if method.receiver == MethodReceiver::Instance => {
                    if let Some(base) = method.name.as_str().strip_suffix('=')
                        && !base.is_empty()
                        && !matches!(base, "=" | "!" | "<" | ">" | "[]")
                    {
                        writers.push(base.to_string());
                    }
                }
                _ => {}
            }
        }
        writers.sort();
        writers.dedup();
        let class_name = model.name.0.as_str().to_string();
        for method in model.methods_mut() {
            if method.receiver != MethodReceiver::Instance || method.name.as_str() != "initialize" {
                continue;
            }
            let zsuper_target = match method.params.as_slice() {
                [] => ZSuperTarget::Empty,
                [p] if (!p.keyword && !p.rest) || (p.keyword && p.rest) => {
                    ZSuperTarget::Single(p.name.clone())
                }
                _ => ZSuperTarget::Unsupported,
            };
            let tmp = fresh_local_name(method);
            replace_super(&mut method.body, &zsuper_target, &tmp, &writers, &class_name);
        }
    }
}

pub(super) fn includes_active_model(model: &crate::dialect::Model) -> bool {
    model.body.iter().any(|item| {
        matches!(item, ModelBodyItem::Unknown { expr, .. } if include_of(expr, &["ActiveModel::Model", "ActiveModel::API"]))
    })
}

enum ZSuperTarget {
    Empty,
    Single(Symbol),
    Unsupported,
}

fn fresh_local_name(method: &crate::dialect::MethodDef) -> Symbol {
    let mut used = crate::det::HashSet::default();
    for p in &method.params {
        used.insert(p.name.as_str().to_string());
    }
    if let Some(bp) = &method.block_param {
        used.insert(bp.as_str().to_string());
    }
    fn collect_locals(e: &Expr, used: &mut crate::det::HashSet<String>) {
        match &*e.node {
            ExprNode::Var { name, .. } | ExprNode::Let { name, .. } => {
                used.insert(name.as_str().to_string());
            }
            ExprNode::Assign { target: crate::expr::LValue::Var { name, .. }, .. }
            | ExprNode::OpAssign { target: crate::expr::LValue::Var { name, .. }, .. } => {
                used.insert(name.as_str().to_string());
            }
            _ => {}
        }
        e.node.for_each_child(&mut |c| collect_locals(c, used));
    }
    collect_locals(&method.body, &mut used);
    if !used.contains("__active_model_attrs") {
        return Symbol::from("__active_model_attrs");
    }
    let mut i = 0usize;
    loop {
        let cand = format!("__active_model_attrs_{i}");
        if !used.contains(&cand) {
            return Symbol::from(cand);
        }
        i += 1;
    }
}

fn include_of(e: &Expr, names: &[&str]) -> bool {
    let ExprNode::Send { recv: None, method, args, .. } = &*e.node else { return false };
    method.as_str() == "include"
        && args.iter().any(|a| matches!(&*a.node, ExprNode::Const { path }
            if names.contains(&path.iter().map(|p| p.as_str()).filter(|p| !p.is_empty()).collect::<Vec<_>>().join("::").as_str())))
}

fn assignment(rest: &Symbol, writers: &[String], class_name: &str) -> Option<Expr> {
    let r = rest.as_str();
    let mut src = format!("def __active_model_assign({r})\n  if {r}\n    {r}.each do |__am_key, __am_value|\n      case __am_key.to_s\n");
    for w in writers {
        src.push_str(&format!("      when \"{w}\" then self.{w} = __am_value\n"));
    }
    src.push_str(&format!(
        "      else raise ActiveModel::UnknownAttributeError.new(self, __am_key.to_s, \"unknown attribute '#{{__am_key}}' for {class_name}.\")\n      end\n    end\n  end\n  nil\nend\n"
    ));
    let mut methods = crate::runtime_src::parse_methods(&src).ok()?;
    methods.pop().map(|m| m.body)
}

fn replace_super(
    e: &mut Expr,
    zsuper_target: &ZSuperTarget,
    tmp: &Symbol,
    writers: &[String],
    class_name: &str,
) {
    e.node.for_each_child_mut(&mut |c| replace_super(c, zsuper_target, tmp, writers, class_name));
    let ExprNode::Super { args, block: None } = &*e.node else {
        return;
    };
    let span = e.span;
    match args {
        None => match zsuper_target {
            ZSuperTarget::Empty => {
                *e = Expr::new(span, ExprNode::Lit { value: Literal::Nil });
            }
            ZSuperTarget::Single(name) => {
                if let Some(mut assign) = assignment(name, writers, class_name) {
                    assign.span = span;
                    *e = assign;
                }
            }
            ZSuperTarget::Unsupported => {}
        },
        Some(args) if args.is_empty() => {
            *e = Expr::new(span, ExprNode::Lit { value: Literal::Nil });
        }
        Some(args) if args.len() == 1 => {
            let arg = &args[0];
            if let ExprNode::KeywordSplat { value } = &*arg.node
                && let ExprNode::Var { name, .. } = &*value.node
            {
                if let Some(mut assign) = assignment(name, writers, class_name) {
                    assign.span = span;
                    *e = assign;
                }
                return;
            }
            let mut value = match &*arg.node {
                ExprNode::KeywordSplat { value } => value.clone(),
                _ => arg.clone(),
            };
            if let ExprNode::Hash { kwargs, .. } = &mut *value.node {
                *kwargs = false;
            }
            if let Some(assign) = assignment(tmp, writers, class_name) {
                let bind = Expr::new(
                    span,
                    ExprNode::Assign {
                        target: crate::expr::LValue::Var { id: crate::ident::VarId(0), name: tmp.clone() },
                        value,
                    },
                );
                *e = Expr::new(span, ExprNode::Seq { exprs: vec![bind, assign] });
            }
        }
        _ => {}
    }
}
