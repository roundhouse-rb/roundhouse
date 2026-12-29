//! `extend ActiveModel::Naming` and `include ActiveModel::Conversion` of a class of the app's own: what activemodel 8.1 gives
//! the class, written into it as methods, so every target has them. The names in them are the class's, so a class below one
//! gets its own.

use crate::app::App;
use crate::det::{HashMap, HashSet};
use crate::dialect::{LibraryClass, MethodDef, MethodReceiver};
use crate::expr::{Expr, ExprNode};
use crate::ident::ClassId;
use crate::naming::{demodulize, pluralize_snake, snake_case, underscore};

const NAMING: &str = "ActiveModel::Naming";
const CONVERSION: &str = "ActiveModel::Conversion";

#[derive(Clone, Copy, Default)]
struct Gives {
    naming: bool,
    conversion: bool,
    /// Its own `extend` or `include`, not one of a class above it.
    itself: bool,
}

pub(super) fn expand(app: &mut App) {
    let mut openings: HashMap<ClassId, Vec<usize>> = HashMap::default();
    for (i, class) in app.library_classes.iter().enumerate().filter(|(_, c)| !c.is_module) {
        openings.entry(class.name.clone()).or_default().push(i);
    }
    let mut own: HashMap<ClassId, Gives> = HashMap::default();
    for (name, at) in &openings {
        let classes = || at.iter().map(|i| &app.library_classes[*i]);
        let naming = classes().any(|c| c.calls().any(extends_naming));
        let conversion = classes().any(|c| c.includes().any(is_conversion));
        // Not in an engine's isolated namespace, which `model_name` leaves out of some of its forms.
        let isolated = app.isolated_namespaces.iter().any(|ns| name.0.as_str().strip_prefix(ns.as_str()).is_some_and(|rest| rest.starts_with("::")));
        if (naming || conversion) && !(naming && isolated) && !classes().any(|c| beyond(c)) {
            own.insert(name.clone(), Gives { naming, conversion, itself: true });
        }
    }
    if own.is_empty() {
        return;
    }
    let mut add: Vec<(usize, Vec<MethodDef>)> = Vec::new();
    for (name, at) in &openings {
        let lineage = lineage(app, &openings, name);
        let gives = lineage.iter().filter_map(|c| own.get(c)).fold(Gives::default(), |a, b| Gives {
            naming: a.naming || b.naming,
            conversion: a.conversion || b.conversion,
            itself: false,
        });
        if !(gives.naming || gives.conversion) {
            continue;
        }
        let here = own.get(name).copied().unwrap_or_default();
        let defines = |class: &ClassId, method: &str, side: MethodReceiver| {
            openings.get(class).into_iter().flatten().any(|i| defines(&app.library_classes[*i], method, side))
        };
        let below = |method: &str, side: MethodReceiver, gives: fn(&Gives) -> bool| {
            // A class between this one and the module may have its own, which this one keeps.
            lineage.iter().take_while(|c| !own.get(*c).is_some_and(gives)).any(|c| defines(c, method, side))
                || lineage.iter().find(|c| own.get(*c).is_some_and(gives)).is_some_and(|c| defines(c, method, side))
        };
        let anywhere = |method: &str| lineage.iter().any(|c| defines(c, method, MethodReceiver::Instance));
        let mut source = String::new();
        if gives.naming {
            if !below("model_name", MethodReceiver::Class, |g| g.naming) {
                source.push_str(&format!("  def self.model_name\n    ActiveModel::Name.new(self, nil, \"{}\")\n  end\n", name.0.as_str()));
            }
            if here.itself && here.naming && !defines(name, "model_name", MethodReceiver::Instance) {
                source.push_str("  def model_name\n    self.class.model_name\n  end\n");
            }
            if !anywhere("dom_prefix") {
                source.push_str(&format!("  def dom_prefix\n    \"{}\"\n  end\n", underscore(name.0.as_str()).replace('/', "_")));
            }
        }
        if gives.conversion && !below("to_partial_path", MethodReceiver::Instance, |g| g.conversion) {
            source.push_str(&format!("  def to_partial_path\n    \"{}\"\n  end\n", partial_path(name.0.as_str())));
        }
        if here.itself && here.conversion {
            let mut give = |method: &str, body: &str| {
                if !defines(name, method, MethodReceiver::Instance) {
                    source.push_str(&format!("  def {method}\n{body}  end\n"));
                }
            };
            give("to_model", "    self\n");
            give("to_key", if anywhere("id") { "    key = id\n    return key if key.is_a?(Array)\n    key ? [key] : nil\n" } else { "    nil\n" });
            // Rails' calls `persisted?`, so a class without one has no `to_param` to answer with.
            if anywhere("persisted?") {
                give("to_param", "    return nil unless persisted?\n    key = to_key\n    return nil if key.nil?\n    return nil unless key.all?\n    key.join(\"-\")\n");
            }
            give("dom_key_text", "    key = to_key\n    return \"\" if key.nil?\n    return \"\" unless key.all?\n    key.join(\"_\")\n");
        }
        if !source.is_empty() {
            add.push((at[0], methods(name.0.as_str(), &source)));
        }
    }
    for (i, methods) in add {
        app.library_classes[i].add_methods(methods);
    }
    for class in app.library_classes.iter_mut().filter(|c| own.contains_key(&c.name)) {
        class.retain_calls(|e| !extends_naming(e));
        class.retain_includes(|i| !is_conversion(i));
    }
}

/// The class and those above it, nearest first.
fn lineage(app: &App, openings: &HashMap<ClassId, Vec<usize>>, name: &ClassId) -> Vec<ClassId> {
    let mut seen = HashSet::default();
    let mut out = Vec::new();
    let mut at = Some(name.clone());
    while let Some(class) = at.filter(|c| seen.insert(c.clone())) {
        at = openings.get(&class).into_iter().flatten().find_map(|i| app.library_classes[*i].parent.clone());
        out.push(class);
    }
    out
}

/// What the written-out methods would answer wrongly: a method that goes on to the module's with `super`, a delimiter of the
/// class's own, or a name that is not its constant's.
fn beyond(class: &LibraryClass) -> bool {
    fn supers(e: &Expr) -> bool {
        let mut found = matches!(&*e.node, ExprNode::Super { .. });
        e.node.for_each_child(&mut |c| found = found || supers(c));
        found
    }
    class.methods().any(|m| {
        matches!(m.name.as_str(), "to_model" | "to_key" | "to_param" | "to_partial_path" | "model_name") && supers(&m.body)
            || m.name.as_str() == "model_name" && m.receiver == MethodReceiver::Class
            || m.name.as_str() == "param_delimiter="
    }) || class.calls().any(|e| matches!(&*e.node, ExprNode::Send { method, .. } if method.as_str() == "param_delimiter="))
}

fn defines(class: &LibraryClass, method: &str, side: MethodReceiver) -> bool {
    class.methods().any(|m| m.receiver == side && m.name.as_str() == method)
}

fn partial_path(name: &str) -> String {
    let element = snake_case(demodulize(name));
    let mut dirs: Vec<String> = name.split("::").map(snake_case).collect();
    if let Some(last) = dirs.last_mut() {
        *last = pluralize_snake(demodulize(name));
    }
    format!("{}/{element}", dirs.join("/"))
}

fn methods(name: &str, body: &str) -> Vec<MethodDef> {
    let source = format!("class {name}\n{body}end\n");
    let (parsed, _) = super::prism::scope(|| super::ingest_library_classes(source.as_bytes(), "<active_model_conversion>"));
    parsed.into_iter().flatten().flat_map(|c| c.into_methods()).collect()
}

fn is_conversion(name: &ClassId) -> bool {
    name.0.as_str().trim_start_matches("::") == CONVERSION
}

fn extends_naming(e: &Expr) -> bool {
    matches!(&*e.node, ExprNode::Send { recv: None, method, args, .. } if method.as_str() == "extend"
        && matches!(args.as_slice(), [arg] if matches!(&*arg.node, ExprNode::Const { path }
            if path.iter().map(|p| p.as_str()).filter(|p| !p.is_empty()).collect::<Vec<_>>().join("::") == NAMING)))
}
