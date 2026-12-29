//! Canonical typing of original test scopes, shared with test emission.
use crate::det::{HashMap, HashSet};

use super::{Analyzer, ClassInfo, ConstScope, Ctx, extract_ivar_assignments};
use crate::App;
use crate::dialect::{AccessorKind, MethodReceiver};
use crate::expr::{Expr, ExprNode, LValue, Literal};
use crate::ident::{ClassId, Symbol};
use crate::ty::Ty;

pub(super) fn register(classes: &mut HashMap<ClassId, ClassInfo>, app: &App) {
    // File-local stand-ins are real source declarations too. Use the
    // same declared surface as test lowering, without replacing an
    // already registered production class or guessing a return type.
    for inner in app.test_modules.iter().flat_map(|module| &module.inner_classes) {
        classes.entry(inner.name.clone()).or_insert_with(|| {
            let mut info = crate::lower::class_info_from_library_class(inner);
            info.test_declared = true;
            info
        });
    }
    for module in &app.test_modules {
        let cls = classes.entry(module.name.clone()).or_default();
        cls.parent = module.parent.clone();
        cls.includes = module.includes.clone();
        for method in &module.helpers {
            let table = match method.receiver {
                MethodReceiver::Instance => &mut cls.instance_methods,
                MethodReceiver::Class => &mut cls.class_methods,
            };
            // Not `Untyped`: callers typed before the first harvest
            // count it as evidence, and once the harvest replaces it
            // the test rounds can alternate between two answers
            // instead of settling.
            table
                .entry(method.name.clone())
                .or_insert_with(|| method.signature.clone().unwrap_or_else(super::body::unknown));
            match method.receiver {
                MethodReceiver::Instance => &mut cls.instance_method_kinds,
                MethodReceiver::Class => &mut cls.class_method_kinds,
            }
            .insert(method.name.clone(), method.kind);
            if method.params.iter().any(|p| p.from_keyword) {
                match method.receiver {
                    MethodReceiver::Instance => &mut cls.from_keyword_instance_methods,
                    MethodReceiver::Class => &mut cls.from_keyword_class_methods,
                }
                .insert(method.name.clone());
            }
        }
        // Register fixture accessors only on source test roots. Children
        // inherit that surface; a synthetic child entry would shadow a
        // real helper defined on an ancestor test class.
        if module.parent.as_ref().is_some_and(|parent| {
            app.test_modules
                .iter()
                .any(|ancestor| ancestor.name == *parent)
        }) {
            continue;
        }
        for fixture in &app.fixtures {
            cls.instance_methods
                .entry(fixture.name.clone())
                .or_insert_with(|| fixture.accessor_signature(&app.models));
            cls.instance_method_kinds
                .entry(fixture.name.clone())
                .or_insert(AccessorKind::Method);
        }
    }
}

/// Helper names by test module name, so `Analyzer::test_helper_owner`
/// looks a name up instead of scanning every module. Modules sharing a
/// name contribute the union of their helpers.
pub(super) fn test_helper_names(app: &App) -> HashMap<&ClassId, HashSet<&Symbol>> {
    let mut names: HashMap<&ClassId, HashSet<&Symbol>> = HashMap::default();
    for module in &app.test_modules {
        names.entry(&module.name).or_default()
            .extend(module.helpers.iter().map(|helper| &helper.name));
    }
    names
}

impl Analyzer {
    /// Test call sites infer test helpers, never production signatures.
    /// Attribute inherited helpers to their real defining test class, but
    /// stop at a nearer registered/include surface that shadows that def.
    /// `helper_names` maps each test module name to the helper names of
    /// every module of that name (see `test_helper_names`).
    pub(super) fn test_helper_owner(
        &self,
        helper_names: &HashMap<&ClassId, HashSet<&Symbol>>,
        class: &ClassId,
        method: &Symbol,
    ) -> Option<ClassId> {
        let mut current = Some(class);
        for _ in 0..32 {
            let id = current?;
            if helper_names.get(id).is_some_and(|names| names.contains(method)) {
                return Some(id.clone());
            }
            let registered = self.classes.get(id)?;
            if registered.instance_methods.contains_key(method)
                || registered.class_methods.contains_key(method)
            {
                return None;
            }
            current = registered.parent.as_ref();
        }
        None
    }

    /// Retype original test scopes only. View trees stay as the last
    /// full views/tests pass typed them; helper-chain rounds must not
    /// walk every template.
    pub(super) fn type_tests_only(&mut self, app: &mut App) {
        let (fallback, resolved_values) = self.build_constant_registry(app);
        self.typed_constants = resolved_values;
        let global_constants = ConstScope::global(fallback);
        self.type_test_modules(app, &global_constants);
    }

    /// Each module types against the registry alone (`&self`), so the modules are typed side by side.
    pub(super) fn type_test_modules(&self, app: &mut App, constants: &ConstScope) {
        super::parallel::map(&mut app.test_modules, |module| self.type_test_module(module, constants));
    }

    fn type_test_module(&self, module: &mut crate::dialect::TestModule, constants: &ConstScope) {
        let migration_consts: Vec<String> = module
            .file_requires
            .iter()
            .filter_map(|req| {
                let file = req.strip_prefix("db/migrate/")?.trim_end_matches(".rb");
                let (digits, slug) = file.split_once('_')?;
                (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) && !slug.is_empty())
                    .then(|| crate::naming::camelize_path(slug))
            })
            .collect();
        let typer = self.body_typer().with_dynamically_loaded_constants(migration_consts);
        let mut ctx = Ctx {
            self_ty: Some(Ty::Class {
                id: module.name.clone(),
                args: vec![].into(),
            }),
            constants: constants.clone(),
            ..Ctx::default()
        };
        let mut own_constants = HashMap::default();
        for (name, value) in &mut module.constants {
            let ty = typer.analyze_expr(value, &ctx);
            own_constants.insert(name.clone(), ty);
            ctx.constants = constants.with_own(own_constants.clone());
        }
        if let Some(setup) = &mut module.setup {
            typer.analyze_expr(setup, &ctx);
            extract_ivar_assignments(setup, &mut ctx.ivar_bindings);
            ctx.ivar_bindings.retain(|_, ty| !ty.is_unknown());
        }
        // A helper runs across every test in the class, so an ivar initialized
        // in `setup` (e.g. `@reply = nil`) and reassigned in a test or helper
        // (e.g. `@reply = ->(x) { ... }`) must not retain its narrow `setup`
        // type while helpers are analyzed and constant-folded.
        let mut helper_ctx = ctx.clone();
        drop_reassigned_setup_ivars(
            module
                .tests
                .iter()
                .map(|t| &t.body)
                .chain(module.helpers.iter().map(|h| &h.body)),
            &mut helper_ctx.ivar_bindings,
        );
        for method in &mut module.helpers {
            let mut default_ctx = helper_ctx.clone();
            for index in 0..method.params.len() {
                let param = &mut method.params[index];
                if let Some(default) = &mut param.default {
                    typer.analyze_expr(default, &default_ctx);
                }
                // Defaults see preceding parameter bindings, not later
                // parameters or locals from another Ruby method scope.
                // Re-seed after typing this default: a dependent default
                // must see the fresh binding, not last round's default.
                let name = param.name.clone();
                let seeded = self.seed_method_params(&helper_ctx, &module.name, method, false);
                if let Some(ty) = seeded.local_bindings.get(&name) {
                    default_ctx.local_bindings.insert(name, ty.clone());
                }
            }
            let method_ctx = self.seed_method_params(&helper_ctx, &module.name, method, false);
            typer.analyze_method_body(&mut method.body, &method_ctx);
        }
        // Setup's ivars survive, its locals do not. Drop any setup binding
        // that a helper or this test reassigns to a different shape so inline
        // guards like `@reply.respond_to?(:call)` are not folded away.
        let mut base_test_ctx = ctx.clone();
        drop_reassigned_setup_ivars(
            module.helpers.iter().map(|h| &h.body),
            &mut base_test_ctx.ivar_bindings,
        );
        for test in &mut module.tests {
            let mut test_ctx = base_test_ctx.clone();
            drop_reassigned_setup_ivars(std::iter::once(&test.body), &mut test_ctx.ivar_bindings);
            typer.analyze_expr(&mut test.body, &test_ctx);
        }
    }
}

fn drop_reassigned_setup_ivars<'a>(
    exprs: impl IntoIterator<Item = &'a Expr>,
    bindings: &mut HashMap<Symbol, Ty>,
) {
    if bindings.is_empty() {
        return;
    }
    fn scan(e: &Expr, bindings: &mut HashMap<Symbol, Ty>) {
        match &*e.node {
            ExprNode::Assign { target: LValue::Ivar { name }, value }
            | ExprNode::OpAssign { target: LValue::Ivar { name }, value, .. } => {
                let drop = match bindings.get(name) {
                    None | Some(Ty::Untyped) => false,
                    Some(Ty::Nil) => !matches!(&*value.node, ExprNode::Lit { value: Literal::Nil }),
                    Some(existing) => {
                        is_callable_expr(value)
                            || literal_shape_differs(value, existing)
                            || value
                                .ty
                                .as_ref()
                                .is_some_and(|t| !t.is_unknown() && t != existing)
                    }
                };
                if drop {
                    // Bind to `Ty::Untyped` rather than removing so a later
                    // short-circuit `&&=` / `||=` unions with `Ty::Untyped`
                    // instead of treating the RHS as the sole surviving type.
                    bindings.insert(name.clone(), Ty::Untyped);
                }
            }
            ExprNode::MultiAssign { targets, .. } => {
                for t in targets {
                    if let LValue::Ivar { name } = t
                        && bindings.contains_key(name)
                    {
                        bindings.insert(name.clone(), Ty::Untyped);
                    }
                }
            }
            _ => {}
        }
        e.node.for_each_child(&mut |child| scan(child, bindings));
    }
    for expr in exprs {
        scan(expr, bindings);
    }
}

fn is_callable_expr(e: &Expr) -> bool {
    match &*e.node {
        ExprNode::Lambda { .. } => true,
        ExprNode::Send { recv: None, method, block: Some(_), .. }
            if matches!(method.as_str(), "lambda" | "proc") =>
        {
            true
        }
        ExprNode::Send { recv: Some(r), method, block: Some(_), .. }
            if method.as_str() == "new"
                && matches!(&*r.node, ExprNode::Const { path } if path.last().is_some_and(|s| s.as_str() == "Proc")) =>
        {
            true
        }
        _ => false,
    }
}

fn literal_shape_differs(value: &Expr, existing: &Ty) -> bool {
    match &*value.node {
        ExprNode::Lit { value: Literal::Nil } => !matches!(existing, Ty::Nil),
        ExprNode::Lit { value: Literal::Str { .. } } => !matches!(existing, Ty::Str),
        ExprNode::Lit { value: Literal::Int { .. } } => !matches!(existing, Ty::Int),
        ExprNode::Lit { value: Literal::Float { .. } } => !matches!(existing, Ty::Float),
        ExprNode::Lit { value: Literal::Bool { .. } } => !matches!(existing, Ty::Bool),
        ExprNode::Lit { value: Literal::Sym { .. } } => !matches!(existing, Ty::Sym),
        ExprNode::Hash { .. } => !matches!(existing, Ty::Hash { .. }),
        ExprNode::Array { .. } => !matches!(existing, Ty::Array { .. }),
        _ => false,
    }
}
