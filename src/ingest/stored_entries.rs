//! `MAPPINGS = {}` in one opening of a class and `MAPPINGS["html4"] = { … }` in the body of another, in another file as htmlentities
//! writes its tables: no emitted body stores the entry, so the constant is written with it. `filled_constants` reads the same within one body.

use crate::App;
use crate::class_body::{BodyItem, ClassBody};
use crate::det::{HashMap, HashSet};
use crate::expr::{Expr, ExprNode, Literal};

pub(super) fn fold(app: &mut App) {
    let mut openings: HashMap<String, Vec<usize>> = HashMap::default();
    for (i, lc) in app.library_classes.iter().enumerate() {
        openings.entry(lc.name.0.as_str().to_string()).or_default().push(i);
    }
    let mut stored: Vec<&String> = openings.keys().filter(|class| openings[*class].iter().any(|i| app.library_classes[*i].calls().any(|c| store(class, c).is_some()))).collect();
    stored.sort();
    let folds: Vec<(Vec<usize>, String, Vec<(Expr, Expr)>)> = stored.into_iter().flat_map(|class| {
        let at = &openings[class];
        let bodies: Vec<&ClassBody> = at.iter().map(|i| &app.library_classes[*i].ran).collect();
        let names: std::collections::BTreeSet<String> = bodies.iter().flat_map(|b| b.statements()).filter_map(|s| Some(store(class, s.call()?)?.0.to_string())).collect();
        names.into_iter().filter_map(|name| Some((at.clone(), name.clone(), entries(class, &name, &bodies)?))).collect::<Vec<_>>()
    }).collect();
    for (at, name, all) in folds {
        for i in at {
            let lc = &mut app.library_classes[i];
            let class = lc.name.0.as_str().to_string();
            let kept: Vec<_> = std::mem::take(&mut lc.ran).into_statements().into_iter().filter(|s| !s.call().and_then(|c| store(&class, c)).is_some_and(|(n, ..)| n == name)).collect();
            lc.ran.extend(kept.into_iter().map(|mut statement| {
                if let BodyItem::Constant((n, value)) = &mut statement.item
                    && n.as_str() == name
                    && let ExprNode::Hash { entries, .. } = &mut *value.node
                {
                    *entries = all.clone();
                }
                statement
            }));
        }
    }
}

/// Every entry the constant holds once the bodies have run, or None where that is not plain: written twice, a key given twice (which
/// file ran last is not known here), a value that is no literal, or a body that reads the constant as it runs.
fn entries(class: &str, name: &str, bodies: &[&ClassBody]) -> Option<Vec<(Expr, Expr)>> {
    let mut written = None;
    let mut stores = Vec::new();
    for statement in bodies.iter().flat_map(|b| b.statements()) {
        if let Some((n, value)) = statement.constant() {
            if n.as_str() != name {
                if names(value, name) { return None }
                continue;
            }
            let ExprNode::Hash { entries, kwargs: false } = &*value.node else { return None };
            if written.replace(entries).is_some() { return None }
        } else if let Some(call) = statement.call().or_else(|| statement.write()) {
            match store(class, call) {
                Some((n, key, value)) if n == name => stores.push((key.clone(), value.clone())),
                _ if names(call, name) => return None,
                _ => {}
            }
        }
    }
    let all: Vec<(Expr, Expr)> = written?.iter().cloned().chain(stores).collect();
    let mut seen = HashSet::default();
    all.iter().all(|(key, value)| literal(value) && key_text(key).is_some_and(|k| seen.insert(k))).then_some(all)
}

/// `NAME[key] = value` on the class's own constant.
fn store<'a>(class: &str, call: &'a Expr) -> Option<(&'a str, &'a Expr, &'a Expr)> {
    let ExprNode::Send { recv: Some(recv), method, args, block: None, .. } = &*call.node else { return None };
    let (ExprNode::Const { path }, "[]=", [key, value]) = (&*recv.node, method.as_str(), args.as_slice()) else { return None };
    let (name, scope) = path.split_last()?;
    let scope: Vec<&str> = scope.iter().map(|s| s.as_str()).collect();
    (scope.is_empty() || scope.join("::") == class).then_some((name.as_str(), key, value))
}

fn key_text(key: &Expr) -> Option<String> {
    match &*key.node {
        ExprNode::Lit { value: value @ (Literal::Str { .. } | Literal::Sym { .. } | Literal::Int { .. }) } => Some(format!("{value:?}")),
        _ => None,
    }
}

fn literal(e: &Expr) -> bool {
    match &*e.node {
        ExprNode::Lit { .. } => true,
        ExprNode::Array { elements, .. } => elements.iter().all(literal),
        ExprNode::Hash { entries, .. } => entries.iter().all(|(k, v)| literal(k) && literal(v)),
        _ => false,
    }
}

fn names(e: &Expr, name: &str) -> bool {
    let mut found = matches!(&*e.node, ExprNode::Const { path } if path.last().is_some_and(|n| n.as_str() == name));
    e.node.for_each_child(&mut |child| found = found || names(child, name));
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(files: &[(&str, &str)]) -> (String, usize) {
        let tree: crate::vfs::FileTree = files.iter().map(|(path, text)| (std::path::PathBuf::from(path), text.as_bytes().to_vec())).collect();
        let app = crate::ingest::ingest_app_from_tree(tree).expect("ingest");
        let constants = app.library_classes.iter().flat_map(|c| c.ran.statements()).filter_map(|s| s.constant()).filter(|(n, _)| n.as_str() == "T");
        let left = app.library_classes.iter().flat_map(|c| c.calls()).filter(|c| store("Shelf", c).is_some()).count();
        (constants.map(|(_, v)| crate::emit::ruby::emit_expr(v)).collect(), left)
    }

    #[test]
    fn a_table_another_file_fills_is_written_with_its_entries() {
        let owner = ("app/models/shelf.rb", "class Shelf\n  T = {}\n  def self.at(k) = T[k]\nend\n");
        let (written, left) = table(&[owner, ("lib/shelf_parts.rb", "class Shelf\n  T[\"a\"] = { \"x\" => 1 }\n  Shelf::T[:b] = %w[y z]\nend\n")]);
        assert_eq!(left, 0);
        assert!(written.contains("\"x\" => 1") && written.contains("b"), "{written}");
        for body in ["T[\"a\"] = 1\n  T[\"a\"] = 2", "T[\"a\"] = Time.now", "T[key] = 1", "T[\"a\"] = 1\n  SIZE = T.size"] {
            let (written, left) = table(&[owner, ("lib/shelf_parts.rb", &format!("class Shelf\n  {body}\nend\n"))]);
            assert!(written == "{}" && left > 0, "{body}: {written}");
        }
    }
}
