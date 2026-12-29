//! Not the ivar's own name: a `static` field shares one namespace with the static methods of the class, its ancestors and its descendants (#1266).

use crate::det::{HashMap, HashSet};
use crate::dialect::{AccessorKind, LibraryClass, MethodDef, MethodReceiver};
use crate::emit::controller_ivars::{ivars_in, rename};
use crate::expr::{Expr, ExprNode, LValue, OpAssignOp};
use crate::ident::Symbol;

pub(super) fn shadowing(app: &[&LibraryClass], runtime: &[LibraryClass]) -> HashMap<String, HashMap<Symbol, Symbol>> {
    let classes: Vec<&LibraryClass> = app.iter().copied().chain(runtime).collect();
    let by_name: HashMap<&str, usize> = classes.iter().enumerate().rev().map(|(i, c)| (c.name.0.as_str(), i)).collect();
    let parent = |i: usize| -> Option<usize> {
        let name = classes[i].parent.as_ref()?.0.as_str();
        by_name.get(name).copied().or_else(|| {
            let last = |n: &str| n.rsplit("::").next().unwrap_or(n).to_string();
            let mut hits = (0..classes.len()).filter(|&j| last(classes[j].name.0.as_str()) == last(name));
            hits.next().filter(|_| hits.next().is_none())
        })
    };
    let ivars: Vec<HashSet<Symbol>> = classes.iter().map(|c| class_side_ivars(c)).collect();
    let mut moved: Vec<HashSet<Symbol>> = classes.iter().zip(&ivars).map(|(c, ivars)| {
        ivars.iter().filter(|n| class_methods(c, n).any(|m| !stands_for_field(m, n))).cloned().collect()
    }).collect();
    let lineage: Vec<(usize, usize)> = (0..app.len())
        .flat_map(|i| std::iter::successors(parent(i), |&j| parent(j)).take(16).filter(move |&j| j != i).map(move |j| (i, j)))
        .collect();
    loop {
        let mut met: Vec<(usize, Symbol)> = Vec::new();
        for &(child, ancestor) in &lineage {
            for (one, other) in [(child, ancestor), (ancestor, child)] {
                for name in ivars[one].difference(&moved[one]) {
                    let keeps_method = class_methods(classes[other], name).next().is_some()
                        && (!ivars[other].contains(name) || moved[other].contains(name));
                    if keeps_method || moved[other].contains(name) {
                        met.push((one, name.clone()));
                    }
                }
            }
        }
        if met.is_empty() {
            break;
        }
        for (i, name) in met {
            moved[i].insert(name);
        }
    }
    let mut taken: HashSet<String> = HashSet::default();
    if moved.iter().take(app.len()).any(|names| !names.is_empty()) {
        for (class, ivars) in classes.iter().zip(&ivars) {
            taken.extend(class.methods().map(|m| super::library::sanitize_identifier(m.name.as_str())));
            taken.extend(ivars.iter().map(|n| n.as_str().to_string()));
        }
    }
    let mut names: Vec<Symbol> = moved.iter().take(app.len()).flatten().cloned().collect();
    names.sort_by(|a, b| a.as_str().cmp(b.as_str()));
    names.dedup();
    let mut fields: HashMap<Symbol, Symbol> = HashMap::default();
    for name in names {
        let base = format!("class_{}", name.as_str());
        let free = (2..).map(|n| format!("{base}_{n}"));
        let to = std::iter::once(base.clone()).chain(free).find(|n| !taken.contains(n)).expect("an unused name");
        taken.insert(to.clone());
        fields.insert(name, Symbol::from(to));
    }
    app.iter()
        .zip(&moved)
        .filter(|(_, names)| !names.is_empty())
        .map(|(class, names)| (class.name.0.as_str().to_string(), names.iter().map(|n| (n.clone(), fields[n].clone())).collect()))
        .collect()
}

pub(super) fn apply(class: &mut LibraryClass, moved: &HashMap<String, HashMap<Symbol, Symbol>>) {
    let Some(names) = moved.get(class.name.0.as_str()) else { return };
    let mut starts = Vec::new();
    for m in class.methods_mut().filter(|m| matches!(m.receiver, MethodReceiver::Class)) {
        // Not left to the `||=`: the field's default for its type, an empty list, is truthy.
        if names.contains_key(&m.name) && stands_for_field(m, &m.name) && m.kind != AccessorKind::AttributeReader {
            starts.extend(memo_start(&m.body));
        }
        // Not a reader any more: the emit drops one for a field of its own name.
        if m.kind == AccessorKind::AttributeReader && names.contains_key(&m.name) {
            m.kind = AccessorKind::Method;
        }
        rename(&mut m.body, names);
        m.params.iter_mut().filter_map(|p| p.default.as_mut()).for_each(|d| rename(d, names));
    }
    let written = |name: &Symbol, class: &LibraryClass| {
        class.ran.variables().any(|e| matches!(&*e.node, ExprNode::Assign { target: LValue::Ivar { name: n }, .. } if n == name))
    };
    // Ahead of the body, which may call the method that reads it.
    let mut first: Vec<(Symbol, Expr)> = Vec::new();
    for (name, start) in starts {
        if !written(&name, class) && !first.iter().any(|(n, _)| *n == name) {
            first.push((name, start));
        }
    }
    class.ran.start_with(first.into_iter().map(|(_, start)| start));
    class.ran.variables_mut().for_each(|e| rename(e, names));
}

fn memo_start(body: &Expr) -> Option<(Symbol, Expr)> {
    let body = match &*body.node {
        ExprNode::Seq { exprs } if exprs.len() == 1 => &exprs[0],
        _ => body,
    };
    let ExprNode::OpAssign { target: LValue::Ivar { name }, value, .. } = &*body.node else { return None };
    let start = ExprNode::Assign { target: LValue::Ivar { name: name.clone() }, value: value.clone() };
    Some((name.clone(), Expr { ty: value.ty.clone(), ..Expr::new(body.span, start) }))
}

// Not one an `attr_writer` writes: its callers assign the field by the attribute's name.
fn class_side_ivars(class: &LibraryClass) -> HashSet<Symbol> {
    let mut out = HashSet::default();
    for m in class.methods().filter(|m| matches!(m.receiver, MethodReceiver::Class)) {
        ivars_in(&m.body, &mut out);
        m.params.iter().filter_map(|p| p.default.as_ref()).for_each(|d| ivars_in(d, &mut out));
    }
    for m in class.methods().filter(|m| matches!(m.receiver, MethodReceiver::Class) && m.kind == AccessorKind::AttributeWriter) {
        out.remove(&Symbol::from(m.name.as_str().trim_end_matches('=')));
    }
    out
}

fn class_methods<'a>(class: &'a LibraryClass, ivar: &'a Symbol) -> impl Iterator<Item = &'a MethodDef> {
    class.methods().filter(move |m| {
        matches!(m.receiver, MethodReceiver::Class) && super::library::sanitize_identifier(m.name.as_str()) == ivar.as_str()
    })
}

fn stands_for_field(m: &MethodDef, ivar: &Symbol) -> bool {
    if m.kind == AccessorKind::AttributeReader {
        return true;
    }
    let body = match &*m.body.node {
        ExprNode::Seq { exprs } if exprs.len() == 1 => &exprs[0],
        _ => &m.body,
    };
    m.params.is_empty()
        && match &*body.node {
            ExprNode::Ivar { name } => name == ivar,
            ExprNode::OpAssign { target: LValue::Ivar { name }, op: OpAssignOp::OrOr, value } => {
                name == ivar && super::declarable_constant_value(value).is_some()
            }
            _ => false,
        }
}
