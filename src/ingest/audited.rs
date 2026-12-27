//! `audited` and `has_associated_audits` (audited 5.8), written as the model code they stand for: the associations over the
//! gem's `audits`, and the callbacks that write a row of what changed.
//!
//! The gem's `Audited::Audit` joins the tree as a model file of the app's, or becomes the class the app derives from it
//! (`audit_class = "ShopAudit"`), so either is read as any model is ([`model_files`]). Who and where from is `runtime/gems/audited/audited.rb`.
//!
//! # Boundary
//!
//! * The gem is in `Gemfile.lock`, and the schema (`schema.rb`, `structure.sql` or the migrations) has its `audits`, whose `audited_changes` is json or jsonb: a text
//!   column holds YAML, which is not written.
//! * Options: `only:`, `except:`, `on:`, `associated_with:`, `redacted:`, `redaction_value:` and `update_with_comment_only:`,
//!   with literal values. Another is refused, as are `after_audit` and `around_audit`, a model that `encrypts`, and a setting
//!   of `Audited.config` other than `audit_class`, `ignored_attributes` and `current_user_method`.
//! * Not generated, so a call stays reported: `revision`, `revisions`, `revision_at`, `undo` and `combine_audits`.

use std::path::{Path, PathBuf};

use super::prism_api::PrismLocation;
use super::{IngestError, IngestResult, is_ident, survey};
use crate::App;
use crate::diagnostic::Diagnostic;
use crate::dialect::{Action, ControllerBodyItem, Model, ModelBodyItem, RenderTarget};
use crate::expr::{Expr, ExprNode, Literal};
use crate::ident::Symbol;
use crate::schema::ColumnType;

const GEM: &str = "audited";
const USER: &str = "__audited_user";
const GEM_CLASS: &str = "Audited::Audit";
const ROW: &str = include_str!("audited/row.rb");
const EVENTS: [&str; 4] = ["create", "update", "touch", "destroy"];

/// The gem's model, for an app that has its table and no file of that name: its body as a concern, and the class that has it.
/// That is the app's own where `audit_class` names one (`class ShopAudit < Audited::Audit`), whose superclass is then the
/// concern. Not a subclass of the gem's: the rows are its, and a subclass of a model has no scopes here.
pub(super) fn model_files<V: crate::vfs::Vfs + ?Sized>(vfs: &V, dir: &Path, lock: Option<&crate::gems::Lockfile>, has_table: impl FnOnce() -> bool) -> Vec<(PathBuf, Vec<u8>)> {
    let row = dir.join("app/models/audited/row.rb");
    let audit = dir.join("app/models/audited/audit.rb");
    if !lock.is_some_and(|lock| lock.has(GEM)) || vfs.exists(&row) || vfs.exists(&audit) || !has_table() {
        return Vec::new();
    }
    let class = survey::surveying(|| settings(vfs, dir)).unwrap_or_default().class;
    let own = if class == GEM_CLASS {
        Some((audit, format!("class {GEM_CLASS} < ActiveRecord::Base\n  include Audited::Row\nend\n")))
    } else {
        let path = dir.join(format!("app/models/{}.rb", crate::naming::underscore(&class)));
        vfs.read_to_string(&path).ok().and_then(|text| {
            let superclass = Declared::of(&text).superclass?;
            let mut text = text;
            // On the line it was, so what follows keeps its line numbers.
            text.replace_range(superclass, "ActiveRecord::Base; include Audited::Row");
            Some((path, text))
        })
    };
    let Some((path, text)) = own else { return Vec::new() };
    vec![(row, ROW.as_bytes().to_vec()), (path, text.into_bytes())]
}

/// Where a file's class names the gem's model as its superclass.
#[derive(Default)]
struct Declared {
    superclass: Option<std::ops::Range<usize>>,
}

impl Declared {
    fn of(text: &str) -> Self {
        let mut declared = Declared::default();
        ruby_prism::Visit::visit(&mut declared, &ruby_prism::parse(text.as_bytes()).node());
        declared
    }
}

impl<'pr> ruby_prism::Visit<'pr> for Declared {
    fn visit_class_node(&mut self, node: &ruby_prism::ClassNode<'pr>) {
        if let Some(superclass) = node.superclass()
            && super::util::constant_path_of(&superclass).is_some_and(|path| path == ["Audited", "Audit"])
            && !superclass.as_constant_path_node().is_some_and(|path| super::util::constant_path_has_value_parent(&path))
            && self.superclass.is_none()
        {
            self.superclass = Some(superclass.location().start_offset()..superclass.location().end_offset());
        }
        ruby_prism::visit_class_node(self, node);
    }
}

pub(super) struct Settings {
    class: String,
    ignored: Vec<String>,
    pub user_method: String,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            class: GEM_CLASS.to_string(),
            ignored: ["lock_version", "created_at", "updated_at", "created_on", "updated_on"].map(str::to_string).to_vec(),
            user_method: "current_user".to_string(),
        }
    }
}

struct Auditing {
    only: Vec<String>,
    except: Vec<String>,
    /// What no model audits: its key, and the settings' `ignored_attributes`.
    ignored: Vec<String>,
    on: Vec<String>,
    associated: Option<String>,
    redacted: Vec<String>,
    redaction: String,
    comment_alone: bool,
}

pub(crate) fn expand<V: crate::vfs::Vfs + ?Sized>(app: &mut App, vfs: &V, dir: &Path) -> IngestResult<()> {
    if !app.gem_lock.as_ref().is_some_and(|lock| lock.has(GEM)) || !app.schema.tables.contains_key(&Symbol::from("audits")) {
        return Ok(());
    }
    let settings = settings(vfs, dir)?;
    if !app.models.iter().any(|m| m.name.0.as_str() == settings.class) {
        return survey::continue_or_fail(IngestError::Unsupported {
            file: "config/initializers".into(),
            message: format!("`Audited.config`: `{}` is not a class of `app/models` written `< Audited::Audit`", settings.class),
        });
    }
    let mut json = false;
    if let Some(table) = app.schema.tables.get(&Symbol::from("audits")) {
        json = table.columns.iter().any(|c| c.name.as_str() == "audited_changes" && matches!(c.col_type, ColumnType::Json | ColumnType::Jsonb));
    }
    for at in 0..app.models.len() {
        let model = &app.models[at];
        let calls = macros(model);
        if calls.is_empty() {
            continue;
        }
        let source = match source_of(model, &calls, &settings, json, app) {
            Ok(source) => source,
            Err(why) => {
                survey::continue_or_fail(IngestError::Unsupported {
                    file: model.name.0.to_string(),
                    message: format!("`audited` on {} is not supported: {why}", model.name.0),
                })?;
                continue;
            }
        };
        let Some(expanded) = super::acts_as_votable::synthesize(&source, "<audited>", "audited", app) else { continue };
        let model = &mut app.models[at];
        let first = calls[0].0;
        // The gem's methods come from modules, so one the model writes itself is called instead.
        let added: Vec<ModelBodyItem> = expanded.body.into_iter().filter(|item| !model.body.iter().any(|own| same_method(own, item))).collect();
        for (index, ..) in calls.iter().rev() {
            model.body.remove(*index);
        }
        model.body.splice(first..first, added);
    }
    sweep(app);
    let class: Vec<Symbol> = settings.class.split("::").map(Symbol::from).collect();
    crate::lower::for_each_emit_body(app, &mut |body| name_class(body, &class));
    Ok(())
}

/// The gem's Sweeper, which it puts around every action of `ActionController::Base` and `API`: here around those of each
/// controller of the app that derives from one, outside its own filters.
fn sweep(app: &mut App) {
    for controller in &mut app.controllers {
        let Some(parent) = controller.parent.as_ref().map(|p| p.0.to_string()) else { continue };
        if !matches!(parent.trim_start_matches("::"), "ActionController::Base" | "ActionController::API") {
            continue;
        }
        let source = format!(
            "class {} < {parent}\n  around_action :__audited_request\n\n  def __audited_request\n    Audited.during(self) {{ yield }}\n  end\nend\n",
            controller.name.0.as_str()
        );
        let (parsed, diags) = super::prism::scope(|| super::ingest_controller(source.as_bytes(), "<audited>"));
        match parsed {
            Ok(Some(made)) if diags.is_empty() => {
                controller.body.splice(0..0, made.body);
            }
            Err(err) => survey::record(&err),
            _ => survey::record_synthesis_failure("<audited>", "the audited sweeper", &diags),
        }
    }
}

/// `__audited_user` on each controller that has the app's `current_user`, for `Audited.current_user` to ask when an audit is
/// written, as the gem's Sweeper does. Not asked before each action: `current_user` may read a row, or sign someone out.
pub(super) fn answer_user<V: crate::vfs::Vfs + ?Sized>(app: &mut App, vfs: &V, dir: &Path) -> IngestResult<()> {
    if !app.gem_lock.as_ref().is_some_and(|lock| lock.has(GEM)) || !app.schema.tables.contains_key(&Symbol::from("audits")) {
        return Ok(());
    }
    let settings = survey::surveying(|| settings(vfs, dir)).unwrap_or_default();
    let user_method = settings.user_method.as_str();
    // Devise defines `current_user` on every controller, for a model `User` that declares it.
    let devise = app.models.iter().any(|m| {
        let declares = |item: &ModelBodyItem| matches!(item, ModelBodyItem::Unknown { expr, .. } if matches!(&*expr.node, ExprNode::Send { recv: None, method, .. } if method.as_str() == "devise"));
        m.body.iter().any(declares) && user_method == format!("current_{}", crate::naming::snake_case(m.name.0.as_str().rsplit("::").next().unwrap_or("")))
    });
    for controller in &mut app.controllers {
        let root = controller.parent.as_ref().is_some_and(|p| matches!(p.0.as_str().trim_start_matches("::"), "ActionController::Base" | "ActionController::API"));
        let defines = |name: &str| controller.body.iter().any(|item| matches!(item, ControllerBodyItem::Action { action, .. } if action.name.as_str() == name));
        if !(defines(user_method) || (devise && root)) || defines(USER) {
            continue;
        }
        let Some(method) = crate::runtime_src::parse_methods(&format!("def {USER}\n  {user_method}\nend\n")).ok().and_then(|mut m| m.pop()) else { continue };
        let item = ControllerBodyItem::Action {
            action: Action {
                name: Symbol::from(USER),
                params: crate::ty::Row::default(),
                opt_params: Vec::new(),
                kw_params: Vec::new(),
                kwrest_param: None,
                block_param: None,
                rest_param: None,
                anonymous_formal: None,
                name_span: crate::span::Span::synthetic(),
                body: method.body,
                renders: RenderTarget::Inferred,
                effects: crate::effect::EffectSet::pure(),
            },
            leading_comments: Vec::new(),
            leading_blank_line: true,
        };
        // Public: the runtime calls it.
        let at = controller.body.iter().position(|item| matches!(item, ControllerBodyItem::PrivateMarker { .. })).unwrap_or(controller.body.len());
        controller.body.insert(at, item);
    }
    Ok(())
}

/// `Audited.audit_class`, which the initializer has named, and the gem's class, which is then that one.
fn name_class(e: &mut Expr, class: &[Symbol]) {
    e.node.for_each_child_mut(&mut |child| name_class(child, class));
    let names = |e: &Expr, want: &[&str]| matches!(&*e.node, ExprNode::Const { path } if path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).eq(want.iter().copied()));
    let asked = matches!(&*e.node, ExprNode::Send { recv: Some(recv), method, args, .. } if method.as_str() == "audit_class" && args.is_empty() && names(recv, &["Audited"]));
    if asked || names(e, &["Audited", "Audit"]) {
        *e.node = ExprNode::Const { path: class.to_vec() };
        e.decisions |= crate::expr::GENERATED_CONST_REF;
    }
}

fn same_method(a: &ModelBodyItem, b: &ModelBodyItem) -> bool {
    matches!((a, b), (ModelBodyItem::Method { method: a, .. }, ModelBodyItem::Method { method: b, .. }) if a.name == b.name && a.receiver == b.receiver)
}

fn macros(model: &Model) -> Vec<(usize, String, Vec<Expr>)> {
    let mut out = Vec::new();
    for (at, item) in model.body.iter().enumerate() {
        let ModelBodyItem::Unknown { expr, .. } = item else { continue };
        if let ExprNode::Send { recv: None, method, args, block: None, .. } = &*expr.node
            && matches!(method.as_str(), "audited" | "has_associated_audits")
        {
            out.push((at, method.to_string(), args.clone()));
        }
    }
    out
}

fn names(value: &Expr) -> Option<Vec<String>> {
    match &*value.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(vec![value.to_string()]),
        ExprNode::Lit { value: Literal::Str { value } } => Some(vec![value.clone()]),
        ExprNode::Array { elements, .. } => elements.iter().map(names).collect::<Option<Vec<_>>>().map(|all| all.concat()),
        _ => None,
    }
    .filter(|all| all.iter().all(|name| is_ident(name)))
}

fn literal(value: &Expr) -> Option<String> {
    Some(match &*value.node {
        ExprNode::Lit { value: Literal::Str { value } } => format!("{value:?}").replace('#', "\\#"),
        ExprNode::Lit { value: Literal::Int { value } } => value.to_string(),
        ExprNode::Array { elements, .. } => format!("[{}]", elements.iter().map(literal).collect::<Option<Vec<_>>>()?.join(", ")),
        _ => return None,
    })
}

fn auditing(args: &[Expr], settings: &Settings, key: &str) -> Result<Auditing, String> {
    let mut out = Auditing {
        only: Vec::new(),
        except: Vec::new(),
        ignored: Vec::new(),
        on: Vec::new(),
        associated: None,
        redacted: Vec::new(),
        redaction: "\"[REDACTED]\"".to_string(),
        comment_alone: true,
    };
    let options = match args {
        [] => &[][..],
        [only] => match &*only.node {
            ExprNode::Hash { entries, .. } => entries,
            _ => return Err("its options are not written out".into()),
        },
        _ => return Err("its options are not written out".into()),
    };
    for (key, value) in options {
        let ExprNode::Lit { value: Literal::Sym { value: key } } = &*key.node else { return Err("its options are not written out".into()) };
        let named = || names(value).ok_or_else(|| format!("`{key}:` is not names written out"));
        match key.as_str() {
            "only" => out.only = named()?,
            "except" => out.except = named()?,
            "on" => out.on = named()?,
            "redacted" => out.redacted = named()?,
            "associated_with" => out.associated = named()?.into_iter().next(),
            "redaction_value" => out.redaction = literal(value).ok_or("`redaction_value:` is not a literal")?,
            "update_with_comment_only" => match &*value.node {
                ExprNode::Lit { value: Literal::Bool { value } } => out.comment_alone = *value,
                _ => return Err("`update_with_comment_only:` is not true or false".into()),
            },
            other => return Err(format!("`{other}:` is not modelled")),
        }
    }
    if let Some(other) = out.on.iter().find(|on| !EVENTS.contains(&on.as_str())) {
        return Err(format!("`on: :{other}` is no event of the gem's"));
    }
    if out.on.is_empty() {
        out.on = EVENTS.map(str::to_string).to_vec();
    }
    // `only:` alone counts where both are given.
    out.ignored = [key, "type"].map(str::to_string).into_iter().chain(settings.ignored.iter().cloned()).collect();
    out.except = out.ignored.iter().cloned().chain(out.except).collect();
    Ok(out)
}

/// The model's own `self.primary_key =`, another opening's or an ancestor's, or else the key its table is created with.
fn key_of(model: &Model, app: &App) -> Symbol {
    let created = || app.schema.tables.get(&model.table.0)?.columns.iter().find(|c| c.primary_key).map(|c| c.name.clone());
    model.primary_key.clone().or_else(|| super::app::declared_primary_key(app, model)).or_else(created).unwrap_or_else(|| Symbol::from("id"))
}

/// The model code the macros stand for.
fn source_of(model: &Model, calls: &[(usize, String, Vec<Expr>)], settings: &Settings, json: bool, app: &App) -> Result<String, String> {
    let class = &settings.class;
    let base = model.parent.as_ref().map_or_else(|| "ApplicationRecord".to_string(), |p| p.0.to_string());
    let mut body = String::new();
    if calls.iter().any(|(_, name, _)| name == "has_associated_audits") {
        body.push_str(&format!("  has_many :associated_audits, as: :associated, class_name: \"::{class}\"\n"));
    }
    let mut audited = calls.iter().filter(|(_, name, _)| name == "audited");
    if let Some((_, _, args)) = audited.next() {
        if audited.next().is_some() {
            return Err("it is declared twice".into());
        }
        if !json {
            return Err("`audits.audited_changes` is not a json or jsonb column".into());
        }
        if let Some(hook) = ["after_audit", "around_audit"].iter().find(|hook| model.methods().any(|m| m.name.as_str() == **hook)) {
            return Err(format!("its `{hook}` is not modelled"));
        }
        let encrypts = |item: &ModelBodyItem| {
            matches!(item, ModelBodyItem::Unknown { expr, .. } if matches!(&*expr.node, ExprNode::Send { recv: None, method, .. } if method.as_str() == "encrypts"))
        };
        if model.body.iter().any(encrypts) {
            return Err("it encrypts a column, which the gem hides".into());
        }
        body.push_str(&methods_of(model, &auditing(args, settings, key_of(model, app).as_str())?, class, app)?);
    }
    let name = model.name.0.as_str();
    Ok(format!("class {name} < {base}\n  self.table_name = \"{}\"\n{body}end\n", model.table.0.as_str()))
}

fn methods_of(model: &Model, auditing: &Auditing, class: &str, app: &App) -> Result<String, String> {
    if let Some(associated) = &auditing.associated
        && !model.associations().any(|a| a.name().as_str() == associated)
        && !model.methods().any(|m| m.name.as_str() == associated)
    {
        return Err(format!("`associated_with: :{associated}` names no association or method of it"));
    }
    let (name, table) = (model.name.0.as_str(), model.table.0.as_str());
    let left_out = if auditing.only.is_empty() {
        format!("%w[{}]", auditing.except.join(" "))
    } else {
        format!("(column_names | %w[{}]) - %w[{}]", auditing.ignored.join(" "), auditing.only.join(" "))
    };
    let kept = if auditing.only.is_empty() {
        format!("!%w[{}].include?(name)", auditing.except.join(" "))
    } else {
        format!("%w[{}].include?(name)", auditing.only.join(" "))
    };
    let column = |name: &str| app.schema.tables.get(&model.table.0).is_some_and(|t| t.columns.iter().any(|c| c.name.as_str() == name));
    let (mut one, mut pair, mut redact) = (String::new(), String::new(), String::new());
    // The stored value, not its label, as the gem writes it.
    for (name, labels) in &model.enums {
        let stored = labels
            .iter()
            .map(|(label, value)| {
                let value = match value {
                    Literal::Int { value } => value.to_string(),
                    Literal::Str { value } => format!("{value:?}"),
                    _ => return Err(format!("the enum `{}` stores a value that is neither an Integer nor a String", name.as_str())),
                };
                Ok(format!("{label:?} => {value}"))
            })
            .collect::<Result<Vec<_>, String>>()?
            .join(", ");
        let name = name.as_str();
        one.push_str(&format!("      value = {{ {stored} }}.fetch(value, value) if name == \"{name}\"\n"));
        pair.push_str(&format!("      pair = pair.map {{ |value| {{ {stored} }}.fetch(value, value) }} if name == \"{name}\"\n"));
    }
    let table_columns = app.schema.tables.get(&model.table.0).map(|t| t.columns.as_slice()).unwrap_or_default();
    for time in table_columns.iter().filter(|c| matches!(c.col_type, ColumnType::DateTime)) {
        let name = time.name.as_str();
        one.push_str(&format!("      value = Audited.time(value) if name == \"{name}\"\n"));
        pair.push_str(&format!("      pair = [Audited.time(pair[0]), Audited.time(pair[1])] if name == \"{name}\"\n"));
    }
    let redaction = &auditing.redaction;
    for name in auditing.redacted.iter().filter(|name| column(name)) {
        one.push_str(&format!("      value = {redaction} if name == \"{name}\"\n"));
        redact.push_str(&format!("      pair = [{redaction}, {redaction}] if name == \"{name}\"\n"));
    }
    let callback = |event: &str| match event {
        "create" => "  after_create :audit_create\n",
        "update" => "  before_update :audit_update\n",
        "touch" => "  after_touch :audit_touch\n",
        _ => "  before_destroy :audit_destroy\n",
    };
    // The gem's order, whatever `on:` has.
    let callbacks: String = EVENTS.iter().filter(|event| auditing.on.iter().any(|on| on == *event)).map(|event| callback(event)).collect();
    let associated = auditing.associated.as_ref().map(|name| format!("associated: {name}, ")).unwrap_or_default();
    let comment_alone = if auditing.comment_alone { "audit_comment.blank?" } else { "true" };
    let blocks = BLOCKS.replace("TABLE", table);
    Ok(format!(
        r#"  has_many :audits, -> {{ order(version: :asc) }}, as: :auditable, class_name: "::{class}", inverse_of: :auditable
  attr_accessor :audit_version, :audit_comment
{callbacks}
  def self.auditing_enabled = Audited.auditing?("{table}")

  def self.auditing_enabled=(value)
    Audited.switch("{table}", value)
  end

  def self.disable_auditing
    self.auditing_enabled = false
  end

  def self.enable_auditing
    self.auditing_enabled = true
  end

  def self.non_audited_columns = {left_out}

  def self.audited_columns = column_names - non_audited_columns

  def self.without_auditing
    before = Audited.table_audited?("{table}")
    Audited.switch("{table}", false)
    yield
  ensure
    Audited.switch("{table}", before)
  end

  def self.with_auditing
    before = Audited.table_audited?("{table}")
    Audited.switch("{table}", true)
    yield
  ensure
    Audited.switch("{table}", before)
  end

{blocks}

  def audited_attributes
    kept = {{}}
    attributes.each do |name, value|
      next unless {kept}
{one}      kept[name] = value
    end
    kept
  end

  def own_and_associated_audits
    own = ::{class}.unscoped.where(auditable_id: id, auditable_type: "{name}")
    own.or(::{class}.unscoped.where(associated_id: id, associated_type: "{name}")).order(created_at: :desc)
  end

  private

  # `last`: what the last audit already has is left out, before a value is redacted, as the gem does for a touch.
  def __audited_changes(changes, last)
    kept = {{}}
    changes.each do |name, pair|
      next unless {kept}
{pair}      next if !last.nil? && [pair.to_json, pair[1].to_json].include?(last[name].to_json)
{redact}      kept[name] = pair
    end
    kept
  end

  def audit_create
    write_audit("create", audited_attributes)
  end

  def audit_update
    changed = __audited_changes(changes_to_save, nil)
    write_audit("update", changed) unless changed.empty? && {comment_alone}
  end

  def audit_touch
    changed = __audited_changes(previous_changes, audits.last&.audited_changes)
    write_audit("update", changed) unless changed.empty?
  end

  def audit_destroy
    write_audit("destroy", audited_attributes) unless new_record?
  end

  def write_audit(action, changed)
    comment = audit_comment
    self.audit_comment = nil
    audits.create({associated}action: action, audited_changes: changed, comment: comment) if self.class.auditing_enabled
  end
"#
    ))
}

/// Each switches and restores for itself. Not through one method that yields: on Spinel `self.class.without_auditing { save }`
/// then answers with another call's type (matz/spinel#19854; fold this once that is fixed).
const BLOCKS: &str = r#"  def self.audit_as(user)
    before = Audited.audited_user
    Audited.audited_user = user
    yield
  ensure
    Audited.audited_user = before
  end

  def save_without_auditing
    before = Audited.table_audited?("TABLE")
    Audited.switch("TABLE", false)
    save
  ensure
    Audited.switch("TABLE", before)
  end

  def save_with_auditing
    before = Audited.table_audited?("TABLE")
    Audited.switch("TABLE", true)
    save
  ensure
    Audited.switch("TABLE", before)
  end

  def without_auditing
    before = Audited.table_audited?("TABLE")
    Audited.switch("TABLE", false)
    yield
  ensure
    Audited.switch("TABLE", before)
  end

  def with_auditing
    before = Audited.table_audited?("TABLE")
    Audited.switch("TABLE", true)
    yield
  ensure
    Audited.switch("TABLE", before)
  end
"#;

/// `Audited.config { |config| config.audit_class = "ShopAudit" }`, and the same set on `Audited` itself.
fn settings<V: crate::vfs::Vfs + ?Sized>(vfs: &V, dir: &Path) -> IngestResult<Settings> {
    let mut out = Settings::default();
    let mut files = Vec::new();
    super::module_factory::collect_rb(vfs, &dir.join("config/initializers"), &mut files);
    files.sort();
    for (path, bytes) in files {
        if !String::from_utf8_lossy(&bytes).contains("Audited") {
            continue;
        }
        let file = path.display().to_string();
        let parsed = ruby_prism::parse(&bytes);
        let mut found = Writes { holders: vec!["Audited".to_string()], writes: Vec::new(), entered: false };
        ruby_prism::Visit::visit(&mut found, &parsed.node());
        for (name, value) in found.writes {
            let given = super::expr::ingest_expr(&value, &file).ok();
            let refused = |what: &str| IngestError::Unsupported { file: file.clone(), message: format!("`Audited.config`: {what}") };
            let done = match name.as_str() {
                "audit_class" => match given.as_ref().map(|e| &*e.node) {
                    Some(ExprNode::Lit { value: Literal::Str { value } }) => Some(value.clone()),
                    Some(ExprNode::Const { path }) => Some(path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("::")),
                    _ => None,
                }
                .map(|class| out.class = class.trim_start_matches("::").to_string()),
                "ignored_attributes" => given.as_ref().and_then(names).map(|all| out.ignored = all),
                "current_user_method" => given.as_ref().and_then(names).and_then(|all| all.into_iter().next()).map(|name| out.user_method = name),
                other => {
                    survey::continue_or_fail(refused(&format!("`{other}` is not modelled")))?;
                    continue;
                }
            };
            if done.is_none() {
                survey::continue_or_fail(refused(&format!("`{name}` is not written out")))?;
            }
        }
    }
    Ok(out)
}

struct Writes<'pr> {
    /// `Audited`, and what its block calls it.
    holders: Vec<String>,
    writes: Vec<(String, ruby_prism::Node<'pr>)>,
    /// The block about to be read is `Audited.config`'s.
    entered: bool,
}

impl<'pr> ruby_prism::Visit<'pr> for Writes<'pr> {
    fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
        let held = self.holders.len();
        let name = super::util::constant_id_str(&node.name()).to_string();
        let receiver = node.receiver().map(|r| String::from_utf8_lossy(r.location().as_slice()).trim_start_matches("::").to_string());
        if receiver.is_some_and(|r| self.holders.contains(&r)) {
            if let Some(setting) = name.strip_suffix('=')
                && let Some(value) = node.arguments().and_then(|a| a.arguments().iter().next())
            {
                self.writes.push((setting.to_string(), value));
            }
            if name == "config"
                && let Some(params) = node.block().and_then(|b| b.as_block_node()).and_then(|b| b.parameters()).and_then(|p| p.as_block_parameters_node()).and_then(|p| p.parameters())
                && let Some(param) = params.requireds().iter().next().and_then(|p| p.as_required_parameter_node())
            {
                self.holders.push(super::util::constant_id_str(&param.name()).to_string());
                self.entered = true;
            }
        }
        ruby_prism::visit_call_node(self, node);
        // The block's name for it is the block's alone.
        self.holders.truncate(held);
    }

    /// Another block's parameter of the same name is not it.
    fn visit_block_node(&mut self, node: &ruby_prism::BlockNode<'pr>) {
        let own = self.holders.len() > 1 && self.entered;
        let kept = self.holders.clone();
        if !own {
            let names: Vec<String> = node
                .parameters()
                .and_then(|p| p.as_block_parameters_node())
                .and_then(|p| p.parameters())
                .map(|p| p.requireds().iter().filter_map(|p| Some(super::util::constant_id_str(&p.as_required_parameter_node()?.name()).to_string())).collect())
                .unwrap_or_default();
            self.holders.retain(|holder| !names.contains(holder));
        }
        self.entered = false;
        ruby_prism::visit_block_node(self, node);
        self.holders = kept;
    }
}

/// What the gem defines on a class and this does not: a method a model's class lacks is no error of the analysis.
const CLASS_METHODS: &[&str] = &["audited_classes", "audited_class_names", "collection_cache_key", "reconstruct_attributes", "assign_revision_attributes"];

pub(crate) fn refusals(app: &App) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    if !app.gem_lock.as_ref().is_some_and(|lock| lock.has(GEM)) {
        return out;
    }
    let named = |has: &dyn Fn(&Model) -> bool| app.models.iter().filter(|m| has(m)).map(|m| m.name.0.to_string()).collect::<crate::det::HashSet<_>>();
    let audits = named(&|m| m.table.0.as_str() == "audits");
    let audited = named(&|m| m.methods().any(|m| m.name.as_str() == "non_audited_columns"));
    crate::lower::for_each_owned_hook_body_ref(app, &mut |_, body| find(body, &audits, &audited, &mut out));
    out
}

fn find(e: &Expr, audits: &crate::det::HashSet<String>, audited: &crate::det::HashSet<String>, out: &mut Vec<Diagnostic>) {
    e.node.for_each_child(&mut |child| find(child, audits, audited, out));
    let ExprNode::Send { recv: Some(recv), method, .. } = &*e.node else { return };
    let Some(crate::ty::Ty::Class { id, .. }) = &recv.ty else { return };
    let (class, method) = (id.0.as_str(), method.as_str());
    if (audits.contains(class) && CLASS_METHODS.contains(&method)) || (audited.contains(class) && matches!(method, "non_audited_columns=" | "audited_options" | "audit_associated_with")) {
        out.push(Diagnostic::unsupported(e.span, None, GEM, format!("`{class}.{method}` is not modelled")));
    }
}
