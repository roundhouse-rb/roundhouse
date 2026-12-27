// Not a class-level ivar like `mattr_accessor`: two requests served at once would read each other's `Current.account`.
use crate::dialect::LibraryClass;
use crate::expr::{ExprNode, Literal};
use crate::ident::Symbol;

const DECLS: &[&str] = &[
    "thread_mattr_accessor",
    "thread_mattr_reader",
    "thread_mattr_writer",
    "thread_cattr_accessor",
    "thread_cattr_reader",
    "thread_cattr_writer",
];

#[derive(Clone)]
struct Decl {
    name: Symbol,
    reader: bool,
    writer: bool,
    instance_reader: bool,
    instance_writer: bool,
}

pub fn lower_thread_mattr(app: &mut crate::App) {
    let mut raw_parents: Vec<(String, String)> = Vec::new();
    let mut known_owners: crate::det::HashSet<String> = crate::det::HashSet::default();
    let mut declared_attrs: crate::det::HashMap<String, crate::det::HashSet<String>> =
        crate::det::HashMap::default();
    for lc in &app.library_classes {
        let owner = lc.name.0.as_str().to_string();
        known_owners.insert(owner.clone());
        if let Some(parent) = &lc.parent {
            raw_parents.push((owner.clone(), parent.0.as_str().to_string()));
        }
        for call in lc.calls() {
            if let Some(found) = parse_decl_call(call) {
                let entry = declared_attrs.entry(owner.clone()).or_default();
                for d in found {
                    entry.insert(d.name.as_str().to_string());
                }
            }
        }
    }
    for model in &app.models {
        let owner = model.name.0.as_str().to_string();
        known_owners.insert(owner.clone());
        if let Some(parent) = &model.parent {
            raw_parents.push((owner.clone(), parent.0.as_str().to_string()));
        }
        for item in &model.body {
            if let crate::dialect::ModelBodyItem::Unknown { expr, .. } = item
                && let Some(found) = parse_decl_call(expr)
            {
                let entry = declared_attrs.entry(owner.clone()).or_default();
                for d in found {
                    entry.insert(d.name.as_str().to_string());
                }
            }
        }
    }
    let mut parent_of: crate::det::HashMap<String, String> = crate::det::HashMap::default();
    for (owner, raw_parent) in raw_parents {
        let canonical = raw_parent.trim_start_matches("::");
        if known_owners.contains(canonical) {
            parent_of.entry(owner).or_insert_with(|| canonical.to_string());
        }
    }

    let mut states: Vec<LibraryClass> = Vec::new();
    for lc in app.library_classes.iter_mut() {
        let decls = take_decls(lc);
        if decls.is_empty() {
            continue;
        }
        let owner = lc.name.0.as_str().to_string();
        let state = format!("{}ThreadState", owner.replace("::", ""));
        let is_class = !lc.is_module;
        let own_decls: Vec<Decl> = decls
            .iter()
            .filter(|d| {
                !is_class
                    || root_owner_for(&owner, d.name.as_str(), &parent_of, &declared_attrs) == owner
            })
            .cloned()
            .collect();
        let has_own_state = !own_decls.is_empty();
        if has_own_state {
            let state_src = synthesized_state_source(&state, &own_decls);
            match crate::ingest::ingest_library_classes(state_src.as_bytes(), "<thread_mattr>") {
                Ok(classes) => states.extend(classes),
                Err(err) => {
                    super::survey::record(&err);
                    continue;
                }
            }
        }
        let owner_src = synthesized_owner_source(
            &owner,
            &state,
            &decls,
            has_own_state,
            is_class,
            &parent_of,
            &declared_attrs,
        );
        match crate::ingest::ingest_library_classes(owner_src.as_bytes(), "<thread_mattr>") {
            Ok(classes) => {
                for c in classes {
                    // An accessor the class writes out itself stands, as one written after the macro does in Ruby.
                    let own = |m: &crate::dialect::MethodDef| {
                        m.receiver == crate::dialect::MethodReceiver::Instance
                            && lc.methods.iter().any(|x| x.receiver == m.receiver && x.name == m.name)
                    };
                    let added: Vec<_> = c.methods.into_iter().filter(|m| !own(m)).collect();
                    lc.methods.extend(added);
                }
            }
            Err(err) => super::survey::record(&err),
        }
    }
    for model in app.models.iter_mut() {
        let mut all_decls: Vec<Decl> = Vec::new();
        let mut positions: Vec<(usize, Vec<Decl>)> = Vec::new();
        for (idx, item) in model.body.iter().enumerate() {
            let crate::dialect::ModelBodyItem::Unknown { expr, .. } = item else { continue };
            if let Some(found) = parse_decl_call(expr) {
                all_decls.extend(found.iter().cloned());
                positions.push((idx, found));
            }
        }
        if all_decls.is_empty() {
            continue;
        }
        let owner = model.name.0.as_str().to_string();
        let state = format!("{}ThreadState", owner.replace("::", ""));
        let own_decls: Vec<Decl> = all_decls
            .iter()
            .filter(|d| root_owner_for(&owner, d.name.as_str(), &parent_of, &declared_attrs) == owner)
            .cloned()
            .collect();
        let has_own_state = !own_decls.is_empty();
        if has_own_state {
            let state_src = synthesized_state_source(&state, &own_decls);
            match crate::ingest::ingest_library_classes(state_src.as_bytes(), "<thread_mattr>") {
                Ok(classes) => states.extend(classes),
                Err(err) => {
                    super::survey::record(&err);
                    continue;
                }
            }
        }
        let mut replacements: crate::det::HashMap<usize, Vec<crate::dialect::ModelBodyItem>> =
            crate::det::HashMap::default();
        let mut include_state_helper = has_own_state;
        for (idx, decls) in positions {
            let owner_src = synthesized_owner_source(
                &owner,
                &state,
                &decls,
                include_state_helper,
                true,
                &parent_of,
                &declared_attrs,
            );
            include_state_helper = false;
            match crate::ingest::ingest_library_classes(owner_src.as_bytes(), "<thread_mattr>") {
                Ok(classes) => {
                    let items: Vec<_> = classes
                        .into_iter()
                        .flat_map(|c| c.methods)
                        .map(|method| crate::dialect::ModelBodyItem::Method {
                            method,
                            leading_comments: Vec::new(),
                            leading_blank_line: false,
                        })
                        .collect();
                    replacements.insert(idx, items);
                }
                Err(err) => super::survey::record(&err),
            }
        }
        let old_body = std::mem::take(&mut model.body);
        let mut new_body = Vec::with_capacity(old_body.len() + all_decls.len() * 4);
        for (idx, item) in old_body.into_iter().enumerate() {
            if let Some(generated) = replacements.remove(&idx) {
                new_body.extend(generated);
            } else {
                new_body.push(item);
            }
        }
        model.body = new_body;
    }
    app.library_classes.extend(states);
}

fn root_owner_for(
    owner: &str,
    attr: &str,
    parent_of: &crate::det::HashMap<String, String>,
    declared_attrs: &crate::det::HashMap<String, crate::det::HashSet<String>>,
) -> String {
    let mut best = owner.to_string();
    let mut seen: crate::det::HashSet<&str> = crate::det::HashSet::default();
    seen.insert(owner);
    let mut cur = owner;
    while let Some(parent) = parent_of.get(cur) {
        if !seen.insert(parent.as_str()) {
            break;
        }
        if declared_attrs.get(parent).is_some_and(|attrs| attrs.contains(attr)) {
            best = parent.clone();
        }
        cur = parent.as_str();
    }
    best
}

fn parse_decl_call(call: &crate::expr::Expr) -> Option<Vec<Decl>> {
    let ExprNode::Send { recv: None, method, args, block: None, .. } = &*call.node else { return None };
    let kw = method.as_str();
    if !DECLS.contains(&kw) {
        return None;
    }
    let mut names = Vec::new();
    let mut instance_accessor = true;
    let mut instance_reader = true;
    let mut instance_writer = true;
    for (idx, a) in args.iter().enumerate() {
        match &*a.node {
            ExprNode::Lit { value: Literal::Sym { value } } => names.push(value.clone()),
            ExprNode::Hash { entries, .. } if idx + 1 == args.len() => {
                for (k, v) in entries {
                    let ExprNode::Lit { value: Literal::Sym { value: key } } = &*k.node else { return None };
                    let ExprNode::Lit { value: Literal::Bool { value: flag } } = &*v.node else { return None };
                    match key.as_str() {
                        "instance_accessor" => instance_accessor = *flag,
                        "instance_reader" => instance_reader = *flag,
                        "instance_writer" => instance_writer = *flag,
                        // `default:` and any other option stay unexpanded for now.
                        _ => return None,
                    }
                }
            }
            _ => return None,
        }
    }
    if names.is_empty() {
        return None;
    }
    let reader = !kw.ends_with("_writer");
    let writer = !kw.ends_with("_reader");
    Some(
        names
            .into_iter()
            .map(|name| Decl {
                name,
                reader,
                writer,
                instance_reader: reader && instance_accessor && instance_reader,
                instance_writer: writer && instance_accessor && instance_writer,
            })
            .collect(),
    )
}

fn take_decls(lc: &mut LibraryClass) -> Vec<Decl> {
    let mut out = Vec::new();
    lc.retain_calls(|call| {
        if let Some(found) = parse_decl_call(call) {
            out.extend(found);
            false
        } else {
            true
        }
    });
    out
}

fn synthesized_state_source(state: &str, decls: &[Decl]) -> String {
    let mut state_src = format!("class {state}\n");
    let mut seen = crate::det::HashSet::default();
    for d in decls {
        let n = d.name.as_str();
        if !seen.insert(n) {
            continue;
        }
        state_src.push_str(&format!("  def {n}\n    @{n}\n  end\n\n  def {n}=(value)\n    @{n} = value\n  end\n\n"));
    }
    state_src.push_str("end\n");
    state_src
}

fn synthesized_owner_source(
    owner: &str,
    state: &str,
    decls: &[Decl],
    include_state_helper: bool,
    is_class: bool,
    parent_of: &crate::det::HashMap<String, String>,
    declared_attrs: &crate::det::HashMap<String, crate::det::HashSet<String>>,
) -> String {
    let owner_slug = owner.replace("::", "_");
    let key = format!("__thread_mattr_{owner_slug}");
    let helper = format!("__thread_state_{owner_slug}");
    let mut owner_src = format!("module {owner}\n");
    if include_state_helper {
        // Not `nil?`-guarded: `Thread#[]` answers untyped, and only an `is_a?` test narrows the slot to the state class.
        // Classes key per receiver (`object_id`, never `name` which could be a declared accessor) and give each
        // declaring owner its own helper so subclasses declaring their own accessors never shadow an inherited helper.
        if is_class {
            owner_src.push_str(&format!(
                "  def self.{helper}\n    slot = \"{key}_#{{object_id}}\"\n    s = Thread.current[slot]\n    return s if s.is_a?({state})\n    s = {state}.new\n    Thread.current[slot] = s\n    s\n  end\n\n"
            ));
        } else {
            owner_src.push_str(&format!(
                "  def self.{helper}\n    s = Thread.current[:{key}]\n    return s if s.is_a?({state})\n    s = {state}.new\n    Thread.current[:{key}] = s\n    s\n  end\n\n"
            ));
        }
    }
    let inst_recv = if is_class { "self.class" } else { owner };
    for d in decls {
        let n = d.name.as_str();
        // When a subclass redeclares one half (`thread_mattr_writer :mode`) of an attribute
        // already declared on an ancestor (`Parent`), route both halves through the ancestor's
        // state helper so reader and writer share one per-receiver slot.
        let attr_helper = if is_class {
            let root = root_owner_for(owner, n, parent_of, declared_attrs);
            format!("__thread_state_{}", root.replace("::", "_"))
        } else {
            helper.clone()
        };
        if d.reader {
            owner_src.push_str(&format!("  def self.{n}\n    {attr_helper}.{n}\n  end\n\n"));
        }
        if d.writer {
            owner_src.push_str(&format!("  def self.{n}=(value)\n    {attr_helper}.{n} = value\n  end\n\n"));
        }
        if d.instance_reader {
            owner_src.push_str(&format!("  def {n}\n    {inst_recv}.{n}\n  end\n\n"));
        }
        if d.instance_writer {
            owner_src.push_str(&format!("  def {n}=(value)\n    {inst_recv}.{n} = value\n  end\n\n"));
        }
    }
    owner_src.push_str("end\n");
    owner_src
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn class_state_helper_uses_distinct_owner_name_and_object_id_key() {
        let mut parent_of = crate::det::HashMap::default();
        parent_of.insert("Child".to_string(), "Parent".to_string());
        let mut declared_attrs: crate::det::HashMap<String, crate::det::HashSet<String>> =
            crate::det::HashMap::default();
        declared_attrs.entry("Parent".to_string()).or_default().insert("mode".to_string());
        declared_attrs.entry("Parent".to_string()).or_default().insert("name".to_string());
        declared_attrs.entry("Child".to_string()).or_default().insert("mode".to_string());
        declared_attrs.entry("Child".to_string()).or_default().insert("trace".to_string());

        let decl = Decl {
            name: crate::ident::Symbol::from("name"),
            reader: true,
            writer: true,
            instance_reader: true,
            instance_writer: true,
        };
        let parent = synthesized_owner_source(
            "Parent",
            "ParentThreadState",
            &[decl],
            true,
            true,
            &parent_of,
            &declared_attrs,
        );
        assert!(parent.contains("def self.__thread_state_Parent"));
        assert!(parent.contains("__thread_mattr_Parent_#{object_id}"));
        assert!(!parent.contains("#{name}"));
        assert!(parent.contains("def self.name\n    __thread_state_Parent.name"));

        let child_decls = vec![
            Decl {
                name: crate::ident::Symbol::from("mode"),
                reader: false,
                writer: true,
                instance_reader: false,
                instance_writer: true,
            },
            Decl {
                name: crate::ident::Symbol::from("trace"),
                reader: true,
                writer: true,
                instance_reader: true,
                instance_writer: true,
            },
        ];
        let child = synthesized_owner_source(
            "Child",
            "ChildThreadState",
            &child_decls,
            true,
            true,
            &parent_of,
            &declared_attrs,
        );
        assert!(child.contains("def self.__thread_state_Child"));
        assert!(child.contains("def self.mode=(value)\n    __thread_state_Parent.mode = value"));
        assert!(child.contains("def self.trace\n    __thread_state_Child.trace"));
        assert!(child.contains("def trace\n    self.class.trace"));
    }

    #[test]
    fn lower_thread_mattr_uses_resolved_superclass_without_rescoping() {
        let src = "\
class Base
  thread_mattr_accessor :mode
end
module N
  class Base
    thread_mattr_accessor :mode
  end
end
class N::Child < ::Base
  thread_mattr_accessor :mode
end
";
        let mut app = crate::App::new();
        app.library_classes =
            crate::ingest::ingest_library_classes(src.as_bytes(), "probe.rb").unwrap();
        // Simulate `written_names::resolve` storing canonical `Base` without leading `::`.
        let child = app
            .library_classes
            .iter_mut()
            .find(|c| c.name.0.as_str() == "N::Child")
            .unwrap();
        child.parent = Some(crate::ident::ClassId(crate::ident::Symbol::from("Base")));

        lower_thread_mattr(&mut app);

        let child = app
            .library_classes
            .iter()
            .find(|c| c.name.0.as_str() == "N::Child")
            .unwrap();
        let mode_reader = child
            .methods
            .iter()
            .find(|m| m.receiver == crate::dialect::MethodReceiver::Class && m.name.as_str() == "mode")
            .expect("generated class reader");
        let rendered = crate::emit::ruby::emit_expr(&mode_reader.body);
        assert!(
            rendered.contains("__thread_state_Base"),
            "expected canonical superclass state helper, got: {rendered}"
        );
        assert!(
            !rendered.contains("__thread_state_N_Base"),
            "must not re-scope canonical superclass into owner namespace: {rendered}"
        );
    }
}
