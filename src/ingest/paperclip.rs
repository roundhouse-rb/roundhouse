//! The kt-paperclip (and paperclip) gem's `has_attached_file`, reading side.
//!
//! `has_attached_file :photo, styles: …` becomes the reader the gem defines: `photo` answers a `Paperclip::Attachment`
//! (`runtime/gems/paperclip/paperclip.rb`) over the record's `photo_*` columns, and `photo?` whether a file is there.
//! The declaration's options go into a class method the reader hands on, with the class body's own locals
//! (`image_styles = { … }`, then `styles: image_styles`) written out: the method cannot see them.
//!
//! `config.paperclip_defaults =` in `config/application.rb` and the environment files becomes a boot statement.
//!
//! A declaration whose files stay on this machine gets the gem's `photo=` and callbacks too
//! (`runtime/gems/paperclip/storing.rb`). One under an option that runtime does not carry (S3, a processor of the app's
//! own) can be read and keeps an error saying what is missing: with it gone, an app whose uploads do nothing would pass
//! `check`.

use std::path::Path;

use crate::app::App;
use crate::dialect::{Model, ModelBodyItem};
use crate::diagnostic::Diagnostic;
use crate::expr::{Expr, ExprNode, LValue, Literal};
use crate::ident::Symbol;
use crate::vfs::Vfs;

use super::is_ident;

const GEMS: &[&str] = &["kt-paperclip", "paperclip"];
const PLACEHOLDER: &str = "__paperclip_declared_options";
/// In a written `photo=`, where the attachment's own validations go: the gem makes no style of a file they refuse.
const CHECKS: &str = "__paperclip_checks";

pub(crate) fn locked(app: &App) -> bool {
    app.gem_lock.as_ref().is_some_and(|lock| GEMS.iter().any(|gem| lock.has(gem)))
}

/// Whether the tree ships the runtime: an app with the gem and no attachment has no use for it.
pub(crate) fn used(app: &App) -> bool {
    app.paperclip_stores || !app.paperclip_attachments.is_empty()
}

/// Whether `attribute` is the reader written here for a `has_attached_file`, not a column or a method of the model's own.
pub(crate) fn reads(model: &Model, attribute: &Symbol) -> bool {
    let options = format!("_{}_attachment_options", attribute.as_str());
    model.body.iter().any(|item| matches!(item, ModelBodyItem::Method { method, .. } if method.name.as_str() == options && method.receiver == crate::dialect::MethodReceiver::Class))
}

/// A declaration's item, and those written in its place.
pub type Replaced = (ModelBodyItem, Vec<ModelBodyItem>);

/// The model with each declaration back where its methods were written, every other item as the later passes left it.
pub(crate) fn as_declared(app: &App, model: &Model) -> Option<Model> {
    let (_, replaced) = app.paperclip_sources.iter().find(|(name, _)| *name == model.name)?;
    let mut model = model.clone();
    for (declaration, written) in replaced {
        // Not `==`: analysis has typed the model's own copies since.
        let same = |item: &ModelBodyItem| {
            written.iter().any(|one| match (one, item) {
                (ModelBodyItem::Method { method: a, .. }, ModelBodyItem::Method { method: b, .. }) => a.name == b.name && a.receiver == b.receiver,
                _ => std::mem::discriminant(one) == std::mem::discriminant(item) && one.span() == item.span(),
            })
        };
        let at = model.body.iter().position(same).unwrap_or(model.body.len());
        model.body.retain(|item| !same(item));
        model.body.insert(at.min(model.body.len()), declaration.clone());
    }
    Some(model)
}

/// Where each attachment read here is declared.
pub(crate) fn attachments(app: &App) -> Vec<crate::span::Span> {
    app.paperclip_sources
        .iter()
        .flat_map(|(_, replaced)| replaced)
        .filter_map(|(declaration, _)| match declaration {
            ModelBodyItem::Unknown { expr, .. } => match &*expr.node {
                ExprNode::Send { method, .. } if method.as_str() == "has_attached_file" => Some(expr.span),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

pub(crate) fn expand<V: Vfs + ?Sized>(app: &mut App, vfs: &V, dir: &Path) {
    if !locked(app) {
        return;
    }
    let mut defaults = Vec::new();
    let mut unread = Vec::new();
    for (path, environment) in config_files(vfs, dir) {
        let Ok(text) = vfs.read_to_string(&path) else { continue };
        let set = match defaults_in(&text) {
            Ok(Some(set)) => set,
            Ok(None) => continue,
            Err(why) => {
                unread.push(Diagnostic::unsupported(
                    crate::span::Span::synthetic(),
                    None,
                    "config.paperclip_defaults",
                    format!("the one in {} {why}", path.strip_prefix(dir).unwrap_or(&path).display()),
                ));
                continue;
            }
        };
        // Each environment file runs only in its own, after `application.rb`, whose value it replaces.
        let source = match &environment {
            Some(name) => format!("if Rails.env.to_s == {name:?}\n{set}\nend"),
            None => set,
        };
        let result = super::prism::parse_silent(source.as_bytes());
        let root = result.node();
        let Some(program) = root.as_program_node() else { continue };
        defaults.extend(program.statements().body().iter().filter_map(|stmt| super::ingest_expr(&stmt, "<paperclip_defaults>").ok()));
    }
    let mut unstored = Vec::new();
    for expr in &defaults {
        options_beyond_storing(expr, &mut unstored);
    }
    let schema = app.schema.clone();
    let mut declared = Declared::default();
    for model in &mut app.models {
        let mut replaced = Vec::new();
        expand_model(model, &schema, &unstored, &mut declared, &mut replaced);
        if !replaced.is_empty() {
            app.paperclip_sources.push((model.name.clone(), replaced));
        }
    }
    if !declared.stores && declared.unstored.is_empty() {
        return;
    }
    app.paperclip_stores = declared.stores;
    app.paperclip_attachments = declared.unstored;
    app.paperclip_attachments.extend(unread);
    // Ahead of the initializers, which may read an attachment.
    app.boot_program.splice(0..0, defaults);
}

#[derive(Default)]
struct Declared {
    /// Some attachment's files are written here, so the storing half ships.
    stores: bool,
    /// What each other declaration does not do, as its error.
    unstored: Vec<Diagnostic>,
}

/// Each option of one style's own Hash that the storing half does not carry, in a lambda that answers the styles too.
fn style_options_beyond_storing(styles: &Expr, out: &mut Vec<String>) {
    if let ExprNode::Const { path } = &*styles.node {
        out.push(format!("styles held in `{}`", path.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("::")));
        return;
    }
    let ExprNode::Hash { entries, .. } = &*styles.node else {
        return styles.node.for_each_child(&mut |child| style_options_beyond_storing(child, out));
    };
    for (_, style) in entries {
        if matches!(&*style.node, ExprNode::Const { .. }) {
            style_options_beyond_storing(style, out);
        }
        let ExprNode::Hash { entries: options, .. } = &*style.node else { continue };
        for (key, _) in options {
            match &*key.node {
                ExprNode::Lit { value: Literal::Sym { value } } if matches!(value.as_str(), "geometry" | "format") => {}
                ExprNode::Lit { value: Literal::Sym { value } } => out.push(format!("a style's `{}:`", value.as_str())),
                _ => out.push("a style's option whose name is not written out".to_string()),
            }
        }
    }
}

/// Each option in a Hash of them that the storing half does not carry: another storage, a processor or a command line
/// of the app's own.
fn options_beyond_storing(expr: &Expr, out: &mut Vec<String>) {
    const CARRIED: &[&str] = &[
        "styles", "path", "url", "default_url", "default_style", "hash_secret", "hash_data", "hash_digest", "use_timestamp", "escape_url",
        "preserve_files", "keep_old_files", "validate_media_type",
    ];
    if let ExprNode::Hash { entries, .. } = &*expr.node {
        for (key, value) in entries {
            let ExprNode::Lit { value: Literal::Sym { value: name } } = &*key.node else {
                out.push("an option whose name is not written out".to_string());
                continue;
            };
            let here = name.as_str() == "storage"
                && matches!(&*value.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "filesystem");
            if !here && !CARRIED.contains(&name.as_str()) {
                out.push(format!("`{}:`", name.as_str()));
            }
            if name.as_str() == "styles" {
                style_options_beyond_storing(value, out);
            }
        }
        return;
    }
    expr.node.for_each_child(&mut |child| options_beyond_storing(child, out));
}

/// A Hash written here, or such ones merged: anything else may hold an option no check sees.
fn written_out(options: &Expr) -> bool {
    match &*options.node {
        ExprNode::Hash { .. } => true,
        ExprNode::Send { recv: Some(recv), method, args, block: None, .. } => {
            matches!(method.as_str(), "merge" | "deep_merge" | "reverse_merge") && written_out(recv) && args.iter().all(written_out)
        }
        _ => false,
    }
}

/// The value of one literal option.
fn given<'a>(options: &'a Expr, name: &str) -> Option<&'a Expr> {
    let ExprNode::Hash { entries, .. } = &*options.node else { return None };
    entries.iter().find_map(|(key, value)| match &*key.node {
        ExprNode::Lit { value: Literal::Sym { value: key } } if key.as_str() == name => Some(value),
        _ => None,
    })
}

/// `options` with each constant the model's own body assigns replaced by its value, for the checks alone: the method that
/// holds the options reads the constant itself.
fn with_constants_written_out(mut options: Expr, model: &Model) -> Expr {
    // One assigned twice has no one value to check.
    fn assigned<'a>(model: &'a Model, path: &[Symbol]) -> Vec<&'a Expr> {
        let mut values = Vec::new();
        for item in &model.body {
            if let ModelBodyItem::Unknown { expr, .. } = item
                && let ExprNode::Assign { target: LValue::Const { path: to }, value } = &*expr.node
                && to.as_slice() == path
            {
                values.push(value);
            }
        }
        values
    }
    fn replace(expr: &mut Expr, model: &Model, depth: usize) {
        if depth < 8
            && let ExprNode::Const { path } = &*expr.node
            && let [value] = assigned(model, path)[..]
        {
            *expr = value.clone();
            return replace(expr, model, depth + 1);
        }
        if let ExprNode::Send { recv: Some(recv), method, args, block: None, .. } = &*expr.node
            && method.as_str() == "freeze"
            && args.is_empty()
        {
            *expr = recv.clone();
            return replace(expr, model, depth);
        }
        expr.node.for_each_child_mut(&mut |child| replace(child, model, depth));
    }
    replace(&mut options, model, 0);
    options
}

fn expand_model(model: &mut Model, schema: &crate::schema::Schema, unstored: &[String], declared: &mut Declared, replaced: &mut Vec<Replaced>) {
    let calls: Vec<(usize, String, Option<Expr>, crate::span::Span)> = model
        .body
        .iter()
        .enumerate()
        .filter_map(|(at, item)| {
            let ModelBodyItem::Unknown { expr, .. } = item else { return None };
            let ExprNode::Send { recv: None, method, args, block: None, .. } = &*expr.node else { return None };
            if method.as_str() != "has_attached_file" || args.len() > 2 {
                return None;
            }
            let ExprNode::Lit { value: Literal::Sym { value: name } } = &*args.first()?.node else { return None };
            is_ident(name.as_str()).then(|| (at, name.as_str().to_string(), args.get(1).cloned(), expr.span))
        })
        .collect();
    let mut additions: Vec<(usize, Vec<ModelBodyItem>)> = Vec::new();
    for (at, name, options, span) in calls {
        let options = match options {
            Some(options) => match with_locals_written_out(options, model, at) {
                Some(options) => options,
                // A local the options read is not one plain assignment: the declaration keeps its error as it is.
                None => continue,
            },
            None => Expr::new(span, ExprNode::Hash { entries: Vec::new(), kwargs: false }),
        };
        let mut beyond = Vec::new();
        let seen = with_constants_written_out(options.clone(), model);
        if !written_out(&seen) {
            beyond.push("options not written out in it".to_string());
        }
        options_beyond_storing(&seen, &mut beyond);
        // A default the declaration gives again is not in force.
        beyond.extend(unstored.iter().filter(|name| given(&seen, name.trim_matches('`').trim_end_matches(':')).is_none()).cloned());
        if given(&seen, "storage").is_some_and(|value| matches!(&*value.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "filesystem")) {
            beyond.retain(|name| !name.starts_with("`s3_") && name != "`bucket:`");
        }
        let beyond = beyond.into_iter().next();
        // The gem's callbacks, where the declaration stands: the files go with the save, and with the commit of a destroy.
        let hooks = format!(
            "  validate :_validate_{name}_file\n  after_save :_save_{name}_file\n  before_destroy :_let_{name}_file_go\n  after_commit :_delete_{name}_file, on: :destroy\n\n",
        );
        let writes = format!(
            "  def {name}=(upload)\n    self.{name}.stage(upload)\n    {CHECKS}\n    self.{name}.process if errors.empty?\n  end\n\n  def _validate_{name}_file\n    {name}.failures.each {{ |failure| errors.add(:{name}, failure) }}\n  end\n\n  def _save_{name}_file\n    {name}.save\n  end\n\n  def _let_{name}_file_go\n    {name}.queue_deletes\n  end\n\n  def _delete_{name}_file\n    {name}.flush_deletes\n  end\n\n",
        );
        let (hooks, writes) = if beyond.is_none() { (hooks, writes) } else { (String::new(), String::new()) };
        let source = format!(
            "class {class} < ActiveRecord::Base\n{hooks}{writes}  def self._{name}_attachment_options\n    @_{name}_attachment_options ||= {PLACEHOLDER}\n  end\n\n  def {name}\n    @_{name}_attachment ||= Paperclip::Attachment.new({name:?}, self, self.class._{name}_attachment_options)\n  end\n\n  def {name}?\n    {name}.file?\n  end\nend\n",
            class = model.name.0.as_str(),
        );
        let (parsed, diagnostics) = super::prism::scope(|| super::model::ingest_model(source.as_bytes(), "<paperclip>", schema, &Default::default()));
        let Ok(Some(synthesized)) = parsed else { continue };
        if !diagnostics.is_empty() {
            continue;
        }
        let own = |method: &crate::dialect::MethodDef| {
            model.body.iter().any(|item| matches!(item, ModelBodyItem::Method { method: m, .. } if m.name == method.name && m.receiver == method.receiver))
        };
        let mut items = Vec::new();
        for mut item in synthesized.body {
            let ModelBodyItem::Method { method, .. } = &mut item else {
                items.push(item);
                continue;
            };
            // The gem defines its readers in a module of their own, so the class's method is in front.
            if own(method) {
                continue;
            }
            fill(&mut method.body, PLACEHOLDER, &options);
            items.push(item);
        }
        additions.push((at, items));
        match beyond {
            None => declared.stores = true,
            Some(option) => declared.unstored.push(Diagnostic::unsupported(
                span,
                None,
                "has_attached_file",
                format!("`{}#{name}` can be read (its URL, path and columns); storing its file under {option} is not modeled", model.name.0.as_str()),
            )),
        }
    }
    for (at, items) in additions.into_iter().rev() {
        replaced.push((model.body.splice(at..=at, items.clone()).next().expect("the declaration's item"), items));
    }
    expand_validators(model, schema, replaced);
}

/// `validates_attachment_content_type`, `_size` and `_presence`, `validates_attachment` and
/// `do_not_validate_attachment_file_type`, each for the attachments whose reader is written here. A declaration whole in
/// the forms below becomes a `validate` where it stood; any other keeps its error.
fn expand_validators(model: &mut Model, schema: &crate::schema::Schema, replaced: &mut Vec<Replaced>) {
    let mut additions: Vec<(usize, Vec<ModelBodyItem>)> = Vec::new();
    let mut checks: Vec<(Symbol, Symbol)> = Vec::new();
    let mut count = 0;
    for (at, item) in model.body.iter().enumerate() {
        let ModelBodyItem::Unknown { expr, .. } = item else { continue };
        let ExprNode::Send { recv: None, method, args, block: None, .. } = &*expr.node else { continue };
        let kinds: Option<Vec<(Kind, Vec<(Symbol, Expr)>)>> = match method.as_str() {
            "do_not_validate_attachment_file_type" => Some(Vec::new()),
            "validates_attachment_content_type" => options_of(args).map(|o| vec![(Kind::ContentType, o)]),
            "validates_attachment_size" => options_of(args).map(|o| vec![(Kind::Size, o)]),
            "validates_attachment_presence" => options_of(args).map(|o| vec![(Kind::Presence, o)]),
            "validates_attachment" => options_of(args).and_then(combined),
            _ => continue,
        };
        let names: Option<Vec<Symbol>> = args
            .iter()
            .filter(|a| !matches!(&*a.node, ExprNode::Hash { .. }))
            .map(|a| match &*a.node {
                ExprNode::Lit { value: Literal::Sym { value } } if reads(model, value) => Some(value.clone()),
                _ => None,
            })
            .collect();
        let (Some(kinds), Some(names)) = (kinds, names) else { continue };
        let mut items = Vec::new();
        let mut whole = true;
        for (kind, options) in &kinds {
            for name in &names {
                count += 1;
                match validator(model, name.as_str(), kind, options, at, count, schema) {
                    Some(made) => {
                        checks.extend(made.iter().filter_map(|item| match item {
                            ModelBodyItem::Method { method, .. } => Some((name.clone(), method.name.clone())),
                            _ => None,
                        }));
                        items.extend(made);
                    }
                    None => whole = false,
                }
            }
        }
        if whole {
            additions.push((at, items));
        }
    }
    for (at, items) in additions.into_iter().rev() {
        replaced.push((model.body.splice(at..=at, items.clone()).next().expect("the declaration's item"), items));
    }
    for item in model.body.iter_mut().chain(replaced.iter_mut().flat_map(|(_, written)| written)) {
        let ModelBodyItem::Method { method, .. } = item else { continue };
        let Some(name) = method.name.as_str().strip_suffix('=').map(Symbol::from) else { continue };
        let calls = checks
            .iter()
            .filter(|(of, _)| *of == name)
            .map(|(_, check)| Expr::new(method.body.span, ExprNode::Send { recv: None, method: check.clone(), args: vec![], block: None, parenthesized: false }))
            .collect();
        let run = Expr::new(method.body.span, ExprNode::Seq { exprs: calls });
        fill(&mut method.body, CHECKS, &run);
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    ContentType,
    Presence,
    Size,
}

/// The one trailing options Hash with literal names, or none at all.
fn options_of(args: &[Expr]) -> Option<Vec<(Symbol, Expr)>> {
    match args.last().map(|a| &*a.node) {
        Some(ExprNode::Hash { entries, .. }) => entries
            .iter()
            .map(|(key, value)| match &*key.node {
                ExprNode::Lit { value: Literal::Sym { value: name } } => Some((name.clone(), value.clone())),
                _ => None,
            })
            .collect(),
        _ => Some(Vec::new()),
    }
}

/// `validates_attachment :photo, presence: true, content_type: {…}, size: {…}, if: …`, in the order the gem runs them.
fn combined(options: Vec<(Symbol, Expr)>) -> Option<Vec<(Kind, Vec<(Symbol, Expr)>)>> {
    let conditions: Vec<_> = options.iter().filter(|(k, _)| matches!(k.as_str(), "if" | "unless")).cloned().collect();
    let mut out = Vec::new();
    for (name, kind) in [("content_type", Kind::ContentType), ("presence", Kind::Presence), ("size", Kind::Size)] {
        let Some((_, value)) = options.iter().find(|(k, _)| k.as_str() == name) else { continue };
        let mut own = match &*value.node {
            ExprNode::Lit { value: Literal::Bool { value: true } } => Vec::new(),
            ExprNode::Hash { .. } => options_of(std::slice::from_ref(value))?,
            _ => return None,
        };
        // The outer condition takes the place of the validator's own, as the gem merges them.
        own.retain(|(k, _)| !conditions.iter().any(|(outer, _)| outer == k));
        own.extend(conditions.iter().cloned());
        out.push((kind, own));
    }
    options.iter().all(|(k, _)| matches!(k.as_str(), "content_type" | "presence" | "size" | "if" | "unless")).then_some(out)
}

/// One `validate` and its method, as Ruby, with each option's expression put in after.
fn validator(model: &Model, name: &str, kind: &Kind, options: &[(Symbol, Expr)], at: usize, count: usize, schema: &crate::schema::Schema) -> Option<Vec<ModelBodyItem>> {
    let mut given: Vec<(String, Expr)> = Vec::new();
    let mut guards = String::new();
    let mut message = None;
    let mut checks: Vec<(&str, String)> = Vec::new();
    for (key, value) in options {
        let slot = format!("__paperclip_{}_{count}", key.as_str());
        let value = with_locals_written_out(value.clone(), model, at)?;
        match (key.as_str(), kind) {
            ("if" | "unless", _) => {
                let word = if key.as_str() == "if" { "unless" } else { "if" };
                guards.push_str(&format!("    return {word} {slot}\n"));
                given.push((slot, condition(value)?));
            }
            ("message", _) => {
                if !matches!(&*value.node, ExprNode::Lit { value: Literal::Str { .. } }) {
                    return None;
                }
                message = Some(slot.clone());
                given.push((slot, value));
            }
            ("content_type" | "not", Kind::ContentType)
            | ("less_than" | "less_than_or_equal_to" | "greater_than" | "greater_than_or_equal_to" | "in", Kind::Size) => {
                // Not a lambda: the gem calls one with the record.
                if matches!(&*value.node, ExprNode::Lambda { .. }) {
                    return None;
                }
                checks.push((key.as_str(), slot.clone()));
                given.push((slot, value));
            }
            _ => return None,
        }
    }
    // What the gem fills into a message, passed where the message asks for it.
    let text = given.iter().find_map(|(slot, v)| match &*v.node {
        ExprNode::Lit { value: Literal::Str { value } } if message.as_ref() == Some(slot) => Some(value.clone()),
        _ => None,
    });
    let filled = |pairs: &[(&str, String)]| {
        let mut out = message.as_ref().map(|m| format!(", message: {m}")).unwrap_or_default();
        for (name, value) in pairs {
            if text.as_ref().is_some_and(|t| t.contains(&format!("%{{{name}}}"))) {
                out.push_str(&format!(", {name}: {value}"));
            }
        }
        out
    };
    let method = format!("_validate_{name}_attachment_{count}");
    let body = match kind {
        Kind::Presence => format!("    errors.add(:{name}, :blank{}) if {name}.blank?\n", message.as_ref().map(|m| format!(", message: {m}")).unwrap_or_default()),
        Kind::ContentType => {
            if checks.is_empty() {
                return None;
            }
            let column = format!("{name}_content_type");
            let mut lines = format!("    value = {column}\n    return if value.nil?\n");
            // The gem asks the allowed ones first, then the refused, and each says so.
            for (key, holds) in [("content_type", "unless Paperclip.type_allowed?"), ("not", "if Paperclip.type_among?")] {
                let Some((_, slot)) = checks.iter().find(|(k, _)| *k == key) else { continue };
                let extra = filled(&[("types", format!("Paperclip.type_names([{slot}].flatten)")), ("value", "value".to_string())]);
                lines.push_str(&format!("    errors.add(:{column}, :invalid{extra}) {holds}(value, [{slot}].flatten)\n"));
            }
            lines.push_str(&format!("    errors[:{column}].each {{ |said| errors.add(:{name}, said) }}\n"));
            lines
        }
        Kind::Size => {
            if checks.is_empty() {
                return None;
            }
            let column = format!("{name}_file_size");
            let mut lines = format!("    value = {column}\n    return if value.nil?\n");
            let of = |key: &str| checks.iter().find(|(k, _)| *k == key).map(|(_, slot)| slot.as_str());
            let within = of("in");
            if within.is_some() && checks.len() > 1 {
                return None;
            }
            // Of a Range, the gem takes the end that bounds.
            let bound_of = |key: &str, slot: &str| match given.iter().any(|(s, v)| s == slot && matches!(&*v.node, ExprNode::Range { .. })) {
                true if key.starts_with("less") => format!("{slot}.max"),
                true => format!("{slot}.min"),
                false => slot.to_string(),
            };
            let human = |bound: Option<String>| bound.map_or("\"\"".to_string(), |b| format!("Paperclip.human_size({b})"));
            let least = within.map(|s| format!("{s}.min")).or_else(|| ["greater_than_or_equal_to", "greater_than"].iter().find_map(|key| of(key).map(|slot| bound_of(key, slot))));
            let most = within.map(|s| format!("{s}.max")).or_else(|| ["less_than_or_equal_to", "less_than"].iter().find_map(|key| of(key).map(|slot| bound_of(key, slot))));
            // In the gem's order, whatever the declaration's.
            let mut bounds: Vec<(&str, &str, String)> = Vec::new();
            for (key, operator) in [("less_than", "<"), ("less_than_or_equal_to", "<="), ("greater_than", ">"), ("greater_than_or_equal_to", ">=")] {
                match (within, key) {
                    (Some(slot), "less_than_or_equal_to") => bounds.push(("in_between", operator, format!("{slot}.max"))),
                    (Some(slot), "greater_than_or_equal_to") => bounds.push(("in_between", operator, format!("{slot}.min"))),
                    _ => bounds.extend(of(key).map(|slot| (key, operator, bound_of(key, slot)))),
                }
            }
            for (kind, operator, bound) in bounds {
                let extra = match (&message, kind) {
                    (Some(_), _) => filled(&[
                        ("count", human(Some(bound.clone()))),
                        ("min", human(least.clone())),
                        ("max", human(most.clone())),
                        ("value", "value".to_string()),
                    ]),
                    // Its text is the gem's, not one of Rails'.
                    (None, "in_between") => {
                        format!(", message: \"must be in between %{{min}} and %{{max}}\", min: {}, max: {}", human(least.clone()), human(most.clone()))
                    }
                    (None, _) => format!(", count: {}", human(Some(bound.clone()))),
                };
                lines.push_str(&format!("    unless value {operator} {bound}\n      errors.add(:{name}, :{kind}{extra})\n      errors.add(:{column}, :{kind}{extra})\n    end\n"));
            }
            lines
        }
    };
    let source = format!("class {} < ActiveRecord::Base\n  validate :{method}\n\n  def {method}\n{guards}{body}  end\nend\n", model.name.0.as_str());
    let (parsed, diagnostics) = super::prism::scope(|| super::model::ingest_model(source.as_bytes(), "<paperclip>", schema, &Default::default()));
    let mut synthesized = parsed.ok()??;
    if !diagnostics.is_empty() {
        return None;
    }
    for item in &mut synthesized.body {
        if let ModelBodyItem::Method { method, .. } = item {
            for (slot, value) in &given {
                fill(&mut method.body, slot, value);
            }
        }
    }
    Some(synthesized.body)
}

/// `if:`'s value as an expression of the record: a method's name, or a lambda's body with its parameter the record.
fn condition(value: Expr) -> Option<Expr> {
    let span = value.span;
    match &*value.node {
        ExprNode::Lit { value: Literal::Sym { value: name } } => {
            Some(Expr::new(span, ExprNode::Send { recv: None, method: name.clone(), args: vec![], block: None, parenthesized: false }))
        }
        ExprNode::Lambda { params, rest_param: None, extra_params, block_param: None, body, .. } if params.len() <= 1 && extra_params.is_empty() => {
            // A `return` or `next` would leave the validation's method, and a block's own name is not the record's.
            fn bars(e: &Expr, param: Option<&Symbol>) -> bool {
                let mut barred = match &*e.node {
                    ExprNode::Return { .. } | ExprNode::Next { .. } | ExprNode::Break { .. } | ExprNode::Redo | ExprNode::Retry => true,
                    ExprNode::Lambda { params, rest_param, extra_params, block_param, block_locals, .. } => param.is_some_and(|p| {
                        params.contains(p)
                            || rest_param.as_ref() == Some(p)
                            || extra_params.iter().any(|extra| extra.name == *p)
                            || block_param.as_ref() == Some(p)
                            || block_locals.contains(p)
                    }),
                    ExprNode::Assign { target: LValue::Var { name, .. }, .. } | ExprNode::OpAssign { target: LValue::Var { name, .. }, .. } => param == Some(name),
                    ExprNode::MultiAssign { targets, .. } => targets.iter().any(|t| matches!(t, LValue::Var { name, .. } if param == Some(name))),
                    _ => false,
                };
                e.node.for_each_child(&mut |child| barred |= bars(child, param));
                barred
            }
            if bars(body, params.first()) {
                return None;
            }
            let mut body = body.clone();
            if let Some(param) = params.first() {
                fn record(e: &mut Expr, name: &Symbol) {
                    if matches!(&*e.node, ExprNode::Var { name: n, .. } if n == name) {
                        *e.node = ExprNode::SelfRef;
                        return;
                    }
                    e.node.for_each_child_mut(&mut |c| record(c, name));
                }
                record(&mut body, param);
            }
            Some(body)
        }
        _ => None,
    }
}

fn fill(expr: &mut Expr, slot: &str, value: &Expr) {
    if matches!(&*expr.node, ExprNode::Send { recv: None, method, .. } if method.as_str() == slot) {
        *expr = value.clone();
        if let ExprNode::Hash { kwargs, .. } = &mut *expr.node {
            *kwargs = false;
        }
        return;
    }
    expr.node.for_each_child_mut(&mut |child| fill(child, slot, value));
}

/// `options` with every local of the class body it reads replaced by that local's one value, or `None` where a local has
/// no single plain assignment above the declaration.
fn with_locals_written_out(mut options: Expr, model: &Model, at: usize) -> Option<Expr> {
    /// How often the class body writes the local, in a condition or a block too.
    fn writes(expr: &Expr, name: &Symbol) -> usize {
        let mut count = usize::from(match &*expr.node {
            ExprNode::Assign { target: LValue::Var { name: n, .. }, .. } | ExprNode::OpAssign { target: LValue::Var { name: n, .. }, .. } => n == name,
            ExprNode::MultiAssign { targets, .. } => targets.iter().any(|t| matches!(t, LValue::Var { name: n, .. } if n == name)),
            _ => false,
        });
        expr.node.for_each_child(&mut |child| count += writes(child, name));
        count
    }
    fn assigned(model: &Model, at: usize, name: &Symbol) -> Option<Expr> {
        let body = || {
            model.body.iter().enumerate().filter_map(|(i, item)| match item {
                ModelBodyItem::Unknown { expr, .. } => Some((i, expr)),
                _ => None,
            })
        };
        if body().map(|(_, expr)| writes(expr, name)).sum::<usize>() != 1 {
            return None;
        }
        body().take_while(|(i, _)| *i < at).find_map(|(_, expr)| match &*expr.node {
            ExprNode::Assign { target: LValue::Var { name: n, .. }, value } if n == name => Some(value.clone()),
            _ => None,
        })
    }
    fn replace(expr: &mut Expr, model: &Model, at: usize, bound: &mut Vec<Symbol>, depth: usize) -> bool {
        if depth > 8 {
            return false;
        }
        if let ExprNode::Var { name, .. } = &*expr.node {
            if bound.contains(name) {
                return true;
            }
            let Some(value) = assigned(model, at, name) else { return false };
            *expr = value;
            return replace(expr, model, at, bound, depth + 1);
        }
        // A lambda's own parameters (`styles: ->(a) { … }`) are not the body's.
        let mut added = 0;
        if let ExprNode::Lambda { params, .. } = &*expr.node {
            for param in params {
                bound.push(param.clone());
                added += 1;
            }
        }
        let mut whole = true;
        expr.node.for_each_child_mut(&mut |child| whole &= replace(child, model, at, bound, depth));
        bound.truncate(bound.len() - added);
        whole
    }
    replace(&mut options, model, at, &mut Vec::new(), 0).then_some(options)
}

fn config_files<V: Vfs + ?Sized>(vfs: &V, dir: &Path) -> Vec<(std::path::PathBuf, Option<String>)> {
    let mut out = vec![(dir.join("config/application.rb"), None)];
    let environments = dir.join("config/environments");
    if vfs.is_dir(&environments)
        && let Ok(files) = super::app::read_rb_files(vfs, &environments)
    {
        out.extend(files.into_iter().map(|f| {
            let name = f.file_stem().map(|s| s.to_string_lossy().into_owned());
            (f, name)
        }));
    }
    out
}

/// What one file does to `config.paperclip_defaults`, as Ruby to run at boot: each assignment, inside the `if` and
/// `unless` it was written in, whose conditions are asked once. An error where that reads a local of the file's.
fn defaults_in(text: &str) -> Result<Option<String>, String> {
    use super::prism_api::PrismLocation;
    use ruby_prism::Node;
    struct Reader<'a> {
        src: &'a str,
        local: bool,
    }
    impl Reader<'_> {
        fn text(&mut self, node: &Node<'_>) -> String {
            fn reads_a_local(e: &Expr, bound: &[Symbol]) -> bool {
                if let ExprNode::Var { name, .. } = &*e.node {
                    return !bound.contains(name);
                }
                let mut bound = bound.to_vec();
                if let ExprNode::Lambda { params, .. } = &*e.node {
                    bound.extend(params.iter().cloned());
                }
                let mut found = false;
                e.node.for_each_child(&mut |c| found |= reads_a_local(c, &bound));
                found
            }
            self.local |= super::ingest_expr(node, "<paperclip_defaults>").is_ok_and(|e| reads_a_local(&e, &[]));
            let location = node.location();
            self.src[location.start_offset()..location.end_offset()].to_string()
        }
        fn statements(&mut self, stmts: Vec<Node<'_>>) -> Option<String> {
            let found: Vec<String> = stmts.into_iter().filter_map(|stmt| self.statement(stmt)).collect();
            (!found.is_empty()).then(|| found.join("\n"))
        }
        fn statement(&mut self, stmt: Node<'_>) -> Option<String> {
            let body = stmt
                .as_class_node()
                .and_then(|c| c.body())
                .or_else(|| stmt.as_module_node().and_then(|m| m.body()))
                .or_else(|| {
                    let call = stmt.as_call_node()?;
                    (super::util::constant_id_str(&call.name()) == "configure").then_some(())?;
                    call.block()?.as_block_node()?.body()
                });
            if let Some(body) = body {
                return self.statements(super::util::flatten_statements(body));
            }
            let (word, condition, arm, rest) = if let Some(cond) = stmt.as_if_node() {
                ("if", cond.predicate(), cond.statements(), cond.subsequent())
            } else if let Some(cond) = stmt.as_unless_node() {
                ("unless", cond.predicate(), cond.statements(), cond.else_clause().map(|e| e.as_node()))
            } else {
                let call = stmt.as_call_node()?;
                if super::util::constant_id_str(&call.name()) != "paperclip_defaults=" {
                    return None;
                }
                let config = call.receiver()?.as_call_node()?;
                (super::util::constant_id_str(&config.name()) == "config").then_some(())?;
                let value = call.arguments()?.arguments().iter().next()?;
                return Some(format!("Paperclip::Attachment.defaults = ({})", self.text(&value)));
            };
            let arm = arm.and_then(|a| self.statements(a.body().iter().collect()));
            let rest = rest.and_then(|rest| match rest.as_else_node() {
                Some(tail) => tail.statements().and_then(|s| self.statements(s.body().iter().collect())),
                None => self.statement(rest),
            });
            if arm.is_none() && rest.is_none() {
                return None;
            }
            let condition = self.text(&condition);
            let otherwise = rest.map(|r| format!("\nelse\n{r}")).unwrap_or_default();
            Some(format!("{word} ({condition})\n{}{otherwise}\nend", arm.unwrap_or_else(|| "nil".to_string())))
        }
    }
    let parsed = super::prism::parse_silent(text.as_bytes());
    let mut reader = Reader { src: text, local: false };
    let found = parsed.node().as_program_node().and_then(|program| reader.statements(program.statements().body().iter().collect()));
    if found.is_some() && reader.local {
        return Err("reads a local variable of the file, which a boot statement has not".to_string());
    }
    Ok(found)
}
