// Not left on the receiver: `permit`, `permit!`, `to_unsafe_h` and `require` are ActionController::Parameters methods, and a request's params reach the emitted program as plain String-keyed hashes.
use crate::app::App;
use crate::expr::{Expr, ExprNode, LValue, Literal};
use crate::ident::{ClassId, Symbol};
use crate::ty::Ty;

pub fn apply_params_permit_lowering(app: &mut App) {
    let lists = helper_filter_lists(&app.controllers);
    let element_lists = element_list_helpers(&app.controllers);
    let none = HelperLists::default();
    // An instance method's body and parameter defaults only: in a singleton method (`def self.x`) the bare name
    // calls the class's own method, which may answer anything.
    for controller in &mut app.controllers {
        let Some(helpers) = element_lists.get(&controller.name) else { continue };
        let lists = lists.get(&controller.name).unwrap_or(&none);
        for action in controller.actions_mut() {
            let defaults = action.opt_params.iter_mut().map(|(_, d)| d);
            for default in defaults.chain(action.kw_params.iter_mut().filter_map(|(_, d)| d.as_mut())) {
                rewrite_helper_list_blocks(default, helpers, lists);
            }
            rewrite_helper_list_blocks(&mut action.body, helpers, lists);
        }
    }
    // Not `action_name` where a controller defines its own: Rails' `params[:action]` is the route's, whatever that answers.
    let overridden = app.controllers.iter().any(|c| c.actions().any(|a| a.name.as_str() == "action_name"));
    for controller in &mut app.controllers {
        for action in controller.actions_mut() {
            name_the_routed_action(&mut action.body, overridden);
        }
    }
    super::for_each_owned_hook_body(app, &mut |owner, body| rewrite(body, owner.and_then(|o| lists.get(o)).unwrap_or(&none)));
}

/// `params[:action]` → `action_name` and `params[:controller]` → `controller_path`: Rails' router puts the two among the
/// params, and the emitted dispatch does not.
fn name_the_routed_action(expr: &mut Expr, overridden: bool) {
    expr.node.for_each_child_mut(&mut |c| name_the_routed_action(c, overridden));
    let ExprNode::Send { recv: Some(r), method, args, block: None, .. } = &*expr.node else { return };
    let [key] = args.as_slice() else { return };
    if !matches!(method.as_str(), "[]" | "fetch" | "dig") || !(is_request_params(r) && is_request_part(r)) {
        return;
    }
    let reader = match sym_name(key).or_else(|| str_name(key)).as_deref() {
        Some("action") => "action_name",
        Some("controller") => "controller_path",
        _ => return,
    };
    let mut read = if overridden && reader == "action_name" {
        Expr::new(expr.span, ExprNode::Ivar { name: Symbol::from(reader) })
    } else {
        send(expr.span, None, reader, vec![])
    };
    read.ty = Some(Ty::Str);
    *expr = read;
}

/// [`keyed_calls_on_parameters`] over the bodies outside controllers. Not with the permits above: `params_merge` first
/// takes a merge into a permitted params object, which it knows by its `merge` (campfire's `FirstRun`).
pub fn apply_keyed_calls_on_parameters(app: &mut App) {
    // Not every method typed as handed Parameters: a `permit` result holds Symbols, which a plain `merge` finds.
    let handed = HandedParams::of(app);
    if handed.methods.is_empty() && handed.ivars.is_empty() {
        return;
    }
    let families = families(app);
    for model in &mut app.models {
        let kept = handed.kept_by(&families[&model.name]);
        for method in model.methods_mut() {
            if handed.methods.contains(&method.name) || reads_any_ivar(&method.body, &kept) {
                keyed_calls_on_parameters(&mut method.body, &kept);
            }
        }
    }
    for class in &mut app.library_classes {
        let kept = handed.kept_by(&families[&class.name]);
        for method in class.methods_mut() {
            if handed.methods.contains(&method.name) || reads_any_ivar(&method.body, &kept) {
                keyed_calls_on_parameters(&mut method.body, &kept);
            }
        }
    }
}

/// Each class of the app with the topmost of the app's classes it inherits from: an ivar a superclass assigns is the
/// one its subclasses read.
fn families(app: &App) -> crate::det::HashMap<ClassId, ClassId> {
    let parents: crate::det::HashMap<&ClassId, Option<&ClassId>> = (app.models.iter().map(|m| (&m.name, m.parent.as_ref())))
        .chain(app.library_classes.iter().map(|c| (&c.name, c.parent.as_ref())))
        .chain(app.controllers.iter().map(|c| (&c.name, c.parent.as_ref())))
        .collect();
    let topmost = |name: &ClassId| {
        let mut top = name.clone();
        // Bounded, as a class reopened under two superclasses could name itself.
        for _ in 0..parents.len() {
            match parents.get(&top) {
                Some(Some(parent)) if parents.contains_key(parent) => top = (*parent).clone(),
                _ => break,
            }
        }
        top
    };
    parents.keys().map(|name| ((*name).clone(), topmost(name))).collect()
}

fn reads_any_ivar(e: &Expr, names: &crate::det::HashSet<Symbol>) -> bool {
    if names.is_empty() {
        return false;
    }
    let mut found = matches!(&*e.node, ExprNode::Ivar { name } if names.contains(name));
    e.node.for_each_child(&mut |c| found = found || reads_any_ivar(c, names));
    found
}

/// Where a request's own params go, String-keyed and not yet permitted, from a controller on.
#[derive(Default)]
struct HandedParams {
    /// The names of the methods a call hands them to. By name only, so another class's method of that name is one too:
    /// the calls it is rewritten to answer a Symbol-keyed Hash as the plain ones do.
    methods: crate::det::HashSet<Symbol>,
    /// The ivars that keep them (`@options = options`), each with its class's family ([`families`]).
    ivars: crate::det::HashSet<(ClassId, Symbol)>,
}

impl HandedParams {
    fn of(app: &App) -> Self {
        let mut found = Self::default();
        let families = families(app);
        let none = crate::det::HashSet::default();
        let mut helpers = crate::det::HashSet::default();
        for controller in &app.controllers {
            for action in controller.actions() {
                let tail = match &*action.body.node {
                    ExprNode::Seq { exprs } => exprs.last(),
                    _ => Some(&action.body),
                };
                let body = HandedBody { family: &families[&controller.name], helpers: &none, locals: Default::default(), found: &mut found };
                if tail.is_some_and(|t| !is_request_params(t) && body.is_raw(t)) {
                    helpers.insert(action.name.clone());
                }
            }
        }
        let methods: Vec<(&ClassId, &crate::dialect::MethodDef)> = (app.models.iter().flat_map(|m| m.methods().map(|d| (&m.name, d))))
            .chain(app.library_classes.iter().flat_map(|c| c.methods().map(|d| (&c.name, d))))
            .collect();
        // A method handed the params hands them on (`search(options)` to `filtered(options)`), and one that keeps them
        // in an ivar hands them to the methods that read it.
        loop {
            let before = (found.methods.len(), found.ivars.len());
            for controller in &app.controllers {
                for action in controller.actions() {
                    HandedBody { family: &families[&controller.name], helpers: &helpers, locals: Default::default(), found: &mut found }
                        .visit(&action.body);
                }
            }
            for (class, method) in &methods {
                let locals = if found.methods.contains(&method.name) {
                    method.params.iter().map(|p| p.name.clone()).collect()
                } else if reads_any_ivar(&method.body, &found.kept_by(&families[*class])) {
                    Default::default()
                } else {
                    continue;
                };
                HandedBody { family: &families[*class], helpers: &none, locals, found: &mut found }.visit(&method.body);
            }
            if (found.methods.len(), found.ivars.len()) == before {
                return found;
            }
        }
    }

    /// The ivars that keep them in a class of `family`.
    fn kept_by(&self, family: &ClassId) -> crate::det::HashSet<Symbol> {
        self.ivars.iter().filter(|(f, _)| f == family).map(|(_, name)| name.clone()).collect()
    }
}

/// One body [`HandedParams::of`] follows the params through.
struct HandedBody<'a> {
    family: &'a ClassId,
    /// The controllers' helpers that answer them.
    helpers: &'a crate::det::HashSet<Symbol>,
    locals: crate::det::HashSet<Symbol>,
    found: &'a mut HandedParams,
}

impl HandedBody<'_> {
    fn is_raw(&self, e: &Expr) -> bool {
        match &*e.node {
            _ if is_request_params(e) => true,
            ExprNode::Var { name, .. } => self.locals.contains(name),
            ExprNode::Ivar { name } => self.found.ivars.contains(&(self.family.clone(), name.clone())),
            ExprNode::Send { recv: Some(r), method, args, .. } => {
                let of_params = matches!(&*r.node, ExprNode::Const { path } if path.len() == 1 && path[0].as_str() == "Params");
                match method.as_str() {
                    "require_key" | "require_present" => of_params && args.first().is_some_and(|a| self.is_raw(a)),
                    "indifferent" => args.first().is_some_and(|a| self.is_raw(a)),
                    "[]" | "fetch" | "dig" | "require" | "permit!" | "to_unsafe_h" | "to_unsafe_hash" | "to_h" | "except" | "slice"
                    | "merge" | "dup" => self.is_raw(r),
                    _ => false,
                }
            }
            ExprNode::Send { recv: None, method, args, .. } => args.is_empty() && self.helpers.contains(method),
            _ => false,
        }
    }

    fn hands_raw(&self, e: &Expr) -> bool {
        if self.is_raw(e) {
            return true;
        }
        matches!(&*e.node, ExprNode::Hash { .. } | ExprNode::Array { .. } | ExprNode::Splat { .. }) && {
            let mut found = false;
            e.node.for_each_child(&mut |c| found |= self.hands_raw(c));
            found
        }
    }

    fn visit(&mut self, e: &Expr) {
        e.node.for_each_child(&mut |c| self.visit(c));
        match &*e.node {
            ExprNode::Assign { target, value } | ExprNode::OpAssign { target, value, .. } if self.is_raw(value) => match target {
                LValue::Var { name, .. } => {
                    self.locals.insert(name.clone());
                }
                LValue::Ivar { name } => {
                    self.found.ivars.insert((self.family.clone(), name.clone()));
                }
                _ => {}
            },
            ExprNode::Send { method, args, .. } if args.iter().any(|a| self.hands_raw(a)) => {
                self.found.methods.insert(if method.as_str() == "new" { Symbol::from("initialize") } else { method.clone() });
            }
            _ => {}
        }
    }
}

/// `merge`, `except`, `slice`, `values_at` and `dig` naming Symbol keys on Parameters a method is handed, as the calls
/// that find the key the Hash holds. A plain `except(:admin)` left a request's "admin" in, and `merge(admin: false)`
/// left it beside the new one (#1658). `kept` are the ivars that keep a request's params in the body's class.
fn keyed_calls_on_parameters(expr: &mut Expr, kept: &crate::det::HashSet<Symbol>) {
    expr.node.for_each_child_mut(&mut |c| keyed_calls_on_parameters(c, kept));
    let may_hold = |e: &Expr| is_parameters(e.ty.as_ref()) || may_be_parameters(e.ty.as_ref());
    let is_handed = |e: &Expr| match &*e.node {
        ExprNode::Var { .. } => may_hold(e),
        ExprNode::Ivar { name } => kept.contains(name) && may_hold(e),
        ExprNode::Send { recv: Some(r), method, .. } => {
            matches!(&*r.node, ExprNode::Const { path } if path.len() == 1 && path[0].as_str() == "Params")
                && matches!(method.as_str(), "indifferent_merge" | "indifferent_defaults" | "indifferent_except" | "indifferent_slice")
        }
        _ => false,
    };
    let span = expr.span;
    let ty = expr.ty.clone();
    let reverse = expr.decisions & crate::expr::REVERSE_MERGE != 0;
    let ExprNode::Send { recv: Some(r), method, args, block: None, .. } = &*expr.node else { return };
    let names_symbols = !args.is_empty() && args.iter().all(|a| sym_name(a).is_some());
    let held = |e: &Expr| matches!(&*e.node, ExprNode::Send { .. }) && is_handed(e);
    let (via, args) = match (method.as_str(), args.as_slice()) {
        // `options.merge(a: 1)[:scope]`, whose key the reads above took for a request's String.
        ("[]" | "key?" | "has_key?" | "fetch", [key]) if held(r) && (sym_name(key).is_some() || str_name(key).is_some()) => {
            let name = sym_name(key).or_else(|| str_name(key)).unwrap_or_default();
            let mut sym = Expr::new(key.span, ExprNode::Lit { value: Literal::Sym { value: Symbol::from(name.as_str()) } });
            sym.ty = Some(Ty::Sym);
            let via = match method.as_str() {
                "[]" => "indifferent_read",
                "fetch" => "indifferent_fetch",
                _ => "indifferent_key?",
            };
            (via, vec![r.clone(), sym])
        }
        ("merge", [defaulted]) if reverse && is_symbol_keyed_hash(r) && is_handed(defaulted) => {
            ("indifferent_defaults", vec![defaulted.clone(), r.clone()])
        }
        ("merge", [other]) if !reverse && is_symbol_keyed_hash(other) && is_handed(r) => {
            ("indifferent_merge", vec![r.clone(), other.clone()])
        }
        ("except" | "slice" | "values_at" | "dig", names) if names_symbols && is_handed(r) => {
            let mut keys = Expr::new(span, ExprNode::Array { elements: names.to_vec(), style: Default::default() });
            keys.ty = Some(Ty::Array { elem: std::sync::Arc::new(Ty::Sym) });
            let via = match method.as_str() {
                "except" => "indifferent_except",
                "slice" => "indifferent_slice",
                "values_at" => "indifferent_values_at",
                _ => "indifferent_dig",
            };
            (via, vec![r.clone(), keys])
        }
        _ => return,
    };
    let params = Expr::new(span, ExprNode::Const { path: vec![Symbol::from("Params")] });
    *expr = send(span, Some(params), via, args);
    expr.ty = ty;
}

/// Per controller, the no-argument methods it has or inherits that answer a request list's permitted elements
/// (`def items_params = params.require(:items).map { it.permit(:a).reverse_merge(b: 1) }`). Rails' elements are
/// Parameters, which read a Symbol key as its String, so a caller's `items_params.each { |i| i[:a] }` reads the
/// String keys the lowered elements hold. The nearest definition wins; a name a descendant defines as anything else,
/// or that a module a descendant includes may define, is left out, as is every name of a controller that includes
/// a module this pass cannot read.
fn element_list_helpers(
    controllers: &[crate::dialect::Controller],
) -> crate::det::HashMap<crate::ident::ClassId, crate::det::HashSet<Symbol>> {
    let by_name: crate::det::HashMap<&crate::ident::ClassId, &crate::dialect::Controller> =
        controllers.iter().map(|c| (&c.name, c)).collect();
    // Per controller, each name it or an ancestor defines, by the nearest definition: whether that one is a list.
    let mut defs: crate::det::HashMap<&crate::ident::ClassId, crate::det::HashMap<Symbol, bool>> =
        crate::det::HashMap::default();
    for controller in controllers {
        let mut names = crate::det::HashMap::default();
        let mut current = Some(controller);
        let mut depth = 0;
        while let Some(c) = current
            && depth < 32
        {
            for def in c.actions().collect::<Vec<_>>().into_iter().rev() {
                let is_list = def.formal_params().is_empty() && def.block_param.is_none() && answers_element_list(&def.body);
                names.entry(def.name.clone()).or_insert(is_list);
            }
            depth += 1;
            current = c.parent.as_ref().and_then(|p| by_name.get(p).copied());
        }
        defs.insert(&controller.name, names);
    }
    let mut out = crate::det::HashMap::default();
    for controller in controllers {
        if includes_unread_module(controller) {
            continue;
        }
        let helpers: crate::det::HashSet<Symbol> = defs[&controller.name]
            .iter()
            .filter(|(_, is_list)| **is_list)
            .map(|(name, _)| name.clone())
            .filter(|name| {
                controllers.iter().filter(|d| descends_from(d, &controller.name, &by_name)).all(|d| {
                    !includes_unread_module(d) && defs[&d.name].get(name).copied().unwrap_or(false)
                })
            })
            .collect();
        if !helpers.is_empty() {
            out.insert(controller.name.clone(), helpers);
        }
    }
    out
}

/// Whether a method body ends in `params.require(:list).map { |item| … }` whose block answers the element through
/// its `permit` or `expect` (and calls that keep its keys).
fn answers_element_list(body: &Expr) -> bool {
    let tail = match &*body.node {
        ExprNode::Seq { exprs } => match exprs.last() {
            Some(last) => last,
            None => return false,
        },
        _ => body,
    };
    let ExprNode::Send { recv: Some(r), method, block: Some(block), .. } = &*tail.node else { return false };
    if !matches!(method.as_str(), "map" | "collect") || !is_required_list(r) {
        return false;
    }
    let ExprNode::Lambda { params, body: block_body, .. } = &*block.node else { return false };
    let Some(item) = params.first() else { return false };
    // Another value the method or an element can answer (`return [{ kind: "x" }] if …`, `next row if …`) is not
    // the element's, so its keys are not the String ones a caller is rewritten to read.
    if assigns_local(block_body, item) || answers_elsewhere(body, false) || answers_elsewhere(block_body, true) {
        return false;
    }
    let body = block_body;
    let ret = match &*body.node {
        ExprNode::Seq { exprs } => match exprs.last() {
            Some(last) => last,
            None => return false,
        },
        _ => body,
    };
    !matches!(&*ret.node, ExprNode::Var { .. }) && element_derived(ret, item)
}

/// Whether `e` holds a `return` (which answers for the method from inside a block too) or, for `block`, a `next`
/// or `break` outside a block of its own (each answers for the block it ends).
fn answers_elsewhere(e: &Expr, block: bool) -> bool {
    match &*e.node {
        ExprNode::Return { .. } => return true,
        ExprNode::Next { .. } | ExprNode::Break { .. } if block => return true,
        _ => {}
    }
    let block = block && !matches!(&*e.node, ExprNode::Lambda { .. });
    let mut found = false;
    e.node.for_each_child(&mut |c| found |= answers_elsewhere(c, block));
    found
}

/// `items_params.each { |item| … }` where `items_params` is one of `helpers`: the block reads an element of the
/// list the helper answers, as `rewrite_element_block` reads one of `params.require(:items)`.
fn rewrite_helper_list_blocks(expr: &mut Expr, helpers: &crate::det::HashSet<Symbol>, lists: &HelperLists) {
    if helpers.is_empty() {
        return;
    }
    expr.node.for_each_child_mut(&mut |c| rewrite_helper_list_blocks(c, helpers, lists));
    let ExprNode::Send { recv: Some(r), method, block: Some(block), .. } = &mut *expr.node else { return };
    if !ELEMENT_BLOCK_METHODS.contains(&method.as_str()) {
        return;
    }
    let is_helper = matches!(&*r.node, ExprNode::Send { recv, method, args, block: None, .. }
        if args.is_empty()
            && helpers.contains(method)
            && recv.as_ref().is_none_or(|s| matches!(&*s.node, ExprNode::SelfRef)));
    if !is_helper {
        return;
    }
    let ExprNode::Lambda { params, body, .. } = &mut *block.node else { return };
    let Some(item) = params.first().cloned() else { return };
    if assigns_local(body, &item) {
        return;
    }
    rewrite_element_calls(body, &item, lists);
}

/// A controller's no-argument methods that answer a literal filter list, by name.
type HelperLists = crate::det::HashMap<Symbol, Vec<Expr>>;

/// Per controller, the methods it has or inherits whose body is a literal list of Symbols or Strings (`%i[a b]`,
/// `%w[a b]`, `[:a, "b"]`, optionally `.freeze`), so `permit(*helper)` can be read as the list written inline (as
/// `permit_splat` does for the typed params chain, #858). The nearest definition wins, and a list a descendant
/// overrides with another, or that may hide behind a module a descendant includes, is left out.
fn helper_filter_lists(
    controllers: &[crate::dialect::Controller],
) -> crate::det::HashMap<crate::ident::ClassId, HelperLists> {
    let by_name: crate::det::HashMap<&crate::ident::ClassId, &crate::dialect::Controller> =
        controllers.iter().map(|c| (&c.name, c)).collect();
    let mut out = crate::det::HashMap::default();
    for controller in controllers {
        let mut lists = HelperLists::default();
        let mut seen = crate::det::HashSet::default();
        let mut current = Some(controller);
        let mut depth = 0;
        while let Some(c) = current
            && depth < 32
        {
            // A later definition in one class body replaces an earlier one, as Ruby's does.
            for def in c.actions().collect::<Vec<_>>().into_iter().rev() {
                if !seen.insert(def.name.clone()) {
                    continue;
                }
                if def.formal_params().is_empty()
                    && def.block_param.is_none()
                    && let Some(list) = literal_filter_list(&def.body)
                {
                    lists.insert(def.name.clone(), list);
                }
            }
            depth += 1;
            current = c.parent.as_ref().and_then(|p| by_name.get(p).copied());
        }
        if !lists.is_empty() {
            out.insert(controller.name.clone(), lists);
        }
    }
    // An ancestor's body runs on its descendants too, where `*helper` answers the descendant's own list. A list a
    // descendant overrides with other names, or with a body that is not a literal list, is not the ancestor's to
    // write inline.
    let names_of = |list: &Vec<Expr>| filter_names(list);
    let overridden: Vec<(crate::ident::ClassId, Symbol)> = out
        .iter()
        .flat_map(|(owner, lists)| lists.iter().map(move |(name, list)| (owner, name, list)))
        .filter(|(owner, name, list)| {
            controllers.iter().any(|d| {
                d.name != **owner
                    && descends_from(d, owner, &by_name)
                    && (out.get(&d.name).and_then(|l| l.get(*name)).map(names_of) != Some(names_of(list))
                        || includes_unread_module(d))
            })
        })
        .map(|(owner, name, _)| (owner.clone(), name.clone()))
        .collect();
    for (owner, name) in overridden {
        if let Some(lists) = out.get_mut(&owner) {
            lists.remove(&name);
        }
    }
    out
}

/// Whether `controller` still includes or prepends a module after ingest spliced in the concerns it could read (a
/// gem's, or one the tree does not define): that module's methods are unknown here and may override a helper.
fn includes_unread_module(controller: &crate::dialect::Controller) -> bool {
    controller.body.iter().any(|item| {
        matches!(item, crate::dialect::ControllerBodyItem::Unknown { expr, .. }
            if matches!(&*expr.node, ExprNode::Send { recv: None, method, .. } if matches!(method.as_str(), "include" | "prepend")))
    })
}

/// Whether `ancestor` is on `controller`'s superclass chain.
fn descends_from(
    controller: &crate::dialect::Controller,
    ancestor: &crate::ident::ClassId,
    by_name: &crate::det::HashMap<&crate::ident::ClassId, &crate::dialect::Controller>,
) -> bool {
    let mut parent = controller.parent.as_ref();
    for _ in 0..32 {
        let Some(p) = parent else { return false };
        if p == ancestor {
            return true;
        }
        parent = by_name.get(p).and_then(|c| c.parent.as_ref());
    }
    false
}

/// The elements of a literal list of Symbols or Strings (`%i[a b]`, `["a", :b].freeze`), or `None`.
fn literal_filter_list(body: &Expr) -> Option<Vec<Expr>> {
    let body = match &*body.node {
        ExprNode::Seq { exprs } if exprs.len() == 1 => &exprs[0],
        _ => body,
    };
    let array = match &*body.node {
        ExprNode::Send { recv: Some(r), method, args, block: None, .. } if method.as_str() == "freeze" && args.is_empty() => r,
        _ => body,
    };
    let ExprNode::Array { elements, .. } = &*array.node else { return None };
    elements
        .iter()
        .all(|e| matches!(&*e.node, ExprNode::Lit { value: Literal::Sym { .. } | Literal::Str { .. } }))
        .then(|| elements.clone())
}

/// `permit`'s arguments with each splat of a literal list (`*%i[a b]`) or of a helper answering one
/// (`*shared_fields`) written inline, or `None` when a splat is neither.
fn inline_filter_splats(args: &[Expr], lists: &HelperLists) -> Option<Vec<Expr>> {
    let mut out = Vec::with_capacity(args.len());
    for arg in args {
        let ExprNode::Splat { value } = &*arg.node else {
            out.push(arg.clone());
            continue;
        };
        match &*value.node {
            ExprNode::Array { .. } => out.extend(literal_filter_list(value)?),
            ExprNode::Send { recv, method, args, block: None, .. }
                if args.is_empty() && recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef)) =>
            {
                out.extend(lists.get(method)?.iter().cloned());
            }
            _ => return None,
        }
    }
    Some(out)
}

fn is_param_value(ty: Option<&Ty>) -> bool {
    matches!(ty, Some(Ty::Class { id, .. }) if id.0.as_str() == crate::analyze::PARAM_VALUE)
}

fn is_non_nil_parameters(ty: Option<&Ty>) -> bool {
    matches!(ty, Some(Ty::Class { id, .. }) if id.0.as_str() == "ActionController::Parameters" || id.0.as_str() == crate::analyze::PARAM_VALUE)
}

/// Rails' `ActionController::Parameters`, which a gem's code names (Devise's `ParameterSanitizer`), or a value read
/// out of one: on the emitted program both are the request's String-keyed Hash.
fn is_parameters(ty: Option<&Ty>) -> bool {
    match ty {
        Some(Ty::Class { id, .. }) => id.0.as_str() == "ActionController::Parameters" || id.0.as_str() == crate::analyze::PARAM_VALUE,
        Some(Ty::Union { variants }) => variants.iter().all(|v| *v == Ty::Nil || is_parameters(Some(v))),
        _ => false,
    }
}

/// Parameters beside another Hash (Devise's `parse_authentication_key_values(hash, keys)`, handed a request's
/// params and a Symbol-keyed Hash): which one a read meets is the run time's.
/// Parameters among other values: only Parameters answer `permit`.
fn holds_parameters(ty: Option<&Ty>) -> bool {
    matches!(ty, Some(Ty::Union { variants }) if variants.iter().any(|v| is_parameters(Some(v)) || holds_parameters(Some(v))))
}

fn may_be_parameters(ty: Option<&Ty>) -> bool {
    fn all_hash_or_params(ty: &Ty) -> bool {
        match ty {
            Ty::Union { variants } => variants.iter().all(all_hash_or_params),
            Ty::Hash { .. } | Ty::Nil => true,
            other => is_parameters(Some(other)),
        }
    }
    holds_parameters(ty) && ty.is_some_and(all_hash_or_params)
}

/// A Hash whose keys may be Strings and whose values are not a request's.
fn holds_own_string_keys(ty: Option<&Ty>) -> bool {
    match ty {
        Some(Ty::Hash { key, value }) => {
            let string = match &**key {
                Ty::Union { variants } => variants.contains(&Ty::Str),
                key => *key == Ty::Str,
            };
            string && !is_param_value(Some(value))
        }
        Some(Ty::Union { variants }) => variants.iter().any(|v| holds_own_string_keys(Some(v))),
        _ => false,
    }
}

/// A String-keyed request-params Hash (`ActionController::Base#params`,
/// `ActionDispatch::Request#params`) or a union holding one. A Symbol read or
/// delete on a variable typed as such lowers through `Params.indifferent_*`,
/// which accepts both Symbol and String keys cleanly.
fn holds_request_params_hash(ty: Option<&Ty>) -> bool {
    match ty {
        Some(Ty::Hash { key, value }) => **key == Ty::Str && is_param_value(Some(value)),
        Some(Ty::Union { variants }) => variants.iter().any(|v| holds_request_params_hash(Some(v))),
        _ => false,
    }
}

/// A request's own params, read through `params` (Warden's strategies' `request.params`), which Rails reads by a
/// Symbol as by its String. Not any `Hash[String, …]` a variable holds: a permitted Symbol-keyed Hash reaches those too.
fn is_request_params_read(e: &Expr) -> bool {
    matches!(&*e.node, ExprNode::Send { method, args, .. } if method.as_str() == "params" && args.is_empty())
        && matches!(e.ty.as_ref(), Some(Ty::Hash { key, value }) if **key == Ty::Str && is_param_value(Some(value)))
}

fn is_request_params(e: &Expr) -> bool {
    match &*e.node {
        ExprNode::Send { recv: None, method, args, .. } => method.as_str() == "params" && args.is_empty(),
        ExprNode::Ivar { name } => name.as_str() == "params",
        _ => false,
    }
}

/// Array methods whose block's first parameter is one element.
const ELEMENT_BLOCK_METHODS: &[&str] =
    &["map", "collect", "each", "flat_map", "filter_map", "select", "filter", "reject", "each_with_index"];

/// `params.require(:list)`, before or after it lowers to `Params.require_key`.
fn is_required_list(e: &Expr) -> bool {
    let ExprNode::Send { recv: Some(r), method, args, block: None, .. } = &*e.node else { return false };
    match method.as_str() {
        "require" => is_request_params(r) && args.len() == 1,
        "require_key" => {
            matches!(&*r.node, ExprNode::Const { path } if path.len() == 1 && path[0].as_str() == "Params")
                && args.first().is_some_and(is_request_params)
        }
        _ => false,
    }
}

/// `params.require(:list).map { |item| ... }`: Rails makes each element an
/// `ActionController::Parameters` (actionpack 8.1.4), and the runtime's
/// are String-keyed Hashes, so the element's own calls lower here.
fn rewrite_element_block(expr: &mut Expr, lists: &HelperLists) {
    let ExprNode::Send { recv: Some(r), method, block: Some(block), .. } = &mut *expr.node else { return };
    if !ELEMENT_BLOCK_METHODS.contains(&method.as_str()) || !is_required_list(r) {
        return;
    }
    let ExprNode::Lambda { params, body, .. } = &mut *block.node else { return };
    let Some(item) = params.first().cloned() else { return };
    // A block that reassigns the name holds another value there (`w = { kind: "old" }`): its keys are not the element's.
    if assigns_local(body, &item) {
        return;
    }
    rewrite_element_calls(body, &item, lists);
}

/// Whether `expr` binds the local `name` anywhere, after which it no longer holds the element. Every binding form
/// a source program can reach here with: an assignment (`=`, `op=`, `||=`, `&&=`, a multiple assignment), a pattern
/// binding (`=> w`, `in w`, a `case … in` arm) and a `rescue … => w`. `for w in …` and a named capture
/// (`/(?<w>…)/ =~ s`) arrive as plain assignments, as ingest desugars them. Not inside a nested block or lambda that
/// binds its own `name`: that write is to its parameter.
pub(crate) fn assigns_local(expr: &Expr, name: &Symbol) -> bool {
    if binds_name(expr, name) {
        return false;
    }
    let is_name = |lv: &crate::expr::LValue| matches!(lv, crate::expr::LValue::Var { name: n, .. } if n == name);
    let mut found = match &*expr.node {
        ExprNode::Assign { target, .. } | ExprNode::OpAssign { target, .. } => is_name(target),
        ExprNode::MultiAssign { targets, .. } => targets.iter().any(is_name),
        ExprNode::MatchRequired { pattern, .. } | ExprNode::MatchPredicate { pattern, .. } => pattern_binds(pattern, name),
        ExprNode::CaseMatch { arms, .. } => arms.iter().any(|arm| pattern_binds(&arm.pattern, name)),
        ExprNode::BeginRescue { rescues, .. } => rescues.iter().any(|r| r.binding.as_ref() == Some(name)),
        _ => false,
    };
    expr.node.for_each_child(&mut |c| found |= assigns_local(c, name));
    found
}

/// Whether a match pattern binds the local `name` anywhere in it (`w`, `{ kind: } => w`, `[*w]`, `{ w: }`, `**w`).
fn pattern_binds(pattern: &crate::expr::MatchPattern, name: &Symbol) -> bool {
    use crate::expr::{HashRest, MatchPattern};
    match pattern {
        MatchPattern::Value { .. } | MatchPattern::Nil => false,
        MatchPattern::Bind { name: n } => n == name,
        MatchPattern::Capture { pattern, name: n } => n == name || pattern_binds(pattern, name),
        MatchPattern::Alt { alternatives } => alternatives.iter().any(|p| pattern_binds(p, name)),
        MatchPattern::Array { pre, rest, post, .. } => {
            matches!(rest, Some(Some(n)) if n == name) || pre.iter().chain(post).any(|p| pattern_binds(p, name))
        }
        MatchPattern::Find { pre_rest, middle, post_rest, .. } => {
            pre_rest.as_ref() == Some(name) || post_rest.as_ref() == Some(name) || middle.iter().any(|p| pattern_binds(p, name))
        }
        MatchPattern::Hash { pairs, rest, .. } => {
            matches!(rest, Some(HashRest::Collect { name: n }) if n == name)
                || pairs.iter().any(|(key, p)| match p {
                    Some(p) => pattern_binds(p, name),
                    None => key == name,
                })
        }
    }
}

/// Whether `expr` is a block or lambda that binds `name` under any parameter kind (`|name|`, `name = {}`, `*name`,
/// `name:`, `&name`), so `name` inside it is its own value.
fn binds_name(expr: &Expr, name: &Symbol) -> bool {
    matches!(&*expr.node, ExprNode::Lambda { params, rest_param, extra_params, block_param, .. }
        if params.contains(name)
            || rest_param.as_ref() == Some(name)
            || block_param.as_ref() == Some(name)
            || extra_params.iter().any(|p| &p.name == name))
}

fn rewrite_element_calls(expr: &mut Expr, item: &Symbol, lists: &HelperLists) {
    // A nested block or lambda that binds the element's name reads its own value there, not the element.
    if binds_name(expr, item) {
        return;
    }
    expr.node.for_each_child_mut(&mut |c| rewrite_element_calls(c, item, lists));
    // A write by Symbol key (`item[:kind] = v`, `item[:kind] ||= v`) stores the String key the reads beside it read:
    // on Rails' Parameters both spellings are one key.
    if let ExprNode::Assign { target: crate::expr::LValue::Index { recv, index }, .. }
    | ExprNode::OpAssign { target: crate::expr::LValue::Index { recv, index }, .. } = &mut *expr.node
        && matches!(&*recv.node, ExprNode::Var { name, .. } if name == item)
    {
        if let Some(name) = sym_name(index) {
            *index = str_lit(index.span, name);
        }
        return;
    }
    // The same write as one target of a multiple assignment (`item[:kind], other = v, w`).
    if let ExprNode::MultiAssign { targets, .. } = &mut *expr.node {
        for target in targets {
            if let crate::expr::LValue::Index { recv, index } = target
                && matches!(&*recv.node, ExprNode::Var { name, .. } if name == item)
                && let Some(name) = sym_name(index)
            {
                *index = str_lit(index.span, name);
            }
        }
        return;
    }
    // A Hash the element answers through a call that keeps it Parameters (`item.permit(:a)`, `item.except(:a)`,
    // `item.permit(:a).reverse_merge(b: 1)`): Rails' is indifferent, the lowered one String-keyed like the element.
    // A Symbol-keyed Hash literal merged into it, or the keys a call names on it, are the String keys it holds.
    let decisions = expr.decisions;
    let ExprNode::Send { recv: Some(r), method, args, block, .. } = &mut *expr.node else { return };
    if !matches!(&*r.node, ExprNode::Var { name, .. } if name == item) {
        // A block (`fetch(:a) { … }`, `merge(b) { |k, x, y| … }`) leaves the receiver's keys what they are.
        match method.as_str() {
            // `item.permit(:a).reverse_merge(b: 1)`, which ingest writes as `{ b: 1 }.merge(item.permit(:a))`.
            "merge"
                if decisions & crate::expr::REVERSE_MERGE != 0
                    && matches!(&*r.node, ExprNode::Hash { .. })
                    && args.first().is_some_and(|a| element_derived(a, item)) =>
            {
                stringify_hash_keys(r);
            }
            // `Parameters#merge` takes no block (`def merge(other_hash)`), so Rails never runs one; with the merged
            // keys now the receiver's String keys, `Hash#merge` would call it on the conflict, so it goes.
            // `merge!` passes its block on (`@parameters.merge!(other_hash.to_h, &block)`) and keeps it.
            "merge" if element_derived(r, item) => {
                args.iter_mut().for_each(stringify_hash_keys);
                *block = None;
            }
            "merge" | "merge!" | "reverse_merge" | "reverse_merge!" | "with_defaults" | "with_defaults!"
                if element_derived(r, item) =>
            {
                args.iter_mut().for_each(stringify_hash_keys);
            }
            "except" | "slice" | "extract!" | "values_at" if element_derived(r, item) => {
                let n = args.len();
                stringify_sym_args(args, n)
            }
            "[]" | "fetch" | "key?" | "has_key?" | "include?" | "member?" | "dig" if element_derived(r, item) => {
                let keys = if method.as_str() == "dig" { args.len() } else { args.len().min(1) };
                stringify_sym_args(args, keys);
            }
            _ => {}
        }
        return;
    }
    match method.as_str() {
        // On the element itself: the keys it names are its String keys, and a Hash merged in joins them.
        "except" | "slice" | "extract!" | "values_at" if block.is_none() => {
                let n = args.len();
                stringify_sym_args(args, n)
            }
        "merge" | "merge!" | "reverse_merge" | "reverse_merge!" | "with_defaults" | "with_defaults!" if block.is_none() => {
            args.iter_mut().for_each(stringify_hash_keys);
        }
        "permit" | "expect" if block.is_none() => {
            // `permit(*shared_fields, :x)`: Rails flattens the filters, so a splat of a literal list is that list.
            let ExprNode::Send { args, .. } = &*expr.node else { return };
            let inlined = if args.iter().any(|a| matches!(&*a.node, ExprNode::Splat { .. })) {
                let Some(args) = inline_filter_splats(args, lists) else { return };
                let mut e = expr.clone();
                if let ExprNode::Send { args: slot, .. } = &mut *e.node {
                    *slot = args;
                }
                Some(e)
            } else {
                None
            };
            if let Some(mut new) = element_filter(inlined.as_ref().unwrap_or(expr)) {
                new.ty = expr.ty.clone();
                *expr = new;
            }
        }
        "[]" | "[]=" | "fetch" | "key?" | "has_key?" | "include?" | "member?" | "dig" => {
            let keys = if method.as_str() == "dig" { args.len() } else { args.len().min(1) };
            for key in args.iter_mut().take(keys) {
                if let Some(name) = sym_name(key) {
                    *key = str_lit(key.span, name);
                }
            }
        }
        _ => {}
    }
}

/// An element's `permit(:a, b: [...])`, and `expect(:a)`, which is Rails'
/// permit then require: a nested or blank value raises `ParameterMissing`.
fn element_filter(e: &Expr) -> Option<Expr> {
    let ExprNode::Send { recv: Some(r), method, args, .. } = &*e.node else { return None };
    if method.as_str() == "expect" {
        let [key] = args.as_slice() else { return None };
        return Some(expected_scalar(e.span, r, sym_name(key)?));
    }
    if matches!(args.last().map(|a| &*a.node), Some(ExprNode::Hash { .. })) {
        return filtered_call(e);
    }
    if args.is_empty() {
        return None;
    }
    Some(allowed_scalars(e.span, r, filter_names(args)?))
}

/// `recv.expect(:name)`: Rails' permit then require.
pub(super) fn expected_scalar(span: crate::span::Span, recv: &Expr, name: String) -> Expr {
    let params_const = Expr::new(span, ExprNode::Const { path: vec![Symbol::from("Params")] });
    let permitted = allowed_scalars(span, recv, vec![name.clone()]);
    send(span, Some(params_const), "require_key", vec![permitted, str_lit(span, name)])
}

/// `params[:spec]&.dig(:arch)`, which ingest binds as `(__safe_nav = params[:spec]) && __safe_nav.dig(:arch)`: the
/// temporary holds the same params value `params[:spec].dig(:os)` reads, so its Symbol literal keys are the String
/// keys the request's Hash holds, as the emit writes them for the plain call.
fn stringify_safe_nav_param_reads(expr: &mut Expr) {
    let ExprNode::BoolOp { op: crate::expr::BoolOpKind::And, left, right, .. } = &mut *expr.node else { return };
    let ExprNode::Assign { target: crate::expr::LValue::Var { name: temp, .. }, value } = &*left.node else { return };
    // A value read out of the request's params, which keeps its String keys. Not any Parameters: a `permit` result
    // (`params.permit(:a)&.dig(:a)`) is lowered to a Symbol-keyed Hash, which its Symbol read finds.
    let params_value = is_param_value(value.ty.as_ref())
        || matches!(&*value.node, ExprNode::Send { recv: Some(r), method, .. } if method.as_str() == "[]" && is_request_params(r));
    if !temp.as_str().starts_with("__safe_nav") || !params_value {
        return;
    }
    let ExprNode::Send { recv: Some(r), method, args, .. } = &mut *right.node else { return };
    if !matches!(&*r.node, ExprNode::Var { name, .. } if name == temp) {
        return;
    }
    let keys = match method.as_str() {
        "dig" => args.len(),
        // Not `include?` / `member?`: a params value may be an Array, where they test an element, not a key.
        "[]" | "fetch" | "key?" | "has_key?" => args.len().min(1),
        _ => 0,
    };
    for key in args.iter_mut().take(keys) {
        if let Some(name) = sym_name(key) {
            *key = str_lit(key.span, name);
        }
    }
}

fn rewrite(expr: &mut Expr, lists: &HelperLists) {
    if matches!(&*expr.node, ExprNode::Send { recv: Some(r), block: Some(_), .. } if is_parameters_chain(r)) {
        drop_merge_block(expr);
    }
    rewrite_element_block(expr, lists);
    stringify_merge_before_permit(expr);
    expr.node.for_each_child_mut(&mut |c| rewrite(c, lists));
    stringify_safe_nav_param_reads(expr);
    // A top-level `params.permit(:a, :b)` CONSUMED IN PLACE, as a call's
    // argument — the Rails 8 authentication generator's
    // `@user.update(params.permit(:password, :password_confirmation))`
    // and `User.authenticate_by(params.permit(:email_address,
    // :password))`. One RETURNED from a params helper (`def note_params
    // = params.permit(:body)`) is the controller lowering's: it becomes
    // that controller's typed params class.
    if let ExprNode::Send { args, .. } = &mut *expr.node {
        for arg in args.iter_mut() {
            if let Some(permitted) = permitted_chain(arg) {
                *arg = permitted;
            }
        }
    }
    stringify_request_key_args(expr);
    merge_over_the_request(expr);
    symbolize_permitted_key_args(expr, &crate::det::HashSet::default());
    if parameters_on_hash(expr) {
        return;
    }
    let ExprNode::Send { recv: Some(r), method, args, block: None, .. } = &*expr.node else { return };
    let nested = is_param_value(r.ty.as_ref());
    let replacement = match (method.as_str(), args.as_slice()) {
        ("permit!", []) if is_non_nil_parameters(r.ty.as_ref()) || is_request_params(r) => Some(r.clone()),
        ("to_unsafe_h" | "to_unsafe_hash", []) if is_non_nil_parameters(r.ty.as_ref()) || is_request_params(r) => {
            let active_support = Expr::new(
                expr.span,
                ExprNode::Const { path: vec![Symbol::from("ActiveSupport")] },
            );
            if nested && !is_request_params(r) {
                // `Roundhouse::ParamValue` can hold an Array or scalar at runtime;
                // only convert Hashes through `ActiveSupport.indifferent`, leaving
                // non-Hash receivers to raise `NoMethodError` (or run their own
                // `to_unsafe_h`) as plain Ruby does.
                let tmp = Symbol::from("__rh_unsafe_h_recv");
                let tmp_ref = Expr::new(
                    expr.span,
                    ExprNode::Var { id: crate::ident::VarId(0), name: tmp.clone() },
                );
                let hash_const = Expr::new(
                    expr.span,
                    ExprNode::Const { path: vec![Symbol::from(""), Symbol::from("Hash")] },
                );
                let cond = send(expr.span, Some(tmp_ref.clone()), "is_a?", vec![hash_const]);
                let then_branch = send(expr.span, Some(active_support), "indifferent", vec![tmp_ref.clone()]);
                let else_branch = send(expr.span, Some(tmp_ref), method.as_str(), vec![]);
                let body = Expr::new(
                    expr.span,
                    ExprNode::If { cond, then_branch, else_branch },
                );
                Some(Expr::new(
                    expr.span,
                    ExprNode::Let {
                        id: crate::ident::VarId(0),
                        name: tmp,
                        value: r.clone(),
                        body,
                    },
                ))
            } else {
                Some(send(expr.span, Some(active_support), "indifferent", vec![r.clone()]))
            }
        }
        // `params.slice(:a).permit(:a)` as well: no Hash answers a `permit` on Spinel. Not `params.require(:a).permit(…)`,
        // which becomes the controller's own params class.
        ("permit", keys) if (nested || is_narrowed_request(r)) && !keys.is_empty() => match filter_names(keys) {
            // Not `slice`, which keeps the Hash or the Array a request puts under a name listed as a scalar (#2254).
            Some(names) => Some(allowed_scalars(expr.span, r, names)),
            // maybe's `params.fetch(:q, {}).permit(:search, accounts: [])`: the nested filters a request's own permit takes.
            None => filtered_call(expr),
        },
        ("require", [key]) if nested => {
            let Some(name) = sym_name(key) else { return };
            let params = Expr::new(expr.span, ExprNode::Const { path: vec![Symbol::from("Params")] });
            Some(send(expr.span, Some(params), "require_key", vec![r.clone(), str_lit(expr.span, name)]))
        }
        _ => None,
    };
    if let Some(mut new) = replacement {
        new.ty = expr.ty.clone();
        *expr = new;
    }
}

/// Every top-level `params.permit(:a, :b)` left in a controller body, in
/// any position: a params helper's tail that names no resource
/// (lobsters' `def search_params = params.permit(:q, :what, …)`) is not
/// a typed params class's, and emitted verbatim it called `permit` on a
/// Hash.
pub(crate) fn rewrite_bare_permits(expr: &mut Expr) {
    expr.node.for_each_child_mut(&mut rewrite_bare_permits);
    if let Some(mut permitted) = permitted_chain(expr) {
        permitted.ty = Some(permitted_ty());
        *expr = permitted;
    } else if let Some(filtered) = filtered_chain(expr) {
        *expr = filtered;
    }
    symbolize_permitted_key_args(expr, &crate::det::HashSet::default());
}

/// Whether `e` answers the Symbol-keyed Hash a top-level `permit` lowers to (`Params.permitted`, or the `permit` call
/// still to be lowered), a no-argument call of one of `helpers` that answers it (`permitted_helpers`), or what a call
/// that keeps its keys answers from either (`params.permit(%w[a b]).merge(c: 1).compact`). By how the value was built,
/// not by its type: a `Hash[Symbol, String]` the app builds itself keeps Ruby's String-is-not-a-Symbol answers.
fn from_permitted(e: &Expr, helpers: &crate::det::HashSet<Symbol>) -> bool {
    if permitted_chain(e).is_some() || is_helper_call(e, helpers) {
        return true;
    }
    // A block can end the call early with `break`, whose value need not hold the receiver's keys, so the walk stops
    // at any call with a block (`merge(a: 1) { break other }`).
    let ExprNode::Send { recv: Some(r), method, args, block: None, .. } = &*e.node else { return false };
    match method.as_str() {
        "permitted" => matches!(&*r.node, ExprNode::Const { path } if path.len() == 1 && path[0].as_str() == "Params"),
        "merge" if e.decisions & crate::expr::REVERSE_MERGE != 0 => {
            is_symbol_keyed_hash(r) && matches!(args.as_slice(), [x] if from_permitted(x, helpers))
        }
        // Any other merged Hash may bring String keys, which a String key argument names in Ruby, so the walk
        // stops at a `merge` that takes anything but Hash literals with Symbol literal keys.
        "merge" | "reverse_merge" | "with_defaults" => args.iter().all(is_symbol_keyed_hash) && from_permitted(r, helpers),
        "compact" | "compact_blank" | "except" | "slice" => from_permitted(r, helpers),
        _ => false,
    }
}

/// A Hash literal whose keys are all Symbol literals (`{ a: 1 }`; no String or computed key, no `**rest`).
fn is_symbol_keyed_hash(e: &Expr) -> bool {
    let ExprNode::Hash { entries, .. } = &*e.node else { return false };
    entries.iter().all(|(k, _)| matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { .. } }))
}

/// `x_params` or `self.x_params`, with no arguments and no block, naming one of `helpers`.
fn is_helper_call(e: &Expr, helpers: &crate::det::HashSet<Symbol>) -> bool {
    matches!(&*e.node, ExprNode::Send { recv, method, args, block: None, .. }
        if args.is_empty()
            && helpers.contains(method)
            && recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef)))
}

/// The private helpers with no parameters whose value is the Symbol-keyed Hash a top-level `permit` with literal
/// names lowers to (`def x_params = params.permit(%w[a b])`), before or after that lowering, so a key-taking call on
/// their result names its Symbol keys (#2279). Only a straight-line body whose last statement is the permit: a body
/// with a `return` may answer something else, and a memoized `@x ||= params.permit(...)` answers whatever the ivar
/// already holds, so neither counts.
pub(crate) fn permitted_helpers<'a>(privs: impl IntoIterator<Item = &'a crate::dialect::Action>) -> crate::det::HashSet<Symbol> {
    let none = crate::det::HashSet::default();
    privs
        .into_iter()
        .filter(|a| a.params.fields.is_empty() && !has_return(&a.body) && from_permitted(value_tail(&a.body), &none))
        .map(|a| a.name.clone())
        .collect()
}

// Not `Untyped`: the emit then writes the keys read on the helper's result as the Strings of the request's own Hash.
pub(crate) fn permitted_helper_ty(helper: &crate::dialect::Action) -> Option<Ty> {
    (!permitted_helpers([helper]).is_empty() && permitted_chain(value_tail(&helper.body)).is_some()).then(permitted_ty)
}

/// What a body answers: its last statement.
fn value_tail(e: &Expr) -> &Expr {
    match &*e.node {
        ExprNode::Seq { exprs } if !exprs.is_empty() => value_tail(exprs.last().unwrap()),
        _ => e,
    }
}

/// Whether `e` holds a `return` anywhere.
fn has_return(e: &Expr) -> bool {
    if matches!(&*e.node, ExprNode::Return { .. }) {
        return true;
    }
    let mut found = false;
    e.node.for_each_child(&mut |c| found = found || has_return(c));
    found
}

/// `x_params.except("a")` → `x_params.except(:a)` for each of `helpers` (`permitted_helpers`), as
/// `symbolize_permitted_key_args` does on the `permit` written inline.
pub(crate) fn symbolize_permitted_helper_reads(expr: &mut Expr, helpers: &crate::det::HashSet<Symbol>) {
    if helpers.is_empty() {
        return;
    }
    expr.node.for_each_child_mut(&mut |c| symbolize_permitted_helper_reads(c, helpers));
    symbolize_permitted_key_args(expr, helpers);
}

/// `params.permit(%w[a b]).except("a")` → `.except(:a)`. Rails' Parameters take a String key as they take a Symbol,
/// and the Hash `permit` lowered to holds Symbol keys, so a String key name on it is its Symbol: a String literal
/// becomes the Symbol, `*%w[a]` becomes `*%i[a]`, another String `key.to_sym`, another splatted String Array
/// `*keys.map { |x| x.to_sym }` (#2279). A Hash literal `merge` takes keeps its
/// keys as written.
fn symbolize_permitted_key_args(expr: &mut Expr, helpers: &crate::det::HashSet<Symbol>) {
    let span = expr.span;
    if let ExprNode::Send { recv: Some(r), block: Some(_), .. } = &*expr.node
        && from_permitted(r, helpers)
    {
        drop_merge_block(expr);
    }
    let ExprNode::Send { recv: Some(r), method, args, block, .. } = &mut *expr.node else { return };
    if !from_permitted(r, helpers) {
        return;
    }
    match method.as_str() {
        "except" | "slice" | "values_at" => args.iter_mut().for_each(symbolize_key),
        // One key: a splatted list may carry more than the key (`fetch(*%w[a default])`), so only its first element is
        // the key (#2293).
        "[]" | "fetch" | "key?" | "has_key?" | "include?" | "member?" | "delete" | "dig" => match key_args(args) {
            KeyArgs::Written(mut spread) => {
                if let Some(first) = spread.first_mut() {
                    symbolize_key(first);
                }
                *args = spread;
            }
            KeyArgs::List(_) if method.as_str() == "dig" => {}
            KeyArgs::List(list) => {
                let params = Expr::new(span, ExprNode::Const { path: vec![Symbol::from("Params")] });
                if method.as_str() == "fetch" && block.is_none() {
                    *expr.node = ExprNode::Send {
                        recv: Some(params),
                        method: Symbol::from("fetch_listed"),
                        args: vec![r.clone(), list],
                        block: None,
                        parenthesized: true,
                    };
                    return;
                }
                let one = if method.as_str() == "fetch" { "first_key" } else { "only_key" };
                let mut key = send(span, Some(params), one, vec![list]);
                key.ty = Some(Ty::Sym);
                *args = vec![key];
            }
            KeyArgs::Symbols | KeyArgs::Unknown => {}
        },
        _ => {}
    }
}

// Not left on the call: `Parameters#merge` runs no block, and the `Hash#merge` it lowers to does (#2293).
fn drop_merge_block(expr: &mut Expr) {
    let ExprNode::Send { recv: Some(r), method, args, block, .. } = &mut *expr.node else { return };
    if !matches!(method.as_str(), "merge" | "reverse_merge" | "with_defaults") {
        return;
    }
    // Not dropped where making the block runs code, which Rails runs too.
    if !block.as_ref().is_some_and(|b| matches!(&*b.node, ExprNode::Lambda { .. } | ExprNode::Var { .. } | ExprNode::Ivar { .. } | ExprNode::Const { .. } | ExprNode::Lit { .. })) {
        return;
    }
    *block = None;
    if method.as_str() == "reverse_merge"
        && let [defaults] = args.as_mut_slice()
        && let ExprNode::Hash { kwargs, .. } = &mut *defaults.node
    {
        *kwargs = false;
        std::mem::swap(r, defaults);
        *method = Symbol::from("merge");
        expr.decisions |= crate::expr::REVERSE_MERGE;
    }
}

// Not by type alone: `to_h` has the same type here, and the Hash it answers in Rails does run a `merge` block.
fn is_parameters_chain(e: &Expr) -> bool {
    if matches!(&*e.node, ExprNode::Send { method, .. } if matches!(method.as_str(), "to_h" | "to_hash" | "to_unsafe_h" | "to_unsafe_hash")) {
        return false;
    }
    is_request_params(e)
        || is_non_nil_parameters(e.ty.as_ref())
        || matches!(&*e.node, ExprNode::Send { recv: Some(r), method, .. }
            if matches!(method.as_str(), "permit" | "permit!" | "require" | "expect" | "except" | "slice" | "merge" | "compact")
                && is_parameters_chain(r))
}

enum KeyArgs {
    Written(Vec<Expr>),
    List(Expr),
    Symbols,
    Unknown,
}

fn key_args(args: &[Expr]) -> KeyArgs {
    fn spread(args: &[Expr], out: &mut Vec<Expr>) {
        for arg in args {
            match &*arg.node {
                ExprNode::Splat { value } if let ExprNode::Array { elements, .. } = &*value.node => spread(elements, out),
                _ => out.push(arg.clone()),
            }
        }
    }
    let mut flat = Vec::new();
    spread(args, &mut flat);
    let Some(ExprNode::Splat { value }) = flat.first().map(|a| &*a.node) else {
        return KeyArgs::Written(flat);
    };
    if is_list_of(value, &Ty::Sym) {
        let symbols = flat.iter().all(|a| !matches!(&*a.node, ExprNode::Splat { value } if !is_list_of(value, &Ty::Sym)));
        return if symbols { KeyArgs::Symbols } else { KeyArgs::Unknown };
    }
    let mut parts: Vec<Expr> = Vec::new();
    for arg in flat {
        match *arg.node {
            ExprNode::Splat { value } if is_list_of(&value, &Ty::Str) => parts.push(value),
            node if arg.ty == Some(Ty::Str) => {
                let mut one = Expr::new(arg.span, node);
                one.ty = Some(Ty::Str);
                let mut list = Expr::new(arg.span, ExprNode::Array { elements: vec![one], style: Default::default() });
                list.ty = Some(Ty::Array { elem: std::sync::Arc::new(Ty::Str) });
                parts.push(list);
            }
            _ => return KeyArgs::Unknown,
        }
    }
    let joined = parts.into_iter().reduce(|left, right| {
        let mut sum = send(left.span, Some(left), "+", vec![right]);
        sum.ty = Some(Ty::Array { elem: std::sync::Arc::new(Ty::Str) });
        sum
    });
    joined.map_or(KeyArgs::Unknown, KeyArgs::List)
}

fn is_list_of(e: &Expr, of: &Ty) -> bool {
    matches!(&e.ty, Some(Ty::Array { elem }) if **elem == *of)
}

pub(super) fn unread_splat_keys(expr: &Expr, helpers: &crate::det::HashSet<Symbol>) -> bool {
    let ExprNode::Send { recv: Some(r), method, args, .. } = &*expr.node else { return false };
    let unread = |arg: &Expr| {
        matches!(&*arg.node, ExprNode::Splat { value }
            if !matches!(&*value.node, ExprNode::Array { .. }) && !is_list_of(value, &Ty::Str) && !is_list_of(value, &Ty::Sym))
    };
    let unread = match method.as_str() {
        "except" | "slice" | "values_at" => args.iter().any(unread),
        "[]" | "fetch" | "key?" | "has_key?" | "include?" | "member?" | "delete" => matches!(key_args(args), KeyArgs::Unknown),
        "dig" => matches!(key_args(args), KeyArgs::Unknown | KeyArgs::List(_)),
        _ => false,
    };
    unread && from_permitted(r, helpers)
}

/// A String literal → its Symbol; false for anything else.
fn symbolize_literal(e: &mut Expr) -> bool {
    let ExprNode::Lit { value: Literal::Str { value } } = &*e.node else { return false };
    let sym = Symbol::from(value.as_str());
    *e.node = ExprNode::Lit { value: Literal::Sym { value: sym } };
    e.ty = Some(Ty::Sym);
    true
}

/// One key argument: a String literal, a splatted String Array literal, or another String (or splatted String Array).
fn symbolize_key(arg: &mut Expr) {
    if symbolize_literal(arg) {
        return;
    }
    let span = arg.span;
    let sym_array = || Some(Ty::Array { elem: std::sync::Arc::new(Ty::Sym) });
    if let ExprNode::Splat { value } = &mut *arg.node {
        if let ExprNode::Array { elements, style } = &mut *value.node {
            if *style == crate::expr::ArrayStyle::PercentW {
                *style = crate::expr::ArrayStyle::PercentI;
            }
            elements.iter_mut().for_each(symbolize_key);
            if !elements.is_empty() && elements.iter().all(|e| e.ty == Some(Ty::Sym)) {
                value.ty = sym_array();
                arg.ty = Some(Ty::Sym);
            }
            return;
        }
        if !is_list_of(value, &Ty::Str) {
            return;
        }
        // `*keys` → `*keys.map { |x| x.to_sym }`.
        let x = Symbol::from("x");
        let mut var = Expr::new(span, ExprNode::Var { id: crate::ident::VarId(0), name: x.clone() });
        var.ty = Some(Ty::Str);
        let mut body = send(span, Some(var), "to_sym", vec![]);
        body.ty = Some(Ty::Sym);
        let block = Expr::new(span, ExprNode::Lambda {
            extra_params: Vec::new(),
            params: vec![x],
            rest_param: None,
            block_param: None,
            block_locals: Vec::new(),
            body,
            block_style: crate::expr::BlockStyle::Brace,
        });
        let mut mapped = Expr::new(span, ExprNode::Send {
            recv: Some(value.clone()),
            method: Symbol::from("map"),
            args: vec![],
            block: Some(block),
            parenthesized: false,
        });
        mapped.ty = sym_array();
        *value = mapped;
        arg.ty = Some(Ty::Sym);
        return;
    }
    if matches!(arg.ty, Some(Ty::Str)) {
        let mut to_sym = send(span, Some(arg.clone()), "to_sym", vec![]);
        to_sym.ty = Some(Ty::Sym);
        *arg = to_sym;
    }
}

/// The private helpers whose value is a nested `params.permit` (`def
/// moderation_params = @moderation_params ||= params.permit(:page, what:
/// [...])`), so their call sites can carry the String-keyed type.
pub(crate) fn filtered_permit_helpers(privs: &[crate::dialect::Action]) -> crate::det::HashSet<Symbol> {
    fn tail(e: &Expr) -> &Expr {
        match &*e.node {
            ExprNode::Seq { exprs } if !exprs.is_empty() => tail(exprs.last().unwrap()),
            ExprNode::OpAssign { value, .. } | ExprNode::Assign { value, .. } => tail(value),
            _ => e,
        }
    }
    privs
        .iter()
        .filter(|a| a.params.fields.is_empty() && filtered_chain(tail(&a.body)).is_some())
        .map(|a| a.name.clone())
        .collect()
}

/// `moderation_params.dig(:what, :stories)` → `.dig("what", "stories")`,
/// the indifferent read Rails' Parameters gives on String-keyed storage.
/// Not left to the Ruby emit's typed key coercion: these helper calls reach it untyped.
pub(crate) fn stringify_filtered_helper_reads(expr: &mut Expr, helpers: &crate::det::HashSet<Symbol>) {
    expr.node.for_each_child_mut(&mut |c| stringify_filtered_helper_reads(c, helpers));
    let ExprNode::Send { recv: Some(r), method, args, .. } = &mut *expr.node else { return };
    let helper_call = matches!(&*r.node, ExprNode::Send { recv, method, args, block: None, .. }
        if args.is_empty()
            && helpers.contains(method)
            && recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef)));
    if !helper_call {
        return;
    }
    let keys = match method.as_str() {
        "dig" => args.len(),
        "[]" | "fetch" | "key?" | "has_key?" | "include?" | "member?" => args.len().min(1),
        _ => 0,
    };
    for key in args.iter_mut().take(keys) {
        if let Some(name) = sym_name(key) {
            *key = str_lit(key.span, name);
        }
    }
}

/// `params.permit(:a, what: [:x, :y])` → `Params.filtered_values(params,
/// ["a"], {"what" => ["x", "y"]}, {"what" => "any"})`.
/// Not the Symbol-keyed `permitted` hash: a nested filter's value is a
/// hash or list, which a `Hash[Symbol, String]` cannot hold, so this keeps
/// Rails' own String-keyed storage and the emit's indifferent key reads.
fn filtered_chain(e: &Expr) -> Option<Expr> {
    let ExprNode::Send { recv: Some(r), method, block: None, .. } = &*e.node else { return None };
    if method.as_str() != "permit" || !is_request_params(r) || is_param_value(r.ty.as_ref()) {
        return None;
    }
    filtered_call(e)
}

/// `Params.filtered_values` for a `permit` call whose last argument is a
/// Hash of nested filters.
fn filtered_call(e: &Expr) -> Option<Expr> {
    use crate::lower::controller_to_library::params::{nested_candidates, params_hash_ty};
    let ExprNode::Send { recv: Some(r), args, .. } = &*e.node else { return None };
    let (last, scalars) = args.split_last()?;
    let ExprNode::Hash { entries, .. } = &*last.node else { return None };
    let names = filter_names(scalars)?;
    let nested = nested_candidates(e, &crate::ident::ClassId(Symbol::from("")));
    // A key the parser could not read (`k: [{ … }]`) would be dropped silently.
    if entries.is_empty() || nested.len() != entries.len() {
        return None;
    }
    let span = e.span;
    let str_array = |items: Vec<String>| {
        let mut a = Expr::new(span, ExprNode::Array {
            elements: items.into_iter().map(|s| str_lit(span, s)).collect(),
            style: Default::default(),
        });
        a.ty = Some(Ty::Array { elem: std::sync::Arc::new(Ty::Str) });
        a
    };
    let hash = |entries: Vec<(Expr, Expr)>, value: Ty| {
        let mut h = Expr::new(span, ExprNode::Hash { entries, kwargs: false });
        h.ty = Some(Ty::Hash { key: std::sync::Arc::new(Ty::Str), value: std::sync::Arc::new(value) });
        h
    };
    let children = hash(
        nested.iter().map(|n| (str_lit(span, n.name.as_str().to_string()), str_array(n.allowed.clone()))).collect(),
        Ty::Array { elem: std::sync::Arc::new(Ty::Str) },
    );
    let modes = hash(
        nested.iter().map(|n| (str_lit(span, n.name.as_str().to_string()), str_lit(span, n.mode.to_string()))).collect(),
        Ty::Str,
    );
    let params_const = Expr::new(span, ExprNode::Const { path: vec![Symbol::from("Params")] });
    let mut out = send(span, Some(params_const), "filtered_values", vec![r.clone(), str_array(names), children, modes]);
    out.ty = Some(params_hash_ty());
    Some(out)
}

/// `params.permit(:a, :b)` on the request's params →
/// `Params.permitted(Params.permitted({}, params, "a", :a), params, "b", :b)`.
/// A model write reads Symbol keys, so this builds a Symbol-keyed hash
/// of the scalars the request provided, where `slice` would have handed
/// it String keys it never reads.
fn permitted_chain(e: &Expr) -> Option<Expr> {
    let ExprNode::Send { recv: Some(r), method, args, block: None, .. } = &*e.node else { return None };
    if method.as_str() != "permit" || args.is_empty() || !is_request_params(r) || is_param_value(r.ty.as_ref()) {
        return None;
    }
    let names = filter_names(args)?;
    let params_const = || Expr::new(e.span, ExprNode::Const { path: vec![Symbol::from("Params")] });
    let mut acc = Expr::new(e.span, ExprNode::Hash { entries: vec![], kwargs: false });
    acc.ty = Some(permitted_ty());
    for name in names {
        let sym = Expr::new(e.span, ExprNode::Lit { value: Literal::Sym { value: Symbol::from(name.as_str()) } });
        acc = send(e.span, Some(params_const()), "permitted", vec![acc, r.clone(), str_lit(e.span, name), sym]);
        acc.ty = Some(permitted_ty());
    }
    Some(acc)
}

/// What `Params.permitted` answers: the Symbol-keyed scalars, nil for a key a JSON body sends as null.
fn permitted_ty() -> Ty {
    let scalar = Ty::Union { variants: vec![Ty::Str, Ty::Nil].into() };
    Ty::Hash { key: std::sync::Arc::new(Ty::Sym), value: std::sync::Arc::new(scalar) }
}

/// The names a `permit` filter list spells, as Rails' `permit(*filters)` reads them: a Symbol or a String literal, or an
/// Array literal of those (`permit(%w[a b])`, `permit("a", "b")`), flattened. `None` for anything else.
fn filter_names(args: &[Expr]) -> Option<Vec<String>> {
    let mut names = Vec::new();
    for arg in args {
        match &*arg.node {
            ExprNode::Array { elements, .. } => names.extend(filter_names(elements)?),
            _ => names.push(filter_name(arg)?),
        }
    }
    Some(names)
}

fn filter_name(e: &Expr) -> Option<String> {
    match &*e.node {
        ExprNode::Lit { value: Literal::Str { value } } => Some(value.clone()),
        _ => sym_name(e),
    }
}

/// `Params.allowed_scalars(recv, ["a", "b"])`: the named keys of `recv` whose values are not a Hash or an Array.
fn allowed_scalars(span: crate::span::Span, recv: &Expr, names: Vec<String>) -> Expr {
    let mut list = Expr::new(span, ExprNode::Array {
        elements: names.into_iter().map(|n| str_lit(span, n)).collect(),
        style: Default::default(),
    });
    list.ty = Some(Ty::Array { elem: std::sync::Arc::new(Ty::Str) });
    let params_const = Expr::new(span, ExprNode::Const { path: vec![Symbol::from("Params")] });
    send(span, Some(params_const), "allowed_scalars", vec![recv.clone(), list])
}

fn str_name(e: &Expr) -> Option<String> {
    match &*e.node {
        ExprNode::Lit { value: Literal::Str { value } } => Some(value.clone()),
        _ => None,
    }
}

fn sym_name(e: &Expr) -> Option<String> {
    match &*e.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.as_str().to_string()),
        _ => None,
    }
}

/// Whether `e` answers the list element `item` as Rails' Parameters do, String-keyed in the emitted program: the
/// element, its lowered `permit`/`expect` (`Params.allowed_scalars(item, …)`, `Params.filtered_values(item, …)`,
/// `Params.require_key(…, "k")`), and a call that keeps a Parameters' keys on any of them (`except`, `slice`,
/// `merge`, a reverse merge, their bang forms, `compact`). Not a block call: a `break` can answer another value.
fn element_derived(e: &Expr, item: &Symbol) -> bool {
    match &*e.node {
        ExprNode::Var { name, .. } => name == item,
        ExprNode::Send { recv: Some(r), method, args, block: None, .. } => match method.as_str() {
            "allowed_scalars" | "filtered_values" | "require_key"
                if matches!(&*r.node, ExprNode::Const { path } if path.len() == 1 && path[0].as_str() == "Params") =>
            {
                args.first().is_some_and(|a| element_derived(a, item))
            }
            "merge" if e.decisions & crate::expr::REVERSE_MERGE != 0 && matches!(&*r.node, ExprNode::Hash { .. }) => {
                literal_keyed(r) && args.first().is_some_and(|a| element_derived(a, item))
            }
            // A merged Hash whose keys are not all literals keeps what it holds, Symbol keys included. The bang forms
            // answer the receiver, mutated (`Parameters#merge!` returns `self`); one with a block is not this arm.
            "merge" | "reverse_merge" | "with_defaults" | "merge!" | "reverse_merge!" | "with_defaults!" => {
                element_derived(r, item) && args.iter().all(|a| literal_keyed(a) || element_derived(a, item))
            }
            "except" | "slice" | "compact" | "compact_blank" => element_derived(r, item),
            // Before the lowering: the element's own filter.
            "permit" | "expect" => matches!(&*r.node, ExprNode::Var { name, .. } if name == item),
            _ => false,
        },
        _ => false,
    }
}

/// A Hash literal every key of which is a Symbol or String literal, so [`stringify_hash_keys`] leaves it String-keyed.
fn literal_keyed(e: &Expr) -> bool {
    matches!(&*e.node, ExprNode::Hash { entries, .. }
        if entries.iter().all(|(k, _)| matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { .. } | Literal::Str { .. } })))
}

/// A Hash literal's Symbol literal keys as the Strings they name. A keyword-argument Hash (`merge(kind: k)`) becomes
/// a braced one, as a String key cannot be written bare.
fn stringify_hash_keys(e: &mut Expr) {
    let ExprNode::Hash { entries, kwargs } = &mut *e.node else { return };
    let mut changed = false;
    for (key, _) in entries.iter_mut() {
        if let Some(name) = sym_name(key) {
            *key = str_lit(key.span, name);
            changed = true;
        }
    }
    if changed {
        *kwargs = false;
        if let Some(Ty::Hash { key, value }) = &e.ty
            && **key == Ty::Sym
        {
            e.ty = Some(Ty::Hash { key: std::sync::Arc::new(Ty::Str), value: value.clone() });
        }
    }
}

/// `params.merge(admin: "0").permit(:admin)`: a `permit` looks its names up as Strings, so the merged key is written as one.
/// As a Symbol it stood beside the request's own "admin", which the `permit` then let through.
fn stringify_merge_before_permit(expr: &mut Expr) {
    fn stringify_deep(e: &mut Expr) {
        stringify_hash_keys(e);
        match &mut *e.node {
            ExprNode::Hash { entries, .. } => entries.iter_mut().for_each(|(_, value)| stringify_deep(value)),
            ExprNode::Array { elements, .. } => elements.iter_mut().for_each(stringify_deep),
            _ => {}
        }
    }
    let ExprNode::Send { recv: Some(r), method, block: None, .. } = &mut *expr.node else { return };
    if method.as_str() != "permit" || !is_request_part(r) {
        return;
    }
    let mut link = r;
    while let ExprNode::Send { recv: Some(r), method, args, .. } = &mut *link.node {
        if method.as_str() == "merge" {
            args.iter_mut().for_each(stringify_deep);
        }
        link = r;
    }
}

/// `params.merge(h)` and `merge!` take String keys. As a Symbol the merged key stood beside the request's own, and a read
/// or a `permit` then found what the client had sent.
fn merge_over_the_request(expr: &mut Expr) {
    let span = expr.span;
    let ExprNode::Send { recv: Some(r), method, args, block: None, .. } = &mut *expr.node else { return };
    let in_place = matches!(method.as_str(), "merge!" | "update") && is_request_params(r);
    if !(in_place || method.as_str() == "merge") || expr.decisions & crate::expr::REVERSE_MERGE != 0 || !is_request_part(r) {
        return;
    }
    for arg in args.iter_mut() {
        match &mut *arg.node {
            ExprNode::Hash { entries, .. } if plain_distinct_keys(entries) => {
                stringify_hash_keys(arg);
            }
            ExprNode::Splat { value } => {
                let mut each = send(span, Some(value.clone()), "map", vec![]);
                if let ExprNode::Send { block, .. } = &mut *each.node {
                    *block = Some(Expr::new(span, ExprNode::Lit { value: Literal::Sym { value: Symbol::from("stringify_keys") } }));
                }
                *value = each;
            }
            // Not known here: a variable, a literal with a splat in it, or `z:` beside `"z" =>`.
            node => {
                if let ExprNode::Hash { kwargs, .. } = node {
                    *kwargs = false;
                }
                let mut named = send(span, Some(arg.clone()), "stringify_keys", vec![]);
                named.ty = arg.ty.as_ref().and_then(|ty| match ty {
                    Ty::Hash { value, .. } => Some(Ty::Hash { key: std::sync::Arc::new(Ty::Str), value: value.clone() }),
                    _ => None,
                });
                *arg = named;
            }
        }
    }
    if in_place {
        *method = Symbol::from("merge");
        // The controller's Hash is replaced, not written to: Spinel lost a store into it from another method.
        let mut kept = Expr::new(span, ExprNode::Assign { target: crate::expr::LValue::Ivar { name: Symbol::from("params") }, value: expr.clone() });
        kept.ty = expr.ty.clone();
        *expr = kept;
    }
}

fn plain_distinct_keys(entries: &[(Expr, Expr)]) -> bool {
    let mut seen = crate::det::HashSet::default();
    entries.iter().all(|(key, _)| sym_name(key).or_else(|| str_name(key)).is_some_and(|name| seen.insert(name.to_string())))
}

/// `params.slice(:a)` and its kind name the String keys a request's Hash holds: a Symbol found none of them, so `slice`
/// answered nothing and `except(:secret)` left it in.
fn stringify_request_key_args(expr: &mut Expr) {
    let ExprNode::Send { recv: Some(r), method, args, block: None, .. } = &mut *expr.node else { return };
    if !is_request_part(r) {
        return;
    }
    match method.as_str() {
        "slice" | "slice!" | "except" | "without" | "extract!" | "values_at" => {
            for arg in args.iter_mut() {
                if let ExprNode::Splat { value } = &mut *arg.node {
                    if let ExprNode::Array { elements, .. } = &mut *value.node {
                        elements.iter_mut().for_each(|key| stringify_sym_args(std::slice::from_mut(key), 1));
                    }
                } else {
                    stringify_sym_args(std::slice::from_mut(arg), 1);
                }
            }
        }
        _ => {}
    }
}

/// `params.slice(…)` or `params.except(…)`.
fn is_narrowed_request(e: &Expr) -> bool {
    is_request_part(e) && matches!(&*e.node, ExprNode::Send { method, .. } if matches!(method.as_str(), "slice" | "except" | "without"))
}

/// The request's own `params`, or a part of them, whose keys are Strings: not what a `permit` answered.
fn is_request_part(e: &Expr) -> bool {
    // Not the name alone: a model or a library class may have a `params` of its own.
    if is_request_params(e) {
        return is_request_params_read(e) || is_non_nil_parameters(e.ty.as_ref());
    }
    if let ExprNode::Assign { target: crate::expr::LValue::Ivar { name }, value } = &*e.node {
        return name.as_str() == "params" && is_request_part(value);
    }
    matches!(&*e.node, ExprNode::Send { recv: Some(r), method, block: None, .. }
        if matches!(method.as_str(), "[]" | "require" | "fetch" | "dig" | "slice" | "except" | "without" | "merge" | "compact" | "compact_blank" | "deep_dup")
            && is_request_part(r))
}

/// The first `n` arguments' Symbol literals as the Strings they name.
fn stringify_sym_args(args: &mut [Expr], n: usize) {
    for key in args.iter_mut().take(n) {
        if let Some(name) = sym_name(key) {
            *key = str_lit(key.span, name);
        }
    }
}

fn str_lit(span: crate::span::Span, value: String) -> Expr {
    let mut e = Expr::new(span, ExprNode::Lit { value: Literal::Str { value } });
    e.ty = Some(Ty::Str);
    e
}

fn send(span: crate::span::Span, recv: Option<Expr>, method: &str, args: Vec<Expr>) -> Expr {
    Expr::new(
        span,
        ExprNode::Send { recv, method: Symbol::from(method), args, block: None, parenthesized: true },
    )
}

/// Parameters whose Hash may be keyed by Symbols: a variable, or what `parameters_on_hash` left of a `Parameters.new`, a
/// Hash literal or a `merge` into a plain Hash.
fn holds_either_key(e: &Expr) -> bool {
    let is_hash = |e: &Expr| matches!(&*e.node, ExprNode::Hash { .. });
    match &*e.node {
        ExprNode::Var { .. } => true,
        ExprNode::Send { recv: Some(r), method, block: None, .. } if method.as_str() == "merge" => {
            is_hash(r) || matches!(r.ty, Some(Ty::Hash { .. })) && !is_request_part(r)
        }
        _ => is_hash(e),
    }
}

fn is_parameters_const_expr(e: &Expr) -> bool {
    matches!(&*e.node, ExprNode::Const { path }
        if path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>() == ["ActionController", "Parameters"])
}

/// Rails' `Parameters` API as a gem writes it, on the Hash the emitted program holds:
/// `Parameters.new(hash)` is the hash, a nested Parameters is a Hash (`respond_to?(:permit)` / `is_a?(Parameters)`),
/// a key a Symbol names is its String (`@params[@resource_name]`), and `permit(*names)` keeps the scalars under those names.
fn parameters_on_hash(expr: &mut Expr) -> bool {
    let span = expr.span;
    let ExprNode::Send { recv: Some(r), method, args, block: None, .. } = &mut *expr.node else { return false };
    let is_parameters_const = is_parameters_const_expr(r);
    // Not a fresh Request: Rails' wraps the env, whose state is the request the routes serve (Devise's warden_compat).
    let is_request_const = matches!(&*r.node, ExprNode::Const { path }
        if path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>() == ["ActionDispatch", "Request"]);
    if is_request_const && method.as_str() == "new" && args.len() == 1 {
        *method = Symbol::from("for_env");
        return true;
    }
    if is_parameters_const && method.as_str() == "new" {
        if let [hash] = args.as_slice() {
            // `Parameters.new(a: 1)`'s keywords are the Hash `Parameters.new({ a: 1 })` is handed.
            let mut hash = crate::lower::try_guard::keywords_as_hash(hash.clone());
            hash.ty = expr.ty.clone();
            *expr = hash;
            return true;
        }
        return false;
    }
    if is_parameters_const && method.as_str() == "===" && let [value] = args.as_slice() {
        let hash = Expr::new(span, ExprNode::Const { path: vec![Symbol::from("Hash")] });
        let mut test = send(span, Some(value.clone()), "is_a?", vec![hash]);
        test.ty = Some(Ty::Bool);
        *expr = test;
        return true;
    }
    if matches!(method.as_str(), "is_a?" | "kind_of?") && let [arg] = args.as_slice() && is_parameters_const_expr(arg) {
        let hash = Expr::new(span, ExprNode::Const { path: vec![Symbol::from("Hash")] });
        let mut test = send(span, Some(r.clone()), "is_a?", vec![hash]);
        test.ty = Some(Ty::Bool);
        *expr = test;
        return true;
    }
    if method.as_str() == "respond_to?" && holds_parameters(r.ty.as_ref()) && let [name] = args.as_slice() && sym_name(name).as_deref() == Some("permit") {
        let hash = Expr::new(span, ExprNode::Const { path: vec![Symbol::from("Hash")] });
        let mut test = send(span, Some(r.clone()), "is_a?", vec![hash]);
        test.ty = Some(Ty::Bool);
        *expr = test;
        return true;
    }
    // `permit(*names)` on a value that may be Parameters (Devise's `permit_keys(parameters, keys)`): only Parameters answers it.
    if method.as_str() == "permit"
        && holds_parameters(r.ty.as_ref())
        && matches!(&*r.node, ExprNode::Var { .. } | ExprNode::Ivar { .. })
        && let [arg] = args.as_slice()
        && let ExprNode::Splat { value } = &*arg.node
    {
        let names = value.clone();
        let params = Expr::new(span, ExprNode::Const { path: vec![Symbol::from("Params")] });
        let ty = expr.ty.clone();
        *expr = send(span, Some(params), "permitted_names", vec![r.clone(), names]);
        expr.ty = ty;
        return true;
    }
    // Not a String read of a value that may be either: Parameters hold String keys here, the Hash beside them Symbols.
    let value_holder = !matches!(&*r.node, ExprNode::Send { method, .. } if method.as_str() == "params");
    // A Symbol (or dynamic key that may be a Symbol at run time) read of a request value that may be Parameters among
    // scalars (Devise's `attributes[:reset_password_token]` over `params.fetch(resource_name, {})`, or
    // `raw = params[:db_scope]; raw[degree]` where `degree` is a Symbol): Parameters answer by Symbol or String key,
    // while Strings, Arrays, and non-Symbol keys keep their native indexing semantics.
    let may_be_sym_key = |k: &Expr| {
        !matches!(
            &*k.node,
            ExprNode::Splat { .. }
                | ExprNode::ForwardArgs
                | ExprNode::KeywordSplat { .. }
                | ExprNode::Lit {
                    value: Literal::Str { .. } | Literal::Int { .. } | Literal::Float { .. } | Literal::Bool { .. } | Literal::Nil
                }
        ) && !matches!(k.ty, Some(Ty::Str | Ty::Int | Ty::Float | Ty::Bool | Ty::Nil))
    };
    let symbol_read = matches!(method.as_str(), "[]" | "delete")
        && matches!(args.as_slice(), [k] if may_be_sym_key(k));
    if value_holder
        && (may_be_parameters(r.ty.as_ref())
            || (symbol_read
                && (holds_parameters(r.ty.as_ref()) || holds_request_params_hash(r.ty.as_ref()))))
        && !is_parameters(r.ty.as_ref())
    {
        // Not a literal String or non-Symbol scalar key, which reads alike either way.
        if matches!(method.as_str(), "[]" | "delete") && let [key] = args.as_slice() && may_be_sym_key(key) {
            let params = Expr::new(span, ExprNode::Const { path: vec![Symbol::from("Params")] });
            let ty = expr.ty.clone();
            let via = if method.as_str() == "delete" { "indifferent_delete" } else { "indifferent_read" };
            *expr = send(span, Some(params), via, vec![r.clone(), key.clone()]);
            expr.ty = ty;
            return true;
        }
        // `key?` answered false and `fetch` raised for the params, whose key is the String. Not where a scalar may be
        // the receiver: the helpers take a Hash. Nor beside a String-keyed Hash of the program's own, whose key a
        // Symbol misses, nor for a splatted default, which may hold none.
        if may_be_parameters(r.ty.as_ref()) && !holds_own_string_keys(r.ty.as_ref()) && args.first().is_some_and(|key| sym_name(key).is_some()) {
            let via = match (method.as_str(), args.len()) {
                ("key?" | "has_key?", 1) => "indifferent_key?",
                ("fetch", 1) => "indifferent_fetch",
                ("fetch", 2)
                    if !matches!(&*args[1].node, ExprNode::Splat { .. } | ExprNode::KeywordSplat { .. } | ExprNode::ForwardArgs) =>
                {
                    "indifferent_fetch_or"
                }
                _ => return false,
            };
            let params = Expr::new(span, ExprNode::Const { path: vec![Symbol::from("Params")] });
            let ty = expr.ty.clone();
            let mut with_hash = vec![r.clone()];
            with_hash.append(args);
            *expr = send(span, Some(params), via, with_hash);
            expr.ty = ty;
            return true;
        }
        return false;
    }
    if !is_parameters(r.ty.as_ref()) && !is_request_params_read(r) {
        return false;
    }
    match (method.as_str(), args.as_mut_slice()) {
        ("respond_to?", [name]) if sym_name(name).as_deref() == Some("permit") => {
            let hash = Expr::new(span, ExprNode::Const { path: vec![Symbol::from("Hash")] });
            let mut test = send(span, Some(r.clone()), "is_a?", vec![hash]);
            test.ty = Some(Ty::Bool);
            *expr = test;
            true
        }
        // A Symbol literal read, presence check, fetch, or removal on Parameters a method is handed
        // (Devise's `update_with_password(params)`, a plain class's `initialize(params)`, or a helper
        // branch narrowed by `is_a?(ActionController::Parameters)`): either key, as Rails' Parameters
        // answer, since the request's Hash holds the String and an ordinary Hash or lowered `permit`
        // may hold the Symbol, as the Hash of a `Parameters.new(a: 1)[:a]` does.
        ("[]" | "delete", [key]) if holds_either_key(r) && matches!(&*key.node, ExprNode::Lit { value: Literal::Sym { .. } }) => {
            let params = Expr::new(span, ExprNode::Const { path: vec![Symbol::from("Params")] });
            let ty = expr.ty.clone();
            let via = if method.as_str() == "delete" { "indifferent_delete" } else { "indifferent_read" };
            *expr = send(span, Some(params), via, vec![r.clone(), key.clone()]);
            expr.ty = ty;
            true
        }
        ("key?" | "has_key?", [key]) if holds_either_key(r) && matches!(&*key.node, ExprNode::Lit { value: Literal::Sym { .. } }) => {
            let params = Expr::new(span, ExprNode::Const { path: vec![Symbol::from("Params")] });
            *expr = send(span, Some(params), "indifferent_key?", vec![r.clone(), key.clone()]);
            expr.ty = Some(Ty::Bool);
            true
        }
        ("fetch", [key]) if holds_either_key(r) && matches!(&*key.node, ExprNode::Lit { value: Literal::Sym { .. } }) => {
            let params = Expr::new(span, ExprNode::Const { path: vec![Symbol::from("Params")] });
            let ty = expr.ty.clone();
            *expr = send(span, Some(params), "indifferent_fetch", vec![r.clone(), key.clone()]);
            expr.ty = ty;
            true
        }
        ("fetch", [key, default]) if holds_either_key(r) && matches!(&*key.node, ExprNode::Lit { value: Literal::Sym { .. } }) => {
            let params = Expr::new(span, ExprNode::Const { path: vec![Symbol::from("Params")] });
            let ty = expr.ty.clone();
            *expr = send(span, Some(params), "indifferent_fetch_or", vec![r.clone(), key.clone(), default.clone()]);
            expr.ty = ty;
            true
        }
        // Any other receiver of Parameters (Warden's `params_auth_hash[:remember_me]`) holds the request's String keys.
        ("[]" | "delete" | "fetch" | "key?" | "has_key?", [key, ..])
            if let ExprNode::Lit { value: Literal::Sym { value } } = &*key.node =>
        {
            let mut text = Expr::new(key.span, ExprNode::Lit { value: Literal::Str { value: value.as_str().to_string() } });
            text.ty = Some(Ty::Str);
            *key = text;
            false
        }
        // Not a literal key: the emit's coercion writes those as Rails reads them. Not a splatted list either, which
        // is the key and the default (`fetch(*%w[a b])`), not one key, nor a Symbol key on a `permit` result, which
        // the permit lowering already named as its Hash's Symbol key (`key?(*keys)`'s `Params.only_key(keys)`, #2293).
        ("[]" | "fetch" | "key?" | "has_key?", [key, ..])
            if !matches!(key.ty, Some(Ty::Str))
                && !matches!(&*key.node, ExprNode::Lit { .. } | ExprNode::Splat { .. })
                && !(matches!(key.ty, Some(Ty::Sym))
                    && matches!(&*r.node, ExprNode::Send { method: m, .. } if m.as_str() == "permit")) =>
        {
            let sym = key.clone();
            let mut text = send(span, Some(sym), "to_s", vec![]);
            text.ty = Some(Ty::Str);
            *key = text;
            false
        }
        // Not a request's `params.require(:x).permit(*names)`: the controller lowering types that one.
        ("permit", [arg]) if let ExprNode::Splat { value } = &*arg.node && matches!(&*r.node, ExprNode::Var { .. } | ExprNode::Ivar { .. }) => {
            let names = value.clone();
            let params = Expr::new(span, ExprNode::Const { path: vec![Symbol::from("Params")] });
            let ty = expr.ty.clone();
            *expr = send(span, Some(params), "permitted_names", vec![r.clone(), names]);
            expr.ty = ty;
            true
        }
        _ => false,
    }
}
