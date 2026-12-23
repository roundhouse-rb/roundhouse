//! Project explicit keyword producer provenance only after the source
//! destination has been classified. Native full forwarders retain `**value`;
//! ordinary calls rejoin the existing keyword lowerings without a new carrier.

use crate::App;
use crate::analyze::forwarding::{
    ConstructorContract, KeywordPolicy, keyword_calls_and_constructor_contracts, keyword_refusal,
};
use crate::diagnostic::Diagnostic;
use crate::expr::{Expr, ExprNode};
use crate::ident::ClassId;
use crate::det::{HashMap, HashSet};

pub(super) fn apply(app: &mut App) -> Vec<Diagnostic> {
    let (plans, constructors) = keyword_calls_and_constructor_contracts(app);
    let names = constructor_names(app, &constructors);
    let mut diagnostics = Vec::new();
    for (span, policy) in &plans {
        if matches!(
            policy,
            KeywordPolicy::Refuse | KeywordPolicy::RefuseOrdinarySuper
        ) {
            diagnostics.push(keyword_refusal(*span, *policy));
        }
    }
    project_with_plans(app, &plans, &names);
    diagnostics
}

pub(super) struct ConstructorNames {
    pub(super) splat_classes: HashSet<String>,
    pub(super) unqualified_class_ids: HashMap<String, String>,
    pub(super) ambiguous_names: HashSet<String>,
    pub(super) lexical_refinement_calls: HashSet<crate::span::Span>,
    pub(super) model_names: HashSet<String>,
    /// Classes a TEST FILE carries whose `initialize` kept keyword
    /// parameters, by full and (when unambiguous) simple name.
    /// `Server.new(**options)` there (campfire's `PushServiceTestHelper`)
    /// reaches the analyzer untyped, and Ruby 3 binds the bundle to
    /// keywords only through the splat, so it is kept. Library classes
    /// are not here: their keyword splats expand (`lower::kwsplat`).
    pub(super) keyword_initializers: HashSet<String>,
}

pub(super) fn constructor_names(
    app: &App,
    constructors: &HashMap<ClassId, ConstructorContract<'_>>,
) -> ConstructorNames {
    let (unqualified_class_ids, ambiguous_names) = unqualified_constructor_names(
        app.library_classes
            .iter()
            .map(|class| &class.name)
            .chain(app.rails_application.iter().map(|class| &class.name))
            .chain(
                app.test_modules
                    .iter()
                    .flat_map(|module| module.inner_classes.iter())
                    .map(|class| &class.name),
            )
            .chain(app.models.iter().map(|model| &model.name)),
    );
    let mut splat_classes: HashSet<String> = constructors
        .iter()
        .filter_map(|(class, contract)| match contract {
            ConstructorContract::Initialize(method)
                if !method
                    .params
                    .iter()
                    .any(|p| p.rest || p.keyword || p.forwarding)
                    && method.params.iter().any(|p| p.from_keyword) =>
            {
                Some(class.0.as_str().to_string())
            }
            ConstructorContract::CustomNew(Some(_)) | ConstructorContract::UnknownLookup => {
                Some(class.0.as_str().to_string())
            }
            _ => None,
        })
        .collect();
    splat_classes.extend(ambiguous_names.iter().cloned());
    let keyword_initializers = keyword_initializer_names(app, &ambiguous_names);
    ConstructorNames {
        splat_classes,
        unqualified_class_ids,
        ambiguous_names,
        lexical_refinement_calls: super::helper_kwargs::lexical_refinement_calls(app),
        model_names: app
            .models
            .iter()
            .map(|model| model.name.0.as_str().to_string())
            .collect(),
        keyword_initializers,
    }
}

fn keyword_initializer_names(app: &App, ambiguous: &HashSet<String>) -> HashSet<String> {
    let mut out = HashSet::default();
    let classes = app.test_modules.iter().flat_map(|module| module.inner_classes.iter());
    for class in classes {
        let keeps = class.methods.iter().any(|m| {
            m.name.as_str() == "initialize"
                && m.receiver == crate::dialect::MethodReceiver::Instance
                && m.params.iter().any(|p| p.keyword)
                && !m.params.iter().any(|p| p.forwarding)
        });
        if !keeps {
            continue;
        }
        let full = class.name.0.as_str();
        out.insert(full.to_string());
        let simple = full.rsplit("::").next().unwrap_or(full);
        if !ambiguous.contains(simple) {
            out.insert(simple.to_string());
        }
    }
    out
}

fn unqualified_constructor_names<'a>(
    class_ids: impl Iterator<Item = &'a ClassId>,
) -> (HashMap<String, String>, HashSet<String>) {
    let mut unqualified_class_ids = HashMap::default();
    let mut ambiguous_names = HashSet::default();
    for class_id in class_ids {
        let full_name = class_id.0.as_str();
        let simple_name = full_name.rsplit("::").next().unwrap_or(full_name);
        match unqualified_class_ids.entry(simple_name.to_string()) {
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(full_name.to_string());
            }
            std::collections::hash_map::Entry::Occupied(entry) => {
                if entry.get() != full_name {
                    ambiguous_names.insert(simple_name.to_string());
                }
            }
        }
    }
    for name in &ambiguous_names {
        unqualified_class_ids.remove(name);
    }
    (unqualified_class_ids, ambiguous_names)
}

pub(super) fn project_with_plans(
    app: &mut App,
    plans: &HashMap<crate::span::Span, KeywordPolicy>,
    names: &ConstructorNames,
) {
    fn project(
        e: &mut Expr,
        plans: &crate::det::HashMap<crate::span::Span, KeywordPolicy>,
        names: &ConstructorNames,
        in_test_class: bool,
    ) {
        if plans.get(&e.span) == Some(&KeywordPolicy::NativeLibrary) {
            e.decisions |= crate::expr::NATIVE_KEYWORD_ARGUMENTS;
        }
        if matches!(plans.get(&e.span), Some(KeywordPolicy::Legacy | KeywordPolicy::LegacyRubySplat))
            && e.decisions & crate::expr::NATIVE_KEYWORD_ARGUMENTS == 0
        {
            // `lower::kwsplat` resolves a callee through the receiver's
            // class (or the enclosing class for a receiverless call) and
            // decides there whether the Hash stays positional, expands
            // to keywords or is restored as `**`. Only a call it cannot
            // resolve keeps the source's splat in emitted Ruby: a dynamic
            // `send`, a receiver with no class type, or a receiverless
            // self-send inside a test class (whose helper signature may
            // keep keyword parameters or live on a parent test base).
            let mut callee_unresolved = false;
            let (args, constructor_splat) = match &mut *e.node {
                ExprNode::Send {
                    recv, method, args, ..
                } => {
                    callee_unresolved = matches!(
                        method.as_str(),
                        "send" | "public_send" | "__send__"
                    ) || match recv.as_ref() {
                        Some(recv) => {
                            if in_test_class && matches!(&*recv.node, ExprNode::SelfRef) {
                                true
                            } else {
                                !matches!(recv.ty, Some(crate::ty::Ty::Class { .. }))
                            }
                        }
                        None => in_test_class,
                    };
                    let constructor_splat = method.as_str() == "new"
                        && args
                            .iter()
                            .any(|arg| matches!(&*arg.node, ExprNode::KeywordSplat { .. }))
                        && recv.as_ref().is_some_and(|recv| {
                            matches!(&*recv.node, ExprNode::Const { .. })
                                && (matches!(
                                    &crate::expr::ExprCold::of(&e.cold).diagnostic,
                                    Some(crate::diagnostic::DiagnosticKind::Unsupported { construct, .. })
                                        if construct.as_str() == crate::diagnostic::CONSTRUCTOR_KEYWORD_ARGUMENTS
                                ) || matches!(
                                    &recv.ty,
                                    Some(crate::ty::Ty::Class { id, .. })
                                        if names.splat_classes.contains(
                                            names.unqualified_class_ids
                                                .get(id.0.as_str())
                                                .map_or(id.0.as_str(), String::as_str)
                                        ) || names.ambiguous_names.contains(id.0.as_str())
                                            || names.lexical_refinement_calls.contains(&e.span)
                                ) || (recv.ty.is_none()
                                    && matches!(&*recv.node, ExprNode::Const { path }
                                        if names.keyword_initializers.contains(
                                            &path.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::")
                                        ))))
                        });
                    (Some(args), constructor_splat)
                }
                ExprNode::Super { args: Some(args), .. } => (Some(args), false),
                _ => (None, false),
            };
            let mut erased = false;
            if let Some(args) = args.filter(|_| !constructor_splat) {
                for arg in args {
                    if let ExprNode::KeywordSplat { value } = &mut *arg.node {
                        *arg = std::mem::replace(value, super::typing::nil_lit());
                        if callee_unresolved || plans.get(&e.span) == Some(&KeywordPolicy::LegacyRubySplat) {
                            arg.decisions |= crate::expr::ERASED_KEYWORD_SPLAT;
                            erased = true;
                        }
                    }
                }
            }
            if erased {
                crate::expr::ExprCold::update(&mut e.cold, |cold| cold.keyword_splat = true);
            }
        }
        e.node.for_each_child_mut(&mut |c| project(c, plans, names, in_test_class));
    }
    super::for_each_hook_body(app, &mut |e| project(e, plans, names, false));
    for view in &mut app.views {
        project(&mut view.body, plans, names, false);
    }
    for tm in &mut app.test_modules {
        if let Some(setup) = tm.setup.as_mut() {
            project(setup, plans, names, true);
        }
        for test in &mut tm.tests {
            project(&mut test.body, plans, names, true);
        }
        for (_, value) in &mut tm.constants {
            project(value, plans, names, true);
        }
        for method in &mut tm.helpers {
            project(&mut method.body, plans, names, true);
            for default in method.params.iter_mut().filter_map(|p| p.default.as_mut()) {
                project(default, plans, names, true);
            }
        }
        for class in &mut tm.inner_classes {
            for method in &mut class.methods {
                project(&mut method.body, plans, names, false);
                for default in method.params.iter_mut().filter_map(|p| p.default.as_mut()) {
                    project(default, plans, names, false);
                }
            }
            for (_, value) in &mut class.constants {
                project(value, plans, names, false);
            }
            for call in &mut class.unknown_calls {
                project(call, plans, names, false);
            }
            for initializer in &mut class.class_ivar_initializers {
                project(initializer, plans, names, false);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::unqualified_constructor_names;
    use crate::ident::{ClassId, Symbol};

    #[test]
    fn repeated_fragments_are_not_short_name_collisions() {
        let classes = [
            ClassId(Symbol::from("Outer::Item")),
            ClassId(Symbol::from("Outer::Item")),
        ];
        let (names, ambiguous) = unqualified_constructor_names(classes.iter());
        assert_eq!(names.get("Item").map(String::as_str), Some("Outer::Item"));
        assert!(ambiguous.is_empty());
    }

    #[test]
    fn distinct_classes_with_the_same_short_name_are_ambiguous() {
        let classes = [
            ClassId(Symbol::from("Outer::Item")),
            ClassId(Symbol::from("Admin::Item")),
        ];
        let (names, ambiguous) = unqualified_constructor_names(classes.iter());
        assert!(!names.contains_key("Item"));
        assert!(ambiguous.contains("Item"));
    }
}
