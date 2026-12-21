//! `ActiveModel::Name.new(self, nil, "Post")` (a form object answering `model_name` as another model), lowered to the
//! runtime's own constructor: the name and the forms Rails derives from it, each written in.
//!
//! The runtime's `ActiveModel::Name` holds the six forms of [`runtime_name_args`] and derives none, as a strict target
//! has no inflector. Rails' `(klass, namespace, name)` is a different signature, so the call raised ArgumentError (given
//! 3, expected 6) the first time a form was built. Only the literal-name shape is claimed: `Name.new(self)` names the
//! class itself, and a name read at run time has no forms to write in. In a module `self` is whatever class includes it,
//! and `human` depends on that class, so the call is left as written there too.

use crate::app::App;
use crate::det::HashMap;
use crate::dialect::LibraryClass;
use crate::expr::{Expr, ExprNode, Literal};
use crate::ident::{ClassId, Symbol};
use crate::lower::typing::{lit_str, lit_sym};

/// The arguments of the runtime's `ActiveModel::Name.new` for a model called `name`: the one derivation of the forms,
/// shared with the `model_name` the model lowering writes (`schema::push_schema_methods`).
pub(crate) fn runtime_name_args(name: &str, human: String) -> Vec<Expr> {
    let underscored = crate::naming::snake_case(&name.replace("::", "/"));
    let singular = underscored.replace('/', "_");
    let element = crate::naming::snake_case(name.rsplit("::").next().unwrap_or(name));
    let plural = crate::naming::pluralize(&singular);
    vec![
        lit_str(name.to_string()),
        lit_str(human),
        lit_str(element),
        lit_str(singular),
        lit_str(plural),
        lit_sym(Symbol::from(underscored.as_str())),
    ]
}

/// Where `Name#human` looks for a class's name.
enum Human {
    /// The i18n scope, and the keys of the ancestors tried after the name's own.
    Translated { scope: String, ancestors: Vec<String> },
    /// No `lookup_ancestors` on the class: Rails answers the humanized element.
    Humanized,
    /// A module, whose `self` is not known here.
    Unknown,
}

pub fn lower_active_model_name(app: &mut App) {
    let humans = humans(app);
    let catalog = app.i18n.clone();
    super::for_each_owned_hook_body(app, &mut |owner, body| {
        let human = owner.and_then(|o| humans.get(o)).unwrap_or(&Human::Humanized);
        rewrite(body, &|name| {
            let key = crate::i18n::i18n_key(name);
            match human {
                Human::Translated { scope, ancestors } => {
                    let keys: Vec<String> = std::iter::once(key).chain(ancestors.iter().cloned()).collect();
                    Some(catalog.model_human_name(scope, &keys))
                }
                Human::Humanized => Some(crate::i18n::humanize(key.rsplit('/').next().unwrap_or(&key))),
                Human::Unknown => None,
            }
        });
    });
}

fn humans(app: &App) -> HashMap<ClassId, Human> {
    let mut out: HashMap<ClassId, Human> = HashMap::default();
    for lc in &app.library_classes {
        let human = if lc.is_module {
            Human::Unknown
        } else if translates(app, lc) {
            Human::Translated { scope: "activemodel".to_string(), ancestors: Vec::new() }
        } else {
            Human::Humanized
        };
        out.insert(lc.name.clone(), human);
    }
    for (name, (scope, keys)) in crate::i18n::model_i18n_keys(app) {
        out.insert(name, Human::Translated { scope, ancestors: keys.into_iter().skip(1).collect() });
    }
    out
}

/// Whether `lc` or a library class above it has `ActiveModel::Translation` on its class side.
fn translates(app: &App, lc: &LibraryClass) -> bool {
    let mut current = Some(lc);
    for _ in 0..32 {
        let Some(lc) = current else { return false };
        let included = lc.includes.iter().any(|i| {
            matches!(
                i.0.as_str().trim_start_matches("::"),
                "ActiveModel::Model" | "ActiveModel::API" | "ActiveModel::Validations"
            )
        });
        if included || lc.unknown_calls.iter().any(extends_translation) {
            return true;
        }
        current = lc.parent.as_ref().and_then(|p| app.library_classes.iter().find(|other| other.name == *p));
    }
    false
}

fn extends_translation(call: &Expr) -> bool {
    matches!(&*call.node, ExprNode::Send { method, args, .. }
        if method.as_str() == "extend" && args.iter().any(|a| is_const(a, &["ActiveModel", "Translation"])))
}

fn is_const(expr: &Expr, name: &[&str]) -> bool {
    matches!(&*expr.node, ExprNode::Const { path }
        if path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).eq(name.iter().copied()))
}

fn rewrite(expr: &mut Expr, human: &dyn Fn(&str) -> Option<String>) {
    expr.node.for_each_child_mut(&mut |c| rewrite(c, human));
    let span = expr.span;
    let ExprNode::Send { recv: Some(recv), method, args, .. } = &mut *expr.node else { return };
    if method.as_str() != "new" || !is_const(recv, &["ActiveModel", "Name"]) {
        return;
    }
    let [klass, namespace, name] = args.as_slice() else { return };
    let (ExprNode::SelfRef, ExprNode::Lit { value: Literal::Nil }, ExprNode::Lit { value: Literal::Str { value: name } }) =
        (&*klass.node, &*namespace.node, &*name.node)
    else {
        return;
    };
    let Some(human) = human(name) else { return };
    let mut forms = runtime_name_args(name, human);
    forms.iter_mut().for_each(|form| form.span = span);
    *args = forms;
}
