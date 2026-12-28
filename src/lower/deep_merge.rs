use crate::app::App;
use crate::det::{HashMap, HashSet};
use crate::diagnostic::Diagnostic;
use crate::dialect::{ControllerBodyItem, Model};
use crate::expr::{Expr, ExprNode, LValue, Literal};
use crate::ident::{ClassId, Symbol};
use crate::schema::ColumnType;
use crate::ty::Ty;

enum Plan {
    Helper(&'static str),
    Refuse(&'static str),
}

pub(crate) fn diagnose(app: &App) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    each_plan(app, &mut |call, plan| {
        if let Plan::Refuse(detail) = plan {
            out.push(Diagnostic::unsupported(call.span, None, "Hash#deep_merge receiver", detail));
        }
    });
    out
}

pub(crate) fn apply(app: &mut App) {
    // Keyed by address, not span: links of one call chain can share a span.
    let mut helpers: HashMap<usize, &'static str> = HashMap::default();
    each_plan(app, &mut |call, plan| {
        if let Plan::Helper(name) = plan {
            helpers.insert(address(call), name);
        }
    });
    if helpers.is_empty() {
        return;
    }
    super::for_each_hook_body(app, &mut |body| rewrite(body, &helpers));
    for view in &mut app.views {
        rewrite(&mut view.body, &helpers);
    }
}

fn address(e: &Expr) -> usize {
    std::ptr::from_ref(e) as usize
}

fn rewrite(e: &mut Expr, helpers: &HashMap<usize, &'static str>) {
    e.node.for_each_child_mut(&mut |c| rewrite(c, helpers));
    let Some(helper) = helpers.get(&address(e)) else { return };
    let ExprNode::Send { recv: Some(recv), args, .. } = &*e.node else { return };
    let mut arg = args[0].clone();
    if let ExprNode::Hash { kwargs, .. } = &mut *arg.node {
        *kwargs = false;
    }
    *e.node = ExprNode::Send {
        recv: Some(Expr::new(e.span, ExprNode::Const { path: vec![Symbol::from("ActiveSupport")] })),
        method: Symbol::from(*helper),
        args: vec![recv.clone(), arg],
        block: None,
        parenthesized: true,
    };
}

fn each_plan(app: &App, f: &mut impl FnMut(&Expr, Plan)) {
    if !mentions_deep_merge(app) {
        return;
    }
    let mut app_defines = false;
    super::for_each_method_name(app, &mut |name, _| app_defines |= is_deep_merge(name));
    if app_defines {
        return;
    }
    let json = json_columns(app);
    let answers = used_answers(app);
    let mut visit = |owner: Option<&ClassId>, body: &Expr, answer_used: bool| {
        let mut walk = Walk { app, json: &json, owner, from_json: HashSet::default(), f };
        walk.collect_from_json(body);
        walk.visit(body, false, answer_used);
    };
    super::for_each_owned_hook_body_ref(app, &mut |owner, body| visit(owner, body, answers.contains(&address(body))));
    for view in &app.views {
        visit(None, &view.body, false);
    }
}

fn is_deep_merge(name: &Symbol) -> bool {
    matches!(name.as_str(), "deep_merge" | "deep_merge!")
}

fn mentions_deep_merge(app: &App) -> bool {
    fn mentions(e: &Expr) -> bool {
        if matches!(&*e.node, ExprNode::Send { method, .. } if is_deep_merge(method)) {
            return true;
        }
        let mut found = false;
        e.node.for_each_child(&mut |c| found = found || mentions(c));
        found
    }
    let mut found = app.views.iter().any(|view| mentions(&view.body));
    super::for_each_hook_body_ref(app, &mut |body| found = found || mentions(body));
    found
}

// Not a `serialize`d column: its value keeps the keys it was assigned with until the record reloads.
fn json_columns(app: &App) -> HashMap<ClassId, HashSet<Symbol>> {
    app.models
        .iter()
        .map(|model| {
            let columns = app.schema.tables.get(&model.table.0).into_iter().flat_map(|table| &table.columns);
            let json = columns
                .filter(|c| !c.array && matches!(c.col_type, ColumnType::Json | ColumnType::Jsonb | ColumnType::Hstore))
                .filter(|c| !super::has_json::has_json_decls(&model.body).iter().any(|decl| decl.column == c.name))
                .map(|c| c.name.clone())
                .collect();
            (model.name.clone(), json)
        })
        .collect()
}

// A trailing `self.settings = …` is the method's answer too, so a caller that reads it would see the converted keys.
fn used_answers(app: &App) -> HashSet<usize> {
    let mut actions: HashSet<usize> = HashSet::default();
    for item in app.controllers.iter().flat_map(|c| &c.body) {
        if let ControllerBodyItem::Action { action, .. } = item {
            actions.insert(address(&action.body));
        }
    }
    let mut read: HashSet<Symbol> = HashSet::default();
    super::for_each_hook_body_ref(app, &mut |body| calls_read(body, !actions.contains(&address(body)), &mut read));
    for view in &app.views {
        calls_read(&view.body, true, &mut read);
    }
    let mut out = HashSet::default();
    let mut method = |name: &Symbol, body: &Expr| {
        if read.contains(name) && !name.as_str().ends_with('=') && name.as_str() != "initialize" {
            out.insert(address(body));
        }
    };
    for model in &app.models {
        model.methods().for_each(|m| method(&m.name, &m.body));
    }
    for class in app.library_classes.iter().chain(&app.rails_application) {
        class.methods().for_each(|m| method(&m.name, &m.body));
    }
    for item in app.controllers.iter().flat_map(|c| &c.body) {
        match item {
            ControllerBodyItem::Action { action, .. } => method(&action.name, &action.body),
            ControllerBodyItem::ClassMethod { method: m, .. } => method(&m.name, &m.body),
            _ => {}
        }
    }
    out
}

fn calls_read(e: &Expr, used: bool, out: &mut HashSet<Symbol>) {
    match &*e.node {
        ExprNode::Seq { exprs } => {
            let last = exprs.len().saturating_sub(1);
            exprs.iter().enumerate().for_each(|(i, x)| calls_read(x, used && i == last, out));
            return;
        }
        ExprNode::If { cond, then_branch, else_branch } => {
            calls_read(cond, true, out);
            calls_read(then_branch, used, out);
            calls_read(else_branch, used, out);
            return;
        }
        ExprNode::Send { method, args, .. } => {
            if used {
                out.insert(method.clone());
            }
            if matches!(method.as_str(), "send" | "public_send" | "__send__" | "try" | "try!" | "method") {
                match args.first().map(|a| &*a.node) {
                    Some(ExprNode::Lit { value: Literal::Sym { value } }) => drop(out.insert(value.clone())),
                    Some(ExprNode::Lit { value: Literal::Str { value } }) => drop(out.insert(Symbol::from(value.as_str()))),
                    _ => {}
                }
            }
        }
        ExprNode::MethodRef { name, .. } => drop(out.insert(name.clone())),
        _ => {}
    }
    e.node.for_each_child(&mut |c| calls_read(c, true, out));
}

struct Walk<'a, F: FnMut(&Expr, Plan)> {
    app: &'a App,
    json: &'a HashMap<ClassId, HashSet<Symbol>>,
    owner: Option<&'a ClassId>,
    from_json: HashSet<Symbol>,
    f: &'a mut F,
}

impl<F: FnMut(&Expr, Plan)> Walk<'_, F> {
    fn collect_from_json(&mut self, body: &Expr) {
        fn assignments<'e>(e: &'e Expr, out: &mut Vec<(&'e Symbol, &'e Expr)>) {
            if let ExprNode::Assign { target: LValue::Var { name, .. } | LValue::Ivar { name }, value }
            | ExprNode::OpAssign { target: LValue::Var { name, .. } | LValue::Ivar { name }, value, .. } = &*e.node
            {
                out.push((name, value));
            }
            e.node.for_each_child(&mut |c| assignments(c, out));
        }
        let mut all = Vec::new();
        assignments(body, &mut all);
        loop {
            let before = self.from_json.len();
            for (name, value) in &all {
                if self.decoded(value) {
                    self.from_json.insert((*name).clone());
                }
            }
            if self.from_json.len() == before {
                return;
            }
        }
    }

    fn visit(&mut self, e: &Expr, to_json: bool, used: bool) {
        match &*e.node {
            ExprNode::Seq { exprs } => {
                let last = exprs.len().saturating_sub(1);
                exprs.iter().enumerate().for_each(|(i, x)| self.visit(x, to_json && i == last, used && i == last));
                return;
            }
            ExprNode::If { cond, then_branch, else_branch } => {
                self.visit(cond, false, true);
                self.visit(then_branch, to_json, used);
                self.visit(else_branch, to_json, used);
                return;
            }
            ExprNode::BoolOp { left, right, .. } => {
                self.visit(left, to_json, true);
                self.visit(right, to_json, used);
                return;
            }
            ExprNode::Assign { target: LValue::Attr { recv, name }, value } => {
                self.visit(recv, false, true);
                self.visit(value, !used && self.writes_json(Some(recv), name), true);
                return;
            }
            ExprNode::Send { recv, method, args, block, .. } => {
                if let Some(recv) = recv
                    && is_deep_merge(method)
                    && let Some(plan) = self.plan(recv, method, args, block.is_some(), to_json)
                {
                    (self.f)(e, plan);
                }
                if let Some(recv) = recv {
                    self.visit(recv, false, true);
                }
                let writer = method.as_str().strip_suffix('=').map(Symbol::from);
                for arg in args {
                    match (&*arg.node, &writer) {
                        (ExprNode::Hash { entries, .. }, _) if takes_attributes(method) => {
                            for (key, value) in entries {
                                let to_json = attribute_name(key).is_some_and(|name| self.writes_json(recv.as_ref(), &name));
                                self.visit(key, false, true);
                                self.visit(value, to_json, true);
                            }
                        }
                        (_, Some(name)) if args.len() == 1 => {
                            let to_json = !used && self.writes_json(recv.as_ref(), name);
                            self.visit(arg, to_json, true);
                        }
                        _ => self.visit(arg, false, true),
                    }
                }
                if let Some(block) = block {
                    self.visit(block, false, true);
                }
                return;
            }
            _ => {}
        }
        e.node.for_each_child(&mut |c| self.visit(c, false, true));
    }

    fn plan(&self, recv: &Expr, method: &Symbol, args: &[Expr], has_block: bool, to_json: bool) -> Option<Plan> {
        if !may_be_untold_hash(recv.ty.as_ref()) {
            return None;
        }
        let refuse = |detail| recv.ty.is_some().then_some(Plan::Refuse(detail));
        if has_block {
            return refuse("only the no-block Rails deep_merge form is supported");
        }
        let [arg] = args else {
            return refuse("exactly one Hash argument is supported");
        };
        let indifferent = |ty: &Ty| crate::analyze::indifferent::value_of(ty).is_some();
        if !matches!(&arg.ty, Some(ty) if matches!(ty, Ty::Hash { .. }) || indifferent(ty)) {
            return refuse("on a receiver whose type is unknown, the argument must be statically typed as a Hash");
        }
        let in_place = method.as_str() == "deep_merge!";
        if arg.ty.as_ref().is_some_and(only_string_keys) || is_empty_hash(arg) {
            return Some(Plan::Helper(if in_place { "deep_merge!" } else { "deep_merge" }));
        }
        // Not `deep_merge`: Spinel cannot hold Symbol keys beside the column's String ones, and the write makes Strings of both.
        if to_json && !in_place {
            return Some(Plan::Helper("deep_merge_for_json"));
        }
        if self.decoded(recv) {
            return refuse(
                "the receiver is a decoded JSON value, whose keys are Strings, and the argument has other keys: the result would hold both; \
                 use String keys, or write the merge straight to the JSON column",
            );
        }
        if super::symbolize_keys::rooted_in_params(recv) || recv.ty.as_ref().is_some_and(crate::analyze::indifferent::mentions) {
            return refuse("the receiver may read its keys as Strings and Symbols alike, and the argument has Symbol keys; use String keys");
        }
        Some(Plan::Helper(if in_place { "deep_merge!" } else { "deep_merge" }))
    }

    fn decoded(&self, e: &Expr) -> bool {
        match &*e.node {
            ExprNode::Var { name, .. } | ExprNode::Ivar { name } => self.from_json.contains(name),
            ExprNode::BoolOp { left, right, .. } => self.decoded(left) || self.decoded(right),
            ExprNode::If { then_branch, else_branch, .. } => self.decoded(then_branch) || self.decoded(else_branch),
            ExprNode::Seq { exprs } => exprs.last().is_some_and(|last| self.decoded(last)),
            ExprNode::Send { recv, method, args, .. } => {
                let name = method.as_str();
                if matches!(name, "parse" | "parse!" | "load" | "decode")
                    && recv.as_ref().is_some_and(is_json_const)
                    && args.len() == 1
                {
                    return true;
                }
                let kept = matches!(
                    name,
                    "[]" | "fetch" | "dig" | "dup" | "clone" | "deep_dup" | "to_h" | "to_hash" | "presence" | "merge" | "deep_merge" | "merge!"
                        | "deep_merge!" | "slice" | "except" | "compact" | "select" | "reject"
                );
                if kept && recv.as_ref().is_some_and(|r| self.decoded(r)) {
                    return true;
                }
                let column = match (name, args.as_slice()) {
                    (_, []) => Some(method.clone()),
                    ("[]" | "read_attribute", [key]) => attribute_name(key),
                    _ => None,
                };
                column.is_some_and(|column| {
                    self.model(recv.as_ref()).is_some_and(|model| {
                        self.json[&model.name].contains(&column) && !model.methods().any(|m| m.name == column)
                    })
                })
            }
            _ => false,
        }
    }

    fn writes_json(&self, recv: Option<&Expr>, column: &Symbol) -> bool {
        self.model(recv).is_some_and(|model| {
            let writer = format!("{}=", column.as_str());
            self.json[&model.name].contains(column) && !model.methods().any(|m| m.name.as_str() == writer)
        })
    }

    fn model(&self, recv: Option<&Expr>) -> Option<&Model> {
        let class = match recv {
            None => self.owner?.clone(),
            Some(r) => match &*r.node {
                ExprNode::SelfRef => self.owner?.clone(),
                ExprNode::Const { path } => {
                    ClassId(Symbol::from(path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("::")))
                }
                _ => {
                    let ty = r.ty.as_ref()?;
                    let element = ty.collection_elem();
                    let Ty::Class { id, .. } = element.as_ref().unwrap_or(ty).peel_nilable() else { return None };
                    id.clone()
                }
            },
        };
        self.app.models.iter().find(|m| m.name == class)
    }
}

fn takes_attributes(method: &Symbol) -> bool {
    matches!(
        method.as_str(),
        "update" | "update!" | "assign_attributes" | "attributes=" | "new" | "build" | "create" | "create!"
    )
}

fn attribute_name(key: &Expr) -> Option<Symbol> {
    match &*key.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.clone()),
        ExprNode::Lit { value: Literal::Str { value } } => Some(Symbol::from(value.as_str())),
        _ => None,
    }
}

fn is_json_const(e: &Expr) -> bool {
    matches!(&*e.node, ExprNode::Const { path }
        if matches!(path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>().as_slice(), ["JSON"] | ["ActiveSupport", "JSON"]))
}

fn may_be_untold_hash(ty: Option<&Ty>) -> bool {
    match ty {
        None | Some(Ty::Untyped | Ty::Var { .. }) => true,
        Some(Ty::Union { variants }) => {
            variants.iter().any(|v| matches!(v, Ty::Hash { .. }) || may_be_untold_hash(Some(v)))
        }
        _ => false,
    }
}

fn is_empty_hash(e: &Expr) -> bool {
    matches!(&*e.node, ExprNode::Hash { entries, .. } if entries.is_empty())
}

fn only_string_keys(ty: &Ty) -> bool {
    match ty {
        Ty::Hash { key, value } => **key == Ty::Str && only_string_keys(value),
        Ty::Union { variants } => variants.iter().all(only_string_keys),
        _ => true,
    }
}
