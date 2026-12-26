//! `def more?` at the top of a template, called further down. Rails compiles a template to a method, so the `def` defines
//! one on the view's class as the template runs. A view here is a function, and the method is a lambda of its own instead:
//! `rh_more_p = -> { @count >= 8 }`, called as `rh_more_p.call`. It reads and writes the template's instance variables, as
//! the method does.
//!
//! What a lambda would answer otherwise keeps the `nested def` report:
//! - a `def` called from outside the block or the branch it is written in, one that takes a block or yields, one whose
//!   default assigns a local, and a name defined twice;
//! - a call that comes before the `def`, or from the body of an earlier one: Ruby finds the method by then only at run time;
//! - a method asked for by name (`send(:more?)`, `defined?(more?)`), which a lambda has none of;
//! - a call in the body of the name of one of the template's locals, which a lambda reads and a method does not;
//! - one whose answer is written, or kept, without it being known for markup or for text: a value's mark of safety does not
//!   outlive a call on Spinel. One that answers only markup is called inside `raw`.

use crate::App;
use crate::det::{HashMap, HashSet};
use crate::dialect::{MethodDef, MethodReceiver};
use crate::expr::{BlockStyle, BoolOpKind, Expr, ExprNode, LValue, Literal};
use crate::ident::{Symbol, VarId};

pub(super) fn lower(app: &mut App) {
    if !app.views.iter().any(|view| holds_def(&view.body)) {
        return;
    }
    // Whatever the app names itself, a helper of Rails' name included, may answer either.
    let own: HashSet<Symbol> = app
        .library_classes
        .iter()
        .filter(|c| c.is_module)
        .flat_map(|c| c.methods.iter().map(|m| m.name.clone()))
        .chain(app.view_visible_controller_methods.iter().cloned())
        .chain(app.helper_method_declarers.keys().cloned())
        .chain(app.generated_helper_methods.values().flatten().cloned())
        .collect();
    for view in &mut app.views {
        // What a pattern binds on the page is no local that `assigned` lists.
        if !holds_def(&view.body) || holds_pattern(&view.body) {
            continue;
        }
        let mut locals = HashSet::default();
        assigned(&view.body, &mut locals);
        locals.extend(view.strict_locals.iter().flatten().map(|p| p.name.clone()));
        let mut lowered = view.body.clone();
        if let Some(names) = defs_as_lambdas(&mut lowered, &locals, &own)
            && calls_stand(&view.body, &names)
        {
            rewrite_calls(&mut lowered, &names);
            view.body = lowered;
        }
    }
}

pub(super) fn holds_def(e: &Expr) -> bool {
    let mut found = e.nested_def().is_some();
    e.node.for_each_child(&mut |c| found = found || holds_def(c));
    found
}

fn holds_pattern(e: &Expr) -> bool {
    let mut found = matches!(&*e.node, ExprNode::CaseMatch { .. } | ExprNode::MatchPredicate { .. } | ExprNode::MatchRequired { .. });
    e.node.for_each_child(&mut |c| found = found || holds_pattern(c));
    found
}

pub(super) fn assigned(e: &Expr, out: &mut HashSet<Symbol>) {
    match &*e.node {
        ExprNode::Assign { target, .. } | ExprNode::OpAssign { target, .. } => local(target, out),
        ExprNode::MultiAssign { targets, .. } => targets.iter().for_each(|t| local(t, out)),
        ExprNode::Lambda { params, rest_param, extra_params, block_param, .. } => {
            out.extend(params.iter().chain(rest_param).chain(block_param).cloned());
            out.extend(extra_params.iter().map(|p| p.name.clone()));
        }
        ExprNode::BeginRescue { rescues, .. } => out.extend(rescues.iter().filter_map(|r| r.binding.clone())),
        _ => {}
    }
    e.node.for_each_child(&mut |c| assigned(c, out));
}

fn local(target: &LValue, out: &mut HashSet<Symbol>) {
    if let LValue::Var { name, .. } = target {
        out.insert(name.clone());
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Answer {
    Markup,
    Text,
    Unknown,
}

/// The lambda a `def` became, and what it answers.
struct Made {
    name: Symbol,
    answer: Answer,
}

/// What a helper of Rails' answers. Only what is certain: `truncate`, `number_to_currency` and `options_for_select` mark
/// some of theirs, and a helper of a gem's is not known here.
fn rails_answer(helper: &str, args: &[Expr]) -> Answer {
    match helper {
        "raw" | "content_tag" | "link_to" | "link_to_if" | "link_to_unless" | "link_to_unless_current" | "mail_to" | "button_to" | "image_tag"
        | "safe_join" | "simple_format" | "sanitize" | "time_tag" | "label_tag" | "text_field_tag" | "hidden_field_tag" | "check_box_tag"
        | "radio_button_tag" | "select_tag" | "text_area_tag" | "submit_tag" | "button_tag" => Answer::Markup,
        "t" | "translate" => match args.first().map(|key| &*key.node) {
            Some(ExprNode::Lit { value: Literal::Str { value } }) if !value.ends_with("html") => Answer::Text,
            Some(ExprNode::Lit { value: Literal::Sym { value } }) if !value.as_str().ends_with("html") => Answer::Text,
            _ => Answer::Unknown,
        },
        "l" | "localize" | "pluralize" | "time_ago_in_words" | "distance_of_time_in_words" => Answer::Text,
        _ => Answer::Unknown,
    }
}

/// `made`: the `def`s before it. `own`: what the app defines itself.
fn answer_of(method: &MethodDef, made: &HashMap<Symbol, Made>, own: &HashSet<Symbol>) -> Answer {
    fn last(e: &Expr, out: &mut Vec<Expr>) {
        match &*e.node {
            ExprNode::Seq { exprs } => exprs.last().into_iter().for_each(|e| last(e, out)),
            ExprNode::If { then_branch, else_branch, .. } => {
                last(then_branch, out);
                last(else_branch, out);
            }
            ExprNode::Case { arms, .. } => arms.iter().for_each(|arm| last(&arm.body, out)),
            // The left of an `&&` is answered only where it is nil or false.
            ExprNode::BoolOp { op: BoolOpKind::And, right, .. } => last(right, out),
            ExprNode::BoolOp { left, right, .. } => {
                last(left, out);
                last(right, out);
            }
            // Collected by `returned`, wherever it stands.
            ExprNode::Return { .. } => {}
            _ => out.push(e.clone()),
        }
    }
    fn returned(e: &Expr, out: &mut Vec<Expr>) {
        if let ExprNode::Return { value } = &*e.node {
            last(value, out);
        }
        e.node.for_each_child(&mut |c| returned(c, out));
    }
    let of = |value: &Expr| match &*value.node {
        ExprNode::Lit { .. } | ExprNode::StringInterp { .. } | ExprNode::Array { .. } | ExprNode::Hash { .. } => Answer::Text,
        ExprNode::OpAssign { value, .. } if matches!(&*value.node, ExprNode::Lit { value: Literal::Int { .. } | Literal::Float { .. } }) => Answer::Text,
        ExprNode::Send { recv: None, method, args, .. } => match made.get(method) {
            Some(made) => made.answer,
            None if own.contains(method) => Answer::Unknown,
            None => rails_answer(method.as_str(), args),
        },
        ExprNode::Send { recv: Some(recv), method, args, .. } => match method.as_str() {
            "html_safe" if args.is_empty() => Answer::Markup,
            "==" | "!=" | "<" | "<=" | ">" | ">=" | "!" | "size" | "count" | "length" | "to_i" | "strftime" => Answer::Text,
            // Onto a list: a text takes neither.
            "<<" if matches!(args.first().map(|a| &*a.node), Some(ExprNode::Hash { .. } | ExprNode::Array { .. })) => Answer::Text,
            name if name.ends_with('?') => Answer::Text,
            _ if matches!(&*recv.node, ExprNode::Send { recv: None, method, args, .. } if method.as_str() == "tag" && args.is_empty() && !own.contains(method)) => {
                Answer::Markup
            }
            _ => Answer::Unknown,
        },
        _ => Answer::Unknown,
    };
    let mut values = Vec::new();
    last(&method.body, &mut values);
    returned(&method.body, &mut values);
    // An empty text or nil is written alike either way.
    values.retain(|value| match &*value.node {
        ExprNode::Lit { value: Literal::Nil } => false,
        ExprNode::Lit { value: Literal::Str { value } } => !value.is_empty(),
        _ => true,
    });
    let mut answers = values.iter().map(of);
    let first = answers.next().unwrap_or(Answer::Text);
    if answers.all(|answer| answer == first) { first } else { Answer::Unknown }
}

/// The template's statements with each `def` as its lambda, and what they are called; `None` where one cannot be.
fn defs_as_lambdas(body: &mut Expr, locals: &HashSet<Symbol>, own: &HashSet<Symbol>) -> Option<HashMap<Symbol, Made>> {
    // Only a statement of a list with another after it: the last is what its block answers, the method's name.
    fn defs(e: &mut Expr, followed: bool, f: &mut dyn FnMut(&mut Expr) -> bool) -> bool {
        if e.nested_def().is_some() {
            return followed && f(e);
        }
        if let ExprNode::Seq { exprs } = &mut *e.node {
            let end = exprs.len().saturating_sub(1);
            return exprs.iter_mut().enumerate().all(|(i, e)| defs(e, i < end, f));
        }
        let mut ok = true;
        e.node.for_each_child_mut(&mut |c| ok = ok && defs(c, false, f));
        ok
    }
    // A lambda's name must reach it from the page and from inside each other lambda.
    let mut taken = locals.clone();
    bound_in_defs(body, &mut taken);
    let mut names: HashMap<Symbol, Made> = HashMap::default();
    let ok = defs(body, true, &mut |statement| {
        let Some(method) = statement.nested_def().cloned() else { return false };
        let name = lambda_name(&method.name);
        if !taken.insert(name.clone()) || names.contains_key(&method.name) || !stands_alone(&method, locals) {
            return false;
        }
        let answer = answer_of(&method, &names, own);
        names.insert(method.name.clone(), Made { name: name.clone(), answer });
        let span = statement.span;
        *statement = Expr::new(span, ExprNode::Assign { target: LValue::Var { id: VarId(0), name }, value: lambda(method, span) });
        true
    });
    ok.then_some(names)
}

fn bound_in_defs(e: &Expr, out: &mut HashSet<Symbol>) {
    if let Some(method) = e.nested_def() {
        assigned(&method.body, out);
        out.extend(method.params.iter().map(|p| p.name.clone()));
    }
    e.node.for_each_child(&mut |c| bound_in_defs(c, out));
}

pub(super) fn lambda_name(method: &Symbol) -> Symbol {
    let name = method.as_str();
    Symbol::from(match name.strip_suffix('?') {
        Some(asked) => format!("rh_{asked}_p"),
        None => match name.strip_suffix('!') {
            Some(bang) => format!("rh_{bang}_bang"),
            None => format!("rh_{name}"),
        },
    })
}

pub(super) fn stands_alone(method: &MethodDef, locals: &HashSet<Symbol>) -> bool {
    fn takes_or_reads(e: &Expr, locals: &HashSet<Symbol>) -> bool {
        let here = match &*e.node {
            ExprNode::Yield { .. } | ExprNode::Super { .. } => true,
            ExprNode::Send { recv: None, method, args, .. } => {
                matches!(method.as_str(), "block_given?" | "__method__" | "__callee__") || args.is_empty() && locals.contains(method)
            }
            _ => e.nested_def().is_some(),
        };
        let mut found = here;
        e.node.for_each_child(&mut |c| found = found || takes_or_reads(c, locals));
        found
    }
    // A required parameter past an optional one or a rest is filled from the other end.
    let mut open = false;
    let ordered = method.params.iter().filter(|p| !p.keyword).all(|p| {
        let required = p.default.is_none() && !p.rest;
        open |= !required;
        !(required && open)
    });
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    // Its own too, those of its blocks included: the lambda declares them all, and one would hide a method of the name.
    let mut hidden = locals.clone();
    assigned(&method.body, &mut hidden);
    ordered
        && method.receiver == MethodReceiver::Instance
        && method.name.as_str().trim_end_matches(['?', '!']).chars().all(word)
        && method.block_param.is_none()
        && !method.has_anonymous_block
        && method.unsupported_formals.is_none()
        && !holds_pattern(&method.body)
        && !takes_or_reads(&method.body, &hidden)
        && !method.params.iter().filter_map(|p| p.default.as_ref()).any(|d| {
            // The lambda's own locals begin after its parameters.
            let mut set = HashSet::default();
            assigned(d, &mut set);
            !set.is_empty() || takes_or_reads(d, locals)
        })
}

pub(super) fn lambda(method: MethodDef, span: crate::span::Span) -> Expr {
    let mut own = HashSet::default();
    assigned(&method.body, &mut own);
    let mut params = Vec::new();
    let mut extra_params = Vec::new();
    let mut rest_param = None;
    for param in method.params {
        if param.rest && !param.keyword {
            rest_param = Some(param.name);
        } else if param.keyword || param.default.is_some() || !extra_params.is_empty() {
            extra_params.push(param);
        } else {
            params.push(param.name);
        }
    }
    let taken: HashSet<Symbol> = params.iter().chain(&rest_param).cloned().chain(extra_params.iter().map(|p| p.name.clone())).collect();
    // The method's own: an assignment in the lambda would otherwise reach a local of the template's.
    let mut block_locals: Vec<Symbol> = own.into_iter().filter(|name| !taken.contains(name)).collect();
    block_locals.sort_by(|a, b| a.as_str().cmp(b.as_str()));
    Expr::new(span, ExprNode::Lambda { params, rest_param, extra_params, block_param: None, block_locals, body: method.body, block_style: BlockStyle::Brace })
}

/// What becomes of a value: written to the page, kept where it may be written later, asked whether it is there, or none.
/// Not asked of markup: the text `raw` answers for nil is there.
#[derive(Clone, Copy, PartialEq)]
enum Use {
    Written,
    Kept,
    Tested,
    Dropped,
}

fn calls_any(e: &Expr, names: &HashMap<Symbol, Made>) -> bool {
    let mut found = matches!(&*e.node, ExprNode::Send { recv, method, .. }
        if names.contains_key(method) && recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef)));
    e.node.for_each_child(&mut |c| found = found || calls_any(c, names));
    found
}

/// Whether every call of `names` comes after its `def`, a call from a `def` counted where that one stands, takes no block,
/// and is written as what it is known to be.
fn calls_stand(body: &Expr, names: &HashMap<Symbol, Made>) -> bool {
    fn walk(e: &Expr, names: &HashMap<Symbol, Made>, defined: &mut HashSet<Symbol>, to: Use) -> bool {
        if let Some(method) = e.nested_def() {
            defined.insert(method.name.clone());
            // What the body answers is `answer_of`'s to judge.
            return method.params.iter().filter_map(|p| p.default.as_ref()).all(|d| walk(d, names, defined, Use::Kept))
                && walk(&method.body, names, defined, Use::Dropped);
        }
        match &*e.node {
            ExprNode::Seq { exprs } => {
                let end = exprs.len().saturating_sub(1);
                // A lambda is a local of the block it is written in, and none after it.
                let before = defined.clone();
                let ok = exprs.iter().enumerate().all(|(i, e)| walk(e, names, defined, if i == end { to } else { Use::Dropped }));
                *defined = before;
                return ok;
            }
            ExprNode::If { cond, then_branch, else_branch } => {
                return walk(cond, names, defined, Use::Tested) && walk(then_branch, names, defined, to) && walk(else_branch, names, defined, to);
            }
            ExprNode::BoolOp { op, left, right, .. } => {
                let asked = if *op == BoolOpKind::And || matches!(to, Use::Dropped | Use::Tested) { Use::Tested } else { Use::Kept };
                return walk(left, names, defined, asked) && walk(right, names, defined, to);
            }
            ExprNode::Return { value } => return walk(value, names, defined, to),
            // Its operand is no child of it, being only asked about.
            ExprNode::Defined { operand } if calls_any(operand, names) => return false,
            // `defined?(more)`, a name alone, is a call given the name as a local.
            ExprNode::Send { recv: None, method, args, .. }
                if method.as_str() == "defined?" && args.iter().any(|a| matches!(&*a.node, ExprNode::Var { name, .. } if names.contains_key(name))) =>
            {
                return false;
            }
            ExprNode::Send { recv, method, args, block, .. } if recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef)) => {
                if let Some(made) = names.get(method) {
                    let shown = match made.answer {
                        Answer::Text => true,
                        Answer::Markup => matches!(to, Use::Written | Use::Dropped),
                        Answer::Unknown => matches!(to, Use::Tested | Use::Dropped),
                    };
                    if block.is_some() || !defined.contains(method) || !shown {
                        return false;
                    }
                }
                if matches!(method.as_str(), "send" | "public_send" | "__send__" | "method" | "respond_to?" | "try") {
                    let named = match args.first().map(|a| &*a.node) {
                        Some(ExprNode::Lit { value: Literal::Sym { value } }) => names.contains_key(value),
                        Some(ExprNode::Lit { value: Literal::Str { value } }) => names.contains_key(&Symbol::from(value.as_str())),
                        _ => true,
                    };
                    if named {
                        return false;
                    }
                }
            }
            // `_buf = _buf + (…)`.
            ExprNode::Assign { target: LValue::Var { name, .. }, value } => {
                if let ExprNode::Send { recv: Some(r), method, args, block: None, .. } = &*value.node
                    && method.as_str() == "+"
                    && matches!(&*r.node, ExprNode::Var { name: read, .. } if read == name)
                {
                    return args.iter().all(|written| walk(written, names, defined, Use::Written));
                }
            }
            // `&method(:more?)`.
            ExprNode::MethodRef { name, .. } if names.contains_key(name) => return false,
            // `(…).to_s`, as ERB writes a value.
            ExprNode::Send { recv: Some(recv), method, args, block: None, .. } if to == Use::Written && method.as_str() == "to_s" && args.is_empty() => {
                return walk(recv, names, defined, to);
            }
            _ => {}
        }
        let to = match &*e.node {
            // A text of its own, whatever goes in it.
            ExprNode::StringInterp { .. } => if to == Use::Written { to } else { Use::Dropped },
            // An argument or a receiver: what it is handed to may tell nil from the text `raw` makes of it.
            _ => Use::Kept,
        };
        let mut ok = true;
        e.node.for_each_child(&mut |c| ok = ok && walk(c, names, defined, to));
        ok
    }
    walk(body, names, &mut HashSet::default(), Use::Dropped)
}

fn rewrite_calls(e: &mut Expr, names: &HashMap<Symbol, Made>) {
    e.node.for_each_child_mut(&mut |c| rewrite_calls(c, names));
    if let ExprNode::Send { recv, method, parenthesized, .. } = &mut *e.node
        && recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef))
        && let Some(made) = names.get(method)
    {
        *recv = Some(Expr::new(e.span, ExprNode::Var { id: VarId(0), name: made.name.clone() }));
        *method = Symbol::from("call");
        *parenthesized = true;
        if made.answer == Answer::Markup {
            let call = e.clone();
            *e.node = ExprNode::Send { recv: None, method: Symbol::from("raw"), args: vec![call], block: None, parenthesized: true };
        }
    }
}
