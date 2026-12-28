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
const AUDITOR: &str = "module Audited\n  module Auditor\n    module AuditedInstanceMethods\n      REDACTED = \"[REDACTED]\"\n    end\n  end\nend\n";
const AUDITOR_FALLBACK: &str = "module Audited\n  module Auditor\n    module AuditedInstanceMethods\n      REDACTED ||= \"[REDACTED]\"\n    end\n  end\nend\n";
const REDACTED_DECL: &str = "REDACTED = \"[REDACTED]\"";
const AUDITOR_PATH: [&str; 3] = ["Audited", "Auditor", "AuditedInstanceMethods"];
const REDACTED_PATH: [&str; 4] = ["Audited", "Auditor", "AuditedInstanceMethods", "REDACTED"];
const EVENTS: [&str; 4] = ["create", "update", "touch", "destroy"];

fn splice_before_data_section(bytes: &mut Vec<u8>, insert_at: usize, snippet: &str) {
    let mut chunk = Vec::with_capacity(snippet.len() + 1);
    if insert_at > 0 && bytes[insert_at - 1] != b'\n' {
        chunk.push(b'\n');
    }
    chunk.extend_from_slice(snippet.as_bytes());
    bytes.splice(insert_at..insert_at, chunk);
}

fn lossy_constant_id(id: &ruby_prism::ConstantId<'_>) -> String {
    String::from_utf8_lossy(id.as_slice()).into_owned()
}

fn lossy_constant_path(node: &ruby_prism::Node<'_>) -> Option<Vec<String>> {
    if let Some(c) = node.as_constant_read_node() {
        return Some(vec![lossy_constant_id(&c.name())]);
    }
    if let Some(p) = node.as_constant_path_node() {
        let mut out = p.parent().and_then(|n| lossy_constant_path(&n)).unwrap_or_default();
        if let Some(id) = p.name() {
            out.push(lossy_constant_id(&id));
        }
        return Some(out);
    }
    None
}

/// The gem's model, for an app that has its table and no file of that name: its body as a concern, and the class that has it.
/// That is the app's own where `audit_class` names one (`class ShopAudit < Audited::Audit`), whose superclass is then the
/// concern. Not a subclass of the gem's: the rows are its, and a subclass of a model has no scopes here.
pub(super) fn model_files<V: crate::vfs::Vfs + ?Sized>(vfs: &V, dir: &Path, lock: Option<&crate::gems::Lockfile>, has_table: impl FnOnce() -> bool) -> Vec<(PathBuf, Vec<u8>)> {
    if !lock.is_some_and(|lock| lock.has(GEM)) {
        return Vec::new();
    }
    let mut out = Vec::new();
    let auditor_instance_methods = dir.join("app/models/audited/auditor/audited_instance_methods.rb");
    if !vfs.exists(&auditor_instance_methods) {
        out.push((auditor_instance_methods, AUDITOR.as_bytes().to_vec()));
    } else if let Ok(mut bytes) = vfs.read(&auditor_instance_methods) {
        let existing = AuditorInstanceMethods::of(&bytes);
        if !existing.defines_redacted {
            let append_at = existing.data_section_start.unwrap_or(bytes.len());
            if existing.defines_redacted_conditionally {
                splice_before_data_section(&mut bytes, append_at, AUDITOR_FALLBACK);
            } else if let Some(insert_at) = existing.module_header_end {
                // On the module header's line, so what follows keeps its line numbers.
                let splice = format!("; {REDACTED_DECL}");
                bytes.splice(insert_at..insert_at, splice.into_bytes());
            } else {
                splice_before_data_section(&mut bytes, append_at, AUDITOR);
            }
            out.push((auditor_instance_methods, bytes));
        }
    }
    let row = dir.join("app/models/audited/row.rb");
    let audit = dir.join("app/models/audited/audit.rb");
    if vfs.exists(&row) || vfs.exists(&audit) || !has_table() {
        return out;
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
    if let Some((path, text)) = own {
        out.push((row, ROW.as_bytes().to_vec()));
        out.push((path, text.into_bytes()));
    }
    out
}

/// Checks an app-supplied `audited/auditor/audited_instance_methods.rb` for a `REDACTED` assignment
/// and locates the `Audited::Auditor::AuditedInstanceMethods` header when splicing the default.
struct AuditorInstanceMethods {
    scope: Vec<String>,
    bound_in_scope: Vec<crate::det::HashSet<String>>,
    conditional_depth: usize,
    defines_redacted: bool,
    defines_redacted_conditionally: bool,
    module_header_end: Option<usize>,
    data_section_start: Option<usize>,
}

impl Default for AuditorInstanceMethods {
    fn default() -> Self {
        Self {
            scope: Vec::new(),
            bound_in_scope: vec![crate::det::HashSet::default()],
            conditional_depth: 0,
            defines_redacted: false,
            defines_redacted_conditionally: false,
            module_header_end: None,
            data_section_start: None,
        }
    }
}

impl AuditorInstanceMethods {
    fn of(bytes: &[u8]) -> Self {
        let parsed = ruby_prism::parse(bytes);
        let mut found = Self {
            data_section_start: parsed.data_loc().map(|loc| loc.start_offset()),
            ..Self::default()
        };
        ruby_prism::Visit::visit(&mut found, &parsed.node());
        found
    }

    fn at_target_module(&self) -> bool {
        self.scope.len() == AUDITOR_PATH.len()
            && self.scope.iter().zip(AUDITOR_PATH).all(|(a, b)| a == b)
    }

    fn record_binding(&mut self, name: String) {
        if let Some(frame) = self.bound_in_scope.last_mut() {
            frame.insert(name);
        }
    }

    fn record_redacted_write(&mut self) {
        if self.conditional_depth == 0 {
            self.defines_redacted = true;
        } else {
            self.defines_redacted_conditionally = true;
        }
    }

    fn resolves_lexically_to(&self, segs: &[String], rooted: bool, target: &[&str]) -> bool {
        if rooted {
            return segs.len() == target.len() && segs.iter().zip(target).all(|(a, b)| a == b);
        }
        let Some(first) = segs.first() else {
            return false;
        };
        // Ruby looks up the leading segment of a qualified path in enclosing lexical scopes
        // from innermost to outermost, stopping at the first enclosing scope that binds it,
        // and falling back to top level only if no enclosing scope binds it.
        for prefix_len in (0..=self.scope.len()).rev() {
            if prefix_len + segs.len() == target.len()
                && self.scope[..prefix_len].iter().chain(segs.iter()).zip(target).all(|(a, b)| a == b)
            {
                return true;
            }
            if prefix_len > 0 && self.bound_in_scope.get(prefix_len).is_some_and(|frame| frame.contains(first)) {
                return false;
            }
        }
        false
    }

    fn resolves_to_redacted(&self, path_node: &ruby_prism::ConstantPathNode<'_>) -> bool {
        if super::util::constant_path_has_value_parent(path_node) {
            return false;
        }
        let Some(segs) = lossy_constant_path(&path_node.as_node()) else {
            return false;
        };
        let rooted = super::util::constant_path_is_rooted(path_node);
        self.resolves_lexically_to(&segs, rooted, &REDACTED_PATH)
    }

    fn push_scope(&mut self, node: &ruby_prism::Node<'_>) -> Option<(Vec<String>, usize)> {
        if node.as_constant_path_node().is_some_and(|p| super::util::constant_path_has_value_parent(&p)) {
            return None;
        }
        let segs = lossy_constant_path(node)?;
        let prev_scope = self.scope.clone();
        let prev_bound_len = self.bound_in_scope.len();
        let rooted = node.as_constant_path_node().is_some_and(|p| super::util::constant_path_is_rooted(&p));
        if !rooted && segs.len() == 1 {
            self.record_binding(segs[0].clone());
        }
        if rooted {
            self.scope = segs;
            self.bound_in_scope.resize_with(self.scope.len() + 1, Default::default);
        } else if segs.len() > 1 && self.resolves_lexically_to(&segs, false, &AUDITOR_PATH) {
            self.scope = AUDITOR_PATH.iter().map(|s| (*s).to_string()).collect();
            self.bound_in_scope.resize_with(self.scope.len() + 1, Default::default);
        } else {
            self.scope.extend(segs.iter().cloned());
            for _ in 0..segs.len() {
                self.bound_in_scope.push(Default::default());
            }
        }
        Some((prev_scope, prev_bound_len))
    }

    fn pop_scope(&mut self, saved: Option<(Vec<String>, usize)>) {
        if let Some((prev_scope, prev_bound_len)) = saved {
            self.scope = prev_scope;
            self.bound_in_scope.truncate(prev_bound_len);
        }
    }
}

impl<'pr> ruby_prism::Visit<'pr> for AuditorInstanceMethods {
    fn visit_module_node(&mut self, node: &ruby_prism::ModuleNode<'pr>) {
        let saved = self.push_scope(&node.constant_path());
        if self.at_target_module() && self.conditional_depth == 0 && self.module_header_end.is_none() {
            self.module_header_end = Some(node.constant_path().location().end_offset());
        }
        ruby_prism::visit_module_node(self, node);
        self.pop_scope(saved);
    }

    fn visit_class_node(&mut self, node: &ruby_prism::ClassNode<'pr>) {
        let saved = self.push_scope(&node.constant_path());
        ruby_prism::visit_class_node(self, node);
        self.pop_scope(saved);
    }

    fn visit_singleton_class_node(&mut self, node: &ruby_prism::SingletonClassNode<'pr>) {
        let prev_scope = self.scope.clone();
        let prev_bound_len = self.bound_in_scope.len();
        self.scope.push("<singleton>".to_string());
        self.bound_in_scope.push(Default::default());
        ruby_prism::visit_singleton_class_node(self, node);
        self.scope = prev_scope;
        self.bound_in_scope.truncate(prev_bound_len);
    }

    fn visit_if_node(&mut self, node: &ruby_prism::IfNode<'pr>) {
        self.conditional_depth += 1;
        ruby_prism::visit_if_node(self, node);
        self.conditional_depth -= 1;
    }

    fn visit_unless_node(&mut self, node: &ruby_prism::UnlessNode<'pr>) {
        self.conditional_depth += 1;
        ruby_prism::visit_unless_node(self, node);
        self.conditional_depth -= 1;
    }

    fn visit_case_node(&mut self, node: &ruby_prism::CaseNode<'pr>) {
        self.conditional_depth += 1;
        ruby_prism::visit_case_node(self, node);
        self.conditional_depth -= 1;
    }

    fn visit_case_match_node(&mut self, node: &ruby_prism::CaseMatchNode<'pr>) {
        self.conditional_depth += 1;
        ruby_prism::visit_case_match_node(self, node);
        self.conditional_depth -= 1;
    }

    fn visit_and_node(&mut self, node: &ruby_prism::AndNode<'pr>) {
        self.conditional_depth += 1;
        ruby_prism::visit_and_node(self, node);
        self.conditional_depth -= 1;
    }

    fn visit_or_node(&mut self, node: &ruby_prism::OrNode<'pr>) {
        self.conditional_depth += 1;
        ruby_prism::visit_or_node(self, node);
        self.conditional_depth -= 1;
    }

    fn visit_while_node(&mut self, node: &ruby_prism::WhileNode<'pr>) {
        self.conditional_depth += 1;
        ruby_prism::visit_while_node(self, node);
        self.conditional_depth -= 1;
    }

    fn visit_until_node(&mut self, node: &ruby_prism::UntilNode<'pr>) {
        self.conditional_depth += 1;
        ruby_prism::visit_until_node(self, node);
        self.conditional_depth -= 1;
    }

    fn visit_def_node(&mut self, node: &ruby_prism::DefNode<'pr>) {
        self.conditional_depth += 1;
        ruby_prism::visit_def_node(self, node);
        self.conditional_depth -= 1;
    }

    fn visit_block_node(&mut self, node: &ruby_prism::BlockNode<'pr>) {
        self.conditional_depth += 1;
        ruby_prism::visit_block_node(self, node);
        self.conditional_depth -= 1;
    }

    fn visit_lambda_node(&mut self, node: &ruby_prism::LambdaNode<'pr>) {
        self.conditional_depth += 1;
        ruby_prism::visit_lambda_node(self, node);
        self.conditional_depth -= 1;
    }

    fn visit_constant_write_node(&mut self, node: &ruby_prism::ConstantWriteNode<'pr>) {
        let name = lossy_constant_id(&node.name());
        self.record_binding(name.clone());
        if self.at_target_module() && name == "REDACTED" {
            self.record_redacted_write();
        }
        ruby_prism::visit_constant_write_node(self, node);
    }

    fn visit_constant_or_write_node(&mut self, node: &ruby_prism::ConstantOrWriteNode<'pr>) {
        let name = lossy_constant_id(&node.name());
        self.record_binding(name.clone());
        if self.at_target_module() && name == "REDACTED" {
            self.record_redacted_write();
        }
        ruby_prism::visit_constant_or_write_node(self, node);
    }

    fn visit_constant_target_node(&mut self, node: &ruby_prism::ConstantTargetNode<'pr>) {
        let name = lossy_constant_id(&node.name());
        self.record_binding(name.clone());
        if self.at_target_module() && name == "REDACTED" {
            self.record_redacted_write();
        }
        ruby_prism::visit_constant_target_node(self, node);
    }

    fn visit_constant_path_write_node(&mut self, node: &ruby_prism::ConstantPathWriteNode<'pr>) {
        if self.resolves_to_redacted(&node.target()) {
            self.record_redacted_write();
        }
        ruby_prism::visit_constant_path_write_node(self, node);
    }

    fn visit_constant_path_or_write_node(&mut self, node: &ruby_prism::ConstantPathOrWriteNode<'pr>) {
        if self.resolves_to_redacted(&node.target()) {
            self.record_redacted_write();
        }
        ruby_prism::visit_constant_path_or_write_node(self, node);
    }

    fn visit_constant_path_target_node(&mut self, node: &ruby_prism::ConstantPathTargetNode<'pr>) {
        if let Some(name) = node.name() {
            let resolved = match node.parent() {
                None => Some((Vec::new(), true)),
                Some(parent) => {
                    if parent.as_constant_path_node().is_some_and(|cp| super::util::constant_path_has_value_parent(&cp)) {
                        None
                    } else {
                        lossy_constant_path(&parent).map(|segs| {
                            let rooted = parent.as_constant_path_node().is_some_and(|cp| super::util::constant_path_is_rooted(&cp));
                            (segs, rooted)
                        })
                    }
                }
            };
            if let Some((mut segs, rooted)) = resolved {
                segs.push(lossy_constant_id(&name));
                if self.resolves_lexically_to(&segs, rooted, &REDACTED_PATH) {
                    self.record_redacted_write();
                }
            }
        }
        ruby_prism::visit_constant_path_target_node(self, node);
    }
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

/// The key the model declares, or else the one its table is created with.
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vfs::MapVfs;

    fn lock_with_audited() -> crate::gems::Lockfile {
        crate::gems::Lockfile::parse("GEM\n  specs:\n    audited (5.8.0)\n")
    }

    fn synthesized_auditor(existing: &[u8]) -> Option<Vec<u8>> {
        let dir = Path::new("/app");
        let path = dir.join("app/models/audited/auditor/audited_instance_methods.rb");
        let mut files = crate::vfs::FileTree::default();
        files.insert(path.clone(), existing.to_vec());
        let vfs = MapVfs::new(files);
        let out = model_files(&vfs, dir, Some(&lock_with_audited()), || false);
        out.into_iter().find(|(p, _)| *p == path).map(|(_, bytes)| bytes)
    }

    #[test]
    fn singleton_class_redacted_does_not_suppress_module_default() {
        let src = b"module Audited\n  module Auditor\n    module AuditedInstanceMethods\n      class << self\n        REDACTED = \"x\"\n      end\n    end\n  end\nend\n";
        let got = String::from_utf8(synthesized_auditor(src).expect("should splice default")).unwrap();
        assert!(got.contains("module AuditedInstanceMethods; REDACTED = \"[REDACTED]\""), "{got}");
    }

    #[test]
    fn lexical_qualified_path_and_multi_assign_preserve_custom_redacted() {
        let qualified = b"module Audited\n  module Auditor\n    module AuditedInstanceMethods\n    end\n    Audited::Auditor::AuditedInstanceMethods::REDACTED ||= \"[CUSTOM]\"\n  end\nend\n";
        assert!(synthesized_auditor(qualified).is_none());

        let multi_bare = b"module Audited\n  module Auditor\n    module AuditedInstanceMethods\n      REDACTED, OTHER = \"[CUSTOM]\", 1\n    end\n  end\nend\n";
        assert!(synthesized_auditor(multi_bare).is_none());

        let multi_path = b"module Audited\n  module Auditor\n    Audited::Auditor::AuditedInstanceMethods::REDACTED, OTHER = \"[CUSTOM]\", 1\n  end\nend\n";
        assert!(synthesized_auditor(multi_path).is_none());
    }

    #[test]
    fn conditional_redacted_appends_guarded_or_write_fallback() {
        let src = b"module Audited\n  module Auditor\n    module AuditedInstanceMethods\n      REDACTED = \"[COND]\" if ENV[\"CUSTOM\"]\n    end\n  end\nend\n";
        let got = String::from_utf8(synthesized_auditor(src).expect("should append fallback")).unwrap();
        assert!(!got.contains("module AuditedInstanceMethods; REDACTED = \"[REDACTED]\""), "{got}");
        assert!(got.contains("REDACTED ||= \"[REDACTED]\""), "{got}");
    }

    #[test]
    fn non_utf8_existing_file_and_constant_names_do_not_panic() {
        let src = b"# encoding: ISO-8859-1\n# caf\xe9\nclass CAF\xc9; end\nmodule Audited\n  module Auditor\n    module AuditedInstanceMethods\n    end\n  end\nend\n";
        let got = synthesized_auditor(src).expect("should splice default into raw bytes");
        assert!(got.windows(4).any(|w| w == b"caf\xe9"), "original non-UTF-8 bytes should stay intact");
        assert!(got.windows(4).any(|w| w == b"CAF\xc9"), "non-UTF-8 constant name should stay intact");
        assert!(got.windows(REDACTED_DECL.len()).any(|w| w == REDACTED_DECL.as_bytes()));
    }

    #[test]
    fn fallback_is_inserted_before_end_data_section_and_handles_short_circuit_and_rebound_scope() {
        let with_end = b"module Audited\n  module Auditor\n    module AuditedInstanceMethods\n      ENV[\"CUSTOM\"] && (REDACTED = \"[COND]\")\n    end\n  end\nend\n__END__\ndata payload\n";
        let got = String::from_utf8(synthesized_auditor(with_end).expect("should insert fallback before __END__")).unwrap();
        let fallback_pos = got.find("REDACTED ||= \"[REDACTED]\"").expect("missing fallback");
        let end_pos = got.find("__END__").expect("missing __END__");
        assert!(fallback_pos < end_pos, "fallback must appear before __END__:\n{got}");

        let rebound = b"module Wrapper\n  Audited = Other\n  Audited::Auditor::AuditedInstanceMethods::REDACTED ||= \"x\"\nend\n__END__\ntrailing\n";
        let got_rebound = String::from_utf8(synthesized_auditor(rebound).expect("rebound Audited must not suppress top-level default")).unwrap();
        let decl_pos = got_rebound.find("REDACTED = \"[REDACTED]\"").expect("missing default");
        let end_pos = got_rebound.find("__END__").expect("missing __END__");
        assert!(decl_pos < end_pos, "default must appear before __END__:\n{got_rebound}");
    }
}
