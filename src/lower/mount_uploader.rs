//! CarrierWave's `mount_uploader :image, ImageUploader` on the Spinel tree.
//!
//! No other compiled tree has the gem behind the call, and each refuses it
//! (`project::report_carrierwave`). Spinel carries the package in
//! `runtime/gems/carrierwave` instead, whose `Mounter` holds one record's
//! column, and the tree has no runtime `define_method`: the macro's methods
//! are written here, in the model body, as the `def`s Rails would have
//! defined, over `CarrierWave::Mounter`.
//!
//! ```ruby
//! def _image_mounter            # one Mounter per record
//! def image                     # the record's uploader
//! def image=(new_file)          # stage a file: cache it
//! def image_url(version = nil)  # its URL, or a version's
//! def image_cache / image_cache=, remove_image / remove_image= / remove_image?
//! def image_identifier, image_integrity_error, image_processing_error
//! def remove_image!             # delete the file, null the column
//! def _validate_image_upload    # validate: a refused or unprocessed upload is an error
//! def _write_image_identifier   # before_save: the column takes the name
//! def _store_image              # after_save: the cache moves to the store
//! def _image_committed          # after_commit: the replaced file goes
//! def _image_rolled_back        # after_rollback: the stored one does
//! def _image_destroyed          # after_commit on destroy
//! def _dup_image                # dup: the copy stages its own file
//! ```
//!
//! The mounted attribute is not a String wherever a value reaches it whole, as a `has_one_attached` one is not:
//! a permitted `:image` is a file field (`params::mark_file_fields`), `new` and `update` hand the writer what they were
//! given, and `presence:` asks the uploader. Each reads
//! `Model::mounted_uploaders`, which this pass fills.
//!
//! Only the single-column form with a literal uploader class
//! (`mount_uploader :name, Klass`). `mount_uploaders`, an anonymous or
//! block uploader and `mount_on:` keep the call, which the target then
//! refuses by name (`project::report_carrierwave`). What an uploader's own body asks for and the package does
//! not carry is refused by [`uploader_refusals`].

use indexmap::IndexMap;

use crate::app::App;
use crate::build_target::BuildTarget;
use crate::dialect::{Callback, CallbackHook, CallbackOn, LibraryClass, MethodDef, MethodReceiver, Model, ModelBodyItem, Validation, ValidationRule};
use crate::expr::{Expr, ExprNode, Literal};
use crate::ident::{ClassId, Symbol};
use crate::span::Span;

pub fn apply_mount_uploader_lowering(app: &mut App, target: BuildTarget) {
    if target != BuildTarget::Spinel {
        return;
    }
    lower(app);
}

/// The lowering itself, whatever the target: the Spinel pass above, and a test that runs the generated methods on
/// CRuby over the same package.
#[doc(hidden)]
pub fn lower(app: &mut App) {
    if !app.gem_lock.as_ref().is_some_and(|lock| lock.has("carrierwave")) {
        return;
    }
    uploader_methods(app);
    for model in &mut app.models {
        let own: Vec<Symbol> =
            model.methods().filter(|m| m.receiver == MethodReceiver::Instance).map(|m| m.name.clone()).collect();
        let body = std::mem::take(&mut model.body);
        let mut lowered = Vec::with_capacity(body.len());
        for item in body {
            match mounted(&item) {
                Some((column, uploader, span)) => {
                    lowered.extend(expansion(model, &own, &column, &uploader, span));
                    model.mounted_uploaders.push(Symbol::from(column));
                }
                None => lowered.push(item),
            }
        }
        model.body = lowered;
    }
    inherit_mounts(app);
}

/// A model takes its superclass's mounts with their methods.
fn inherit_mounts(app: &mut App) {
    let by_name: IndexMap<ClassId, (Option<ClassId>, Vec<Symbol>)> =
        app.models.iter().map(|m| (m.name.clone(), (m.parent.clone(), m.mounted_uploaders.clone()))).collect();
    for model in &mut app.models {
        let lineage = std::iter::successors(by_name.get(&model.name), |(parent, _)| by_name.get(parent.as_ref()?));
        for mounted in lineage.take(16).flat_map(|(_, mounted)| mounted) {
            push_new(&mut model.mounted_uploaders, mounted.clone());
        }
    }
}

/// `mount_uploader :column, Const` and nothing else about it.
fn mounted(item: &ModelBodyItem) -> Option<(String, String, crate::span::Span)> {
    let ModelBodyItem::Unknown { expr, .. } = item else { return None };
    let ExprNode::Send { recv: None, method, args, block: None, .. } = &*expr.node else { return None };
    if method.as_str() != "mount_uploader" || expr.decisions & crate::expr::REPLAYED_CLASS_BODY == 0 {
        return None;
    }
    let [column, uploader] = args.as_slice() else { return None };
    let ExprNode::Lit { value: Literal::Sym { value: column } } = &*column.node else { return None };
    let ExprNode::Const { path } = &*uploader.node else { return None };
    let written = path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("::");
    Some((column.as_str().to_string(), written, expr.span))
}

fn source(column: &str, uploader: &str, human: &str) -> String {
    let error = |kind: &str| {
        format!(
            "  text = _{column}_mounter.{kind}_message\n  \
               unless text.empty?\n    \
                 self.errors << {human:?} + \" \" + text\n    \
                 self.error_details << ActiveRecord::ErrorDetail.new({column:?}, \"carrierwave_{kind}_error\", text, {human:?} + \" \" + text, true, false)\n  \
               end\n"
        )
    };
    let delegate = |name: String, to: &str| format!("def {name}\n  _{column}_mounter.{to}\nend\n");
    let hook = |name: String, to: &str| format!("def {name}\n  _{column}_mounter.{to}\n  nil\nend\n");
    [
        format!("def _{column}_mounter\n  @_{column}_mounter ||= CarrierWave::Mounter.new(self, :{column}, {uploader})\nend\n"),
        delegate(column.to_string(), "uploader"),
        format!("def {column}=(new_file)\n  _{column}_mounter.cache(new_file)\n  nil\nend\n"),
        format!("def {column}?\n  {column}.present?\nend\n"),
        format!("def {column}_url(version = nil)\n  if version.nil?\n    {column}.url\n  else\n    {column}.url(version)\n  end\nend\n"),
        delegate(format!("{column}_cache"), "cache_name"),
        format!("def {column}_cache=(name)\n  _{column}_mounter.cache_name = name\n  nil\nend\n"),
        delegate(format!("{column}_identifier"), "identifier"),
        delegate(format!("{column}_integrity_error"), "integrity_error"),
        delegate(format!("{column}_processing_error"), "processing_error"),
        delegate(format!("remove_{column}"), "remove"),
        format!("def remove_{column}=(value)\n  _{column}_mounter.remove = value\n  nil\nend\n"),
        delegate(format!("remove_{column}?"), "remove?"),
        hook(format!("remove_{column}!"), "remove!"),
        format!("def _validate_{column}_upload\n{}{}  nil\nend\n", error("integrity"), error("processing")),
        hook(format!("_write_{column}_identifier"), "write_identifier"),
        hook(format!("_store_{column}"), "store!"),
        hook(format!("_{column}_committed"), "committed"),
        hook(format!("_{column}_rolled_back"), "rolled_back"),
        hook(format!("_{column}_destroyed"), "destroyed"),
        format!("def _dup_{column}\n  @_{column}_mounter = _{column}_mounter.for_dup(self)\n  nil\nend\n"),
    ]
    .concat()
}

fn expansion(model: &Model, own: &[Symbol], column: &str, uploader: &str, span: Span) -> Vec<ModelBodyItem> {
    let source = source(column, uploader, &model.i18n.human_attribute_name(column));
    let methods: Vec<MethodDef> = crate::runtime_src::parse_methods(&source)
        .unwrap_or_else(|e| panic!("mount_uploader methods for `{}.{column}` do not parse: {e}", model.name.0.as_str()));
    let mut items: Vec<ModelBodyItem> = methods
        .into_iter()
        // Not over the model's own `def` of a name the gem gives it, which Ruby finds first (the gem's sit in an included
        // module). The column's own two are redefined on the class, so an earlier `def` of those yields to them.
        .filter(|method| {
            let accessor = method.name.as_str().trim_end_matches('=') == column;
            accessor || !own.contains(&method.name)
        })
        .map(|mut method| {
            method.enclosing_class = Some(model.name.0.clone());
            // The call's place, as the attachment methods take theirs: a real span is what lets a method yield the column's
            // own accessor of the same name (`push_user_methods`), and names where a diagnostic comes from.
            method.name_span = span;
            method.body.inherit_span(span);
            ModelBodyItem::Method { method, leading_comments: Vec::new(), leading_blank_line: false }
        })
        .collect();
    let check = Symbol::from(format!("_validate_{column}_upload"));
    items.push(ModelBodyItem::Validation {
        validation: Validation {
            prepend: false,
            attribute: check.clone(),
            rules: vec![ValidationRule::Custom { method: check, if_method: None, unless_method: None }],
            if_cond: None,
            unless_cond: None,
            message: None,
            message_key: None,
            message_translation: None,
        },
        leading_comments: Vec::new(),
        leading_blank_line: false,
        span,
    });
    for (hook, on, name) in [
        (CallbackHook::BeforeSave, None, format!("_write_{column}_identifier")),
        (CallbackHook::AfterSave, None, format!("_store_{column}")),
        (CallbackHook::AfterSaveCommit, None, format!("_{column}_committed")),
        (CallbackHook::AfterCommit, Some(CallbackOn::Destroy), format!("_{column}_destroyed")),
        (CallbackHook::AfterRollback, None, format!("_{column}_rolled_back")),
    ] {
        items.push(ModelBodyItem::Callback {
            callback: Callback { hook, targets: vec![Symbol::from(name)], on, also_on: Vec::new(), condition: None, prepend: false },
            leading_comments: Vec::new(),
            leading_blank_line: false,
            span,
        });
    }
    items
}

/// The app's uploaders: each class whose ancestry, through the app's own classes, reaches the package's base.
fn uploaders(app: &App) -> Vec<&LibraryClass> {
    let parents: crate::det::HashMap<&ClassId, &ClassId> =
        app.library_classes.iter().filter(|lc| !lc.is_module).filter_map(|lc| Some((&lc.name, lc.parent.as_ref()?))).collect();
    app.library_classes
        .iter()
        .filter(|lc| !lc.is_module)
        .filter(|lc| {
            let mut at = lc.parent.as_ref();
            for _ in 0..16 {
                match at {
                    Some(id) if id.0.as_str().trim_start_matches("::") == "CarrierWave::Uploader::Base" => return true,
                    Some(id) => at = parents.get(id).copied(),
                    None => return false,
                }
            }
            false
        })
        .collect()
}

/// What an uploader's body says, read once: the versions, processors and conditions the package runs, and what it does
/// not carry, each at its place. A new option is read here, and in the package's `process` or `version`.
#[derive(Clone, Default)]
struct UploaderBody {
    parent: Option<ClassId>,
    versions: Vec<Symbol>,
    /// Each with how many arguments it is given.
    processors: Vec<(Symbol, usize)>,
    /// The methods `if:` and `unless:` name.
    conditions: Vec<Symbol>,
    refusals: Vec<(Span, String)>,
}

/// Each uploader's body by its class, a reopened class's as one.
fn uploader_bodies(app: &App) -> IndexMap<ClassId, UploaderBody> {
    let mut bodies: IndexMap<ClassId, UploaderBody> =
        uploaders(app).into_iter().map(|lc| (lc.name.clone(), UploaderBody::default())).collect();
    for lc in &app.library_classes {
        if let Some(body) = bodies.get_mut(&lc.name) {
            body.class(lc);
        }
    }
    bodies
}

impl UploaderBody {
    fn class(&mut self, lc: &LibraryClass) {
        if self.parent.is_none() {
            self.parent = lc.parent.clone();
        }
        lc.calls().for_each(|call| self.statement(call));
        for (i, module) in lc.includes().enumerate() {
            let module = module.0.as_str().trim_start_matches("::");
            if matches!(module, "CarrierWave::MiniMagick" | "CarrierWave::RMagick") {
                let span = lc.include_spans().nth(i).copied().unwrap_or(lc.parent_span);
                self.refuse(span, format!("the `{module}` processors are not carried (`CarrierWave::Vips` is)"));
            }
        }
        for method in lc.methods().filter(|m| m.receiver == MethodReceiver::Instance) {
            // Each a check or a storage choice the gem reads and the package does not: silently not applied otherwise.
            if matches!(
                method.name.as_str(),
                "content_type_allowlist" | "content_type_denylist" | "content_type_whitelist" | "content_type_blacklist"
                    | "extension_whitelist" | "extension_blacklist" | "size_range" | "width_range" | "height_range"
                    | "move_to_cache" | "move_to_store" | "asset_host"
            ) {
                self.refuse(method.name_span, format!("`{}` is not applied by the carried CarrierWave", method.name.as_str()));
            }
        }
    }

    fn statement(&mut self, call: &Expr) {
        let ExprNode::Send { recv: None, method, args, block, .. } = &*call.node else { return };
        match method.as_str() {
            "process" => self.process(call.span, args),
            "version" => self.version(call.span, args, block.as_ref()),
            "storage" if args.first().and_then(symbol).is_none_or(|s| s.as_str() != "file") => {
                self.refuse(call.span, "a `storage` other than `:file` is not carried");
            }
            "before" | "after" | "configure" | "cache_storage" | "permissions" | "directory_permissions" | "force_extension" => {
                self.refuse(call.span, format!("`{}` in an uploader's body is not carried", method.as_str()));
            }
            _ => {}
        }
    }

    /// `version :thumb, if: :big? do … end`, its block holding `process` calls alone.
    fn version(&mut self, span: Span, args: &[Expr], block: Option<&Expr>) {
        match args.first().and_then(symbol) {
            Some(name) => push_new(&mut self.versions, name),
            None => self.refuse(span, "a `version` whose name is not a Symbol is not carried"),
        }
        match args.get(1).map(|options| &*options.node) {
            None => {}
            Some(ExprNode::Hash { entries, .. }) if args.len() == 2 => {
                for (key, value) in entries {
                    match symbol(key) {
                        Some(name) if is_condition(&name) => self.condition(span, "version", value),
                        Some(name) => self.refuse(span, format!("`version`'s `{}:` is not carried", name.as_str())),
                        None => self.refuse(span, "`version` options not written in place are not carried"),
                    }
                }
            }
            Some(_) => self.refuse(span, "`version` options not written in place are not carried"),
        }
        let Some(block) = block else { return };
        let ExprNode::Lambda { body, .. } = &*block.node else {
            return self.refuse(span, "a `version` block that is not written in place is not carried");
        };
        let statements = match &*body.node {
            ExprNode::Seq { exprs } => exprs.as_slice(),
            ExprNode::Lit { value: Literal::Nil } => &[],
            _ => std::slice::from_ref(body),
        };
        for stmt in statements {
            match &*stmt.node {
                ExprNode::Send { recv: None, method, args, block: None, .. } if method.as_str() == "process" => self.process(span, args),
                // Not a `def full_filename` either: the block runs as the uploader's own body, where it would rename the
                // original too.
                _ => self.refuse(span, "a `version` block with anything but `process` in it is not carried"),
            }
        }
    }

    /// `process :mark, resize_to_fit: [10, 10], if: :big?`.
    fn process(&mut self, span: Span, args: &[Expr]) {
        for arg in args {
            if let Some(name) = symbol(arg) {
                push_new(&mut self.processors, (name, 0));
                continue;
            }
            let ExprNode::Hash { entries, .. } = &*arg.node else {
                self.refuse(span, "a `process` argument that is not a Symbol or a Hash is not carried");
                continue;
            };
            for (key, value) in entries {
                match symbol(key) {
                    Some(name) if is_condition(&name) => self.condition(span, "process", value),
                    Some(name) => self.processor(span, name, value),
                    None => self.refuse(span, "a `process` name that is not a Symbol is not carried"),
                }
            }
        }
    }

    fn processor(&mut self, span: Span, name: Symbol, value: &Expr) {
        let values = match &*value.node {
            ExprNode::Array { elements, .. } => elements.as_slice(),
            _ => std::slice::from_ref(value),
        };
        // A constant is taken at its word: a size written once (`[THUMB, THUMB]`).
        let carried = |v: &Expr| matches!(&*v.node, ExprNode::Lit { value: Literal::Int { .. } } | ExprNode::Const { .. });
        if values.len() > 4 {
            self.refuse(span, format!("`process {}:` with more than four arguments is not carried", name.as_str()));
        } else if !values.iter().all(carried) {
            self.refuse(span, format!("`process {}:` with an argument that is not an Integer is not carried", name.as_str()));
        }
        push_new(&mut self.processors, (name, values.len()));
    }

    fn condition(&mut self, span: Span, of: &str, value: &Expr) {
        match symbol(value) {
            Some(name) => push_new(&mut self.conditions, name),
            None => self.refuse(span, format!("`{of}` with a condition that is not the name of a method is not carried")),
        }
    }

    fn refuse(&mut self, span: Span, why: impl Into<String>) {
        self.refusals.push((span, why.into()));
    }

    /// The methods the gem defines or calls by name at run time, written out: a reader for each of this class's
    /// versions (`image.thumb.url`), and the package's `call_processor` and `call_condition` over `ancestry`, this body
    /// and the ones it inherits from.
    ///
    /// Spinel compiles a `send` of a name only known at run time as a call of every method it could be, in one frame;
    /// two of them, a version inside its original, overflow the stack of the thread a request runs on.
    fn source(&self, ancestry: &[&UploaderBody]) -> String {
        let mut processors = Vec::new();
        let mut conditions = Vec::new();
        for body in ancestry {
            body.processors.iter().cloned().for_each(|p| push_new(&mut processors, p));
            body.conditions.iter().cloned().for_each(|c| push_new(&mut conditions, c));
        }
        let mut out = String::new();
        for name in &self.versions {
            out += &format!("def {name}\n  versions[:{name}]\nend\n", name = name.as_str());
        }
        out += "def call_processor(name, params)\n";
        for (name, given) in &processors {
            let args = (0..*given).map(|i| format!("params[{i}]")).collect::<Vec<_>>().join(", ");
            out += &format!("  if name == :{name} && params.length == {given}\n    {name}({args})\n    return nil\n  end\n", name = name.as_str());
        }
        out += "  raise NoMethodError, \"undefined processor `#{name}'\"\nend\ndef call_condition(name)\n";
        for name in &conditions {
            out += &format!("  return ({name}(@file) ? true : false) if name == :{name}\n", name = name.as_str());
        }
        out + "  raise NoMethodError, \"undefined condition `#{name}'\"\nend\n"
    }
}

fn push_new<T: PartialEq>(list: &mut Vec<T>, item: T) {
    if !list.contains(&item) {
        list.push(item);
    }
}

fn is_condition(option: &Symbol) -> bool {
    matches!(option.as_str(), "if" | "unless")
}

fn symbol(e: &Expr) -> Option<Symbol> {
    match &*e.node {
        ExprNode::Lit { value: Literal::Sym { value } } => Some(value.clone()),
        _ => None,
    }
}

/// Each uploader with the versions its body declares, whose readers the analyzer types as the uploader and
/// [`uploader_methods`] writes.
pub(crate) fn declared_versions(app: &App) -> Vec<(ClassId, Vec<Symbol>)> {
    uploader_bodies(app).into_iter().filter(|(_, body)| !body.versions.is_empty()).map(|(name, body)| (name, body.versions)).collect()
}

/// Whether `call`, in the body of `lc`, is one the package answers for an uploader. The emitted body keeps those of an
/// uploader that inherits from another of the app's, as it does a gem's direct subclass's.
pub(crate) fn runs_uploader_call(app: &App, lc: &LibraryClass, call: &Expr) -> bool {
    let ExprNode::Send { recv: None, method, .. } = &*call.node else { return false };
    matches!(method.as_str(), "process" | "version" | "storage") && uploaders(app).iter().any(|uploader| uploader.name == lc.name)
}

/// Each uploader of a tree with no CarrierWave behind it.
pub fn unloadable_uploaders(app: &App) -> Vec<(Span, String)> {
    uploaders(app)
        .into_iter()
        .map(|lc| (lc.parent_span, format!("`{}` is a CarrierWave uploader, and this tree has no CarrierWave to load", lc.name.0.as_str())))
        .collect()
}

/// What the app's uploaders ask for that the package does not carry, each at its place: a gap here would otherwise be a
/// class that fails to load, or an upload checked or processed less than the app says.
pub fn uploader_refusals(app: &App) -> Vec<(Span, String)> {
    uploader_bodies(app)
        .into_iter()
        .flat_map(|(name, body)| body.refusals.into_iter().map(move |(span, why)| (span, format!("`{}`: {why}", name.0.as_str()))))
        .collect()
}

/// Writes [`UploaderBody::source`] into each uploader, beside the calls it reads.
fn uploader_methods(app: &mut App) {
    let bodies = uploader_bodies(app);
    for (owner, body) in &bodies {
        // Bounded, as `uploaders` is: a class that inherits from itself in the source.
        let ancestry: Vec<&UploaderBody> =
            std::iter::successors(Some(body), |body| bodies.get(body.parent.as_ref()?)).take(16).collect();
        let methods = crate::runtime_src::parse_methods(&body.source(&ancestry))
            .unwrap_or_else(|e| panic!("uploader methods of `{}` do not parse: {e}", owner.0.as_str()));
        let own: Vec<Symbol> = app
            .library_classes
            .iter()
            .filter(|lc| lc.name == *owner)
            .flat_map(|lc| lc.methods())
            .filter(|m| m.receiver == MethodReceiver::Instance)
            .map(|m| m.name.clone())
            .collect();
        let Some(lc) = app.library_classes.iter_mut().find(|lc| lc.name == *owner) else { continue };
        for mut method in methods.into_iter().filter(|method| !own.contains(&method.name)) {
            method.enclosing_class = Some(owner.0.clone());
            lc.add_method(method);
        }
    }
}
