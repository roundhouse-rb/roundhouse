//! Form builder calls in the Roda conversion's views: the HTML Rails 8.1.4 renders, or an error of the emit (#1706).
//! Read from the views' IR, not their lines, so a call inside other markup is found and a converted one is never also refused.

use crate::app::App;
use crate::dialect::{Model, ModelBodyItem};
use crate::expr::{Expr, ExprNode, Literal};
use crate::i18n::FormI18n;
use crate::lower::routes::FlatRoute;
use crate::schema::{Column, ColumnType};
use crate::span::Span;

use super::views::{FormState, ViewCx, translate_form_with};

pub(crate) struct Refused {
    pub span: Span,
    pub construct: &'static str,
    pub detail: String,
}

struct Edit {
    start: usize,
    end: usize,
    text: String,
}

#[derive(Default)]
pub(crate) struct Plan {
    edits: crate::det::HashMap<u32, Vec<Edit>>,
    pub refused: Vec<Refused>,
}

impl Plan {
    pub fn apply(&self, id: u32, src: &str) -> String {
        let mut out = src.to_string();
        let Some(edits) = self.edits.get(&id) else { return out };
        let mut edits: Vec<&Edit> = edits.iter().collect();
        edits.sort_by_key(|e| std::cmp::Reverse(e.start));
        for e in edits {
            out.replace_range(e.start..e.end, &e.text);
        }
        out
    }
}

#[derive(Clone)]
struct Builder<'a> {
    name: String,
    form: Option<Form<'a>>,
}

#[derive(Clone)]
struct Form<'a> {
    state: FormState,
    model: Option<&'a Model>,
}

type Handoffs = crate::det::HashMap<String, Vec<String>>;

/// Not `Var` alone: a partial reads the local it was handed as a bare call.
fn builder_index(e: &Expr, builders: &[Builder]) -> Option<usize> {
    let name = match &*e.node {
        ExprNode::Var { name, .. } => name,
        ExprNode::Send { recv: None, method, args, block: None, .. } if args.is_empty() => method,
        _ => return None,
    };
    builders.iter().rposition(|b| b.name == name.as_str())
}

fn form_block<'e>(e: &'e Expr, builders: &[Builder]) -> Option<(Option<&'e str>, &'e Expr)> {
    let ExprNode::Send { recv, method, block: Some(block), .. } = &*e.node else { return None };
    let helper = match recv {
        None => matches!(method.as_str(), "form_with" | "form_for" | "fields_for" | "fields"),
        Some(r) => matches!(method.as_str(), "fields_for" | "fields") && builder_index(r, builders).is_some(),
    };
    if !helper {
        return None;
    }
    let ExprNode::Lambda { params, body, .. } = &*block.node else { return None };
    Some((params.first().map(|p| p.as_str()), body))
}

fn partial_view(dir: &str, path: &str) -> String {
    match path.rsplit_once('/') {
        Some((d, base)) => format!("{d}/_{base}"),
        None => format!("{dir}/_{path}"),
    }
}

fn handoffs(e: &Expr, dir: &str, builders: &mut Vec<Builder>, out: &mut Handoffs) {
    if let Some((param, body)) = form_block(e, builders) {
        let depth = builders.len();
        builders.extend(param.map(|p| Builder { name: p.to_string(), form: None }));
        handoffs(body, dir, builders, out);
        builders.truncate(depth);
        return;
    }
    if let ExprNode::Send { recv: None, method, args, .. } = &*e.node
        && method.as_str() == "render"
        && let (Some(first), Some(last)) = (args.first(), args.last())
        && let ExprNode::Lit { value: Literal::Str { value: path } } = &*first.node
        && let ExprNode::Hash { entries, .. } = &*last.node
    {
        for (k, v) in entries {
            if let ExprNode::Lit { value: Literal::Sym { value: local } } = &*k.node
                && builder_index(v, builders).is_some()
            {
                let locals = out.entry(partial_view(dir, path)).or_default();
                if !locals.iter().any(|l| l == local.as_str()) {
                    locals.push(local.as_str().to_string());
                }
            }
        }
    }
    if let ExprNode::Lambda { params, .. } = &*e.node
        && builders.iter().any(|b| params.iter().any(|p| p.as_str() == b.name))
    {
        let mut inner: Vec<Builder> = builders.iter().filter(|b| !params.iter().any(|p| p.as_str() == b.name)).cloned().collect();
        e.node.for_each_child(&mut |c| handoffs(c, dir, &mut inner, out));
        return;
    }
    e.node.for_each_child(&mut |c| handoffs(c, dir, builders, out));
}

pub(crate) fn plan(app: &App, routes: &[FlatRoute]) -> Plan {
    // To a fixed point: a partial handed the builder can hand it on.
    let mut handed = Handoffs::default();
    let locals = |handed: &Handoffs, view: &str| -> Vec<Builder<'static>> {
        let names = handed.get(view).cloned().unwrap_or_default();
        names.into_iter().map(|name| Builder { name, form: None }).collect()
    };
    loop {
        let before: usize = handed.values().map(Vec::len).sum();
        for view in &app.views {
            let dir = view.name.as_str().rsplit_once('/').map_or("", |(d, _)| d);
            let mut builders = locals(&handed, view.name.as_str());
            handoffs(&view.body, dir, &mut builders, &mut handed);
        }
        if handed.values().map(Vec::len).sum::<usize>() == before {
            break;
        }
    }
    let mut walk = Walk { app, cx: ViewCx { app, routes }, i18n: FormI18n::of(app), plan: Plan::default() };
    for view in &app.views {
        let mut builders = locals(&handed, view.name.as_str());
        walk.visit(&view.body, &mut builders);
    }
    walk.plan
}

struct Walk<'a> {
    app: &'a App,
    cx: ViewCx<'a>,
    i18n: FormI18n,
    plan: Plan,
}

impl<'a> Walk<'a> {
    fn source(&self, span: Span) -> Option<&'a str> {
        let file = self.app.sources.get((span.file.0 as usize).checked_sub(1)?)?;
        let (_, view) = file.path.split_once("app/views/")?;
        (view.ends_with(".html.erb") && !view.starts_with("layouts/")).then_some(file.text.as_str())
    }

    fn edit(&mut self, span: Span, start: usize, end: usize, text: String) {
        self.plan.edits.entry(span.file.0).or_default().push(Edit { start, end, text });
    }

    fn refuse(&mut self, span: Span, construct: &'static str, detail: String) {
        if !span.is_synthetic() {
            self.plan.refused.push(Refused { span, construct, detail });
        }
    }

    fn visit(&mut self, e: &Expr, builders: &mut Vec<Builder<'a>>) {
        if let Some((param, body)) = form_block(e, builders) {
            let ExprNode::Send { recv, method, args, .. } = &*e.node else { return };
            let form = if recv.is_none() && method.as_str() == "form_with" { self.open_form(e) } else { None };
            if form.is_none() {
                self.refuse(
                    e.span,
                    "form helper",
                    format!("`{method}` in this shape: the converted page has a plain `<form>` for `form_with` over a record with a `class:`, on tags of its own"),
                );
            }
            for arg in args {
                self.visit(arg, builders);
            }
            let depth = builders.len();
            builders.extend(param.map(|p| Builder { name: p.to_string(), form }));
            self.visit(body, builders);
            builders.truncate(depth);
            return;
        }
        if let ExprNode::Send { recv: Some(recv), method, args, block, .. } = &*e.node
            && let Some(at) = builder_index(recv, builders)
        {
            let html = match &builders[at].form {
                None => Err("the builder is not one this view's own converted `form_with` gives".to_string()),
                Some(_) if block.is_some() => Err("a block".to_string()),
                Some(form) => self.field(form, method.as_str(), args),
            };
            let tag = self.source(e.span).and_then(|src| output_tag(src, e.span));
            match (html, tag) {
                (Ok(html), Some((start, end))) => self.edit(e.span, start, end, html),
                (html, tag) => {
                    let why = html.err().unwrap_or_else(|| "the call is not the whole of its `<%= … %>` tag".to_string());
                    self.refuse(e.span, "form builder field", format!("`form.{method}`: {why}, and the converted page has no form builder"));
                    if let (Some((start, end)), Some(src)) = (tag, self.source(e.span)) {
                        let call = one_line(&src[e.span.start as usize..e.span.end as usize]);
                        self.edit(e.span, start, end, format!("<%# ROUNDHOUSE-TODO: form builder call: {call} %>"));
                    }
                    for arg in args {
                        self.visit(arg, builders);
                    }
                }
            }
            return;
        }
        if builder_index(e, builders).is_some() {
            self.refuse(e.span, "form builder field", "the form builder itself is read, and the converted page has none".to_string());
            return;
        }
        if let ExprNode::Lambda { params, body, .. } = &*e.node
            && builders.iter().any(|b| params.iter().any(|p| p.as_str() == b.name))
        {
            let mut inner: Vec<Builder<'a>> = builders.clone();
            inner.retain(|b| !params.iter().any(|p| p.as_str() == b.name));
            self.visit(body, &mut inner);
            return;
        }
        let mut children: Vec<&Expr> = Vec::new();
        e.node.for_each_child(&mut |c| children.push(c));
        for c in children {
            self.visit(c, builders);
        }
    }

    fn open_form(&mut self, e: &Expr) -> Option<Form<'a>> {
        let src = self.source(e.span)?;
        let (at, to) = (e.span.start as usize, e.span.end as usize);
        let open = src[..at].rfind("<%=")?;
        if !src[open + 3..at].trim().is_empty() {
            return None;
        }
        let open_end = at + src.get(at..to)?.find("%>")? + 2;
        let inner = one_line(&src[at..open_end - 2]);
        let close = src[..to].rfind("<%")?;
        let close_end = to + src[to..].find("%>")? + 2;
        if close < open_end || src[close + 2..close_end - 2].trim_matches('-').trim() != "end" {
            return None;
        }
        let line = src[..open].rfind('\n').map_or(0, |n| n + 1);
        let pad: String = src[line..open].chars().take_while(|c| c.is_whitespace()).collect();
        let (lines, state) = translate_form_with(&inner, &self.cx, &pad)?;
        let model = self.app.models.iter().find(|m| self.app.model_param_key(m.name.0.as_str()) == state.name);
        self.edit(e.span, open, open_end, lines.join("\n").trim_start().to_string());
        self.edit(e.span, close, close_end, "</form>".to_string());
        Some(Form { state, model })
    }

    fn field(&self, form: &Form<'a>, method: &str, args: &[Expr]) -> Result<String, String> {
        match method {
            "label" => self.label(form, args),
            "text_field" => self.input(form, args, "text", Vec::new()),
            "email_field" => self.input(form, args, "email", Vec::new()),
            "url_field" => self.input(form, args, "url", Vec::new()),
            "telephone_field" | "phone_field" => self.input(form, args, "tel", Vec::new()),
            "search_field" => self.input(form, args, "search", Vec::new()),
            "number_field" => self.input(form, args, "number", Vec::new()),
            "range_field" => self.input(form, args, "range", Vec::new()),
            "color_field" => self.input(form, args, "color", Vec::new()),
            // Rails never writes the stored password back.
            "password_field" => self.input(form, args, "password", vec![("value".to_string(), Val::Nil)]),
            "hidden_field" => {
                let first = self.app.hidden_field_autocomplete.then(|| ("autocomplete".to_string(), text("off")));
                self.input(form, args, "hidden", first.into_iter().collect())
            }
            "text_area" | "textarea" => self.text_area(form, args),
            "check_box" | "checkbox" => self.check_box(form, args),
            "radio_button" => self.radio_button(form, args),
            "select" => self.select(form, args),
            "submit" => self.submit(form, args),
            _ => Err("it has no plain HTML form here".to_string()),
        }
    }

    fn input(&self, form: &Form<'a>, args: &[Expr], ty: &str, first: Vec<(String, Val)>) -> Result<String, String> {
        let (name, rest) = field_name(args)?;
        let mut attrs = Attrs(first);
        self.options(form, one_hash(rest)?, &mut attrs)?;
        match ty {
            "number" | "range" => attrs.expand_range()?,
            "search" if attrs.has("autosave") || attrs.has("onsearch") => return Err("`autosave:` or `onsearch:`".to_string()),
            "color" if !matches!(attrs.get("value"), Some(Val::Text(_))) => {
                let read = self.column_read(form, name)?;
                attrs.set("value", read.color_attr()?);
            }
            _ => {}
        }
        if !attrs.has("size") {
            let size = attrs.get("maxlength").cloned().unwrap_or(Val::Nil);
            attrs.set("size", size);
        }
        if !matches!(attrs.get("type"), Some(Val::Text(_))) {
            attrs.set("type", text(ty));
        }
        if !attrs.has("value") {
            let read = self.column_read(form, name)?;
            attrs.set("value", read.value_attr());
        }
        self.name_and_id(form, name, &mut attrs)?;
        let hidden = matches!(attrs.get("type"), Some(Val::Text(t)) if t == "hidden");
        let tag = format!("<input{} />", attrs.html());
        if hidden { Ok(tag) } else { self.wrap_errors(form, name, tag) }
    }

    fn text_area(&self, form: &Form<'a>, args: &[Expr]) -> Result<String, String> {
        let (name, rest) = field_name(args)?;
        let mut attrs = Attrs::default();
        self.options(form, one_hash(rest)?, &mut attrs)?;
        self.name_and_id(form, name, &mut attrs)?;
        if let Some(Val::Text(size)) = attrs.remove("size") {
            let (cols, rows) = size.split_once('x').ok_or("`size:` with no `x`")?;
            attrs.set("cols", text(cols));
            attrs.set("rows", text(rows));
        }
        let body = match attrs.remove("value") {
            Some(Val::Text(t)) => escape(&t),
            Some(Val::False) => "false".to_string(),
            Some(Val::Nil) => String::new(),
            Some(Val::Markup(_)) => return Err("a computed `value:`".to_string()),
            None => self.column_read(form, name)?.body(),
        };
        self.wrap_errors(form, name, format!("<textarea{}>\n{body}</textarea>", attrs.html()))
    }

    fn label(&self, form: &Form<'a>, args: &[Expr]) -> Result<String, String> {
        let (name, rest) = field_name(args)?;
        let (content, rest) = match rest.split_first() {
            Some((c, more)) if !matches!(&*c.node, ExprNode::Hash { .. }) => (literal_text(c).ok_or("a computed text")?, more),
            _ => (None, rest),
        };
        let mut attrs = Attrs::default();
        self.options(form, one_hash(rest)?, &mut attrs)?;
        if attrs.has("value") {
            return Err("`value:`".to_string());
        }
        attrs.remove("name");
        let blank = !matches!(attrs.get("for"), Some(Val::Text(t)) if !t.trim().is_empty());
        if !attrs.has("for") {
            attrs.set("for", text(&format!("{}_{}", form.state.name, name.trim_end_matches('?'))));
        } else if blank {
            return Err("an empty `for:`".to_string());
        }
        let content = match content.filter(|c| !c.trim().is_empty()) {
            Some(c) => c,
            None => self.i18n.label(&form.state.name, name),
        };
        self.wrap_errors(form, name, format!("<label{}>{}</label>", attrs.html(), escape(&content)))
    }

    fn check_box(&self, form: &Form<'a>, args: &[Expr]) -> Result<String, String> {
        let (name, rest) = field_name(args)?;
        let (hash, values) = match rest.split_first() {
            Some((h, more)) => (&rest[..1], if more.len() <= 2 && matches!(&*h.node, ExprNode::Hash { .. }) { more } else { return Err("its arguments".to_string()) }),
            None => (rest, rest),
        };
        let value = |at: usize, default: &str| -> Result<Option<String>, String> {
            match values.get(at) {
                None => Ok(Some(default.to_string())),
                Some(v) if matches!(&*v.node, ExprNode::Lit { value: Literal::Bool { value: false } }) => Err("a `false` value".to_string()),
                Some(v) => literal_text(v).ok_or_else(|| "a computed value".to_string()),
            }
        };
        let (on, off) = (value(0, "1")?.ok_or("a nil value")?, value(1, "0")?);
        let on_is_text = values.first().is_none_or(|v| matches!(&*v.node, ExprNode::Lit { value: Literal::Str { .. } }));
        let mut attrs = Attrs::default();
        self.options(form, one_hash(hash)?, &mut attrs)?;
        if attrs.has("multiple") {
            return Err("`multiple:`".to_string());
        }
        let with_hidden = match attrs.remove("include_hidden") {
            None => true,
            Some(Val::Text(_)) => true,
            Some(_) => false,
        };
        attrs.set("type", text("checkbox"));
        attrs.set("value", text(&on));
        match attrs.remove("checked") {
            Some(Val::Text(t)) if t == "true" || t == "checked" => attrs.set("checked", text("checked")),
            Some(Val::Markup(_)) => return Err("a computed `checked:`".to_string()),
            Some(_) => {}
            None => {
                let read = self.column_read(form, name)?;
                let is = match &read.column.col_type {
                    ColumnType::Boolean => Some("true".to_string()),
                    ColumnType::String { .. } | ColumnType::Text if on_is_text => Some(ruby_string(&on)),
                    ColumnType::String { .. } | ColumnType::Text => None,
                    _ if read.is_integer() => Some(ruby_to_i(&on).to_string()),
                    _ => return Err(format!("whether `{name}` is checked")),
                };
                if let Some(is) = is {
                    attrs.set("checked", Val::Markup(read.when(|value| format!("{value} == {is}"), " checked=\"checked\"")));
                }
            }
        }
        self.name_and_id(form, name, &mut attrs)?;
        let mut hidden = Attrs::default();
        for key in ["name", "disabled", "form"] {
            if let Some(v) = attrs.get(key) {
                hidden.set(key, v.clone());
            }
        }
        let hidden = match off.filter(|_| with_hidden) {
            Some(off) => {
                hidden.set("type", text("hidden"));
                hidden.set("value", text(&off));
                if self.app.hidden_field_autocomplete {
                    hidden.set("autocomplete", text("off"));
                }
                format!("<input{} />", hidden.html())
            }
            None => String::new(),
        };
        Ok(hidden + &self.wrap_errors(form, name, format!("<input{} />", attrs.html()))?)
    }

    fn radio_button(&self, form: &Form<'a>, args: &[Expr]) -> Result<String, String> {
        let (name, rest) = field_name(args)?;
        let (value, rest) = rest.split_first().ok_or("no value")?;
        let value = literal_text(value).ok_or("a computed value")?.ok_or("a nil value")?;
        let mut attrs = Attrs::default();
        self.options(form, one_hash(rest)?, &mut attrs)?;
        attrs.set("type", text("radio"));
        attrs.set("value", text(&value));
        match attrs.remove("checked") {
            Some(Val::Text(t)) if t == "true" || t == "checked" => attrs.set("checked", text("checked")),
            Some(Val::Markup(_)) => return Err("a computed `checked:`".to_string()),
            Some(_) => {}
            None => {
                let read = self.column_read(form, name)?;
                let is = ruby_string(&value);
                attrs.set("checked", Val::Markup(read.when(|read| format!("{read}.to_s == {is}"), " checked=\"checked\"")));
            }
        }
        let own_id = attrs.has("id");
        self.name_and_id(form, name, &mut attrs)?;
        if !own_id {
            let suffix: String = value
                .chars()
                .map(|c| if c.is_whitespace() || c == '.' { '_' } else { c })
                .filter(|c| c.is_alphanumeric() || matches!(c, '_' | '-'))
                .collect();
            attrs.set("id", text(&format!("{}_{}_{}", form.state.name, name, suffix.to_lowercase())));
        }
        self.wrap_errors(form, name, format!("<input{} />", attrs.html()))
    }

    fn select(&self, form: &Form<'a>, args: &[Expr]) -> Result<String, String> {
        let (name, rest) = field_name(args)?;
        let (choices, rest) = rest.split_first().ok_or("no choices")?;
        let choices = literal_choices(choices).ok_or("computed or grouped choices")?;
        let (options, html) = match rest {
            [] => (None, None),
            [o] => (Some(o), None),
            [o, h] => (Some(o), Some(h)),
            _ => return Err("its arguments".to_string()),
        };
        let mut attrs = Attrs::default();
        self.options(form, one_hash(html.map(std::slice::from_ref).unwrap_or_default())?, &mut attrs)?;
        let (mut blank, mut prompt) = (None, None);
        for (key, value) in hash_entries(options)? {
            let given = literal_text(value).ok_or_else(|| format!("a computed `{key}:`"))?;
            let is_true = matches!(&*value.node, ExprNode::Lit { value: Literal::Bool { value: true } });
            let is_text = matches!(&*value.node, ExprNode::Lit { value: Literal::Str { .. } });
            match key.as_str() {
                "include_blank" if is_true => blank = Some(None),
                "include_blank" if is_text => blank = Some(given),
                "prompt" if is_text => prompt = given,
                // Its text is `helpers.select.prompt`, in a locale file or not.
                "required" if !attrs.has("required") => attrs.set("required", given.map_or(Val::Nil, Val::Text)),
                _ => return Err(format!("`{key}:`")),
            }
        }
        if attrs.has("multiple") || attrs.has("size") {
            return Err("`multiple:` or `size:`".to_string());
        }
        self.name_and_id(form, name, &mut attrs)?;
        // The browser's own check of a required select needs an empty choice.
        if attrs.get("required").is_some_and(|v| v.truthy()) && prompt.is_none() && blank.is_none() {
            blank = Some(None);
        }
        let read = self.column_read(form, name)?;
        let mut out = String::new();
        if let Some(prompt) = prompt {
            let option = format!("<option value=\"\">{}</option>\n", escape(&prompt));
            out.push_str(&read.when(|value| format!("{value}.to_s.strip.empty?"), &option));
        }
        match blank {
            Some(None) => out.push_str("<option value=\"\" label=\" \"></option>\n"),
            Some(Some(t)) => out.push_str(&format!("<option value=\"\">{}</option>\n", escape(&t))),
            None => {}
        }
        let choices: Vec<String> = choices
            .iter()
            .map(|(label, value)| {
                let selected = read.when(|read| format!("{read}.to_s == {}", ruby_string(value)), " selected=\"selected\"");
                format!("<option{selected} value=\"{}\">{}</option>", escape(value), escape(label))
            })
            .collect();
        out.push_str(&choices.join("\n"));
        self.wrap_errors(form, name, format!("<select{}>{out}</select>", attrs.html()))
    }

    /// `submit_tag`, whose `data-disable-with` repeats the button's text.
    fn submit(&self, form: &Form<'a>, args: &[Expr]) -> Result<String, String> {
        if self.app.sources.iter().any(|s| s.text.contains("automatically_disable_submit_tag")) {
            return Err("`automatically_disable_submit_tag` is set".to_string());
        }
        let (given, rest) = match args.split_first() {
            Some((v, more)) if !matches!(&*v.node, ExprNode::Hash { .. }) => (literal_text(v).ok_or("a computed text")?, more),
            _ => (None, args),
        };
        let value = match (given, &form.state.value_expr) {
            (Some(t), _) => escape(&t),
            (None, None) => escape(&self.i18n.submit(&form.state.name, "create")),
            (None, Some(record)) => {
                let text = |key| ruby_string(&self.i18n.submit(&form.state.name, key));
                format!("<%= {record}.id ? {} : {} %>", text("update"), text("create"))
            }
        };
        let mut attrs = Attrs(vec![
            ("type".to_string(), text("submit")),
            ("name".to_string(), text("commit")),
            ("value".to_string(), Val::Markup(format!(" value=\"{value}\""))),
        ]);
        let options = one_hash(rest)?;
        if hash_entries(options)?.iter().any(|(k, _)| k == "value" || k.starts_with("data-disable")) {
            return Err("`value:` or `data-disable-with`".to_string());
        }
        self.options(form, options, &mut attrs)?;
        let disable = format!(" data-disable-with=\"{value}\"");
        match attrs.0.iter_mut().find(|(k, _)| k == "data") {
            Some((_, Val::Markup(data))) if !data.contains(" data-disable-with=") => data.push_str(&disable),
            Some(_) => return Err("its `data:`".to_string()),
            None => attrs.set("data", Val::Markup(disable)),
        }
        Ok(format!("<input{} />", attrs.html()))
    }

    fn name_and_id(&self, form: &Form<'a>, name: &str, attrs: &mut Attrs) -> Result<(), String> {
        let many = attrs.get("multiple").is_some_and(|v| v.truthy());
        let bare = name.trim_end_matches('?');
        if !attrs.has("name") {
            attrs.set("name", text(&format!("{}[{bare}]{}", form.state.name, if many { "[]" } else { "" })));
        }
        if !attrs.has("id") {
            attrs.set("id", text(&format!("{}_{bare}", form.state.name)));
        }
        Ok(())
    }

    /// Rails' default `field_error_proc` around a field whose record has errors on it.
    fn wrap_errors(&self, form: &Form<'a>, name: &str, tag: String) -> Result<String, String> {
        if let Some(file) = self.i18n.field_error_proc() {
            return Err(format!("{file} sets its own `field_error_proc`"));
        }
        Ok(match &form.state.value_expr {
            Some(record) => format!(
                "<% if {record}.errors.on(:{name}) %><div class=\"field_with_errors\"><% end %>{tag}<% if {record}.errors.on(:{name}) %></div><% end %>"
            ),
            None => tag,
        })
    }

    /// The column a field reads, when its text is the same through Sequel.
    fn column_read(&self, form: &Form<'a>, name: &str) -> Result<Read<'a>, String> {
        let model = form.model.ok_or_else(|| format!("no model behind `{}`", form.state.name))?;
        let table = self.app.schema.tables.get(&model.table.0).ok_or("the model has no table")?;
        let column = table.columns.iter().find(|c| c.name.as_str() == name).ok_or_else(|| format!("`{name}` is not a column of `{}`", table.name.as_str()))?;
        let same_text = matches!(
            column.col_type,
            ColumnType::String { .. }
                | ColumnType::Text
                | ColumnType::Integer
                | ColumnType::BigInt
                | ColumnType::Reference { .. }
                | ColumnType::Boolean
                | ColumnType::Float
        );
        if !same_text || column.computed_default().is_some() || column.generated.is_some() {
            return Err(format!("the text of the column `{name}`, which Sequel reads as another type"));
        }
        if model.enums.keys().any(|e| e.as_str() == name) || declares(model, name) {
            return Err(format!("`{}` declares its own `{name}` over the column", model.name.0.as_str()));
        }
        let default = match column.default.as_deref() {
            None => None,
            Some(d) => Some(match column.col_type {
                ColumnType::Boolean => match d {
                    "true" | "1" | "t" => "true".to_string(),
                    "false" | "0" | "f" => "false".to_string(),
                    _ => return Err(format!("the default of `{name}`")),
                },
                ColumnType::String { .. } | ColumnType::Text => ruby_string(d),
                ColumnType::Float => format!("{:?}", d.parse::<f64>().map_err(|_| format!("the default of `{name}`"))?),
                _ => d.parse::<i64>().map_err(|_| format!("the default of `{name}`"))?.to_string(),
            }),
        };
        // A new record holds its column's default in Rails; in Sequel it has no such value until one is assigned.
        let value = match (&form.state.value_expr, default) {
            (Some(record), None) => Some(format!("{record}.{name}")),
            (Some(record), Some(d)) => Some(format!("({record}.values.key?(:{name}) ? {record}.{name} : {d})")),
            (None, default) => default,
        };
        Ok(Read { column, value })
    }

    fn options(&self, form: &Form<'a>, hash: Option<&Expr>, attrs: &mut Attrs) -> Result<(), String> {
        for (key, value) in hash_entries(hash)? {
            let val = match key.as_str() {
                "index" | "namespace" | "object" | "skip_default_ids" | "allow_method_names_outside_object" | "direct_upload" => {
                    return Err(format!("`{key}:`"));
                }
                "data" | "aria" if matches!(&*value.node, ExprNode::Hash { .. }) => {
                    let mut out = String::new();
                    for (k, v) in hash_entries(Some(value))? {
                        let v = literal_text(v).ok_or_else(|| format!("a computed `{key}: {{ {k}: }}`"))?;
                        if let Some(v) = v {
                            out.push_str(&format!(" {key}-{}=\"{}\"", k.replace('_', "-"), escape(&v)));
                        }
                    }
                    Val::Markup(out)
                }
                "class" => match literal_text(value) {
                    Some(v) => v.map_or(Val::Nil, Val::Text),
                    None => Val::Markup(format!(" class=\"{}\"", class_tokens(form, self.source(value.span).unwrap_or_default(), value)?)),
                },
                "placeholder" if matches!(&*value.node, ExprNode::Lit { value: Literal::Bool { value: true } }) => {
                    return Err("`placeholder: true`".to_string());
                }
                "in" | "within" => match &*value.node {
                    ExprNode::Range { begin: Some(b), end: Some(e), exclusive } => match (integer(b), integer(e)) {
                        (Some(b), Some(e)) if b <= e - i64::from(*exclusive) => Val::Markup(format!("{b} {}", e - i64::from(*exclusive))),
                        _ => return Err(format!("the range of `{key}:`")),
                    },
                    _ => return Err(format!("the range of `{key}:`")),
                },
                _ if matches!(&*value.node, ExprNode::Lit { value: Literal::Bool { value: false } }) => Val::False,
                _ => literal_text(value).ok_or_else(|| format!("a computed `{key}:`"))?.map_or(Val::Nil, Val::Text),
            };
            attrs.set(&key, val);
        }
        Ok(())
    }
}

struct Read<'a> {
    column: &'a Column,
    value: Option<String>,
}

impl Read<'_> {
    fn is_integer(&self) -> bool {
        matches!(self.column.col_type, ColumnType::Integer | ColumnType::BigInt | ColumnType::Reference { .. })
    }

    fn when(&self, cond: impl Fn(&str) -> String, then: &str) -> String {
        format!("<% if {} %>{then}<% end %>", cond(self.value.as_deref().unwrap_or("nil")))
    }

    fn body(&self) -> String {
        self.value.as_ref().map_or(String::new(), |v| format!("<%= {v} %>"))
    }

    fn value_attr(&self) -> Val {
        match &self.value {
            Some(v) => Val::Markup(format!("<% unless {v}.nil? %> value=\"<%= {v} %>\"<% end %>")),
            None => Val::Nil,
        }
    }

    /// `Tags::ColorField#validate_color_string`.
    fn color_attr(&self) -> Result<Val, String> {
        if !matches!(self.column.col_type, ColumnType::String { .. } | ColumnType::Text) {
            return Err("a color from a column that is no text".to_string());
        }
        Ok(match &self.value {
            Some(v) => Val::Markup(format!(" value=\"<%= {v}.to_s.match?(/#[0-9a-fA-F]{{6}}/) ? {v}.downcase : \"#000000\" %>\"")),
            None => text("#000000"),
        })
    }
}

#[derive(Clone, Debug)]
enum Val {
    /// Given as nil: Rails leaves the attribute out, and keeps its default out too.
    Nil,
    /// Not the text "false", which is true to Ruby.
    False,
    Text(String),
    /// The whole attribute as template text, its leading space included.
    Markup(String),
}

impl Val {
    fn truthy(&self) -> bool {
        !matches!(self, Val::Nil | Val::False)
    }
}

fn text(s: &str) -> Val {
    Val::Text(s.to_string())
}

/// `ActionView::Helpers::TagHelper::BOOLEAN_ATTRIBUTES`.
const BOOLEAN: &[&str] = &[
    "allowfullscreen", "allowpaymentrequest", "async", "autofocus", "autoplay", "checked", "compact", "controls",
    "declare", "default", "defaultchecked", "defaultmuted", "defaultselected", "defer", "disabled", "enabled",
    "formnovalidate", "hidden", "indeterminate", "inert", "ismap", "itemscope", "loop", "multiple", "muted", "nohref",
    "nomodule", "noresize", "noshade", "novalidate", "nowrap", "open", "pauseonexit", "playsinline", "readonly",
    "required", "reversed", "scoped", "seamless", "selected", "sortable", "truespeed", "typemustmatch", "visible",
];

/// Rails' options hash: a key keeps the place it was first given.
#[derive(Default)]
struct Attrs(Vec<(String, Val)>);

impl Attrs {
    fn get(&self, key: &str) -> Option<&Val> {
        self.0.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    fn has(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    fn set(&mut self, key: &str, val: Val) {
        match self.0.iter_mut().find(|(k, _)| k == key) {
            Some((_, v)) => *v = val,
            None => self.0.push((key.to_string(), val)),
        }
    }

    fn remove(&mut self, key: &str) -> Option<Val> {
        let at = self.0.iter().position(|(k, _)| k == key)?;
        Some(self.0.remove(at).1)
    }

    /// `Tags::NumberField`'s `in:`/`within:`, as `min` and `max`.
    fn expand_range(&mut self) -> Result<(), String> {
        let (first, second) = (self.remove("in"), self.remove("within"));
        let Some(Val::Markup(range)) = first.or(second) else { return Ok(()) };
        let (min, max) = range.split_once(' ').ok_or("its range")?;
        self.set("min", text(min));
        self.set("max", text(max));
        Ok(())
    }

    fn html(&self) -> String {
        let mut out = String::new();
        for (key, val) in &self.0 {
            match val {
                Val::Nil => {}
                Val::Markup(m) => out.push_str(m),
                Val::Text(_) if BOOLEAN.contains(&key.as_str()) => out.push_str(&format!(" {key}=\"{key}\"")),
                Val::False if BOOLEAN.contains(&key.as_str()) => {}
                Val::False => out.push_str(&format!(" {key}=\"false\"")),
                Val::Text(t) => out.push_str(&format!(" {key}=\"{}\"", escape(t))),
            }
        }
        out
    }
}

fn output_tag(src: &str, span: Span) -> Option<(usize, usize)> {
    let (at, to) = (span.start as usize, span.end as usize);
    let open = src.get(..at)?.rfind("<%=")?;
    if !src[open + 3..at].trim_start_matches('=').trim().is_empty() {
        return None;
    }
    let rest = src.get(to..)?;
    let close = rest.find("%>")?;
    let trims = match rest[..close].trim() {
        "" => false,
        "-" => true,
        _ => return None,
    };
    let mut end = to + close + 2;
    // `-%>` takes the line's end with it.
    if trims && src[end..].starts_with('\n') {
        end += 1;
    }
    Some((open, end))
}

fn one_line(tag: &str) -> String {
    tag.lines().map(str::trim).collect::<Vec<_>>().join(" ").trim().to_string()
}

/// Whether the model says what `name` reads itself (`serialize :tags`, `def title`).
fn declares(model: &Model, name: &str) -> bool {
    model.body.iter().any(|item| match item {
        ModelBodyItem::Method { method, .. } => method.name.as_str() == name,
        ModelBodyItem::Unknown { expr, .. } => match &*expr.node {
            ExprNode::Send { recv: None, args, .. } => {
                args.iter().any(|a| matches!(&*a.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == name))
            }
            _ => false,
        },
        _ => false,
    })
}

fn field_name(args: &[Expr]) -> Result<(&str, &[Expr]), String> {
    let (first, rest) = args.split_first().ok_or("no field name")?;
    match &*first.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Ok((value.as_str(), rest)),
        ExprNode::Lit { value: Literal::Str { value } } => Ok((value.as_str(), rest)),
        _ => Err("a computed field name".to_string()),
    }
}

fn one_hash(args: &[Expr]) -> Result<Option<&Expr>, String> {
    match args {
        [] => Ok(None),
        [h] => Ok(Some(h)),
        _ => Err("its arguments".to_string()),
    }
}

fn hash_entries(hash: Option<&Expr>) -> Result<Vec<(String, &Expr)>, String> {
    let Some(hash) = hash else { return Ok(Vec::new()) };
    let ExprNode::Hash { entries, .. } = &*hash.node else { return Err("computed options".to_string()) };
    entries
        .iter()
        .map(|(k, v)| match &*k.node {
            ExprNode::Lit { value: Literal::Sym { value } } => Ok((value.as_str().to_string(), v)),
            ExprNode::Lit { value: Literal::Str { value } } => Ok((value.clone(), v)),
            _ => Err("a computed option name".to_string()),
        })
        .collect()
}

/// A literal's `to_s`: `Some(None)` for nil, `None` for anything computed.
fn literal_text(e: &Expr) -> Option<Option<String>> {
    let ExprNode::Lit { value } = &*e.node else { return None };
    Some(match value {
        Literal::Nil => None,
        Literal::Bool { value } => Some(value.to_string()),
        Literal::Int { value } => Some(value.to_string()),
        // Ruby writes the others with an exponent.
        Literal::Float { value } if *value == 0.0 || (1e-4..1e16).contains(&value.abs()) => Some(format!("{value:?}")),
        Literal::Str { value } => Some(value.clone()),
        Literal::Sym { value } => Some(value.as_str().to_string()),
        Literal::Float { .. } | Literal::Regex { .. } => return None,
    })
}

fn integer(e: &Expr) -> Option<i64> {
    match &*e.node {
        ExprNode::Lit { value: Literal::Int { value } } => Some(*value),
        _ => None,
    }
}

fn literal_choices(e: &Expr) -> Option<Vec<(String, String)>> {
    let one = |e: &Expr| literal_text(e).map(Option::unwrap_or_default);
    let choices: Vec<(String, String)> = match &*e.node {
        ExprNode::Array { elements, .. } => elements
            .iter()
            .map(|c| match &*c.node {
                ExprNode::Array { elements, .. } => match elements.as_slice() {
                    [label, value] => Some((one(label)?, one(value)?)),
                    _ => None,
                },
                _ => one(c).map(|t| (t.clone(), t)),
            })
            .collect::<Option<_>>()?,
        ExprNode::Hash { entries, .. } => entries.iter().map(|(k, v)| Some((one(k)?, one(v)?))).collect::<Option<_>>()?,
        _ => return None,
    };
    (!choices.is_empty()).then_some(choices)
}

/// Conditions other than the scaffold's own are refused: the app's code may call what the converted page does not have.
fn class_tokens(form: &Form, src: &str, e: &Expr) -> Result<String, String> {
    fn walk(form: &Form, src: &str, e: &Expr, out: &mut String) -> Result<(), String> {
        let computed = || "a computed `class:`".to_string();
        match &*e.node {
            ExprNode::Array { elements, .. } => elements.iter().try_for_each(|e| walk(form, src, e, out)),
            ExprNode::Hash { .. } => hash_entries(Some(e))?.into_iter().try_for_each(|(token, when)| {
                let token = escape(&token);
                match &*when.node {
                    ExprNode::Lit { value: Literal::Nil | Literal::Bool { value: false } } => return Ok(()),
                    ExprNode::Lit { .. } => push(out, &token),
                    _ if out.is_empty() => return Err(computed()),
                    _ => out.push_str(&format!("<% if {} %> {token}<% end %>", error_query(form, src, when).ok_or_else(computed)?)),
                }
                Ok(())
            }),
            _ => {
                if matches!(&*e.node, ExprNode::Lit { value: Literal::Bool { value: false } }) {
                    return Ok(());
                }
                if let Some(t) = literal_text(e).ok_or_else(computed)?.filter(|t| !t.trim().is_empty()) {
                    push(out, &escape(&t));
                }
                Ok(())
            }
        }
    }
    fn push(out: &mut String, token: &str) {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(token);
    }
    let mut out = String::new();
    walk(form, src, e, &mut out)?;
    Ok(out)
}

/// Read from the source, not the IR, where a lowering may have rewritten the query.
fn error_query(form: &Form, src: &str, e: &Expr) -> Option<String> {
    let record = form.state.value_expr.as_deref()?;
    let call = src.get(e.span.start as usize..e.span.end as usize)?;
    let (key, query) = call.strip_prefix(record)?.strip_prefix(".errors[:")?.split_once("].")?;
    if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return None;
    }
    match query {
        "any?" | "present?" => Some(format!("{record}.errors.on(:{key})")),
        "none?" | "empty?" | "blank?" => Some(format!("!{record}.errors.on(:{key})")),
        _ => None,
    }
}

/// `ERB::Util.html_escape`.
fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#39;")
}

/// A Ruby literal of `s` that no ERB scan reads as a tag's end.
fn ruby_string(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' | '\\' | '#' => out.extend(['\\', c]),
            '\n' => out.push_str("\\n"),
            '%' => out.push_str("\\x25"),
            _ => out.push(c),
        }
    }
    out + "\""
}

/// `String#to_i`.
fn ruby_to_i(s: &str) -> i64 {
    let s = s.trim_start();
    let (sign, digits) = match s.strip_prefix('-') {
        Some(rest) => (-1, rest),
        None => (1, s.strip_prefix('+').unwrap_or(s)),
    };
    let digits: String = digits.chars().take_while(char::is_ascii_digit).collect();
    sign * digits.parse::<i64>().unwrap_or(0)
}
