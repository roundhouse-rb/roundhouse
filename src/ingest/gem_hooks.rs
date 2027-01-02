//! What a gem's code does that the generic passes cannot model, written
//! here once per gem rather than in the passes. Each hook is keyed on the
//! gem's own names and applies only where they stand, so an app needs no
//! setting for it.

use crate::App;
use crate::det::{HashMap, HashSet};
use crate::expr::{Expr, ExprNode, LValue, Literal};

use super::configured_superclass::Val;

/// What a gem's own predicate answers on Spinel, where its load-time branch asks: how jwt builds an RSA or EC key, and that RbNaCl is not loaded.
pub(super) const SPINEL_ANSWERS: &[(&str, &str, bool)] = &[("JWT", "openssl_3?", true), ("JWT", "rbnacl?", false), ("JWT", "rbnacl_6_or_greater?", false)];

/// What a gem writes that Spinel has no way to run, and the same said another way: the file, then each text and what stands there.
/// A text the file does not hold, as another version's may not, is left.
const RESPELLED: &[(&str, &[(&str, &str)])] = &[
    // Spinel's shift overflows at the width of an Integer. The gem gives the same codes at 32 bits, its own setting for a smaller word
    // (`RQRCODE_CORE_ARCH_BITS`).
    ("rqrcode_core/qrcode/qr_util.rb", &[("1.size * 8", "32"), ("num.size * 8", "32")]),
    // A reader put on the one `env` Hash. An app that calls it is told Hash has no such method; the controllers' own reads the entry.
    ("http_accept_language/middleware.rb", &[("def env.http_accept_language\n        self[\"http_accept_language.parser\"]\n      end", "\n\n")]),
    // A whole secret is shifted through one Integer, of which only the bits not yet taken, under 16, are ever read.
    ("rotp/base32.rb", &[("buffer = buffer << SHIFT", "buffer = (buffer & 0xffff) << SHIFT"), ("buffer = buffer << 8", "buffer = (buffer & 0xffff) << 8")]),
    // An encoder defines its two methods on itself, as text, for the instructions it is given.
    ("htmlentities/encoder.rb", &[
        ("instance_eval <<-END\n        def encode_basic(char)\n          #{method}(char)\n        end\n      END", "@basic = method\n\n\n\n"),
        (
            "instance_eval <<-END\n        def encode_extended(char)\n          #{operations.map{ |encoder| %{\n            encoded = encode_#{encoder}(char)\n            return encoded if encoded\n          }}.join(\"\\n\")}\n          char\n        end\n      END",
            "@extended = operations\n\n\n\n\n\n\n\n",
        ),
        (
            "    def encode_named(char)\n",
            "    def encode_basic(char) = @basic == :encode_named ? encode_named(char) : @basic == :encode_decimal ? encode_decimal(char) : encode_hexadecimal(char); \
             def encode_extended(char) = (@extended.include?(:named) && encode_named(char)) || (@extended.include?(:decimal) ? encode_decimal(char) : @extended.include?(:hexadecimal) ? encode_hexadecimal(char) : char); \
             def encode_named(char)\n",
        ),
    ]),
    // The class of a render's filters is made as it renders (`liquid_filters`): a list of their modules stands for it, before 5.5 and after.
    ("liquid/strainer_factory.rb", &[
        ("strainer_class_cache.clear\n      GlobalCache.add_filter(filter)", "\n      global_filters << filter unless global_filters.include?(filter)"),
        ("strainer_from_cache(filters).new(context)", "Strainer.new(context, global_filters + filters)"),
        ("GlobalCache.filter_method_names", "Strainer.names_of(global_filters)"),
        ("    GlobalCache = Class.new(StrainerTemplate)\n", "\n"),
        ("    def strainer_from_cache(filters)\n      if filters.empty?\n        GlobalCache\n      else\n        strainer_class_cache[filters] ||= begin\n          klass = Class.new(GlobalCache)\n          filters.each { |f| klass.add_filter(f) }\n          klass\n        end\n      end\n    end\n", "\n\n\n\n\n\n\n\n\n\n\n"),
        ("    def strainer_class_cache\n      @strainer_class_cache ||= {}", "    def global_filters\n      @global_filters ||= []"),
    ]),
    ("liquid/environment.rb", &[
        ("    attr_accessor :strainer_template\n", "\n"),
        ("@strainer_template = Class.new(StrainerTemplate).tap do |klass|\n        klass.add_filter(StandardFilters)\n      end", "@filters = [StandardFilters]\n\n"),
        ("      @strainer_template_class_cache = {}\n", "\n"),
        ("      @strainer_template_class_cache.clear\n", "\n"),
        ("@strainer_template.add_filter(filter)", "@filters << filter unless @filters.include?(filter)"),
        ("filters.each { |f| @strainer_template.add_filter(f) }", "filters.each { |f| register_filter(f) }"),
        ("return @strainer_template.new(context) if filters.empty?", "Strainer.new(context, @filters + filters)"),
        ("      strainer_template = @strainer_template_class_cache[filters] ||= begin\n        klass = Class.new(@strainer_template)\n        filters.each { |f| klass.add_filter(f) }\n        klass\n      end\n\n      strainer_template.new(context)\n", "\n\n\n\n\n\n\n"),
        ("@strainer_template.filter_method_names", "Strainer.names_of(@filters)"),
    ]),
    // `disable_tags` prepends to the class that calls it. The gem's one caller says it in its method; an app's is told there is no such method.
    ("liquid/tag.rb", &[
        ("      def disable_tags(*tag_names)\n        @disabled_tags ||= []\n        @disabled_tags.concat(tag_names)\n        prepend(Disabler)\n      end\n", "\n\n\n\n\n"),
        ("      def disable_tags(*tag_names)\n        tag_names += disabled_tags\n        define_singleton_method(:disabled_tags) { tag_names }\n        prepend(Disabler)\n      end\n", "\n\n\n\n\n"),
    ]),
    ("liquid/tag/disabler.rb", &[("self.class.disabled_tags", "[]"), ("self.class.send(:disabled_tags)", "[]")]),
    ("liquid/tags/render.rb", &[
        ("    disable_tags \"include\"\n", "\n"),
        ("      render_tag(context, output)\n", "      context.with_disabled_tags([\"include\"]) { render_tag(context, output) }\n"),
    ]),
    // `respond_to?(:blank?)`, which Rails has every object answer.
    ("liquid/condition.rb", &[
        (
            "if right.respond_to?(left.method_name)\n          return right.send(left.method_name)\n        else\n          return nil\n        end",
            "return right.blank? if left.method_name == :blank?\n        return right.respond_to?(:empty?) ? right.empty? : nil\n\n\n",
        ),
        (
            "if left.respond_to?(right.method_name)\n          return left.send(right.method_name)\n        else\n          return nil\n        end",
            "return left.blank? if right.method_name == :blank?\n        return left.respond_to?(:empty?) ? left.empty? : nil\n\n\n",
        ),
    ]),
    // The caller's line is not known to a compiled program; the warning is given without it.
    ("liquid/deprecations.rb", &[
        ("caller_location = caller_locations(2, 1).first", ""),
        ("Warning.warn(\"[DEPRECATION] #{name} is deprecated. Use #{alternative} instead. Called from #{caller_location}\\n\")", "$stderr.puts(\"[DEPRECATION] #{name} is deprecated. Use #{alternative} instead.\")"),
    ]),
    ("lib/liquid.rb", &[
        ("singleton_class.send(:attr_accessor, :cache_classes)", "class << self; attr_accessor :cache_classes; end"),
        ("StringScanner.instance_methods.include?(:scan_byte)", "false"),
    ]),
    // matz/spinel#22070: a computed `send` in the same class is refused over this method's declared Integer. Delete once the pin has it.
    ("chunky_png/canvas.rb", &[
        (
            "assert_y!(y) && assert_width!(vector.length)",
            "assert_y!(y) && (width == vector.length || raise(ChunkyPNG::ExpectationFailed, \"The length of the vector (#{vector.length}) does not match the canvas width (#{width})!\"))",
        ),
        (
            "    def assert_width!(vector_length)\n      if width != vector_length\n        raise ChunkyPNG::ExpectationFailed,\n          \"The length of the vector (#{vector_length}) does not match the canvas width (#{width})!\"\n      end\n      true\n    end\n",
            "\n\n\n\n\n\n\n",
        ),
    ]),
    // Spinel refuses a `send` of a built name, and a `to_enum` of another method with arguments, in a tree that keeps them.
    ("chunky_png/chunk.rb", &[
        ("ChunkyPNG::Canvas.send(decode_method_name, c)", "case bit_depth when 16 then ChunkyPNG::Canvas.send(:decode_png_resample_16bit_value, c) when 8 then ChunkyPNG::Canvas.send(:decode_png_resample_8bit_value, c) when 4 then ChunkyPNG::Canvas.send(:decode_png_resample_4bit_value, c) when 2 then ChunkyPNG::Canvas.send(:decode_png_resample_2bit_value, c) when 1 then ChunkyPNG::Canvas.send(:decode_png_resample_1bit_value, c) else raise(NoMethodError, \"undefined method 'decode_png_resample_#{bit_depth}bit_value' for class ChunkyPNG::Canvas\") end"),
        ("ChunkyPNG::Canvas.send(:\"decode_png_resample_#{bit_depth}bit_value\", content.unpack(\"n\")[0])", "case bit_depth when 16 then ChunkyPNG::Canvas.send(:decode_png_resample_16bit_value, content.unpack(\"n\")[0]) when 8 then ChunkyPNG::Canvas.send(:decode_png_resample_8bit_value, content.unpack(\"n\")[0]) when 4 then ChunkyPNG::Canvas.send(:decode_png_resample_4bit_value, content.unpack(\"n\")[0]) when 2 then ChunkyPNG::Canvas.send(:decode_png_resample_2bit_value, content.unpack(\"n\")[0]) when 1 then ChunkyPNG::Canvas.send(:decode_png_resample_1bit_value, content.unpack(\"n\")[0]) else raise(NoMethodError, \"undefined method 'decode_png_resample_#{bit_depth}bit_value' for class ChunkyPNG::Canvas\") end"),
    ]),
    ("chunky_png/vector.rb", &[("to_enum(:each_edge, close)", "Enumerator.new { |y| each_edge(close) { |a, b| y.yield(a, b) } }")]),
    // matz/spinel#22085: a bare `include?(M)` is refused beside a class with an `include?` of its own. Delete once the pin has it.
    ("liquid/drop.rb", &[("if include?(Enumerable)", "if ancestors.include?(Enumerable)")]),
    // The bounds of a 64-bit Integer, written without the one past them that Spinel's has not.
    // matz/spinel#22086: `input_str[0...l]` is read as what `Dir[]` gives too. Delete that line once the pin has it.
    ("liquid/standardfilters.rb", &[
        ("input_str[0...l].concat(", "input_str.slice(0, l).concat("),
        ("-(1 << 63)", "-9223372036854775807 - 1"),
        ("(1 << 63) - 1", "9223372036854775807"),
    ]),
    // Whose `to_s` a Hash's class answers: Ruby's for the two classes an app's hashes are of.
    ("liquid/utils.rb", &[
        ("obj.class.instance_method(:to_s) == HASH_TO_S_METHOD", "[\"Hash\", \"ActiveSupport::HashWithIndifferentAccess\"].include?(obj.class.name)"),
        ("obj.class.instance_method(:inspect) == HASH_INSPECT_METHOD", "[\"Hash\", \"ActiveSupport::HashWithIndifferentAccess\"].include?(obj.class.name)"),
        ("collection.method(method_name).owner != Range.instance_method(method_name).owner", "!collection.instance_of?(Range)"),
    ]),
];

/// The text of a gem's file as the Spinel tree compiles it, where that is not as written.
pub(super) fn spinel_text(path: &std::path::Path, source: &[u8]) -> Option<Vec<u8>> {
    let (_, spellings) = RESPELLED.iter().find(|(file, _)| path.ends_with(file))?;
    let text = std::str::from_utf8(source).ok()?;
    let read = spellings.iter().fold(text.to_string(), |text, (written, read)| text.replace(written, read));
    (read != text).then(|| read.into_bytes())
}

/// A gem's class only one option of its calls reaches, and how an app writes that option or the class: jwt checks a token's certificate chain
/// for `x5c:` alone, with the revocation lists Spinel's openssl has not.
const BY_OPTION: &[(&str, &[&str])] = &[("JWT::X5cKeyFinder", &["x5c", "X5cKeyFinder"])];

/// A class of `BY_OPTION` whose option no file of the app names raises in place of its bodies, which go unreported; named, what
/// they need is reported as any code's.
pub(super) fn stub_unasked_classes(app: &mut App) {
    for (class, written) in BY_OPTION {
        let from_gem = |file: crate::span::FileId| app.source_path(file).is_some_and(super::absence_guards::is_source_gem_path);
        if !app.library_classes.iter().any(|c| c.name.0.as_str() == *class && c.methods().any(|m| from_gem(m.name_span.file)))
            || app.sources.iter().any(|file| !super::absence_guards::is_source_gem_path(&file.path) && written.iter().any(|w| file.text.contains(w)))
        {
            continue;
        }
        for lc in app.library_classes.iter_mut().filter(|c| c.name.0.as_str() == *class) {
            for m in lc.methods_mut() {
                let span = m.body.span;
                let mut class_ref = Expr::new(span, ExprNode::Const { path: vec![crate::ident::Symbol::from("NotImplementedError")] });
                class_ref.decisions |= crate::expr::GENERATED_CONST_REF;
                let error = Expr::new(span, ExprNode::Send {
                    recv: Some(class_ref),
                    method: crate::ident::Symbol::from("new"),
                    args: vec![Expr::new(span, ExprNode::Lit { value: Literal::Str { value: format!("{class}: no file of the app names `{}`", written[0]) } })],
                    block: None,
                    parenthesized: true,
                });
                m.body = Expr::new(span, ExprNode::Raise { value: error });
            }
        }
    }
}

/// jwt's key classes collect themselves (`def self.inherited(klass) = ::JWT::JWK.classes << klass`) and a loop over the list asks each
/// `klass.const_defined?('KTYS')`. No type here says an element is a class, so the loop asks that first; it always is one.
pub(super) fn guard_collected_classes(app: &mut App) {
    let from_gem: Vec<bool> = app.library_classes.iter().map(|c| {
        c.name.0.as_str() == "JWT::JWK" && c.methods().any(|m| app.source_path(m.name_span.file).is_some_and(super::absence_guards::is_source_gem_path))
    }).collect();
    for (lc, _) in app.library_classes.iter_mut().zip(from_gem).filter(|(_, gem)| *gem) {
        for m in lc.methods_mut().filter(|m| m.name.as_str() == "generate_mappings") {
            guard_const_defined(&mut m.body);
        }
    }
}

fn guard_const_defined(e: &mut Expr) {
    if let ExprNode::Send { recv: Some(recv), method, .. } = &*e.node
        && method.as_str() == "const_defined?"
        && matches!(&*recv.node, ExprNode::Var { .. })
    {
        let span = e.span;
        let mut class = Expr::new(span, ExprNode::Const { path: vec![crate::ident::Symbol::from("Class")] });
        class.decisions |= crate::expr::GENERATED_CONST_REF;
        let is_class = Expr::new(span, ExprNode::Send {
            recv: Some(recv.clone()),
            method: crate::ident::Symbol::from("is_a?"),
            args: vec![class],
            block: None,
            parenthesized: true,
        });
        let asked = e.clone();
        *e = Expr::new(span, ExprNode::BoolOp { op: crate::expr::BoolOpKind::And, surface: crate::expr::BoolOpSurface::Symbol, left: is_class, right: asked });
        return;
    }
    e.node.for_each_child_mut(&mut guard_const_defined);
}

/// What the evaluator does with a call on the routing mapper in place of recording it.
pub(super) enum RouterCall {
    /// Runs the call's block as though the call were not there.
    RunBlock,
}

/// `caller` is the program's method the call is made from, as (owner, name).
pub(super) fn router_call(known: &HashSet<String>, caller: Option<(&str, &str)>, method: &str, argv: &[Val]) -> Option<RouterCall> {
    // devise's `devise_scope` wraps its block in `constraints(lambda { |request| request.env["devise.mapping"] = …; true })`: always true, so the block runs where it stands and its routes take the constraint afterwards (`configured_superclass`), which then writes the env devise's controllers read.
    if known.contains("Devise")
        && caller == Some(("ActionDispatch::Routing::Mapper", "devise_scope"))
        && method == "constraints"
        && matches!(argv, [Val::Proc { .. }])
    {
        return Some(RouterCall::RunBlock);
    }
    None
}

/// What the hooks read off the app once.
#[derive(Default)]
pub(super) struct Facts {
    /// Each model's `devise :a, :b` modules, by class name.
    devise_models: HashMap<String, Vec<String>>,
    /// The options each model's `devise` calls pass (`unlock_strategy: :time`), which set that model's own config; `*` when one cannot be named.
    devise_configured: HashMap<String, HashSet<String>>,
    /// The `omniauth_providers: [:a, :b]` a model's own `devise` call writes as a literal.
    devise_providers: HashMap<String, Vec<String>>,
}

impl Facts {
    pub(super) fn of(app: &App) -> Self {
        let parents = app.class_parents();
        let calls = devise_calls(app);
        let mut own: HashMap<String, HashSet<String>> = HashMap::default();
        for (class, args) in &calls {
            let options = own.entry(class.to_string()).or_default();
            for arg in args.iter() {
                match &*arg.node {
                    ExprNode::Lit { value: Literal::Sym { .. } } => {}
                    ExprNode::Hash { entries, .. } => options.extend(entries.iter().map(|(key, _)| match &*key.node {
                        ExprNode::Lit { value: Literal::Sym { value } } => value.as_str().to_string(),
                        _ => "*".to_string(),
                    })),
                    _ => {
                        options.insert("*".to_string());
                    }
                }
            }
        }
        // A subclass's are its parent's too (`class_attribute`): chatwoot's `SuperAdmin < User` declares none of its own.
        let mut devise_configured = own.clone();
        for name in parents.keys() {
            for ancestor in crate::app::class_ancestors(&parents, name) {
                if let Some(inherited) = own.get(ancestor) {
                    devise_configured.entry(name.to_string()).or_default().extend(inherited.iter().cloned());
                }
            }
        }
        let mut devise_providers: HashMap<String, Vec<String>> = HashMap::default();
        for (class, args) in &calls {
            for arg in args.iter() {
                let ExprNode::Hash { entries, .. } = &*arg.node else { continue };
                for (key, value) in entries {
                    let ExprNode::Lit { value: Literal::Sym { value: k } } = &*key.node else { continue };
                    if k.as_str() != "omniauth_providers" {
                        continue;
                    }
                    // A later `omniauth_providers` replaces an earlier one, as the class attribute does; one not a
                    // literal list leaves nothing known.
                    let names: Option<Vec<String>> = match &*value.node {
                        ExprNode::Array { elements, .. } => elements
                            .iter()
                            .map(|e| match &*e.node {
                                ExprNode::Lit { value: Literal::Sym { value } } => Some(value.as_str().to_string()),
                                _ => None,
                            })
                            .collect(),
                        _ => None,
                    };
                    match names {
                        Some(names) => {
                            devise_providers.insert(class.to_string(), names);
                        }
                        None => {
                            devise_providers.remove(&class.to_string());
                        }
                    }
                }
            }
        }
        Facts { devise_models: devise_modules(&parents, &calls), devise_configured, devise_providers }
    }

    /// Whether `class`'s own `devise` calls set `option`, which then is not Devise's.
    fn sets_option(&self, class: &str, option: &str) -> bool {
        self.devise_configured.get(class).is_some_and(|set| set.contains(option) || set.contains("*"))
    }

    /// Whether `class_answer` may answer for `class`.
    pub(super) fn answers_for(&self, class: &str) -> bool {
        self.devise_models.contains_key(class.trim_start_matches("::"))
    }
}

/// Each class's `devise :a, :b` call, a model's or a library class's (a subclass with no table of its own), with its arguments.
fn devise_calls(app: &App) -> Vec<(&str, &[Expr])> {
    fn is_devise(e: &Expr) -> Option<&[Expr]> {
        match &*e.node {
            ExprNode::Send { recv: None, method, args, .. } if method.as_str() == "devise" => Some(args.as_slice()),
            _ => None,
        }
    }
    let mut out = Vec::new();
    for model in &app.models {
        for item in &model.body {
            if let crate::dialect::ModelBodyItem::Unknown { expr, .. } = item
                && let Some(args) = is_devise(expr)
            {
                out.push((model.name.0.as_str(), args));
            }
        }
    }
    for class in &app.library_classes {
        for call in class.calls() {
            if let Some(args) = is_devise(call) {
                out.push((class.name.0.as_str(), args));
            }
        }
    }
    // Not only the calls still standing: one whose body's mixins took its place (`configured_superclass::expand_model_mixin_macros`) declared the modules too.
    for (class, call) in &app.expanded_macro_calls {
        if let Some(args) = is_devise(call) {
            out.push((class.0.as_str(), args));
        }
    }
    out
}

/// Each class's modules as `Devise::Models#devise` reads them: its superclasses' first, as `devise_modules |=` keeps them.
fn devise_modules(parents: &HashMap<&str, Option<&str>>, calls: &[(&str, &[Expr])]) -> HashMap<String, Vec<String>> {
    let mut own: HashMap<&str, Vec<String>> = HashMap::default();
    for (class, args) in calls {
        let modules = own.entry(class).or_default();
        for arg in args.iter() {
            if let ExprNode::Lit { value: Literal::Sym { value } } = &*arg.node {
                modules.push(value.as_str().to_string());
            }
        }
    }
    let mut out: HashMap<String, Vec<String>> = HashMap::default();
    for name in parents.keys() {
        let mut chain: Vec<&str> = crate::app::class_ancestors(parents, name).collect();
        chain.reverse();
        chain.push(name);
        let mut modules: Option<Vec<String>> = None;
        for class in chain {
            if let Some(declared) = own.get(class) {
                modules.get_or_insert_with(Vec::new).extend(declared.iter().cloned());
            }
        }
        if let Some(modules) = modules {
            out.insert(name.to_string(), modules);
        }
    }
    out
}

/// A method of a gem's on the mapper whose routes, when it cannot run, are left out and reported, the rest of the call's still drawn.
pub(super) fn omits_on_failure(known: &HashSet<String>, owner: &str, name: &str) -> Option<&'static str> {
    // devise's OmniAuth callbacks: one route per provider `Devise.omniauth_configs` holds, which an app often sets from ENV at boot (mastodon's CAS, SAML and OIDC).
    (known.contains("Devise") && owner == "ActionDispatch::Routing::Mapper" && name == "devise_omniauth_callback")
        .then_some("devise_for: the OmniAuth callback routes are not drawn: they are one per provider the app configures, which is not known here")
}

/// A statement of a gem's routing method whose routes, when it cannot run, are left out and reported, the rest of the call's still drawn.
pub(super) fn omits_statement_on_failure(known: &HashSet<String>, statement: &Expr) -> Option<&'static str> {
    // devise_token_auth's OmniAuth routes: one of them redirects through a block that builds its URL per request, which no route table holds.
    let ExprNode::If { cond, .. } = &*statement.node else { return None };
    if !known.contains("DeviseTokenAuth") {
        return None;
    }
    (crate::emit::ruby::emit_expr(cond).starts_with("defined?(::OmniAuth)") && crate::emit::ruby::emit_expr(statement).contains("DeviseTokenAuth.omniauth_prefix"))
        .then_some("mount_devise_token_auth_for: the OmniAuth routes are not drawn: one redirects through a block that builds its URL per request")
}

/// Devise's mapping, as its controllers reach it: `request.env["devise.mapping"]`, which the `devise_scope`
/// constraint writes (`Devise.mappings[scope]`), is a `Devise::Mapping`, and its `to` is the class one of the
/// app's `devise` models is: Devise reads the mapping's class name back as a constant (`Devise::Getter`).
/// `Devise::ParameterSanitizer#sanitize(action)` answers the request's permitted `ActionController::Parameters`, as
/// Rails' `permit` does: its branches (`permissions.call(...)`, `permit_keys`) type nothing the analysis can follow,
/// and what reads it (`update_with_password(params)`'s `params[:password]`, `params.delete(:current_password)`) reads
/// Parameters, indifferently.
pub(super) fn devise_sanitized_params(app: &mut App) {
    let owner = crate::ident::ClassId(crate::ident::Symbol::from("Devise::ParameterSanitizer"));
    if !app.library_classes.iter().any(|c| c.name == owner && c.methods().any(|m| m.name.as_str() == "sanitize")) {
        return;
    }
    let parameters = crate::ty::Ty::Class { id: crate::ident::ClassId(crate::ident::Symbol::from("ActionController::Parameters")), args: vec![].into() };
    let sig = crate::ty::Ty::Fn(Box::new(crate::ty::FnTy {
        params: vec![crate::ty::Param { name: crate::ident::Symbol::from("action"), ty: std::sync::Arc::new(crate::ty::Ty::Sym), kind: crate::ty::ParamKind::Required }].into(),
        block: None,
        ret: std::sync::Arc::new(parameters),
        effects: crate::effect::EffectSet::default(),
    }));
    app.rbs_signatures.entry(owner).or_default().entry(crate::ident::Symbol::from("sanitize")).or_insert(sig);
}

pub(super) fn devise_mapping_types(app: &mut App) {
    if !app.library_classes.iter().any(|c| c.name.0.as_str() == "Devise::Mapping") {
        return;
    }
    let writes = crate::lower::route_guards::guards(&app.routes.entries).iter().any(|guard| {
        let mut found = false;
        visit(guard, &mut |e| {
            if let ExprNode::Send { method, args, .. } = &*e.node
                && method.as_str() == "[]="
                && matches!(args.first().map(|a| &*a.node), Some(ExprNode::Lit { value: Literal::Str { value } }) if value == "devise.mapping")
            {
                found = true;
            }
        });
        found
    });
    if !writes {
        return;
    }
    let facts = Facts::of(app);
    let mut models: Vec<String> = facts.devise_models.keys().cloned().collect();
    models.sort();
    if models.is_empty() {
        return;
    }
    // `Mapping#validatable?` is `self.modules.include?(:validatable)`, and a mapping's modules are its model's: where every
    // devise model answers alike, so does every mapping, as a constant the analysis can take a branch on.
    let all: Vec<&Vec<String>> = facts.devise_models.values().collect();
    // Not where a model's modules are not all named (`devise :database_authenticatable, *extra`).
    let named = models.iter().all(|m| !facts.devise_configured.get(m).is_some_and(|set| set.contains("*")));
    for lc in app.library_classes.iter_mut().filter(|c| named && c.name.0.as_str() == "Devise::Mapping") {
        for m in lc.methods_mut().filter(|m| m.receiver == crate::dialect::MethodReceiver::Instance && m.params.is_empty()) {
            let Some(module) = includes_module(&m.body) else { continue };
            let having = all.iter().filter(|modules| modules.iter().any(|x| x == &module)).count();
            if having == 0 || having == all.len() {
                let span = m.body.span;
                m.body = Expr::new(span, ExprNode::Lit { value: Literal::Bool { value: having > 0 } });
            }
        }
    }
    app.rack_env_writes.insert("devise.mapping".to_string(), "Devise::Mapping".to_string());
    let class_of = |m: &str| crate::ty::Ty::Class {
        id: crate::ident::ClassId(crate::ident::Symbol::from("Class")),
        args: vec![crate::ty::Ty::Class { id: crate::ident::ClassId(crate::ident::Symbol::from(m)), args: vec![].into() }].into(),
    };
    let to = match models.as_slice() {
        [one] => class_of(one),
        many => crate::ty::Ty::Union { variants: many.iter().map(|m| class_of(m)).collect::<Vec<_>>().into() },
    };
    let signature = crate::ty::Ty::Fn(Box::new(crate::ty::FnTy { params: Vec::new().into(), block: None, ret: to.into(), effects: Default::default() }));
    app.rbs_signatures
        .entry(crate::ident::ClassId(crate::ident::Symbol::from("Devise::Mapping")))
        .or_default()
        .entry(crate::ident::Symbol::from("to"))
        .or_insert(signature);
    // The mailer's actions are sent by name (`devise_mailer.send(notification, self, *args)` in `send_devise_notification`),
    // which no call site types: the record is a devise model's, the token a String, as Devise's modules pass them.
    let record = match models.as_slice() {
        [one] => crate::ty::Ty::Class { id: crate::ident::ClassId(crate::ident::Symbol::from(one.as_str())), args: vec![].into() },
        many => crate::ty::Ty::Union {
            variants: many.iter().map(|m| crate::ty::Ty::Class { id: crate::ident::ClassId(crate::ident::Symbol::from(m.as_str())), args: vec![].into() }).collect::<Vec<_>>().into(),
        },
    };
    // `DeviseController#resource` is `instance_variable_get(:"@#{resource_name}")`, the ivar a devise model's name spells.
    app.rbs_signatures
        .entry(crate::ident::ClassId(crate::ident::Symbol::from("DeviseController")))
        .or_default()
        .entry(crate::ident::Symbol::from("resource"))
        .or_insert(crate::ty::Ty::Fn(Box::new(crate::ty::FnTy { params: Vec::new().into(), block: None, ret: record.clone().into(), effects: Default::default() })));
    if let Some(mailer) = app.library_classes.iter().find(|c| c.name.0.as_str() == "Devise::Mailer") {
        let param = |name: &crate::ident::Symbol, ty: crate::ty::Ty, optional: bool| crate::ty::Param {
            name: name.clone(),
            ty: std::sync::Arc::new(ty),
            kind: if optional { crate::ty::ParamKind::Optional } else { crate::ty::ParamKind::Required },
        };
        let mut actions = Vec::new();
        for m in mailer.methods().filter(|m| m.receiver == crate::dialect::MethodReceiver::Instance) {
            let params: Vec<crate::ty::Param> = m.params.iter().map(|p| match p.name.as_str() {
                "record" => param(&p.name, record.clone(), p.default.is_some()),
                "token" => param(&p.name, crate::ty::Ty::Str, p.default.is_some()),
                _ => param(&p.name, crate::ty::Ty::Untyped, p.default.is_some()),
            }).collect();
            if m.params.first().is_some_and(|p| p.name.as_str() == "record") {
                actions.push((m.name.clone(), crate::ty::Ty::Fn(Box::new(crate::ty::FnTy { params: params.into(), block: None, ret: crate::ty::Ty::Untyped.into(), effects: Default::default() }))));
            }
        }
        let table = app.rbs_signatures.entry(crate::ident::ClassId(crate::ident::Symbol::from("Devise::Mailer"))).or_default();
        for (name, sig) in actions {
            table.entry(name).or_insert(sig);
        }
    }
}

/// Devise's `configure_warden!` hands Warden a block per mapping, which `Warden::Manager.serialize_into_session`
/// makes a `SessionSerializer` method with `define_method(name, &block)`: a body known only when it runs, which
/// Spinel cannot compile. The mappings are known here, so each is written as the method that block makes
/// (`user_serialize`, `user_deserialize`), and `configure_warden!` no longer hands the blocks over.
pub(super) fn unroll_warden_serializers(app: &mut App, mappings: &[(String, String)]) {
    if mappings.is_empty() || !app.library_classes.iter().any(|c| c.name.0.as_str() == "Warden::SessionSerializer") {
        return;
    }
    let mut src = String::from("class Warden::SessionSerializer\n");
    // `mapping.to` is the model class `class_name` names (`Devise.ref(class_name).get`).
    for (name, class) in mappings {
        src.push_str(&format!(
            "  def {name}_serialize(record)\n    {class}.serialize_into_session(record)\n  end\n\n  def {name}_deserialize(args)\n    {class}.serialize_from_session(*args)\n  end\n\n"
        ));
    }
    src.push_str("end\n");
    let parsed = super::prism::scope(|| super::ingest_library_classes(src.as_bytes(), "<warden serializers>")).0;
    let Ok(classes) = parsed else { return };
    let methods: Vec<_> = classes.into_iter().flat_map(|c| c.into_methods()).collect();
    let mut removed = false;
    for lc in app.library_classes.iter_mut().filter(|c| c.name.0.as_str() == "Devise") {
        for m in lc.methods_mut().filter(|m| m.receiver == crate::dialect::MethodReceiver::Class && m.name.as_str() == "configure_warden!") {
            removed |= drop_serializer_calls(&mut m.body);
        }
    }
    if !removed {
        return;
    }
    if let Some(serializer) = app.library_classes.iter_mut().find(|c| c.name.0.as_str() == "Warden::SessionSerializer") {
        serializer.add_methods(methods);
    }
}

/// `warden_config.serialize_into_session(…) { … }` and `serialize_from_session` dropped from a body, as statements.
/// A Devise view's `resource_name` (and `scope_name`) is `devise_mapping.name`, the mapping the request's route set:
/// where the app has one mapping, every request a Devise controller serves has that one, so the view's form spells
/// its name (`form_for(resource, as: resource_name, …)`, whose field prefix is lowered from a literal). With more,
/// the view is a `case resource_name` over the mappings, each arm the view with that mapping's name spelled.
pub(super) fn fold_devise_view_scope(app: &mut App, mappings: &[(String, String)]) {
    if mappings.is_empty() {
        return;
    }
    let app_defines = |m: &str, span: crate::span::Span| {
        matches!(m, "resource_name" | "scope_name") && !super::sources::path_of(span.file).is_some_and(|p| super::absence_guards::is_source_gem_path(&p))
    };
    // Not where the app answers it too (a helper that renders Devise's forms on its own pages): that answer is the app's.
    if app.library_classes.iter().any(|c| c.methods().any(|m| app_defines(m.name.as_str(), m.name_span)))
        || app.controllers.iter().any(|c| c.actions().any(|a| app_defines(a.name.as_str(), a.name_span)))
    {
        return;
    }
    // Devise's own controllers read it the same way (`send("current_#{resource_name}")`): every request they serve
    // carries the one mapping.
    if let [(name, _)] = mappings {
        for c in app.controllers.iter_mut().filter(|c| c.name.0.as_str().starts_with("Devise")) {
            for a in c.actions_mut() {
                fold_scope_reads(&mut a.body, name);
            }
        }
    }
    for view in app.views.iter_mut() {
        if let [(name, _)] = mappings {
            fold_scope_reads(&mut view.body, name);
            continue;
        }
        // Not an app's own view, which may read the name only in a branch a request without a mapping never takes: the case would read it first.
        if !devise_rendered(view.name.as_str(), mappings) || !reads_scope(&view.body) {
            continue;
        }
        let span = view.body.span;
        let mut arms: Vec<crate::expr::Arm> = mappings
            .iter()
            .map(|(name, _)| {
                let mut body = view.body.clone();
                fold_scope_reads(&mut body, name);
                crate::expr::Arm {
                    pattern: crate::expr::Pattern::Lit { value: Literal::Sym { value: crate::ident::Symbol::from(name.as_str()) } },
                    guard: None,
                    body,
                }
            })
            .collect();
        // Not a raise for a name no mapping has: every request a Devise controller serves carries one of them.
        if let Some(last) = arms.last_mut() {
            last.pattern = crate::expr::Pattern::Wildcard;
        }
        let scrutinee = Expr::new(span, ExprNode::Send { recv: None, method: crate::ident::Symbol::from("resource_name"), args: Vec::new(), block: None, parenthesized: false });
        view.body = Expr::new(span, ExprNode::Case { scrutinee, arms });
    }
}

/// A view only Devise's controllers render: its own `devise/…`, or a scoped one (`config.scoped_views`) under a
/// mapping's plural, in one of Devise's controllers' directories (`users/sessions/new`).
fn devise_rendered(view: &str, mappings: &[(String, String)]) -> bool {
    const CONTROLLERS: &[&str] = &["sessions", "registrations", "passwords", "confirmations", "unlocks", "omniauth_callbacks", "shared", "mailer"];
    // Not a mailer's view: a mailer has no request mapping for the case to read.
    if view.split('/').any(|dir| dir == "mailer") {
        return false;
    }
    if view.starts_with("devise/") {
        return true;
    }
    mappings.iter().any(|(name, _)| {
        let plural = crate::naming::pluralize(name);
        view.strip_prefix(&format!("{plural}/"))
            .and_then(|rest| rest.split('/').next())
            .is_some_and(|dir| CONTROLLERS.contains(&dir))
    })
}

fn reads_scope(e: &Expr) -> bool {
    let mut found = matches!(&*e.node, ExprNode::Send { recv: None, method, args, block: None, .. }
        if args.is_empty() && matches!(method.as_str(), "resource_name" | "scope_name"));
    e.node.for_each_child(&mut |c| found |= reads_scope(c));
    found
}

/// Devise's FailureApp names the route it sends a visitor to as `route(scope)`, `:"new_#{scope}_session_url"`, and
/// asks the router for it with `respond_to?` and `send`; an emitted program sends no name it learns at run time. With
/// one mapping the scope is that mapping's (another raises in `Devise.mappings[scope]` before), so the name is a literal.
///
/// The router it asks is `send(router_name)`, `Devise.available_router_name` (`router_name || :main_app`) where the
/// mapping names none: `main_app` while the app sets no `config.router_name`.
pub(super) fn fold_devise_failure_route(app: &mut App, mappings: &[(String, String)]) {
    if mappings.is_empty() {
        return;
    }
    let router_named = app.boot_program.iter().any(|e| sends(e, "router_name="));
    for lc in app.library_classes.iter_mut().filter(|c| c.name.0.as_str() == "Devise::FailureApp") {
        if !lc.methods().any(|m| m.receiver == crate::dialect::MethodReceiver::Instance && m.name.as_str() == "route") {
            continue;
        }
        for m in lc.methods_mut().filter(|m| m.receiver == crate::dialect::MethodReceiver::Instance && m.name.as_str() != "route") {
            match mappings {
                [(name, _)] => fold_route_local(&mut m.body, &format!("new_{name}_session_url")),
                _ => spread_route_local(&mut m.body, mappings),
            }
            if !router_named {
                fold_router_send(&mut m.body);
            }
        }
    }
}

/// `router_name ? send(router_name) : self` (Devise's `after_inactive_sign_up_path_for`, `signed_in_root_path`) and
/// `send(Devise.available_router_name)`, where the app names no router: a mapping's `router_name` is then nil, and
/// the available one `main_app`. An emitted program sends no name it learns at run time.
pub(super) fn fold_devise_unnamed_router(app: &mut App) {
    if app.boot_program.iter().any(|e| sends(e, "router_name=")) {
        return;
    }
    fn fold(e: &mut Expr) {
        e.node.for_each_child_mut(&mut |c| fold(c));
        if let ExprNode::If { cond, then_branch, else_branch } = &*e.node
            && matches!(&*cond.node, ExprNode::Var { name, .. } if name.as_str() == "router_name")
            && matches!(&*then_branch.node, ExprNode::Send { recv: None, method, args, .. }
                if method.as_str() == "send" && matches!(args.as_slice(), [a] if matches!(&*a.node, ExprNode::Var { name, .. } if name.as_str() == "router_name")))
        {
            *e = else_branch.clone();
            return;
        }
        if let ExprNode::Send { recv: None, method, args, block: None, .. } = &*e.node
            && method.as_str() == "send"
            && let [arg] = args.as_slice()
            && matches!(&*arg.node, ExprNode::Send { recv: Some(r), method, args, .. }
                if method.as_str() == "available_router_name" && args.is_empty()
                    && matches!(&*r.node, ExprNode::Const { path } if path.iter().filter(|p| !p.as_str().is_empty()).map(|p| p.as_str()).eq(["Devise"])))
        {
            *e.node = ExprNode::Send { recv: None, method: crate::ident::Symbol::from("main_app"), args: Vec::new(), block: None, parenthesized: false };
        }
    }
    for lc in app.library_classes.iter_mut().filter(|c| c.name.0.as_str().starts_with("Devise")) {
        for m in lc.methods_mut() {
            fold(&mut m.body);
        }
    }
    for c in app.controllers.iter_mut().filter(|c| c.name.0.as_str().starts_with("Devise")) {
        for a in c.actions_mut() {
            fold(&mut a.body);
        }
    }
}

/// The strategy a Devise OmniAuth provider's config stacks (`Devise::OmniAuth::Config#strategy_class`), as Devise finds
/// it: its `strategy_class:` option, else the strategy whose name ends with the camelized strategy name or whose
/// `option :name` is it (`find_strategy` over `OmniAuth.strategies`, the classes `OmniAuth::Strategy` was included in,
/// in load order), else `OmniAuth::Strategies::<Provider>`.
// Not evaluated: `OmniAuth.strategies` is filled by the module's `included` hook as each gem file loads, which the
// evaluation of the boot does not run. Nor `OmniAuth.config.camelizations` read: a strategy gem's `add_camelization`
// (omniauth-github's `GitHub`) is not, so its provider is found by the strategy's `option :name` alone.
pub(super) fn devise_strategy_class(app: &App, class: &str, ivars: &HashMap<String, Val>) -> Option<String> {
    if class.trim_start_matches("::") != "Devise::OmniAuth::Config" {
        return None;
    }
    if let Some(Val::Class(c)) = ivars.get("strategy_class") {
        return Some(c.trim_start_matches("::").to_string());
    }
    let text = |v: Option<&Val>| match v {
        Some(Val::Sym(s) | Val::Str(s)) => Some(s.clone()),
        _ => None,
    };
    let name = text(ivars.get("strategy_name"))?;
    let provider = text(ivars.get("provider"))?;
    let camelize = |word: &str| -> String {
        word.split('/')
            .map(|part| part.split('_').map(|w| {
                let mut c = w.chars();
                c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
            }).collect::<String>())
            .collect::<Vec<_>>()
            .join("::")
    };
    let wanted = camelize(&name);
    let named = |c: &crate::dialect::LibraryClass| {
        c.calls().any(|call| matches!(&*call.node, ExprNode::Send { recv: None, method, args, .. }
            if method.as_str() == "option" && matches!(args.as_slice(), [k, v]
                if matches!(&*k.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == "name")
                && (matches!(&*v.node, ExprNode::Lit { value: Literal::Str { value } } if *value == name)
                    || matches!(&*v.node, ExprNode::Lit { value: Literal::Sym { value } } if value.as_str() == name)))))
    };
    let found = app
        .library_classes
        .iter()
        .filter(|c| c.includes().any(|i| i.0.as_str().trim_start_matches("::") == "OmniAuth::Strategy"))
        .find(|c| c.name.0.as_str().ends_with(&wanted) || named(c));
    if let Some(c) = found {
        return Some(c.name.0.as_str().to_string());
    }
    let autoloaded = format!("OmniAuth::Strategies::{}", camelize(&provider));
    app.library_classes.iter().any(|c| c.name.0.as_str() == autoloaded).then_some(autoloaded)
}

/// `resource.respond_to?(:remember_me)` in Devise's own code (`Controllers::Rememberable#remember_me_is_active?`, which
/// the `:timeoutable` hook asks): Devise asks whether the model has a module by a method the module gives it, and its
/// resource is a model, so the answer is whether every Devise model has that module, or none does.
// Not left to the call: its receiver is not typed, so the gem shake keeps every method of that name the program
// defines (the Proxy's own `remember_me`), whose body calls the module's class methods no model defines.
pub(super) fn fold_devise_module_probes(app: &mut App) {
    let facts = Facts::of(app);
    if facts.devise_models.is_empty() {
        return;
    }
    let module_of: HashMap<String, String> = app
        .library_classes
        .iter()
        .filter_map(|c| c.name.0.as_str().strip_prefix("Devise::Models::").filter(|m| !m.contains("::")).map(|m| (c, m)))
        .flat_map(|(c, m)| {
            let module = crate::naming::snake_case(m);
            c.methods().filter(|d| d.receiver == crate::dialect::MethodReceiver::Instance).map(move |d| (d.name.as_str().to_string(), module.clone()))
        })
        .collect();
    let answer = |method: &str| -> Option<bool> {
        let module = module_of.get(method)?;
        let has = facts.devise_models.values().filter(|mods| mods.iter().any(|m| m == module)).count();
        if has == 0 {
            Some(false)
        } else if has == facts.devise_models.len() {
            Some(true)
        } else {
            None
        }
    };
    fn fold(e: &mut Expr, answer: &dyn Fn(&str) -> Option<bool>) {
        e.node.for_each_child_mut(&mut |c| fold(c, answer));
        if let ExprNode::Send { recv: Some(r), method, args, block: None, .. } = &*e.node
            && method.as_str() == "respond_to?"
            && matches!(&*r.node, ExprNode::Var { name, .. } if matches!(name.as_str(), "resource" | "record"))
            && let [arg] = args.as_slice()
            && let ExprNode::Lit { value: Literal::Sym { value } } = &*arg.node
            && let Some(known) = answer(value.as_str())
        {
            *e.node = ExprNode::Lit { value: Literal::Bool { value: known } };
        }
    }
    for lc in app.library_classes.iter_mut().filter(|c| c.name.0.as_str().starts_with("Devise::")) {
        for m in lc.methods_mut() {
            fold(&mut m.body, &answer);
        }
    }
}

/// A statement a routing method runs that the evaluation passes over, whose write the boot has to make as Rails' route
/// load did: Devise's `set_omniauth_path_prefix!(path_prefix)` sets `OmniAuth.config.path_prefix`, where each provider's
/// strategy answers its request and callback paths. The receiver's text and the method; the arguments are the call's.
pub(super) fn route_side_effect(known: &HashSet<String>, caller: Option<(&str, &str)>, statement: &Expr) -> Option<(&'static str, &'static str)> {
    (known.contains("Devise")
        && caller == Some(("ActionDispatch::Routing::Mapper", "devise_omniauth_callback"))
        && matches!(&*statement.node, ExprNode::Send { recv: None, method, args, .. } if method.as_str() == "set_omniauth_path_prefix!" && args.len() == 1))
        .then_some(("OmniAuth.config", "path_prefix="))
}

/// `Devise::TimeInflector.time_ago_in_words(t)` (`:confirmable`'s expiry message): the class only hands the call to an
/// instance that includes `ActionView::Helpers::DateHelper`, whose method the runtime carries as the view helper's.
// Not through the class: its `delegate` sits in `class << self` and forwards arguments, which the delegate expansion's
// zero-argument instance forwarders cannot spell.
pub(super) fn fold_devise_time_inflector(app: &mut App) {
    fn fold(e: &mut Expr) {
        e.node.for_each_child_mut(&mut |c| fold(c));
        if let ExprNode::Send { recv: Some(r), method, args, block: None, .. } = &mut *e.node
            && method.as_str() == "time_ago_in_words"
            && args.len() == 1
            && matches!(&*r.node, ExprNode::Const { path } if path.iter().filter(|p| !p.as_str().is_empty()).map(|p| p.as_str()).eq(["Devise", "TimeInflector"]))
        {
            let span = r.span;
            let mut helpers = Expr::new(span, ExprNode::Const { path: vec![crate::ident::Symbol::from("ActionView"), crate::ident::Symbol::from("ViewHelpers")] });
            helpers.decisions |= crate::expr::GENERATED_CONST_REF;
            *r = helpers;
        }
    }
    for lc in app.library_classes.iter_mut().filter(|c| c.name.0.as_str().starts_with("Devise")) {
        for m in lc.methods_mut() {
            fold(&mut m.body);
        }
    }
}

fn sends(e: &Expr, name: &str) -> bool {
    let mut found = matches!(&*e.node, ExprNode::Send { method, .. } if method.as_str() == name);
    e.node.for_each_child(&mut |c| found |= sends(c, name));
    found
}

// Not any `send(x)`: only the one naming the router (`router_name = Devise.mappings[scope].router_name || …`).
fn fold_router_send(e: &mut Expr) {
    if let ExprNode::Send { recv: None, method, args, block: None, .. } = &*e.node
        && method.as_str() == "send"
        && let [arg] = args.as_slice()
        && matches!(&*arg.node, ExprNode::Var { name, .. } if name.as_str() == "router_name")
    {
        *e.node = ExprNode::Send { recv: None, method: crate::ident::Symbol::from("main_app"), args: Vec::new(), block: None, parenthesized: false };
        return;
    }
    e.node.for_each_child_mut(&mut |c| fold_router_send(c));
}

fn is_route_call(e: &Expr) -> bool {
    matches!(&*e.node, ExprNode::Send { recv: None, method, args, block: None, .. } if method.as_str() == "route" && args.len() == 1)
}

// Not where the local is written twice: the read after the second write is not the route's name.
fn fold_route_local(body: &mut Expr, literal: &str) {
    let mut locals: Vec<crate::ident::Symbol> = Vec::new();
    let mut writes: Vec<crate::ident::Symbol> = Vec::new();
    collect_route_locals(body, &mut locals, &mut writes);
    locals.retain(|l| writes.iter().filter(|w| *w == l).count() == 1);
    replace_route_reads(body, &locals, literal);
}

// With more mappings, each call handed the route local (`context.respond_to?(route)`, `context.send(route, opts)`) is a
// `case scope` over them, the name each arm's: the scope is one of the mappings', as `Devise.mappings[scope]` holds.
fn spread_route_local(body: &mut Expr, mappings: &[(String, String)]) {
    let mut locals: Vec<crate::ident::Symbol> = Vec::new();
    let mut writes: Vec<crate::ident::Symbol> = Vec::new();
    collect_route_locals(body, &mut locals, &mut writes);
    locals.retain(|l| writes.iter().filter(|w| *w == l).count() == 1);
    if locals.is_empty() {
        return;
    }
    spread_calls(body, &locals, mappings);
}

fn spread_calls(e: &mut Expr, locals: &[crate::ident::Symbol], mappings: &[(String, String)]) {
    let hands_route = matches!(&*e.node, ExprNode::Send { args, .. }
        if args.iter().any(|a| matches!(&*a.node, ExprNode::Var { name, .. } if locals.contains(name))));
    if hands_route {
        let span = e.span;
        let mut arms: Vec<crate::expr::Arm> = mappings
            .iter()
            .map(|(name, _)| {
                let mut call = e.clone();
                replace_route_reads(&mut call, locals, &format!("new_{name}_session_url"));
                crate::expr::Arm {
                    pattern: crate::expr::Pattern::Lit { value: Literal::Sym { value: crate::ident::Symbol::from(name.as_str()) } },
                    guard: None,
                    body: call,
                }
            })
            .collect();
        // Not a raise for another scope: `Devise.mappings[scope]` has already raised for one no mapping has.
        if let Some(last) = arms.last_mut() {
            last.pattern = crate::expr::Pattern::Wildcard;
        }
        let scrutinee = Expr::new(span, ExprNode::Send { recv: None, method: crate::ident::Symbol::from("scope"), args: Vec::new(), block: None, parenthesized: false });
        *e = Expr::new(span, ExprNode::Case { scrutinee, arms });
        return;
    }
    e.node.for_each_child_mut(&mut |c| spread_calls(c, locals, mappings));
}

fn collect_route_locals(e: &Expr, locals: &mut Vec<crate::ident::Symbol>, writes: &mut Vec<crate::ident::Symbol>) {
    if let ExprNode::Assign { target: crate::expr::LValue::Var { name, .. }, value } = &*e.node {
        writes.push(name.clone());
        if is_route_call(value) {
            locals.push(name.clone());
        }
    }
    e.node.for_each_child(&mut |c| collect_route_locals(c, locals, writes));
}

fn replace_route_reads(e: &mut Expr, locals: &[crate::ident::Symbol], literal: &str) {
    let sym = || ExprNode::Lit { value: Literal::Sym { value: crate::ident::Symbol::from(literal) } };
    if is_route_call(e) {
        *e.node = sym();
        return;
    }
    if let ExprNode::Var { name, .. } = &*e.node
        && locals.contains(name)
    {
        *e.node = sym();
        return;
    }
    e.node.for_each_child_mut(&mut |c| replace_route_reads(c, locals, literal));
}

/// Devise 5's FailureApp takes its status from `ActionDispatch::Response.try(:rack_status_code, status) || Rack::Utils.status_code(status)`:
/// Rails' method only renames `:unprocessable_entity` or `:unprocessable_content` to the one the Rack knows without a warning, and
/// `Rack::Utils.status_code` answers 422 for both here.
pub(super) fn fold_devise_rack_status(app: &mut App) {
    fn fold(e: &mut Expr) {
        e.node.for_each_child_mut(&mut |c| fold(c));
        if let ExprNode::BoolOp { op: crate::expr::BoolOpKind::Or, left, right, .. } = &*e.node
            && let ExprNode::Send { recv: Some(r), method, args, block: None, .. } = &*left.node
            && method.as_str() == "try"
            && matches!(args.first().map(|a| &*a.node), Some(ExprNode::Lit { value: Literal::Sym { value } }) if value.as_str() == "rack_status_code")
            && matches!(&*r.node, ExprNode::Const { path } if path.iter().map(|p| p.as_str()).filter(|p| !p.is_empty()).eq(["ActionDispatch", "Response"]))
        {
            *e = right.clone();
        }
    }
    for lc in app.library_classes.iter_mut().filter(|c| c.name.0.as_str() == "Devise::FailureApp") {
        for m in lc.methods_mut() {
            fold(&mut m.body);
        }
    }
}

/// Devise's `rails/warden_compat.rb` reopens `Warden::Mixins::Common` after Warden has loaded (`devise.rb` requires
/// warden first and `devise/rails` last), so its `request` (an `ActionDispatch::Request` over the env, whose params
/// are Rails') and `reset_session!` are the ones Ruby keeps. The reopens are not held in load order, so Warden's own
/// definitions of those names are left out.
pub(super) fn devise_warden_compat(app: &mut App) {
    let compat = |m: &crate::dialect::MethodDef| super::sources::path_of(m.name_span.file).is_some_and(|p| p.ends_with("lib/devise/rails/warden_compat.rb"));
    let overridden: Vec<(crate::ident::Symbol, crate::dialect::MethodReceiver)> = app
        .library_classes
        .iter()
        .filter(|c| c.name.0.as_str() == "Warden::Mixins::Common")
        .flat_map(|c| c.methods().filter(|m| compat(m)).map(|m| (m.name.clone(), m.receiver)))
        .collect();
    if overridden.is_empty() {
        return;
    }
    for lc in app.library_classes.iter_mut().filter(|c| c.name.0.as_str() == "Warden::Mixins::Common") {
        lc.retain_methods(|m| compat(m) || !overridden.iter().any(|(n, r)| *n == m.name && *r == m.receiver));
    }
}

fn fold_scope_reads(e: &mut Expr, name: &str) {
    if let ExprNode::Send { recv: None, method, args, block: None, .. } = &*e.node
        && args.is_empty()
        && matches!(method.as_str(), "resource_name" | "scope_name")
    {
        *e.node = ExprNode::Lit { value: Literal::Sym { value: crate::ident::Symbol::from(name) } };
        return;
    }
    e.node.for_each_child_mut(&mut |c| fold_scope_reads(c, name));
}

fn drop_serializer_calls(e: &mut Expr) -> bool {
    let mut removed = false;
    if let ExprNode::Seq { exprs } = &mut *e.node {
        let before = exprs.len();
        exprs.retain(|x| !matches!(&*x.node, ExprNode::Send { method, block: Some(_), .. } if matches!(method.as_str(), "serialize_into_session" | "serialize_from_session")));
        removed |= exprs.len() != before;
    }
    e.node.for_each_child_mut(&mut |c| removed |= drop_serializer_calls(c));
    removed
}

/// `:x` of a `self.modules.include?(:x)` body.
fn includes_module(body: &Expr) -> Option<String> {
    let body = match &*body.node {
        ExprNode::Seq { exprs } if exprs.len() == 1 => &exprs[0],
        _ => body,
    };
    let ExprNode::Send { recv: Some(r), method, args, block: None, .. } = &*body.node else { return None };
    let ExprNode::Send { recv: inner, method: modules, args: none, .. } = &*r.node else { return None };
    if method.as_str() != "include?" || modules.as_str() != "modules" || !none.is_empty() || !inner.as_ref().is_none_or(|i| matches!(&*i.node, ExprNode::SelfRef)) {
        return None;
    }
    match args.as_slice() {
        [a] => match &*a.node {
            ExprNode::Lit { value: Literal::Sym { value } } => Some(value.to_string()),
            _ => None,
        },
        _ => None,
    }
}

/// What a gem's module answers about a model, where the answer is the Rails the compiler takes rather than the model:
/// devise's `Devise::Orm.active_record_51?(model)` picks its dirty-tracking methods by ActiveRecord's version,
/// and every Rails the compiler takes (7.0 on) is past 5.1.
pub(super) fn module_answer(facts: &Facts, class: &str, method: &str, argv: &[Val]) -> Option<Val> {
    match (class.trim_start_matches("::"), method, argv) {
        (module, method, [Val::Class(model)]) if asks_of_the_model(module, method) && facts.devise_models.contains_key(model.trim_start_matches("::")) => Some(Val::Bool(true)),
        _ => None,
    }
}

/// The module predicates [`module_answer`] answers of a model.
pub(super) fn asks_of_the_model(module: &str, method: &str) -> bool {
    matches!((module.trim_start_matches("::"), method), ("Devise::Orm", "active_record?" | "active_record_51?"))
}

/// [`module_answer`] for a concern's `included do` guard (`if Devise::Orm.active_record?(self)`), asked of the includer.
pub(super) fn includer_answer(facts: &Facts, module: &str, method: &str, includer: &str) -> Option<bool> {
    match module_answer(facts, module, method, &[Val::Class(includer.to_string())])? {
        Val::Bool(answer) => Some(answer),
        _ => None,
    }
}

/// What a class outside the library classes (a model) answers that a gem's macro gave it.
/// `all` is `Devise::ALL` as the evaluation holds it, the order `devise` keeps its modules in.
/// `config` reads a setting of the gem's (`Devise.unlock_strategy`).
/// An `Err` stops the evaluation with why: what the gem would answer is not known here.
pub(super) fn class_answer(facts: &Facts, class: &str, method: &str, argv: &[Val], all: Option<&[Val]>, config: &mut dyn FnMut(&str) -> Option<Val>) -> Option<Result<Val, String>> {
    // `Devise::Models#devise`, which Devise extends onto every model: it records the modules as `devise_modules`, sorted by `Devise::ALL`.
    let class = class.trim_start_matches("::");
    let modules = facts.devise_models.get(class)?;
    match (method, argv) {
        // `Devise::Models::Omniauthable::ClassMethods`: the model's providers are Devise's (`config.omniauth :github`) unless its own `devise` call names them.
        ("omniauth_providers", []) if modules.iter().any(|m| m == "omniauthable") && !facts.sets_option(class, "omniauth_providers") => config("omniauth_providers").map(Ok),
        // Its own call's list, where it writes one.
        ("omniauth_providers", []) if modules.iter().any(|m| m == "omniauthable") && facts.devise_providers.contains_key(class) => {
            Some(Ok(Val::Array(facts.devise_providers[class].iter().cloned().map(Val::Sym).collect())))
        }
        // `Devise::Models::Lockable::ClassMethods`: the model's `unlock_strategy` is Devise's unless its own `devise` call sets one.
        ("unlock_strategy_enabled?", [Val::Sym(strategy)]) if modules.iter().any(|m| m == "lockable") && !facts.sets_option(class, "unlock_strategy") => {
            let Val::Sym(set) = config("unlock_strategy")? else { return None };
            Some(Ok(Val::Bool(set == *strategy || set == "both")))
        }
        ("respond_to?", [Val::Sym(name), ..]) if matches!(name.as_str(), "devise" | "devise_modules") => Some(Ok(Val::Bool(true))),
        // Not with a module no `Devise.add_module` the evaluation ran registered (devise-two-factor's `:two_factor_authenticatable`): which routes it adds is that gem's.
        ("devise_modules", []) if all.is_none() => Some(Err("`Devise::ALL`, the modules gems register, is not known here".into())),
        ("devise_modules", []) if all.is_some_and(|all| modules.iter().any(|m| !all.iter().any(|a| matches!(a, Val::Sym(s) if s == m)))) => {
            let unknown: Vec<&str> = modules.iter().filter(|m| !all.is_some_and(|all| all.iter().any(|a| matches!(a, Val::Sym(s) if s == *m)))).map(String::as_str).collect();
            Some(Err(format!("`{class}` declares devise modules no gem read here registers (`:{}`)", unknown.join("`, `:"))))
        }
        ("devise_modules", []) => {
            let mut selected: Vec<String> = Vec::new();
            for m in modules {
                if !selected.contains(m) {
                    selected.push(m.clone());
                }
            }
            let rank = |m: &String| all.and_then(|all| all.iter().position(|a| matches!(a, Val::Sym(s) if s == m))).map_or(-1, |i| i as i64);
            selected.sort_by_key(rank);
            Some(Ok(Val::Array(selected.into_iter().map(Val::Sym).collect())))
        }
        _ => None,
    }
}

/// A statement of a gem's method the evaluation passes over without running it, and that writes nothing it reads.
pub(super) fn skips(known: &HashSet<String>, caller: Option<(&str, &str)>, statement: &Expr) -> bool {
    // `Devise.add_mapping`'s `@@helpers.each { |h| h.define_helpers(mapping) }`: each helper module `class_eval`s the mapping's controller helpers (`authenticate_user!`), which no route reads.
    known.contains("Devise")
        && caller == Some(("Devise", "add_mapping"))
        && matches!(&*statement.node, ExprNode::Send { method, block: Some(_), .. } if method.as_str() == "each")
        && crate::emit::ruby::emit_expr(statement).contains("define_helpers(mapping)")
}

/// A top-level statement that only registers its block for later, so replaying the files runs none of it.
/// `has_program_mixin_override(recv, op)` reports whether an explicit constant receiver overrides a mixin
/// method (e.g. `Settings::Base.include`) in the program, in which case write analysis must inspect it.
pub(super) fn registers_for_later_with(
    statement: &Expr,
    has_program_mixin_override: &dyn Fn(&str, &str) -> bool,
) -> bool {
    // Warden's `Manager.after_set_user { … }` and the other `Warden::Hooks`: each appends its block to a list Warden runs per request.
    let ExprNode::Send { recv: Some(recv), method, block, args, .. } = &*statement.node else { return false };
    let ExprNode::Const { path } = &*recv.node else { return false };
    let written: Vec<&str> = path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect();
    // `Warden::Strategies.add(:label, StrategyClass)`: Warden subclasses the class it is given and keeps it by label; nothing of it runs as it loads.
    if written == ["Warden", "Strategies"] && method.as_str() == "add" && block.is_none() {
        return matches!(args.as_slice(), [label, class] if matches!(&*label.node, ExprNode::Lit { value: Literal::Sym { .. } }) && matches!(&*class.node, ExprNode::Const { .. }));
    }
    // `ActiveSupport.on_load(:active_record) { extend Devise::Models }` (and similar ORM load hooks):
    // registers a pure mixin/require hook on a Rails base without mutating gem configuration state.
    if written == ["ActiveSupport"] && method.as_str() == "on_load" {
        if let Some(blk) = block
            && let [hook] = args.as_slice()
            && let ExprNode::Lit { value: Literal::Sym { value: hook_name } } = &*hook.node
            && let ExprNode::Lambda { params, rest_param: None, extra_params, block_param: None, body, .. } = &*blk.node
            && params.is_empty()
            && extra_params.is_empty()
        {
            fn hook_target_bases(hook: &str) -> Option<&'static [&'static str]> {
                match hook {
                    "active_record" => Some(&["ActiveRecord::Base"]),
                    "action_controller" => Some(&["ActionController::Base", "ActionController::API"]),
                    "action_controller_base" => Some(&["ActionController::Base"]),
                    "action_controller_api" => Some(&["ActionController::API"]),
                    "action_view" => Some(&["ActionView::Base"]),
                    "action_mailer" => Some(&["ActionMailer::Base"]),
                    "active_job" => Some(&["ActiveJob::Base"]),
                    "action_cable" => Some(&["ActionCable::Channel::Base", "ActionCable::Connection::Base"]),
                    "action_cable_channel" => Some(&["ActionCable::Channel::Base"]),
                    "action_cable_connection" => Some(&["ActionCable::Connection::Base"]),
                    "active_model" => Some(&["ActiveModel::Model"]),
                    _ => None,
                }
            }
            fn const_written(path: &[crate::ident::Symbol]) -> String {
                path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("::")
            }
            fn pure_mixin_stmt(
                e: &Expr,
                hook_bases: Option<&[&str]>,
                has_override: &dyn Fn(&str, &str) -> bool,
            ) -> bool {
                match &*e.node {
                    ExprNode::Seq { exprs } => exprs.iter().all(|s| pure_mixin_stmt(s, hook_bases, has_override)),
                    ExprNode::Send { recv: None, method, args, block: None, .. }
                        if matches!(method.as_str(), "extend" | "include" | "prepend") && !args.is_empty() =>
                    {
                        let Some(bases) = hook_bases else { return false };
                        bases.iter().all(|base| !has_override(base, method.as_str()))
                            && args.iter().all(|a| matches!(&*a.node, ExprNode::Const { .. }))
                    }
                    ExprNode::Send { recv: None, method, args, block: None, .. }
                        if matches!(method.as_str(), "require" | "require_relative") && args.len() == 1 =>
                    {
                        matches!(&*args[0].node, ExprNode::Lit { value: Literal::Str { .. } })
                    }
                    ExprNode::Send { recv: Some(r), method, args, block: None, .. }
                        if matches!(method.as_str(), "send" | "__send__") =>
                    {
                        let ExprNode::Const { path } = &*r.node else { return false };
                        let recv_name = const_written(path);
                        match args.as_slice() {
                            [op, target]
                                if matches!(&*target.node, ExprNode::Const { .. }) =>
                            {
                                let ExprNode::Lit { value: Literal::Sym { value: op_name } } = &*op.node else {
                                    return false;
                                };
                                matches!(op_name.as_str(), "extend" | "include" | "prepend")
                                    && !has_override(&recv_name, method.as_str())
                                    && !has_override(&recv_name, op_name.as_str())
                            }
                            _ => false,
                        }
                    }
                    ExprNode::Send { recv: Some(r), method, args, block: None, .. }
                        if matches!(method.as_str(), "extend" | "include" | "prepend") && !args.is_empty() =>
                    {
                        let ExprNode::Const { path } = &*r.node else { return false };
                        let recv_name = const_written(path);
                        !has_override(&recv_name, method.as_str())
                            && args.iter().all(|a| matches!(&*a.node, ExprNode::Const { .. }))
                    }
                    _ => false,
                }
            }
            if pure_mixin_stmt(body, hook_target_bases(hook_name.as_str()), has_program_mixin_override) {
                return true;
            }
        }
    }
    block.is_some()
        && written == ["Warden", "Manager"]
        && matches!(
            method.as_str(),
            "after_set_user" | "after_authentication" | "after_fetch" | "after_failed_fetch" | "before_failure" | "before_logout" | "on_request"
                | "prepend_after_set_user" | "prepend_after_authentication" | "prepend_after_fetch" | "prepend_before_failure" | "prepend_before_logout" | "prepend_on_request"
        )
}

#[cfg(test)]
pub(super) fn registers_for_later(statement: &Expr) -> bool {
    registers_for_later_with(statement, &|_, _| false)
}

/// What a statement passed over in a gem's method may write, when the gem's own contract bounds it tighter than its calls do.
/// `devise` are the locals that hold `Devise` itself where the statement runs; `writer` answers for a setter
/// Devise defines: `Ok` with the class variable it writes and nothing else (`def self.prefix=(v) @@prefix = v end`), `Err` for any other.
/// `yields_other` answers for a method Devise defines that only hands its block another object (`yields_another_object`).
/// `None` leaves the statement to the general analysis.
pub(super) fn confined_writes(
    known: &HashSet<String>,
    caller: Option<(&str, &str)>,
    statement: &Expr,
    devise: &HashSet<crate::ident::Symbol>,
    writer: &dyn Fn(&str) -> Option<Result<String, ()>>,
    yields_other: &dyn Fn(&str) -> bool,
    subconfig_writer: &dyn Fn(&str, &str) -> Option<String>,
) -> Option<HashSet<(String, bool, String)>> {
    // `set_omniauth_path_prefix!(path_prefix)` in Devise's OmniAuth routes: it checks or sets OmniAuth's `config.path_prefix` (a
    // `Singleton` whose defaults build a logger and an AuthHash), and nothing the routes read.
    if known.contains("Devise")
        && caller == Some(("ActionDispatch::Routing::Mapper", "devise_omniauth_callback"))
        && matches!(&*statement.node, ExprNode::Send { recv: None, method, .. } if method.as_str() == "set_omniauth_path_prefix!")
    {
        return Some(HashSet::from_iter([("OmniAuth::Configuration".to_string(), false, "path_prefix".to_string())]));
    }
    // `Devise.setup do |config| … end` (`yield self`): what it runs configures Devise. An app's `if ENV[…]` around a setting leaves that setting unsure.
    let is_devise = |p: &[crate::ident::Symbol]| p.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).eq(["Devise"]);
    let mut devise = devise.clone();
    // The call itself fails only by its block's last statement: each earlier one ran, or was passed over with what it names.
    let mut written = statement;
    let setup_call = match &*statement.node {
        ExprNode::Send { recv: Some(r), method, block: Some(b), .. } if method.as_str() == "setup" && matches!(&*r.node, ExprNode::Const { path } if is_devise(path)) => {
            if let ExprNode::Lambda { params, body, .. } = &*b.node {
                devise.extend(params.iter().cloned());
                written = match &*body.node {
                    ExprNode::Seq { exprs } => exprs.last().unwrap_or(body),
                    _ => body,
                };
            }
            true
        }
        _ => false,
    };
    if !known.contains("Devise") || !(caller == Some(("Devise", "setup")) || setup_call) {
        return None;
    }
    struct Walk<'a> {
        devise: &'a HashSet<crate::ident::Symbol>,
        known: &'a HashSet<String>,
        writer: &'a dyn Fn(&str) -> Option<Result<String, ()>>,
        yields_other: &'a dyn Fn(&str) -> bool,
        subconfig_writer: &'a dyn Fn(&str, &str) -> Option<String>,
        out: HashSet<(String, bool, String)>,
        general: bool,
        /// Locals the statement itself assigns, from what bounds it (`cas_options = {}`): calls on them reach nothing of the app's.
        fresh: HashSet<crate::ident::Symbol>,
    }
    impl Walk<'_> {
        fn is_devise_recv(&self, r: &Expr) -> bool {
            match &*r.node {
                ExprNode::Var { name, .. } => self.devise.contains(name),
                ExprNode::Const { path } => path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).eq(["Devise"]),
                _ => false,
            }
        }
        fn devise_subconfig_target(&self, recv: &Expr, setter: &str) -> Option<String> {
            let ExprNode::Send { recv: Some(r), method, args, block: None, .. } = &*recv.node else {
                return None;
            };
            if !args.is_empty() || !self.is_devise_recv(r) {
                return None;
            }
            (self.subconfig_writer)(method.as_str(), setter)
        }
        fn safe(&self, r: &Expr) -> bool {
            match &*r.node {
                ExprNode::Var { name, .. } => self.fresh.contains(name),
                // A framework's (`Rails.configuration.x`, `ENV`), whose methods write none of the program's.
                ExprNode::Const { path } => !self.known.contains(&path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("::")),
                ExprNode::Send { .. } | ExprNode::Lit { .. } | ExprNode::StringInterp { .. } | ExprNode::Array { .. } | ExprNode::Hash { .. } => true,
                _ => false,
            }
        }
        fn setting(&mut self, name: &str) {
            let tag = match name {
                "omniauth" => "@@omniauth_configs".to_string(),
                "warden" => "@@warden_config_blocks".to_string(),
                // Not by its name where Devise defines the setter: one of its own may keep another (`mailer=` writes `@@mailer_ref`). One defined
                // nowhere read here is a `mattr_accessor` of a gem or an initializer not read (mastodon's `ldap_*`, devise_pam's `pam_*`), as Devise's settings are.
                m if m.ends_with('=') => match (self.writer)(m) {
                    Some(Ok(cvar)) => cvar,
                    Some(Err(())) => "*".into(),
                    None => format!("@@{}", m.trim_end_matches('=')),
                },
                _ => "*".into(),
            };
            self.out.insert(("Devise".to_string(), true, tag));
        }
        fn visit(&mut self, e: &Expr) {
            match &*e.node {
                // Not run as the statement runs: a lambda handed to a setting (`setup: ->(env) { … }`), or the block `config.warden` keeps.
                ExprNode::Lambda { .. } => return,
                ExprNode::Send { recv: None, method, block: Some(_), args, .. } if args.is_empty() && matches!(method.as_str(), "lambda" | "proc") => return,
                // Not a setting of Devise's (devise-jwt's `config.jwt do |jwt| … end`): the block runs on what it is handed, and only what it writes through `config` is Devise's.
                ExprNode::Send { recv: Some(r), method, args, block: Some(b), .. } if self.is_devise_recv(r) && (self.yields_other)(method.as_str()) => {
                    for a in args {
                        self.visit(a);
                    }
                    match &*b.node {
                        ExprNode::Lambda { body, params, rest_param, .. } => {
                            self.fresh.extend(params.iter().chain(rest_param.iter()).cloned());
                            self.visit(body);
                        }
                        _ => self.general = true,
                    }
                    return;
                }
                ExprNode::Assign { target: LValue::Attr { recv, name }, value }
                    if let Some(target) = self.devise_subconfig_target(recv, &format!("{}=", name.as_str())) =>
                {
                    self.out.insert((target, true, "*".into()));
                    self.visit(value);
                    return;
                }
                ExprNode::Send { recv: Some(recv), method, args, block: None, .. }
                    if method.as_str().ends_with('=')
                        && args.len() == 1
                        && let Some(target) = self.devise_subconfig_target(recv, method.as_str()) =>
                {
                    self.out.insert((target, true, "*".into()));
                    self.visit(&args[0]);
                    return;
                }
                ExprNode::Send { recv: Some(r), method, args, block, .. } if self.is_devise_recv(r) => {
                    self.setting(method.as_str());
                    for a in args {
                        self.visit(a);
                    }
                    if let Some(b) = block {
                        self.visit(b);
                    }
                    return;
                }
                ExprNode::Assign { target: LValue::Attr { recv, name }, value } | ExprNode::OpAssign { target: LValue::Attr { recv, name }, value, .. } if self.is_devise_recv(recv) => {
                    self.setting(&format!("{}=", name.as_str()));
                    self.visit(value);
                    return;
                }
                // Not a form whose writes the settings named bound: `config` handed on or aliased, a write to anything else, a call of the app's.
                ExprNode::Var { name, .. } if self.devise.contains(name) => self.general = true,
                ExprNode::MultiAssign { .. } => self.general = true,
                ExprNode::Assign { target: LValue::Var { name, .. }, value } if !name.as_str().starts_with("@@") && !name.as_str().starts_with('$') => {
                    self.visit(value);
                    // Not fresh when it holds what it was handed (`target = Devise`, `t = outer`): calls through it reach the app's.
                    if self.safe(value) {
                        self.fresh.insert(name.clone());
                    } else {
                        self.general = true;
                    }
                    return;
                }
                ExprNode::Assign { target: LValue::Index { recv, .. } | LValue::Attr { recv, .. }, .. } | ExprNode::OpAssign { target: LValue::Index { recv, .. } | LValue::Attr { recv, .. }, .. }
                    if matches!(&*recv.node, ExprNode::Var { name, .. } if self.fresh.contains(name)) => {}
                ExprNode::Assign { target, .. } | ExprNode::OpAssign { target, .. } if !matches!(target, LValue::Var { name, .. } if !name.as_str().starts_with("@@") && !name.as_str().starts_with('$')) => self.general = true,
                ExprNode::Send { recv: None, method, .. } if !matches!(method.as_str(), "lambda" | "proc" | "raise" | "require" | "require_relative" | "format" | "sprintf") => self.general = true,
                ExprNode::Send { recv: Some(r), .. } if !self.safe(r) => self.general = true,
                ExprNode::MethodRef { .. } => self.general = true,
                _ => {}
            }
            // A block attached to a call runs with it (`hosts.each { |h| config.host = h }`): its body is walked, not passed over as a value lambda is.
            if let ExprNode::Send { recv, args, block, .. } = &*e.node {
                if let Some(r) = recv {
                    self.visit(r);
                }
                for a in args {
                    self.visit(a);
                }
                if let Some(b) = block {
                    match &*b.node {
                        // Not the app's objects: what a call on a safe receiver yields (`split(",").map(&:strip)`).
                        ExprNode::Lambda { body, params, rest_param, .. } => {
                            self.fresh.extend(params.iter().chain(rest_param.iter()).cloned());
                            self.visit(body);
                        }
                        _ => self.visit(b),
                    }
                }
                return;
            }
            e.node.for_each_child(&mut |c| self.visit(c));
        }
    }
    let mut walk = Walk { devise: &devise, known, writer, yields_other, subconfig_writer, out: HashSet::default(), general: false, fresh: HashSet::default() };
    walk.visit(written);
    (!walk.general).then_some(walk.out)
}

/// A bare `add_module(…)` in a `module Devise` body, as the call on `Devise` it is: a module body is otherwise the library walk's and runs nothing here.
pub(super) fn module_body_registration(module: &str, call: &Expr) -> Option<Expr> {
    let ExprNode::Send { recv: None, method, args, block: None, parenthesized } = &*call.node else { return None };
    (module == "Devise" && method.as_str() == "add_module").then(|| {
        let recv = Expr::new(call.span, ExprNode::Const { path: vec![crate::ident::Symbol::from("Devise")] });
        Expr::new(call.span, ExprNode::Send { recv: Some(recv), method: method.clone(), args: args.clone(), block: None, parenthesized: *parenthesized })
    })
}

/// A method body that is only `yield(Some::Constant.reader)`, as devise-jwt's `def self.jwt; yield(Devise::JWT.config); end`:
/// it writes nothing, and its block is handed an object read off another constant, not the receiver.
pub(super) fn yields_another_object(body: &Expr) -> bool {
    let only = match &*body.node {
        ExprNode::Seq { exprs } if exprs.len() == 1 => &exprs[0],
        _ => body,
    };
    let ExprNode::Yield { args } = &*only.node else { return false };
    let [arg] = args.as_slice() else { return false };
    let ExprNode::Send { recv: Some(r), args: given, block: None, .. } = &*arg.node else { return false };
    let ExprNode::Const { path } = &*r.node else { return false };
    given.is_empty() && !path.iter().map(|s| s.as_str()).filter(|s| !s.is_empty()).eq(["Devise"])
}

/// What one `devise_for` left in the evaluation for `Devise::Controllers::UrlHelpers.generate_helpers!`.
#[derive(Clone, Debug)]
pub(super) struct DeviseUrlFacts {
    /// `Devise::URL_HELPERS`: each route module and the actions it names a helper for (`nil` is none).
    pub modules: Vec<(String, Vec<Option<String>>)>,
    pub mappings: Vec<DeviseMapping>,
}

#[derive(Clone, Debug)]
pub(super) struct DeviseMapping {
    pub name: String,
    pub class_name: String,
    pub used_helpers: Vec<String>,
}

/// Reads `Devise::URL_HELPERS` and `Devise.mappings` as the evaluation left them. `router_of` answers a mapping's `@router_name`,
/// the context the generated helper would send to; `Err` names what cannot be written down.
pub(super) fn devise_url_facts(url_helpers: Option<&Val>, mappings: Option<&Val>, ivar: &dyn Fn(usize, &str) -> Option<Val>) -> Result<DeviseUrlFacts, String> {
    let Some(Val::Hash(helpers)) = url_helpers else { return Err("`Devise::URL_HELPERS` was not read".into()) };
    let mut modules = Vec::new();
    for (key, actions) in helpers {
        let Val::Sym(module) = key else { return Err(format!("`Devise::URL_HELPERS` has the key {key:?}")) };
        let Val::Array(actions) = actions else { return Err(format!("`Devise::URL_HELPERS[:{module}]` is not a list")) };
        let mut names = Vec::new();
        for action in actions {
            names.push(match action {
                Val::Nil => None,
                Val::Sym(a) | Val::Str(a) => Some(a.clone()),
                other => return Err(format!("`Devise::URL_HELPERS[:{module}]` holds {other:?}")),
            });
        }
        modules.push((module.clone(), names));
    }
    let Some(Val::Hash(entries)) = mappings else { return Err("`Devise.mappings` was not read".into()) };
    let mut rows = Vec::new();
    for (key, value) in entries {
        let (Val::Sym(name), Val::Obj(id)) = (key, value) else { return Err(format!("`Devise.mappings` holds {key:?}")) };
        // `send(router_name)`: a helper of another router's, which `RouteHelpers` does not hold.
        match ivar(*id, "router_name") {
            None | Some(Val::Nil) => {}
            Some(_) => return Err(format!("mapping `{name}` names a `router_name`")),
        }
        let Some(Val::Str(class_name)) = ivar(*id, "class_name") else { return Err(format!("mapping `{name}`'s class is not read")) };
        let Some(Val::Array(used)) = ivar(*id, "used_helpers") else { return Err(format!("mapping `{name}`'s `used_helpers` are not read")) };
        let mut used_helpers = Vec::new();
        for helper in used {
            let Val::Sym(helper) = helper else { return Err(format!("mapping `{name}` uses the helper {helper:?}")) };
            used_helpers.push(helper);
        }
        rows.push(DeviseMapping { name: name.clone(), class_name, used_helpers });
    }
    Ok(DeviseUrlFacts { modules, mappings: rows })
}

/// The keys `url_for` takes for itself rather than the query, which the helpers below do not write.
const DEVISE_URL_RESERVED: &str = "format anchor only_path host protocol port domain subdomain tld_length trailing_slash script_name user password params routing_type use_route original_script_name relative_url_root";

/// `RouteHelpers` methods standing for what `generate_helpers!` defines: `new_session_path(resource_or_scope, *args)` calling
/// `new_user_session_path(*args)`. Written against the program's own routes, since the runtime holds no `Devise.mappings` and no routes proxy.
/// `routes` maps each helper the routes draw to the segments it needs.
///
/// Every name of `URL_HELPERS` gets one, used by a mapping or not: Devise's shared views call `new_password_path` behind
/// `devise_mapping.recoverable?`, and Rails, which never defines the unused ones, raises `NoMethodError` only if the call is reached, as these do.
/// A route of the same name keeps its own helper, as it does in Rails, where the routes module sits nearer than Devise's in a controller's ancestors.
pub(super) fn devise_url_helpers_source(facts: &DeviseUrlFacts, routes: &HashMap<String, usize>) -> String {
    let mut out = String::new();
    out.push_str("def self.devise_scope_of(obj)\n  return obj.to_sym if obj.is_a?(String) || obj.is_a?(Symbol)\n  if obj.is_a?(Class)\n");
    for m in &facts.mappings {
        out.push_str(&format!("    return :{} if obj <= ::{}\n", m.name, m.class_name));
    }
    out.push_str("  else\n");
    for m in &facts.mappings {
        out.push_str(&format!("    return :{} if obj.is_a?(::{})\n", m.name, m.class_name));
    }
    out.push_str("  end\n  raise \"Could not find a valid mapping for #{obj.inspect}\"\nend\n\n");
    out.push_str(&format!(
        "def self.devise_path_with(path, params)\n  return path if params.nil?\n  raise ArgumentError, \"a positional argument to a Devise url helper is not supported\" unless params.is_a?(Hash)\n  params.each_key {{ |key| raise ArgumentError, \"`#{{key}}:` on a Devise url helper is not supported\" if %w[{DEVISE_URL_RESERVED}].include?(key.to_s) }}\n  path + RouteHelpers.query_suffix(params)\nend\n\n"
    ));
    // Devise's FailureApp answers Warden with `main_app.send(route(scope), opts)` (`fold_devise_failure_route`), and
    // Rails' `main_app` answers each `_url` helper; the nil options it passes Rails' url_for skips, and a `script_name:`
    // (`RAILS_RELATIVE_URL_ROOT`) leads the path.
    for m in &facts.mappings {
        let path = format!("new_{}_session_path", m.name);
        if routes.get(&path) == Some(&0) {
            out.push_str(&format!(
                "def self.new_{name}_session_url(options = nil)\n  given = options.nil? ? nil : options.reject {{ |_, value| value.nil? }}\n  script = given.nil? ? nil : given.delete(:script_name)\n  Rails.application.request_url_protocol + Rails.application.request_url_host + script.to_s.chomp(\"/\") + RouteHelpers.devise_path_with(RouteHelpers.{path}, given)\nend\n\n",
                name = m.name
            ));
        }
    }
    for (module, actions) in &facts.modules {
        for action in actions {
            let prefix = action.as_ref().map_or(String::new(), |a| format!("{a}_"));
            let name = format!("{prefix}{module}_path");
            if routes.contains_key(&name) {
                continue;
            }
            let mut arms = String::new();
            for m in &facts.mappings {
                let target = format!("{prefix}{}_{module}_path", m.name);
                if !m.used_helpers.iter().any(|h| h == module) {
                    continue;
                }
                let Some(segments) = routes.get(&target) else { continue };
                // A statement of its own: as the argument of a call, `raise` would take `params` for its backtrace.
                if *segments == 0 {
                    arms.push_str(&format!("  return RouteHelpers.devise_path_with(RouteHelpers.{target}, params) if scope == :{}\n", m.name));
                } else {
                    arms.push_str(&format!("  raise ArgumentError, \"`{target}` needs its {segments} path segment(s), which a Devise url helper does not pass\" if scope == :{}\n", m.name));
                }
            }
            out.push_str(&format!(
                "def self.{name}(resource_or_scope, params = nil)\n  scope = RouteHelpers.devise_scope_of(resource_or_scope)\n{arms}  raise NoMethodError, \"undefined method '{prefix}#{{scope}}_{module}_path'\"\nend\n\n"
            ));
        }
    }
    // `Devise::OmniAuth::UrlHelpers`, which Devise's engine includes once a provider is configured: the mapping's
    // `"#{scope}_#{provider}_omniauth_authorize_path"` (and `_callback_`), one arm per provider route drawn.
    for kind in ["authorize", "callback"] {
        let mut arms = String::new();
        for m in &facts.mappings {
            let prefix = format!("{}_", m.name);
            let suffix = format!("_omniauth_{kind}_path");
            let mut providers: Vec<&str> = routes
                .iter()
                .filter(|(name, segments)| **segments == 0 && name.starts_with(&prefix) && name.ends_with(&suffix))
                .map(|(name, _)| &name[prefix.len()..name.len() - suffix.len()])
                .filter(|p| !p.is_empty())
                .collect();
            providers.sort_unstable();
            for provider in providers {
                arms.push_str(&format!(
                    "  return RouteHelpers.devise_path_with(RouteHelpers.{}{provider}{suffix}, params) if scope == :{} && provider.to_s == \"{provider}\"\n",
                    prefix, m.name
                ));
            }
        }
        if arms.is_empty() {
            continue;
        }
        out.push_str(&format!(
            "def self.omniauth_{kind}_path(resource_or_scope, provider, params = nil)\n  scope = RouteHelpers.devise_scope_of(resource_or_scope)\n{arms}  raise NoMethodError, \"undefined method '#{{scope}}_#{{provider}}_omniauth_{kind}_path'\"\nend\n\n"
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_route_needing_segments_raises_as_its_own_statement() {
        let facts = DeviseUrlFacts {
            modules: vec![("session".to_string(), vec![Some("new".to_string())])],
            mappings: vec![DeviseMapping { name: "user".to_string(), class_name: "User".to_string(), used_helpers: vec!["session".to_string()] }],
        };
        let routes = HashMap::from_iter([("new_user_session_path".to_string(), 1)]);
        let source = devise_url_helpers_source(&facts, &routes);
        assert!(source.contains("\n  raise ArgumentError, \"`new_user_session_path` needs its 1 path segment(s), which a Devise url helper does not pass\" if scope == :user\n"), "{source}");
        assert!(!source.contains("devise_path_with(raise"), "{source}");
    }

    #[test]
    fn on_load_pure_mixin_hooks_register_for_later_only_when_pure() {
        let parse_stmt = |src: &str| {
            let mut classes = crate::ingest::ingest_library_classes(
                format!("module OnLoadProbe\n  def self.run\n    {src}\n  end\nend\n").as_bytes(),
                "on_load_probe.rb",
            )
            .expect("parse on_load probe");
            classes.remove(0).take_methods().remove(0).body
        };
        assert!(registers_for_later(&parse_stmt(
            "ActiveSupport.on_load(:active_record) { extend Foo::Models }"
        )));
        assert!(registers_for_later(&parse_stmt(
            "ActiveSupport.on_load(:action_controller) { include Foo::Helpers; require \"foo/bar\" }"
        )));
        assert!(registers_for_later(&parse_stmt(
            "ActiveSupport.on_load(:active_record) { Foo::Base.send(:include, Foo::Ext) }"
        )));
        assert!(!registers_for_later(&parse_stmt(
            "ActiveSupport.on_load(:active_record) { Foo.secret = \"x\" }"
        )));
        assert!(!registers_for_later(&parse_stmt(
            "ActiveSupport.on_load(:active_record) { extend compute_mod() }"
        )));
        assert!(!registers_for_later_with(
            &parse_stmt("ActiveSupport.on_load(:action_controller) { Settings::Base.include Settings::Extension }"),
            &|recv, op| recv == "Settings::Base" && op == "include",
        ));
        assert!(!registers_for_later_with(
            &parse_stmt("ActiveSupport.on_load(:action_controller) { include Settings::Extension }"),
            &|recv, op| recv == "ActionController::Base" && op == "include",
        ));
        assert!(!registers_for_later(&parse_stmt(
            "ActiveSupport.on_load(:custom_unknown_hook) { include Settings::Extension }"
        )));
    }
}

fn visit(e: &Expr, f: &mut dyn FnMut(&Expr)) {
    f(e);
    e.node.for_each_child(&mut |c| visit(c, f));
}

/// The keys a gem's `method_missing` class documents, read as attributes (`auth.info.email`), and what each holds:
/// OmniAuth's Auth Hash Schema (`OmniAuth::AuthHash`, whose `regular_writer` makes `info` an InfoHash, and hashie's
/// `convert_value` makes a nested Hash the class itself). `Some` for a value that may be nil; the `?` and `=` forms follow.
// Not inferred from the writes: `auth.info = info` stores a Hash that the writer converts, which the analysis does not follow.
pub(crate) fn method_missing_readers() -> &'static [(&'static str, &'static [(&'static str, &'static str)])] {
    &[
        (
            "OmniAuth::AuthHash",
            &[("provider", "String"), ("uid", "String"), ("info", "OmniAuth::AuthHash::InfoHash"), ("credentials", "OmniAuth::AuthHash?"), ("extra", "OmniAuth::AuthHash?")],
        ),
        (
            "OmniAuth::AuthHash::InfoHash",
            &[
                ("email", "String?"), ("nickname", "String?"), ("first_name", "String?"), ("last_name", "String?"),
                ("location", "String?"), ("description", "String?"), ("image", "String?"), ("phone", "String?"),
            ],
        ),
    ]
}

/// A class macro this file writes the methods of, which the class-macro expansion leaves as a call (view_component's
/// `renders_one` / `renders_many`, [`view_component_slots`]).
pub(super) fn macro_written_by_hook(lineage: &[crate::ident::ClassId], method: &str) -> bool {
    matches!(method, "renders_one" | "renders_many") && lineage.iter().any(|c| c.0.as_str() == "ViewComponent::Base")
}

/// Where [`view_component_templates`] writes the gem's methods it replaces.
const VIEW_COMPONENT_HOOK: &str = "(roundhouse)/view_component.rb";

/// view_component compiles a component's template when it first renders (`Compiler#compile`, through
/// `ActionView::Template` and a `class_eval` of the template's Ruby), which no compiled tree can do. The templates are
/// compiled here instead, each into its component's `call`, as an inline component writes it; the gem's compiler then
/// only registers the component, and `render_template_for` calls `call`. `Base.inherited` is the gem's without the
/// per-child `render_template_for` it `class_eval`s for a compiler that redefines it, which this one does not, and
/// without the source location where a tree has no caller locations (Spinel's): the identifier and virtual path only
/// name the sidecar files (translations, previews) the compiled templates no longer read.
/// `renders_one` / `renders_many` only check and register the slot: its methods are written per component
/// ([`view_component_slots`]), where the gem `define_method`s them as it runs. A variant or another format's template
/// (`foo_component.html+phone.erb`) is not compiled. A polymorphic slot (`types:`) and `use_helpers` are not
/// supported: the gem `define_method`s / `class_eval`s a name built as it runs, so they raise here, and a component
/// using either is reported (`use_helpers` by the class-macro expansion).
pub(super) fn view_component_templates<V: crate::vfs::Vfs + ?Sized>(app: &mut App, vfs: &V) {
    if !app.library_classes.iter().any(|c| c.name.0.as_str() == "ViewComponent::Base") {
        return;
    }
    // Not the drained registry as it is: a file registered here would take the id of one of the app's (FileId(1) is
    // config/application.rb), and its spans would read that file's lines and constants.
    super::sources::resume(&app.sources);
    compile_components(app, vfs);
    // Not kept in the app's sources: another file there is one the index has not read, and the analysis would index
    // them all again; the generated files' constants read the program's classes instead.
    super::sources::drain();
}

fn compile_components<V: crate::vfs::Vfs + ?Sized>(app: &mut App, vfs: &V) {
    let indexed = app.sources.len();
    // ViewComponent 4.x prefixed its internal class/slot methods with `__vc_`
    // and removed `config.view_component_path` (using `child.name&.underscore`
    // for `virtual_path`). Detect 4.x by the presence of `Base.__vc_compile`.
    let is_v4 = app.library_classes.iter().any(|c| {
        c.name.0.as_str() == "ViewComponent::Base"
            && c.methods()
                .any(|m| m.receiver == crate::dialect::MethodReceiver::Class && m.name.as_str() == "__vc_compile")
    });
    // Not `child.name` in `inherited`, as the gem has it: any gem's own `name` that may change a class would leave every
    // component's constructor unknown.
    let hook = if is_v4 {
        "module ViewComponent\n  class Compiler\n    def compile(raise_errors: false, force: false)\n      return if compiled? && !force\n      return if @component == ViewComponent::Base\n      @component.__vc_validate_initialization_parameters! if raise_errors\n      @component.__vc_register_default_slots\n      @component.__vc_build_i18n_backend\n      CompileCache.register(@component)\n      @component.after_compile if @component.respond_to?(:after_compile)\n    end\n  end\n\n  module CacheDigest\n    def self.install!\n      nil\n    end\n  end\n\n  class Base\n    def render_template_for(variant = nil, format = nil)\n      call\n    end\n\n    def self.inherited(child)\n      __vc_compile\n      location = caller_locations(1, 10).to_a.reject { |l| l.base_label == \"inherited\" }.first\n      child.identifier = location.nil? ? nil : location.path\n      child.with_collection_parameter __vc_provided_collection_parameter\n      child.registered_slots = registered_slots.clone\n      super\n    end\n\n    def self.virtual_path\n      @virtual_path ||= name ? name.underscore : nil\n    end\n\n    def self.renders_one(slot_name, callable = nil)\n      __vc_validate_singular_slot_name(slot_name)\n      __vc_validate_plural_slot_name(ActiveSupport::Inflector.pluralize(slot_name).to_sym)\n      __vc_register_slot(slot_name, collection: false, callable: callable)\n    end\n\n    def self.renders_many(slot_name, callable = nil)\n      __vc_validate_plural_slot_name(slot_name)\n      __vc_validate_singular_slot_name(ActiveSupport::Inflector.singularize(slot_name).to_sym)\n      __vc_register_slot(slot_name, collection: true, callable: callable)\n    end\n\n    def self.__vc_define_slot(slot_name, collection:, callable:)\n      slot = {collection: collection}\n      return slot unless callable\n      if callable.is_a?(Module) && callable.method_defined?(:render_in)\n        slot[:renderable] = callable\n      elsif callable.is_a?(String)\n        slot[:renderable_class_name] = callable\n      elsif callable.respond_to?(:call)\n        slot[:renderable_function] = slot_name\n      else\n        raise(InvalidSlotDefinitionError)\n      end\n      slot\n    end\n\n    def self.__vc_register_polymorphic_slot(slot_name, types, collection:)\n      raise NotImplementedError, \"roundhouse: polymorphic slots are not supported\"\n    end\n\n    def self.use_helper(helper_method, from: nil, prefix: false)\n      raise NotImplementedError, \"roundhouse: use_helpers is not supported\"\n    end\n\n    def __vc_call_slot_function(slot_name, *args, **kwargs, &block)\n      raise(InvalidSlotDefinitionError)\n    end\n\n    def __vc_slot_component_new(slot_name, *args, **kwargs)\n      raise(InvalidSlotDefinitionError)\n    end\n\n    def __vc_slot_component_dynamic(slot_name, *args, **kwargs)\n      slot_definition = self.class.registered_slots[slot_name]\n      return slot_definition[:renderable].new(*args, **kwargs) if slot_definition[:renderable]\n      self.class.const_get(slot_definition[:renderable_class_name]).new(*args, **kwargs)\n    end\n\n    def self.__vc_build_i18n_backend\n      nil\n    end\n\n    def self.translate(key = nil, **options)\n      raise NotImplementedError, \"roundhouse: component translations are not supported\"\n    end\n\n    def self.t(key = nil, **options)\n      raise NotImplementedError, \"roundhouse: component translations are not supported\"\n    end\n  end\n\n  module Translatable\n    def translate(key = nil, **options)\n      raise NotImplementedError, \"roundhouse: component translations are not supported\"\n    end\n\n    def t(key = nil, **options)\n      raise NotImplementedError, \"roundhouse: component translations are not supported\"\n    end\n  end\n\n  module Slotable\n    def __vc_set_slot(slot_name, slot_definition = nil, *args, **kwargs, &block)\n      slot_definition ||= self.class.registered_slots[slot_name]\n      slot = Slot.new(self)\n      slot.__vc_content_block = block if block\n      if slot_definition[:renderable]\n        slot.__vc_component_instance = __vc_slot_component_new(slot_name, *args, **kwargs)\n      elsif slot_definition[:renderable_class_name]\n        slot.__vc_component_instance = __vc_slot_component_new(slot_name, *args, **kwargs)\n      elsif slot_definition[:renderable_function]\n        renderable_value =\n          if block\n            __vc_call_slot_function(slot_definition[:renderable_function], *args, **kwargs) do |*rargs|\n              view_context.capture(*rargs, &block)\n            end\n          else\n            __vc_call_slot_function(slot_definition[:renderable_function], *args, **kwargs)\n          end\n        if renderable_value.respond_to?(:render_in)\n          slot.__vc_component_instance = renderable_value\n        else\n          slot.__vc_content = renderable_value\n        end\n      end\n      @__vc_set_slots ||= {}\n      if slot_definition[:collection]\n        @__vc_set_slots[slot_name] ||= []\n        @__vc_set_slots[slot_name].push(slot)\n      else\n        @__vc_set_slots[slot_name] = slot\n      end\n      slot\n    end\n  end\n\n  class Slot\n    def to_s\n      return @content if defined?(@content)\n      view_context = @parent.send(:view_context)\n      if defined?(@__vc_content_block) && defined?(@__vc_content_set_by_with_content)\n        raise DuplicateSlotContentError.new(self.class.name)\n      end\n      @content =\n        if __vc_component_instance?\n          @__vc_component_instance.__vc_original_view_context = @parent.__vc_original_view_context\n          if defined?(@__vc_content_block)\n            @__vc_component_instance.render_in(view_context) do |*args|\n              @__vc_content_block.call(*args)\n            end\n          else\n            @__vc_component_instance.render_in(view_context)\n          end\n        elsif defined?(@__vc_content)\n          @__vc_content\n        elsif defined?(@__vc_content_block)\n          view_context.capture(&@__vc_content_block)\n        elsif defined?(@__vc_content_set_by_with_content)\n          @__vc_content_set_by_with_content\n        end\n      @content = @content.to_s\n    end\n  end\nend\n"
    } else {
        "module ViewComponent\n  class Compiler\n    def compile(raise_errors: false, force: false)\n      return if compiled? && !force\n      return if @component == ViewComponent::Base\n      @component.validate_initialization_parameters! if raise_errors\n      @component.register_default_slots\n      @component.build_i18n_backend\n      CompileCache.register(@component)\n    end\n  end\n\n  class Base\n    def render_template_for(variant = nil, format = nil)\n      call\n    end\n\n    def self.inherited(child)\n      compile\n      location = caller_locations(1, 10).to_a.reject { |l| l.base_label == \"inherited\" }.first\n      child.identifier = location.nil? ? nil : location.path\n      if defined?(Rails) && Rails.application && !child.identifier.nil?\n        child.virtual_path = child.identifier.gsub(/(.*#{Regexp.quote(ViewComponent::Base.config.view_component_path)})|(\\.rb)/, \"\")\n      end\n      child.with_collection_parameter provided_collection_parameter\n      child.registered_slots = registered_slots.clone\n      super\n    end\n\n    def self.renders_one(slot_name, callable = nil)\n      validate_singular_slot_name(slot_name)\n      validate_plural_slot_name(ActiveSupport::Inflector.pluralize(slot_name).to_sym)\n      register_slot(slot_name, collection: false, callable: callable)\n    end\n\n    def self.renders_many(slot_name, callable = nil)\n      validate_plural_slot_name(slot_name)\n      validate_singular_slot_name(ActiveSupport::Inflector.singularize(slot_name).to_sym)\n      register_slot(slot_name, collection: true, callable: callable)\n    end\n\n    def self.define_slot(slot_name, collection:, callable:)\n      slot = {collection: collection}\n      return slot unless callable\n      if callable.is_a?(Module) && callable.method_defined?(:render_in)\n        slot[:renderable] = callable\n      elsif callable.is_a?(String)\n        slot[:renderable_class_name] = callable\n      elsif callable.respond_to?(:call)\n        slot[:renderable_function] = slot_name\n      else\n        raise(InvalidSlotDefinitionError)\n      end\n      slot\n    end\n\n    def self.register_polymorphic_slot(slot_name, types, collection:)\n      raise NotImplementedError, \"roundhouse: polymorphic slots are not supported\"\n    end\n\n    def self.use_helper(helper_method, from: nil, prefix: false)\n      raise NotImplementedError, \"roundhouse: use_helpers is not supported\"\n    end\n\n    def __vc_call_slot_function(slot_name, *args, **kwargs, &block)\n      raise(InvalidSlotDefinitionError)\n    end\n\n    def __vc_slot_component_new(slot_name, *args, **kwargs)\n      raise(InvalidSlotDefinitionError)\n    end\n\n    def __vc_slot_component_dynamic(slot_name, *args, **kwargs)\n      slot_definition = self.class.registered_slots[slot_name]\n      return slot_definition[:renderable].new(*args, **kwargs) if slot_definition[:renderable]\n      self.class.const_get(slot_definition[:renderable_class_name]).new(*args, **kwargs)\n    end\n\n    def self.build_i18n_backend\n      nil\n    end\n\n    def self.translate(key = nil, **options)\n      raise NotImplementedError, \"roundhouse: component translations are not supported\"\n    end\n\n    def self.t(key = nil, **options)\n      raise NotImplementedError, \"roundhouse: component translations are not supported\"\n    end\n  end\n\n  module Translatable\n    def translate(key = nil, **options)\n      raise NotImplementedError, \"roundhouse: component translations are not supported\"\n    end\n\n    def t(key = nil, **options)\n      raise NotImplementedError, \"roundhouse: component translations are not supported\"\n    end\n  end\n\n  module Slotable\n    def set_slot(slot_name, slot_definition = nil, *args, **kwargs, &block)\n      slot_definition ||= self.class.registered_slots[slot_name]\n      slot = Slot.new(self)\n      slot.__vc_content_block = block if block\n      if slot_definition[:renderable]\n        slot.__vc_component_instance = __vc_slot_component_new(slot_name, *args, **kwargs)\n      elsif slot_definition[:renderable_class_name]\n        slot.__vc_component_instance = __vc_slot_component_new(slot_name, *args, **kwargs)\n      elsif slot_definition[:renderable_function]\n        renderable_value =\n          if block\n            __vc_call_slot_function(slot_definition[:renderable_function], *args, **kwargs) do |*rargs|\n              view_context.capture(*rargs, &block)\n            end\n          else\n            __vc_call_slot_function(slot_definition[:renderable_function], *args, **kwargs)\n          end\n        if renderable_value.respond_to?(:render_in)\n          slot.__vc_component_instance = renderable_value\n        else\n          slot.__vc_content = renderable_value\n        end\n      end\n      @__vc_set_slots ||= {}\n      if slot_definition[:collection]\n        @__vc_set_slots[slot_name] ||= []\n        @__vc_set_slots[slot_name].push(slot)\n      else\n        @__vc_set_slots[slot_name] = slot\n      end\n      slot\n    end\n  end\n\n  class Slot\n    def to_s\n      return @content if defined?(@content)\n      view_context = @parent.send(:view_context)\n      if defined?(@__vc_content_block) && defined?(@__vc_content_set_by_with_content)\n        raise DuplicateSlotContentError.new(self.class.name)\n      end\n      @content =\n        if __vc_component_instance?\n          @__vc_component_instance.__vc_original_view_context = @parent.__vc_original_view_context\n          if defined?(@__vc_content_block)\n            @__vc_component_instance.render_in(view_context) do |*args|\n              @__vc_content_block.call(*args)\n            end\n          else\n            @__vc_component_instance.render_in(view_context)\n          end\n        elsif defined?(@__vc_content)\n          @__vc_content\n        elsif defined?(@__vc_content_block)\n          view_context.capture(&@__vc_content_block)\n        elsif defined?(@__vc_content_set_by_with_content)\n          @__vc_content_set_by_with_content\n        end\n      @content = @content.to_s\n    end\n  end\nend\n"
    };
    if let Ok(replacements) = super::library_class::ingest_library_classes(hook.as_bytes(), VIEW_COMPONENT_HOOK) {
        for replacement in replacements {
            // Every part of the class drops the gem's own definition (a reopening holds one too), and the first takes
            // the hook's.
            let mut first = true;
            for lc in app.library_classes.iter_mut().filter(|c| c.name == replacement.name) {
                for method in replacement.methods() {
                    lc.retain_methods(|m| !(m.name == method.name && m.receiver == method.receiver));
                    if first {
                        let mut method = method.clone();
                        synthetic_constants(&mut method.body);
                        lc.add_method(method);
                    }
                }
                first = false;
            }
        }
    }
    // The run-time template compiler the hook's `compile` no longer calls, and Base's `method_missing`, which the gem
    // defines only in development and test to hint at `helpers.`: Rails' production class has none.
    for lc in app.library_classes.iter_mut() {
        let unused: &[&str] = match lc.name.0.as_str() {
            "ViewComponent::Compiler" => &["define_render_template_for", "gather_templates", "template_errors"],
            "ViewComponent::Template" => &["compile_to_component", "compiled_source"],
            "ViewComponent::Base" => &["method_missing"],
            _ => continue,
        };
        lc.retain_methods(|m| m.receiver != crate::dialect::MethodReceiver::Instance || !unused.contains(&m.name.as_str()));
        lc.conditional_definitions.retain(|c| {
            !c.arms.iter().all(|arm| arm.methods.iter().all(|m| unused.contains(&m.name.as_str())) && arm.nested.is_empty())
        });
    }
    let files: Vec<(String, Vec<crate::ident::ClassId>)> = app.library_class_files.iter().filter(|(path, _)| path.starts_with("app/components/") || path.contains("/app/components/")).cloned().collect();
    let mut class_to_file: crate::det::HashMap<crate::ident::ClassId, String> = Default::default();
    for (path, names) in files.iter().chain(app.library_class_files.iter()) {
        for class in names {
            class_to_file.entry(class.clone()).or_insert_with(|| path.clone());
        }
    }
    let mut children_by_parent: crate::det::HashMap<crate::ident::ClassId, Vec<crate::ident::ClassId>> = Default::default();
    for lc in &app.library_classes {
        if let Some(parent) = &lc.parent {
            children_by_parent.entry(parent.clone()).or_default().push(lc.name.clone());
        }
    }
    let mut sidecar_cache: crate::det::HashMap<String, bool> = Default::default();
    for (path, names) in files {
        let Some(file_stem) = path.strip_suffix(".rb") else { continue };
        let file_leaf = file_stem.rsplit_once('/').map_or(file_stem, |(_, n)| n);
        for class in &names {
            let has_sidecar = component_lineage_has_sidecar_locales(app, vfs, class, &class_to_file, &mut sidecar_cache)
                || component_descendants_have_sidecar_locales(vfs, class, &children_by_parent, &class_to_file, &mut sidecar_cache);
            if renders_as_component(app, class) {
                // Base.inherited's `child.include Rails.application.routes.url_helpers unless child < url_helpers`, which a
                // tree's ancestry fixes as it builds (Spinel's): a component under another already has them.
                let inherits_them = app
                    .library_classes
                    .iter()
                    .filter(|c| &c.name == class)
                    .find_map(|c| c.parent.clone())
                    .is_some_and(|parent| parent.0.as_str() != "ViewComponent::Base" && renders_as_component(app, &parent));
                if !inherits_them
                    && let Some(lc) = app.library_classes.iter_mut().find(|c| &c.name == class)
                    && !lc.includes().any(|i| i.0.as_str() == "RouteHelpers")
                {
                    lc.prepend_include(crate::ident::ClassId(crate::ident::Symbol::from("RouteHelpers")));
                }
                view_component_slots(app, vfs, &path, class, is_v4);
                let instance = translations_answered(app, class, crate::dialect::MethodReceiver::Instance);
                let singleton = translations_answered(app, class, crate::dialect::MethodReceiver::Class);
                let instance_blocked = descendant_translation_overrides(app, class, crate::dialect::MethodReceiver::Instance, &children_by_parent);
                let singleton_blocked = descendant_translation_overrides(app, class, crate::dialect::MethodReceiver::Class, &children_by_parent);
                for lc in app.library_classes.iter_mut().filter(|c| &c.name == class) {
                    for m in lc.methods_mut() {
                        let is_instance = m.receiver != crate::dialect::MethodReceiver::Class;
                        let (answered, blocked) = if !is_instance {
                            (&singleton, &singleton_blocked)
                        } else {
                            (&instance, &instance_blocked)
                        };
                        lower_or_report_component_translations(&mut m.body, answered, blocked, has_sidecar, is_instance, &app.i18n);
                    }
                }
            }
            // Each class's own template: the file's class beside it (as the file is spelled: maybe's `DS/button.rb`),
            // a class nested in it under the file's name (`Outer::InnerComponent` in outer_component.rb is
            // outer_component/inner_component.html.erb), either one also in its sidecar directory.
            let class_leaf = crate::naming::underscore(class.0.as_str().rsplit("::").next().unwrap_or(class.0.as_str()));
            let stem = if class_leaf == file_leaf { file_stem.to_string() } else { format!("{file_stem}/{class_leaf}") };
            let leaf = stem.rsplit_once('/').map_or(stem.as_str(), |(_, n)| n).to_string();
            let template = [format!("{stem}.html.erb"), format!("{stem}/{leaf}.html.erb")]
                .into_iter()
                .find(|t| vfs.exists(std::path::Path::new(t)));
            // Else the template its class body writes (`erb_template <<~ERB … ERB`, maybe's `DS::Tabs::Nav`), whose
            // call the gem answers with a `class_eval` of the compiled source: compiled here as a sidecar file is.
            let (template, source) = match template {
                Some(template) => {
                    let Ok(source) = vfs.read_to_string(std::path::Path::new(&template)) else { continue };
                    (template, source)
                }
                None => {
                    let Some(source) = take_inline_erb_template(app, class) else { continue };
                    (format!("{stem}.inline.html.erb"), source)
                }
            };
            if !renders_as_component(app, class) {
                continue;
            }
            let answered_here = translations_answered(app, class, crate::dialect::MethodReceiver::Instance);
            let blocked_here = descendant_translation_overrides(app, class, crate::dialect::MethodReceiver::Instance, &children_by_parent);
            let Some(lc) = app.library_classes.iter_mut().find(|c| &c.name == class) else { continue };
            if lc.methods().any(|m| m.name.as_str() == "call" && m.receiver == crate::dialect::MethodReceiver::Instance) {
                continue;
            }
            let late = super::sources::register(&template, &source).0 as usize > indexed;
            let (compiled, map) = crate::erb::compile_erb_mapped(&source);
            let Ok(mut body) = super::expr::ingest_ruby_program(&compiled, &template) else { continue };
            crate::erb::translate_spans(&mut body, &map);
            lower_or_report_component_translations(&mut body, &answered_here, &blocked_here, has_sidecar, true, &app.i18n);
            // Not its own file's: one outside the app's `app/components` (a gem's) was not registered before the index.
            if late {
                synthetic_constants(&mut body);
            }
            escape_template_output(&mut body);
            let mut call = super::library_class::synth_mattr_reader(class, &crate::ident::Symbol::from("call"), crate::dialect::MethodReceiver::Instance);
            call.body = body;
            call.kind = crate::dialect::AccessorKind::Method;
            lc.add_method(call);
        }
    }
}

/// A component class body's `erb_template "…"`, taken out of the body: the template it names is compiled into `call`.
fn take_inline_erb_template(app: &mut App, class: &crate::ident::ClassId) -> Option<String> {
    // A heredoc reads as an interpolation of its lines; one with no `#{}` is its text.
    fn text(e: &Expr) -> Option<String> {
        match &*e.node {
            ExprNode::Lit { value: crate::expr::Literal::Str { value } } => Some(value.clone()),
            ExprNode::StringInterp { parts } => parts
                .iter()
                .map(|p| match p {
                    crate::expr::InterpPart::Text { value } => Some(value.as_str()),
                    _ => None,
                })
                .collect::<Option<Vec<_>>>()
                .map(|t| t.concat()),
            _ => None,
        }
    }
    for lc in app.library_classes.iter_mut().filter(|c| &c.name == class) {
        let at = lc.calls().position(|call| {
            matches!(&*call.node, ExprNode::Send { recv: None, method, args, .. }
                if method.as_str() == "erb_template" && matches!(args.as_slice(), [arg] if text(arg).is_some()))
        });
        if let Some(at) = at {
            let call = lc.calls().nth(at).cloned()?;
            lc.remove_calls(&[at]);
            let ExprNode::Send { args, .. } = &*call.node else { unreachable!() };
            return text(&args[0]);
        }
    }
    None
}

/// The hook's constants read from the program's classes, not from an index of a file none was built for.
fn synthetic_constants(e: &mut Expr) {
    if matches!(&*e.node, ExprNode::Const { .. }) {
        e.span = crate::span::Span::synthetic();
    }
    e.node.for_each_child_mut(&mut |c| synthetic_constants(c));
}

/// A component's `t` / `translate`, which the hook answers with a raise: the gem's per-component I18n backend (sidecar
/// `*.yml` loaded into an `I18n::Backend::Simple` subclass) is not modelled.
/// Which of `t` / `translate` a component's own lineage answers below `ViewComponent::Base` (its own class, an
/// `ApplicationComponent` it extends) on `receiver`'s side, each apart: one does not answer the other's calls.
fn resolve_mixin_const_id(
    app: &App,
    owner: &crate::ident::ClassId,
    path: &[crate::ident::Symbol],
    already_resolved: bool,
) -> Option<crate::ident::ClassId> {
    let rooted = already_resolved || path.first().is_some_and(|p| p.as_str().is_empty());
    let written = path
        .iter()
        .filter(|p| !p.as_str().is_empty())
        .map(|p| p.as_str())
        .collect::<Vec<_>>()
        .join("::");
    if written.is_empty() {
        return None;
    }
    if !rooted {
        let mut prefix = owner.0.as_str();
        loop {
            let candidate = format!("{prefix}::{written}");
            if let Some(found) = app.library_classes.iter().find(|c| c.name.0.as_str() == candidate) {
                return Some(found.name.clone());
            }
            let Some((parent, _)) = prefix.rsplit_once("::") else { break };
            prefix = parent;
        }
    }
    app.library_classes
        .iter()
        .find(|c| c.name.0.as_str() == written)
        .map(|c| c.name.clone())
}

/// Collect `t` / `translate` methods defined by `class` or any module
/// transitively mixed into it (`include`/`prepend` on the instance side,
/// `extend` -> module instance methods on the class side), excluding
/// `ViewComponent::Base` and `ViewComponent::Translatable`.
fn collect_class_and_mixin_translations(
    app: &App,
    class: &crate::ident::ClassId,
    receiver: crate::dialect::MethodReceiver,
    out: &mut Vec<&'static str>,
) {
    let mut visited: crate::det::HashSet<(crate::ident::ClassId, crate::dialect::MethodReceiver)> = Default::default();
    let mut queue: Vec<(crate::ident::ClassId, crate::dialect::MethodReceiver)> = vec![(class.clone(), receiver)];
    while let Some((name, recv)) = queue.pop() {
        if matches!(name.0.as_str(), "ViewComponent::Base" | "ViewComponent::Translatable")
            || !visited.insert((name.clone(), recv))
        {
            continue;
        }
        for c in app.library_classes.iter().filter(|c| c.name == name) {
            for method in ["t", "translate"] {
                if c.methods().any(|m| m.receiver == recv && m.name.as_str() == method)
                    && !out.contains(&method)
                {
                    out.push(method);
                }
            }
            if recv == crate::dialect::MethodReceiver::Instance {
                for inc in c.includes() {
                    queue.push((inc.clone(), crate::dialect::MethodReceiver::Instance));
                }
                for call in c.calls() {
                    if let ExprNode::Send { recv: None, method, args, .. } = &*call.node
                        && method.as_str() == "prepend"
                    {
                        for arg in args {
                            if let ExprNode::Const { path } = &*arg.node
                                && let Some(mod_id) = resolve_mixin_const_id(
                                    app,
                                    &name,
                                    path,
                                    arg.decisions & crate::expr::RESOLVED_MIXIN != 0,
                                )
                            {
                                queue.push((mod_id, crate::dialect::MethodReceiver::Instance));
                            }
                        }
                    }
                }
            } else {
                for call in c.calls() {
                    if let ExprNode::Send { recv: None, method, args, .. } = &*call.node
                        && method.as_str() == "extend"
                    {
                        for arg in args {
                            if let ExprNode::Const { path } = &*arg.node
                                && let Some(mod_id) = resolve_mixin_const_id(
                                    app,
                                    &name,
                                    path,
                                    arg.decisions & crate::expr::RESOLVED_MIXIN != 0,
                                )
                            {
                                queue.push((mod_id, crate::dialect::MethodReceiver::Instance));
                            }
                        }
                    }
                }
            }
        }
    }
}

fn translations_answered(app: &App, class: &crate::ident::ClassId, receiver: crate::dialect::MethodReceiver) -> Vec<&'static str> {
    let mut answered = Vec::new();
    let mut current = Some(class.clone());
    for _ in 0..32 {
        let Some(name) = current else { break };
        if name.0.as_str() == "ViewComponent::Base" {
            break;
        }
        collect_class_and_mixin_translations(app, &name, receiver, &mut answered);
        current = app.library_classes.iter().filter(|c| c.name == name).find_map(|c| c.parent.clone());
    }
    answered
}

/// Whether `stem` (e.g. `app/components/foo_component`) has any ViewComponent
/// sidecar locale file (`foo_component.yml`, `foo_component.en.yml`,
/// `foo_component/foo_component.en.yaml`, etc.).
fn stem_has_sidecar_locales<V: crate::vfs::Vfs + ?Sized>(
    vfs: &V,
    stem: &str,
    cache: &mut crate::det::HashMap<String, bool>,
) -> bool {
    if let Some(&cached) = cache.get(stem) {
        return cached;
    }
    let is_locale_for = |file_name: &str, leaf: &str| {
        let Some(rest) = file_name.strip_prefix(leaf) else { return false };
        rest.starts_with('.') && (rest.ends_with(".yml") || rest.ends_with(".yaml"))
    };
    let (dir, leaf) = stem.rsplit_once('/').unwrap_or((".", stem));
    let beside = vfs.read_dir(std::path::Path::new(dir)).ok().is_some_and(|entries| {
        entries.iter().any(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| is_locale_for(n, leaf)))
    });
    let nested = !beside
        && vfs.is_dir(std::path::Path::new(stem))
        && vfs.read_dir(std::path::Path::new(stem)).ok().is_some_and(|entries| {
            entries.iter().any(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| is_locale_for(n, leaf)))
        });
    let found = beside || nested;
    cache.insert(stem.to_string(), found);
    found
}

/// Whether `class` or any ancestor component below `ViewComponent::Base` has a
/// sidecar locale file.
fn component_lineage_has_sidecar_locales<V: crate::vfs::Vfs + ?Sized>(
    app: &App,
    vfs: &V,
    class: &crate::ident::ClassId,
    class_to_file: &crate::det::HashMap<crate::ident::ClassId, String>,
    cache: &mut crate::det::HashMap<String, bool>,
) -> bool {
    let mut current = Some(class.clone());
    for _ in 0..32 {
        let Some(name) = current else { break };
        if name.0.as_str() == "ViewComponent::Base" {
            break;
        }
        if let Some(path) = class_to_file.get(&name)
            && let Some(file_stem) = path.strip_suffix(".rb")
        {
            let file_leaf = file_stem.rsplit_once('/').map_or(file_stem, |(_, n)| n);
            let class_leaf = crate::naming::underscore(name.0.as_str().rsplit("::").next().unwrap_or(name.0.as_str()));
            let stem = if class_leaf == file_leaf { file_stem.to_string() } else { format!("{file_stem}/{class_leaf}") };
            if stem_has_sidecar_locales(vfs, &stem, cache) {
                return true;
            }
        }
        current = app.library_classes.iter().filter(|c| c.name == name).find_map(|c| c.parent.clone());
    }
    false
}

/// Whether any strict descendant of `class` has a sidecar locale file.
fn component_descendants_have_sidecar_locales<V: crate::vfs::Vfs + ?Sized>(
    vfs: &V,
    class: &crate::ident::ClassId,
    children_by_parent: &crate::det::HashMap<crate::ident::ClassId, Vec<crate::ident::ClassId>>,
    class_to_file: &crate::det::HashMap<crate::ident::ClassId, String>,
    cache: &mut crate::det::HashMap<String, bool>,
) -> bool {
    let mut seen: crate::det::HashSet<crate::ident::ClassId> = Default::default();
    let mut queue: Vec<crate::ident::ClassId> = children_by_parent.get(class).cloned().unwrap_or_default();
    while let Some(name) = queue.pop() {
        if !seen.insert(name.clone()) {
            continue;
        }
        if let Some(path) = class_to_file.get(&name)
            && let Some(file_stem) = path.strip_suffix(".rb")
        {
            let file_leaf = file_stem.rsplit_once('/').map_or(file_stem, |(_, n)| n);
            let class_leaf = crate::naming::underscore(name.0.as_str().rsplit("::").next().unwrap_or(name.0.as_str()));
            let stem = if class_leaf == file_leaf { file_stem.to_string() } else { format!("{file_stem}/{class_leaf}") };
            if stem_has_sidecar_locales(vfs, &stem, cache) {
                return true;
            }
        }
        if let Some(kids) = children_by_parent.get(&name) {
            queue.extend(kids.iter().cloned());
        }
    }
    false
}

/// Which of `t` / `translate` any strict descendant of `class` defines on
/// `receiver`'s side (so rewriting the parent's body to `I18n.t` would bypass
/// the descendant's override).
fn descendant_translation_overrides(
    app: &App,
    class: &crate::ident::ClassId,
    receiver: crate::dialect::MethodReceiver,
    children_by_parent: &crate::det::HashMap<crate::ident::ClassId, Vec<crate::ident::ClassId>>,
) -> Vec<&'static str> {
    let mut overridden = Vec::new();
    let mut seen: crate::det::HashSet<crate::ident::ClassId> = Default::default();
    let mut queue: Vec<crate::ident::ClassId> = children_by_parent.get(class).cloned().unwrap_or_default();
    while let Some(name) = queue.pop() {
        if !seen.insert(name.clone()) {
            continue;
        }
        collect_class_and_mixin_translations(app, &name, receiver, &mut overridden);
        if let Some(kids) = children_by_parent.get(&name) {
            queue.extend(kids.iter().cloned());
        }
    }
    overridden
}

/// Whether a `default:` translation option value is guaranteed not to resolve
/// to an HTML-safe fallback key (only literal strings, non-relative non-HTML
/// literal symbols, or literal arrays of those).
fn safe_non_html_default(expr: &Expr) -> bool {
    match &*expr.node {
        ExprNode::Lit { value: crate::expr::Literal::Str { .. } } => true,
        ExprNode::Lit { value: crate::expr::Literal::Sym { value } } => {
            let s = value.as_str();
            !s.is_empty() && !s.starts_with('.') && !is_html_translation_key(s)
        }
        ExprNode::Array { elements, .. } => elements.iter().all(safe_non_html_default),
        _ => false,
    }
}

/// A non-relative, non-HTML literal translation key (`"shared.saving"`,
/// `:cancel`) whose options cannot select an HTML-safe fallback key via
/// `default:` or forwarded/splatted kwargs, matching `ViewComponent::Translatable#translate`'s
/// direct `::I18n.translate` fallback when no sidecar locale files exist.
fn plain_global_translation_key(args: &[Expr]) -> bool {
    let Some(first) = args.first() else { return false };
    let key = match &*first.node {
        ExprNode::Lit { value: crate::expr::Literal::Str { value } } => value.as_str(),
        ExprNode::Lit { value: crate::expr::Literal::Sym { value } } => value.as_str(),
        _ => return false,
    };
    if key.is_empty() || key.starts_with('.') || is_html_translation_key(key) {
        return false;
    }
    for arg in &args[1..] {
        match &*arg.node {
            ExprNode::KeywordSplat { .. }
            | ExprNode::ForwardKeywords
            | ExprNode::ForwardKeywordsWithPairs { .. }
            | ExprNode::Splat { .. } => return false,
            ExprNode::Hash { entries, .. } => {
                for (k, v) in entries {
                    let is_default = match &*k.node {
                        ExprNode::Lit { value: crate::expr::Literal::Sym { value } } => value.as_str() == "default",
                        ExprNode::Lit { value: crate::expr::Literal::Str { value } } => value == "default",
                        _ => return false,
                    };
                    if is_default && !safe_non_html_default(v) {
                        return false;
                    }
                }
            }
            _ => {}
        }
    }
    true
}

/// `ViewComponent::Translatable::HTML_SAFE_TRANSLATION_KEY`, `/(?:_|\b)html\z/`:
/// `html` at the end of the key, preceded by `_`, a non-word character, or start of string.
fn is_html_translation_key(key: &str) -> bool {
    key.strip_suffix("html")
        .is_some_and(|prefix| prefix.chars().last().is_none_or(|c| !c.is_alphanumeric()))
}

/// For an instance-side component `t`/`translate`, ViewComponent delegates to
/// ActionView's `TranslationHelper`, whose missing-key output is a
/// `<span class="translation_missing">` rather than `I18n.t`'s plain string.
/// Only rewrite to `I18n.t` when missing-key rendering cannot fire: a literal
/// String `default:` is given, `raise: true` is set, or the key exists in
/// every loaded locale without dynamic `scope:`/`locale:`/`count:` modifiers.
fn instance_translation_cannot_miss(args: &[Expr], i18n: &crate::i18n::Catalog) -> bool {
    let Some(first) = args.first() else { return false };
    let key = match &*first.node {
        ExprNode::Lit { value: crate::expr::Literal::Str { value } } => value.as_str(),
        ExprNode::Lit { value: crate::expr::Literal::Sym { value } } => value.as_str(),
        _ => return false,
    };
    let mut has_string_default = false;
    let mut has_raise = false;
    let mut has_lookup_modifier = false;
    for arg in &args[1..] {
        if let ExprNode::Hash { entries, .. } = &*arg.node {
            for (k, v) in entries {
                let kname = match &*k.node {
                    ExprNode::Lit { value: crate::expr::Literal::Sym { value } } => value.as_str(),
                    ExprNode::Lit { value: crate::expr::Literal::Str { value } } => value.as_str(),
                    _ => return false,
                };
                match kname {
                    "default" => {
                        if matches!(&*v.node, ExprNode::Lit { value: crate::expr::Literal::Str { .. } }) {
                            has_string_default = true;
                        } else if let ExprNode::Array { elements, .. } = &*v.node
                            && elements.iter().any(|e| matches!(&*e.node, ExprNode::Lit { value: crate::expr::Literal::Str { .. } }))
                        {
                            has_string_default = true;
                        }
                    }
                    "raise" => {
                        if matches!(&*v.node, ExprNode::Lit { value: crate::expr::Literal::Bool { value: true } }) {
                            has_raise = true;
                        }
                    }
                    "scope" | "locale" | "count" => has_lookup_modifier = true,
                    _ => {}
                }
            }
        }
    }
    if has_string_default || has_raise {
        return true;
    }
    if has_lookup_modifier {
        return false;
    }
    let locales = i18n.locales();
    !locales.is_empty()
        && locales
            .iter()
            .all(|loc| i18n.catalog_for(loc).is_some_and(|cat| cat.lookup(key).is_some()))
}

fn lower_or_report_component_translations(
    body: &mut Expr,
    answered: &[&str],
    descendant_overrides: &[&str],
    has_sidecar_locales: bool,
    is_instance: bool,
    i18n: &crate::i18n::Catalog,
) {
    let span = body.span;
    if let ExprNode::Send { recv, method, args, .. } = &mut *body.node
        && recv.is_none()
        && matches!(method.as_str(), "t" | "translate")
        && !answered.contains(&method.as_str())
        && !span.is_synthetic()
    {
        if !has_sidecar_locales
            && !descendant_overrides.contains(&method.as_str())
            && plain_global_translation_key(args)
            && (!is_instance || instance_translation_cannot_miss(args, i18n))
        {
            *recv = Some(Expr::new(
                crate::span::Span::synthetic(),
                ExprNode::Const { path: vec![crate::ident::Symbol::from("I18n")] },
            ));
        } else {
            super::prism::push(crate::diagnostic::Diagnostic::unsupported(
                span,
                None,
                "view_component",
                "a component's translation (its sidecar locale files read through the gem's I18n backend) is not supported",
            ));
        }
    }
    body.node
        .for_each_child_mut(&mut |c| lower_or_report_component_translations(c, answered, descendant_overrides, has_sidecar_locales, is_instance, i18n));
}

fn unsupported_component_macro(call: &ruby_prism::CallNode<'_>) -> Option<&'static str> {
    match super::util::constant_id_str(&call.name()).as_ref() as &str {
        "renders_one" | "renders_many" => {
            let typed = call.arguments().is_some_and(|args| {
                args.arguments().iter().any(|arg| {
                    arg.as_keyword_hash_node().is_some_and(|hash| {
                        hash.elements().iter().any(|element| {
                            element.as_assoc_node().and_then(|assoc| assoc.key().as_symbol_node()).is_some_and(|key| key.unescaped() == b"types")
                        })
                    })
                })
            });
            typed.then_some("a polymorphic slot (`types:`) defines its setters with `define_method` of names built as it runs")
        }
        _ => None,
    }
}

/// A component's `renders_one :name[, callable]` / `renders_many :names[, callable]`: the macro `define_method`s its
/// slot's methods with `*args, &block` under `ruby2_keywords` (written here with `**kwargs`, which reach `set_slot`'s
/// own `ruby2_keywords` the same way), and a callable lambda's as `_call_<name>`, which the class-macro expansion
/// cannot carry. The slot's methods are written here as the gem defines them, for the analysis and every target, and
/// the call itself runs in the class body as Ruby loads it, which registers the slot as the gem does.
fn view_component_slots<V: crate::vfs::Vfs + ?Sized>(app: &mut App, vfs: &V, path: &str, class: &crate::ident::ClassId, is_v4: bool) {
    let Ok(text) = vfs.read_to_string(std::path::Path::new(path)) else { return };
    let parsed = ruby_prism::parse(text.as_bytes());
    let mut calls: Vec<(String, bool, Expr, Option<String>, Option<(String, bool)>)> = Vec::new();
    fn find<'pr>(node: &ruby_prism::Node<'pr>, class: &str, scope: &mut Vec<String>, file: &str, file_id: crate::span::FileId, out: &mut Vec<(String, bool, Expr, Option<String>, Option<(String, bool)>)>) {
        let (path, body) = if let Some(c) = node.as_class_node() {
            (String::from_utf8_lossy(c.constant_path().location().as_slice()).into_owned(), c.body())
        } else if let Some(m) = node.as_module_node() {
            (String::from_utf8_lossy(m.constant_path().location().as_slice()).into_owned(), m.body())
        } else {
            if let Some(statements) = node.as_statements_node() {
                for child in statements.body().iter() {
                    find(&child, class, scope, file, file_id, out);
                }
            } else if let Some(program) = node.as_program_node() {
                for child in program.statements().body().iter() {
                    find(&child, class, scope, file, file_id, out);
                }
            }
            return;
        };
        scope.push(path.trim_start_matches("::").to_string());
        let here = scope.join("::");
        for child in body.iter().flat_map(|b| b.as_statements_node()).flat_map(|s| s.body().iter().collect::<Vec<_>>()) {
            if here == class
                && let Some(call) = child.as_call_node()
                && call.receiver().is_none_or(|r| r.as_self_node().is_some())
                && let Some(why) = unsupported_component_macro(&call)
            {
                use crate::ingest::prism_api::PrismLocation;
                let at = child.location();
                let span = crate::span::Span { file: file_id, start: at.start_offset() as u32, end: at.end_offset() as u32 };
                super::prism::push(crate::diagnostic::Diagnostic::unsupported(span, None, "view_component", why));
            }
            if here == class
                && let Some(call) = child.as_call_node()
                && call.receiver().is_none_or(|r| r.as_self_node().is_some())
                && let macro_name = super::util::constant_id_str(&call.name())
                && matches!(macro_name.as_ref() as &str, "renders_one" | "renders_many")
                && let Some(first) = call.arguments().and_then(|a| a.arguments().iter().next())
                && let Some(name) = first.as_symbol_node()
            {
                // A lambda callable (`->(title:, &block) { … }`) as the method the gem defines from it, `_call_<name>`;
                // the call replayed hands the slot an empty lambda in its place, which `define_slot` only asks to be
                // callable.
                let name = String::from_utf8_lossy(name.unescaped()).into_owned();
                let lambda = call.arguments().and_then(|a| a.arguments().iter().nth(1)).and_then(|arg| {
                    let lambda = arg.as_lambda_node()?;
                    let params = lambda
                        .parameters()
                        .map(|p| String::from_utf8_lossy(p.location().as_slice()).into_owned())
                        .unwrap_or_default();
                    let params = params.trim().trim_start_matches(['(', '|']).trim_end_matches([')', '|']).to_string();
                    let body = lambda.body().map(|b| String::from_utf8_lossy(b.location().as_slice()).into_owned()).unwrap_or_default();
                    Some(format!("  def _call_{name}({params})\n    {body}\n  end\n\n"))
                });
                let replayed = if lambda.is_some() {
                    let text = format!("{} :{name}, -> {{}}\n", macro_name.as_ref() as &str);
                    let parsed = ruby_prism::parse(text.as_bytes());
                    let stmt = parsed.node().as_program_node().and_then(|p| p.statements().body().iter().next());
                    stmt.and_then(|stmt| super::expr::ingest_expr(&stmt, file).ok()).map(|mut e| {
                        use crate::ingest::prism_api::PrismLocation;
                        let at = child.location();
                        e.span = crate::span::Span { file: file_id, start: at.start_offset() as u32, end: at.end_offset() as u32 };
                        e
                    })
                } else {
                    super::expr::ingest_expr(&child, file).ok().map(|mut e| {
                        e.span.file = file_id;
                        e
                    })
                };
                // A class callable (`Ui::Link`) or its name (`"Ui::Link"`), as written: the class the slot `new`s.
                let class_named = call.arguments().and_then(|a| a.arguments().iter().nth(1)).and_then(|mut arg| {
                    // (`(LabelComponent)` is the class it wraps)
                    while let Some(inner) = arg
                        .as_parentheses_node()
                        .and_then(|p| p.body())
                        .and_then(|b| b.as_statements_node())
                        .and_then(|st| { let mut body: Vec<_> = st.body().iter().collect(); (body.len() == 1).then(|| body.remove(0)) })
                    {
                        arg = inner;
                    }
                    if arg.as_constant_read_node().is_some() || arg.as_constant_path_node().is_some() {
                        Some((String::from_utf8_lossy(arg.location().as_slice()).into_owned(), false))
                    } else if let Some(s) = arg.as_string_node() {
                        Some((String::from_utf8_lossy(s.unescaped()).into_owned(), true))
                    } else if arg.as_lambda_node().is_some() {
                        None
                    } else {
                        // (a class or name computed as it runs: no name here, so the gem's own lookup builds it)
                        Some((String::new(), false))
                    }
                });
                if let Some(expr) = replayed {
                    out.push((name, macro_name.as_ref() as &str == "renders_many", expr, lambda, class_named));
                }
            } else {
                find(&child, class, scope, file, file_id, out);
            }
        }
        scope.pop();
    }
    // Not `sources::file_id(path)`: the sources are drained by now, and it answers the unregistered file 0.
    let Some(file_id) = app.library_classes.iter().find(|c| &c.name == class).map(|c| c.parent_span.file) else { return };
    find(&parsed.node(), class.0.as_str(), &mut Vec::new(), path, file_id, &mut calls);
    if calls.is_empty() {
        return;
    }
    let set_slot_fn = if is_v4 { "__vc_set_slot" } else { "set_slot" };
    let get_slot_fn = if is_v4 { "__vc_get_slot" } else { "get_slot" };
    let mut source = format!("class {}\n", class.0.as_str());
    for (name, many, _, lambda, _) in &calls {
        if let Some(method) = lambda {
            source.push_str(method);
        }
        if *many {
            let one = crate::naming::singularize(name);
            source.push_str(&format!(
                "  def with_{one}(*args, **kwargs, &block)\n    {set_slot_fn}(:{name}, nil, *args, **kwargs, &block)\n  end\n\n  def with_{one}_content(content)\n    with_{one} {{ content.to_s }}\n    self\n  end\n\n  def with_{name}(collection_args = nil, &block)\n    collection_args.map do |args|\n      if args.respond_to?(:to_hash)\n        {set_slot_fn}(:{name}, nil, **args, &block)\n      else\n        {set_slot_fn}(:{name}, nil, *args, &block)\n      end\n    end\n  end\n\n"
            ));
        } else {
            source.push_str(&format!(
                "  def with_{name}(*args, **kwargs, &block)\n    {set_slot_fn}(:{name}, nil, *args, **kwargs, &block)\n  end\n\n  def with_{name}_content(content)\n    with_{name} {{ content.to_s }}\n    self\n  end\n\n"
            ));
        }
        source.push_str(&format!("  def {name}\n    {get_slot_fn}(:{name})\n  end\n\n  def {name}?\n    {get_slot_fn}(:{name}).present?\n  end\n\n"));
    }
    // Not the gem's `instance_method(:"_call_#{name}")`, a name built as it runs: the lambda slots' methods, by name.
    let mut lambdas: Vec<String> = app
        .library_classes
        .iter()
        .filter(|c| &c.name == class)
        .flat_map(|c| c.methods())
        .filter_map(|m| m.name.as_str().strip_prefix("_call_").map(str::to_string))
        .collect();
    for (name, ..) in calls.iter().filter(|(_, _, _, lambda, _)| lambda.is_some()) {
        if !lambdas.contains(name) {
            lambdas.push(name.clone());
        }
    }
    if !lambdas.is_empty() {
        source.push_str("  def __vc_call_slot_function(slot_name, *args, **kwargs, &block)\n    case slot_name\n");
        for name in lambdas {
            source.push_str(&format!("    when :{name}\n      _call_{name}(*args, **kwargs, &block)\n"));
        }
        source.push_str("    else\n      super\n    end\n  end\n");
    }
    // Not `slot_definition[:renderable].new` / `const_get(slot_definition[:renderable_class_name]).new`: a class read
    // out of the slot table, or a name looked up as it runs, is any class to an analysis, and every class's `new` was
    // an arm of the slot's component instance.
    let mut built: Vec<String> = app
        .library_classes
        .iter()
        .filter(|c| &c.name == class)
        .flat_map(|c| c.methods())
        .filter_map(|m| m.name.as_str().strip_prefix("__vc_build_").map(str::to_string))
        .collect();
    for (name, _, _, _, class_named) in &calls {
        let Some((named, by_string)) = class_named else { continue };
        // Not resolved here where Ruby's lookup is the answer: a relative String is the gem's `const_get` on the
        // receiver's class, by a literal name an analysis resolves per class (a subclass's own constant answers it
        // there); a constant is the one class of the program's its name can only mean, or else the gem's own lookup.
        let body = if *by_string && !named.is_empty() && !named.starts_with("::") {
            format!("self.class.const_get({named:?}).new(*args, **kwargs)")
        } else {
            match sole_component_class(app, named, *by_string) {
                Some(full) if initialize_below_component_base(app, &full) => format!("::{full}.new(*args, **kwargs)"),
                _ => format!("__vc_slot_component_dynamic(:{name}, *args, **kwargs)"),
            }
        };
        source.push_str(&format!("  def __vc_build_{name}(*args, **kwargs)\n    {body}\n  end\n\n"));
        if !built.contains(name) {
            built.push(name.clone());
        }
    }
    if !built.is_empty() {
        source.push_str("  def __vc_slot_component_new(slot_name, *args, **kwargs)\n    case slot_name\n");
        for name in built {
            source.push_str(&format!("    when :{name}\n      __vc_build_{name}(*args, **kwargs)\n"));
        }
        source.push_str("    else\n      super\n    end\n  end\n");
    }
    source.push_str("end\n");
    let file = format!("(roundhouse)/view_component_slots/{}.rb", crate::naming::underscore(class.0.as_str()));
    let classes = match super::library_class::ingest_library_classes(source.as_bytes(), &file) {
        Ok(classes) => classes,
        Err(_) => return,
    };
    let Some(lc) = app.library_classes.iter_mut().find(|c| &c.name == class) else { return };
    // Placed just ahead of the first `renders_*` call: the call, replayed where it stands, registers a lambda slot
    // through its `_call_<name>`, which has to exist by then, as the gem's `define_method` made it.
    let first = calls.iter().map(|(_, _, call, _, _)| call.span).min_by_key(|span| span.start);
    let is_first = |call: &Expr| first.is_some_and(|span| call.span == span);
    for mut generated in classes {
        for mut method in generated.take_methods() {
            synthetic_constants(&mut method.body);
            if let Some(first) = first {
                method.name_span = first;
            }
            // Not the first file's dispatcher alone: a reopening's lambda slots join it (rebuilt below).
            if matches!(method.name.as_str(), "__vc_call_slot_function" | "__vc_slot_component_new") {
                lc.retain_methods(|m| m.name != method.name);
            }
            if !lc.methods().any(|m| m.name == method.name && m.receiver == method.receiver) {
                lc.ran.insert_methods([method], |s| s.call().is_some_and(is_first));
            }
        }
        for mut call in generated.ran.calls().cloned().collect::<Vec<_>>() {
            synthetic_constants(&mut call);
            if let Some(first) = first {
                call.span = first;
            }
            let there = lc.calls().position(is_first);
            lc.insert_calls(there.unwrap_or(usize::MAX), [call]);
        }
    }
    for (_, _, mut call, lambda, _) in calls {
        call.decisions |= crate::expr::REPLAYED_CLASS_BODY;
        let written = |e: &Expr| matches!(&*e.node, ExprNode::Send { method, .. } if matches!(method.as_str(), "renders_one" | "renders_many"));
        // Not the first copy alone: the class body and the macro expansion each keep the call, and an unmarked one is reported dropped.
        let mut kept = false;
        for written_call in lc.calls_mut().filter(|u| written(u) && u.span == call.span) {
            if lambda.is_some() {
                *written_call = call.clone();
            }
            written_call.decisions |= crate::expr::REPLAYED_CLASS_BODY;
            kept = true;
        }
        if !kept {
            lc.add_call(call);
        }
    }
}

/// The one class of the program's a constant callable can name, or None. Ruby reads the name through the declaration's
/// lexical scopes, the class's ancestors and their mixins, and constants holding classes; rather than follow all of
/// that, a name is taken only where a single class of the program's ends in it and no constant of that leaf exists.
fn sole_component_class(app: &App, named: &str, by_string: bool) -> Option<String> {
    let absolute = named.trim_start().starts_with("::");
    let segments: Vec<&str> = { let t = named.trim_start(); t.strip_prefix("::").unwrap_or(t) }.split("::").collect();
    // Not trimmed for a String: `"::Ui:: Link"` is a NameError in Ruby, which only the gem's lookup keeps.
    if segments.iter().any(|s| s.trim().is_empty() || (by_string && s.trim() != *s)) {
        return None;
    }
    let segments: Vec<&str> = segments.into_iter().map(str::trim).collect();
    let named = segments.join("::");
    // Not only the leaf: a prefix that is an alias, or a namespace name two modules share, can be resolved by Ruby
    // through a namespace (or its ancestors) other than the one whose class the suffix matches.
    for (i, seg) in segments.iter().enumerate() {
        if app.library_classes.iter().any(|c| c.constants().any(|(n, _)| n.as_str() == *seg)) {
            return None;
        }
        if i + 1 < segments.len() {
            // (a namespace only its classes' names open, `module Catalog` around `Catalog::Label`, counts too)
            let mut owners: Vec<&str> = app
                .library_classes
                .iter()
                .map(|c| c.name.0.as_str())
                .flat_map(|n| n.match_indices("::").map(move |(at, _)| &n[..at]).chain(std::iter::once(n)))
                .filter(|n| n.rsplit("::").next() == Some(*seg))
                .collect();
            owners.sort_unstable();
            owners.dedup();
            if owners.len() > 1 {
                return None;
            }
        }
    }
    let suffix = format!("::{named}");
    let mut found: Vec<&str> = app
        .library_classes
        .iter()
        .filter(|c| !c.is_module)
        .map(|c| c.name.0.as_str())
        .filter(|n| *n == named || (!absolute && n.ends_with(&suffix)))
        .collect();
    found.sort_unstable();
    found.dedup();
    (found.len() == 1).then(|| found[0].to_string())
}

/// `name` and the classes it inherits, nearest first: each superclass read off whichever declaration of the class
/// names one (a reopening may name none).
fn component_ancestors(app: &App, name: &str) -> Vec<String> {
    let mut out = vec![name.to_string()];
    let mut current = name.to_string();
    for _ in 0..32 {
        let Some(parent) = app.library_classes.iter().filter(|c| c.name.0.as_str() == current).find_map(|c| c.parent.clone()) else { break };
        current = parent.0.as_str().to_string();
        out.push(current.clone());
    }
    out
}

/// Whether `full` or a class it inherits, below `ViewComponent::Base`, defines its own `initialize`.
fn initialize_below_component_base(app: &App, full: &str) -> bool {
    for name in component_ancestors(app, full) {
        if name == "ViewComponent::Base" {
            return false;
        }
        if app.library_classes.iter().filter(|c| c.name.0.as_str() == name).flat_map(|c| c.methods()).any(|m| m.name.as_str() == "initialize" && m.receiver == crate::dialect::MethodReceiver::Instance) {
            return true;
        }
    }
    false
}

/// Whether `class` is a ViewComponent: `ViewComponent::Base` among its superclasses.
fn renders_as_component(app: &App, class: &crate::ident::ClassId) -> bool {
    let mut current = Some(class.clone());
    let mut depth = 0;
    while let Some(name) = current {
        if name.0.as_str() == "ViewComponent::Base" {
            return true;
        }
        depth += 1;
        if depth > 32 {
            return false;
        }
        // Not the first declaration's: a reopening that names no superclass may come before the one that does.
        current = app.library_classes.iter().filter(|c| c.name == name).find_map(|c| c.parent.clone());
    }
    false
}

/// `<%= helper do %>INNER<% end %>` as Rails' `capture` runs it: INNER writes a buffer of its own, which the block
/// answers marked safe, not the template's `_buf`, which would take INNER ahead of the helper's own markup.
fn capture_output_blocks(e: &mut Expr, depth: usize, prefix: &str) {
    // Under the escaping `html_escape((EXPR).to_s)` and the `.to_s` the compile closes the block with.
    fn output_block_body(e: &mut Expr) -> Option<&mut Expr> {
        let step = match &*e.node {
            ExprNode::Send { method, args, block: None, .. } if method.as_str() == "html_escape" && args.len() == 1 => 1,
            ExprNode::Send { recv: Some(_), method, args, block: None, .. } if method.as_str() == "to_s" && args.is_empty() => 2,
            _ => 0,
        };
        match (&mut *e.node, step) {
            (ExprNode::Send { args, .. }, 1) => output_block_body(&mut args[0]),
            (ExprNode::Send { recv: Some(recv), .. }, 2) => output_block_body(recv),
            (ExprNode::Send { block: Some(block), .. }, _) => match &mut *block.node {
                ExprNode::Lambda { body, .. } => Some(body),
                _ => None,
            },
            _ => None,
        }
    }
    fn writes_buf(e: &Expr) -> bool {
        let mut found = matches!(&*e.node, ExprNode::Assign { target: LValue::Var { name, .. }, .. } if name.as_str() == "_buf");
        e.node.for_each_child(&mut |c| found = found || writes_buf(c));
        found
    }
    fn rename(e: &mut Expr, to: &crate::ident::Symbol) {
        match &mut *e.node {
            ExprNode::Var { name, .. } | ExprNode::Assign { target: LValue::Var { name, .. }, .. } if name.as_str() == "_buf" => *name = to.clone(),
            _ => {}
        }
        e.node.for_each_child_mut(&mut |c| rename(c, to));
    }
    if let ExprNode::Assign { target: LValue::Var { name, .. }, value } = &mut *e.node
        && name.as_str() == "_buf"
        && let ExprNode::Send { method, args, .. } = &mut *value.node
        && method.as_str() == "+"
        && let [arg] = args.as_mut_slice()
    {
        let inner = output_block_body(arg);
        if let Some(body) = inner
            && writes_buf(body)
        {
            capture_output_blocks(body, depth + 1, prefix);
            let cap = crate::ident::Symbol::from(format!("{prefix}{depth}").as_str());
            rename(body, &cap);
            let span = body.span;
            let init = Expr::new(span, ExprNode::Assign {
                target: LValue::Var { name: cap.clone(), id: crate::ident::VarId(0) },
                value: Expr::new(span, ExprNode::Lit { value: crate::expr::Literal::Str { value: String::new() } }),
            });
            let helpers = Expr::new(crate::span::Span::synthetic(), ExprNode::Const { path: vec![crate::ident::Symbol::from("ActionView"), crate::ident::Symbol::from("ViewHelpers")] });
            let read = Expr::new(span, ExprNode::Var { name: cap, id: crate::ident::VarId(0) });
            let result = Expr::new(span, ExprNode::Send { recv: Some(helpers), method: crate::ident::Symbol::from("raw"), args: vec![read], block: None, parenthesized: true });
            let old = std::mem::replace(body, Expr::new(span, ExprNode::Seq { exprs: vec![] }));
            *body = Expr::new(span, ExprNode::Seq { exprs: vec![init, old, result] });
            return;
        }
    }
    e.node.for_each_child_mut(&mut |c| capture_output_blocks(c, depth, prefix));
}

/// A compiled template's `_buf = _buf + (EXPR).to_s` as Rails' `<%= %>` writes it: escaped unless html_safe; its text
/// as written; and the buffer, at the end, marked safe as a template's output is. Not with `.html_safe`, which the
/// emit drops from an app's code: `ActionView::ViewHelpers.raw`, which it keeps.
fn escape_template_output(body: &mut Expr) {
    fn walk(e: &mut Expr) {
        if let ExprNode::Assign { target: LValue::Var { name, .. }, value } = &mut *e.node
            && name.as_str() == "_buf"
            && let ExprNode::Send { recv: Some(buf), method, args, .. } = &mut *value.node
            && method.as_str() == "+"
            && matches!(&*buf.node, ExprNode::Var { name, .. } if name.as_str() == "_buf")
            && let [arg] = args.as_mut_slice()
            && let ExprNode::Send { recv: Some(_), method: to_s, args: none, block: None, .. } = &*arg.node
            && to_s.as_str() == "to_s"
            && none.is_empty()
        {
            // Not the value itself: `<%= 42 %>` and `<%= nil %>` escape its `to_s`, which keeps a safe buffer's mark.
            let inner = arg.clone();
            let helpers = Expr::new(crate::span::Span::synthetic(), ExprNode::Const { path: vec![crate::ident::Symbol::from("ActionView"), crate::ident::Symbol::from("ViewHelpers")] });
            let escaped = Expr::new(
                arg.span,
                ExprNode::Send { recv: Some(helpers), method: crate::ident::Symbol::from("html_escape"), args: vec![inner], block: None, parenthesized: true },
            );
            *arg = escaped;
        }
        e.node.for_each_child_mut(&mut |c| walk(c));
    }
    walk(body);
    // Not a name the template's own code holds: its locals live in the same method.
    fn locals(e: &Expr, out: &mut Vec<String>) {
        match &*e.node {
            ExprNode::Var { name, .. } | ExprNode::Assign { target: LValue::Var { name, .. }, .. } => out.push(name.as_str().to_string()),
            _ => {}
        }
        e.node.for_each_child(&mut |c| locals(c, out));
    }
    let mut held = Vec::new();
    locals(body, &mut held);
    let mut prefix = String::from("_vc_cap");
    while held.iter().any(|n| n.starts_with(&prefix)) {
        prefix.push('_');
    }
    capture_output_blocks(body, 1, &prefix);
    if let ExprNode::Seq { exprs } = &mut *body.node
        && let Some(last) = exprs.last_mut()
        && matches!(&*last.node, ExprNode::Var { name, .. } if name.as_str() == "_buf")
    {
        let buf = last.clone();
        let helpers = Expr::new(crate::span::Span::synthetic(), ExprNode::Const { path: vec![crate::ident::Symbol::from("ActionView"), crate::ident::Symbol::from("ViewHelpers")] });
        *last = Expr::new(buf.span, ExprNode::Send { recv: Some(helpers), method: crate::ident::Symbol::from("raw"), args: vec![buf], block: None, parenthesized: true });
    }
}

/// Not left to `Faker.const_get` and `send`: the names they take are the `#{…}` tokens of the app's faker translations.
pub(super) fn fold_faker_parse(app: &mut App) {
    let Some(base) = app.library_classes.iter().position(|c| c.name.0.as_str() == "Faker::Base") else { return };
    let is_parse = |m: &crate::dialect::MethodDef| m.receiver == crate::dialect::MethodReceiver::Class && m.name.as_str() == "parse";
    let Some(parse) = app.library_classes[base].methods().position(is_parse) else { return };
    let tokens = faker_tokens(&app.i18n);
    // Not a method that needs an argument: `send(meth)` passes none, and Ruby raises there.
    let callable = |m: &crate::dialect::MethodDef| {
        m.receiver == crate::dialect::MethodReceiver::Class
            && m.unsupported_formals.is_none()
            && m.params.iter().all(|p| p.default.is_some() || p.rest || (p.keyword && p.default.is_some()))
    };
    let faker: Vec<&crate::dialect::LibraryClass> = app.library_classes.iter().filter(|c| c.name.0.as_str().starts_with("Faker::")).collect();
    let ancestry = |lc: &crate::dialect::LibraryClass| {
        let mut chain = vec![lc.name.0.as_str().to_string()];
        let mut at = lc.parent.clone();
        while let Some(p) = at.filter(|p| !chain.iter().any(|c| c == p.0.as_str())) {
            chain.push(p.0.as_str().to_string());
            at = faker.iter().find(|c| c.name == p).and_then(|c| c.parent.clone());
        }
        chain
    };
    let declared = |name: &str| faker.iter().find(|c| c.name.0.as_str() == name);
    // Not the declared methods alone: a subclass answers its ancestors' class methods, with itself as the receiver.
    let mut methods: std::collections::BTreeMap<String, std::collections::BTreeSet<String>> = Default::default();
    // A public method `respond_to?` finds but `send(meth)` cannot call with no argument, with Ruby's ArgumentError message.
    let mut arity_errors: std::collections::BTreeMap<(String, String), String> = Default::default();
    let mut parsers: HashSet<String> = HashSet::default();
    for lc in &faker {
        let entry = methods.entry(lc.name.0.as_str().to_string()).or_default();
        let mut seen: HashSet<String> = HashSet::default();
        for c in ancestry(lc).iter().filter_map(|n| declared(n)) {
            // Not every ancestor's method, nor a class's first `def`: the nearest, last definition decides, private or not.
            for m in c.methods().rev().filter(|m| m.receiver == crate::dialect::MethodReceiver::Class) {
                if seen.insert(m.name.as_str().to_string()) && m.visibility == crate::dialect::MethodVisibility::Public {
                    if callable(m) {
                        entry.insert(m.name.as_str().to_string());
                    } else if let Some(message) = zero_arity_error(m) {
                        entry.insert(m.name.as_str().to_string());
                        arity_errors.insert((lc.name.0.as_str().to_string(), m.name.as_str().to_string()), message);
                    }
                }
            }
            if c.methods().any(|m| calls_parse(&m.body)) {
                parsers.insert(lc.name.0.as_str().to_string());
            }
        }
    }
    let is_name = |s: &str| {
        let mut chars = s.chars();
        chars.next().is_some_and(|c| c.is_ascii_lowercase() || c == '_')
            && s.trim_end_matches(['?', '!']).chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    };
    // Not every bare arm on Base: on the class that calls `parse`, its arms leave the tree with it when nothing reaches it.
    let mut named: std::collections::BTreeSet<(String, String)> = Default::default();
    let mut own: std::collections::BTreeMap<String, std::collections::BTreeSet<String>> = Default::default();
    for (class, method) in tokens.iter().filter(|(_, m)| is_name(m)) {
        match class {
            Some(short) => {
                let full = format!("Faker::{short}");
                if methods.get(&full).is_some_and(|ms| ms.contains(method)) {
                    named.insert((full, method.clone()));
                }
            }
            None => {
                for (c, _) in methods.iter().filter(|(c, ms)| parsers.contains(c.as_str()) && ms.contains(method)) {
                    own.entry(c.clone()).or_default().insert(method.clone());
                }
            }
        }
    }
    let dispatch = |name: &str, arms: &mut dyn Iterator<Item = (String, String)>, keyed: bool| -> (String, String) {
        let (params, test) = if keyed { ("(cls, meth)", "cls == {c:?} && meth == {m:?}") } else { ("(meth)", "meth == {m:?}") };
        let mut responds = format!("def self.__parse_{name}_responds?{params}\n");
        let mut sends = format!("def self.__parse_{name}_send{params}\n");
        for (c, m) in arms {
            // Not the full name: a `"Faker::…"` string is read as naming that class, which keeps it in the tree.
            let short = c.strip_prefix("Faker::").unwrap_or(&c);
            let cond = test.replace("{c:?}", &format!("{short:?}")).replace("{m:?}", &format!("{m:?}"));
            responds.push_str(&format!("  return true if {cond}\n"));
            match arity_errors.get(&(c.clone(), m.clone())) {
                Some(message) => sends.push_str(&format!("  raise ArgumentError, {message:?} if {cond}\n")),
                None => sends.push_str(&format!("  return {c}.{m} if {cond}\n")),
            }
        }
        responds.push_str("  false\nend\n");
        sends.push_str("  nil\nend\n");
        (responds, sends)
    };
    let owner = app.library_classes[base].name.clone();
    // Not left at a synthetic span: a body outside the gem's files is the app's own, which reaches every class it names.
    let at = |lc: &crate::dialect::LibraryClass| lc.methods().next().map(|m| m.body.span);
    let mut added: Vec<(String, crate::dialect::MethodDef)> = Vec::new();
    let (r, s_) = dispatch("named", &mut named.iter().cloned(), true);
    let (r0, s0) = dispatch("own", &mut std::iter::empty(), false);
    for src in [r, s_, r0, s0] {
        let Some(mut def) = synthesized_def(&src, &owner) else { return };
        let Some(span) = at(&app.library_classes[base]) else { return };
        respan_def(&mut def, span);
        added.push((owner.0.as_str().to_string(), def));
    }
    for (class, ms) in &own {
        let Some(lc) = app.library_classes.iter().find(|c| c.name.0.as_str() == class) else { continue };
        let Some(span) = at(lc) else { continue };
        let (r, s_) = dispatch("own", &mut ms.iter().map(|m| (class.clone(), m.clone())), false);
        for src in [r, s_] {
            let Some(mut def) = synthesized_def(&src, &lc.name) else { return };
            respan_def(&mut def, span);
            added.push((class.clone(), def));
        }
    }
    let (Some(class_value), Some(responds_call), Some(send_call)) = (
        synthesized_expr("kls ? kls.chop : self.to_s"),
        synthesized_expr("kls ? Faker::Base.__parse_named_responds?(cls, meth) : __parse_own_responds?(meth)"),
        synthesized_expr("kls ? Faker::Base.__parse_named_send(cls, meth) : __parse_own_send(meth)"),
    ) else {
        return;
    };
    let mut body = app.library_classes[base].method_at(parse).body.clone();
    let (mut class_value, mut responds_call, mut send_call) = (class_value, responds_call, send_call);
    for e in [&mut class_value, &mut responds_call, &mut send_call] {
        respan(e, body.span);
    }
    let mut rewrote = 0;
    rewrite_faker_parse(&mut body, &class_value, &responds_call, &send_call, &mut rewrote);
    // Not a partial rewrite: a `cls` left a class object would meet a dispatch that takes its name.
    if rewrote != 3 {
        return;
    }
    app.library_classes[base].method_at_mut(parse).body = body;
    for (class, def) in added {
        if let Some(lc) = app.library_classes.iter_mut().find(|c| c.name.0.as_str() == class) {
            lc.add_method(def);
        }
    }
}

/// Ruby's ArgumentError message for `m` called with no argument, or `None` when it takes none (or a form this does
/// not spell: a block or anything `unsupported_formals` names).
fn zero_arity_error(m: &crate::dialect::MethodDef) -> Option<String> {
    if m.unsupported_formals.is_some() {
        return None;
    }
    // Not a flattened keyword slot (`style: nil`, `**opts` read positionally by the ingest): Ruby counts neither.
    let positional: Vec<&crate::dialect::Param> =
        m.params.iter().filter(|p| !p.keyword && !p.forwarding && !p.from_keyword && !p.from_kwrest).collect();
    let required = positional.iter().filter(|p| p.default.is_none() && !p.rest).count();
    let keywords: Vec<String> =
        m.params.iter().filter(|p| p.keyword && p.default.is_none() && !p.rest).map(|p| p.name.as_str().to_string()).collect();
    if required > 0 {
        let optional = positional.iter().filter(|p| p.default.is_some()).count();
        let expected = if positional.iter().any(|p| p.rest) {
            format!("{required}+")
        } else if optional > 0 {
            format!("{required}..{}", required + optional)
        } else {
            required.to_string()
        };
        let keyword_note = match keywords.len() {
            0 => String::new(),
            1 => format!("; required keyword: {}", keywords[0]),
            _ => format!("; required keywords: {}", keywords.join(", ")),
        };
        return Some(format!("wrong number of arguments (given 0, expected {expected}{keyword_note})"));
    }
    match keywords.len() {
        0 => None,
        1 => Some(format!("missing keyword: :{}", keywords[0])),
        _ => Some(format!("missing keywords: {}", keywords.iter().map(|k| format!(":{k}")).collect::<Vec<_>>().join(", "))),
    }
}

fn faker_tokens(catalog: &crate::i18n::Catalog) -> std::collections::BTreeSet<(Option<String>, String)> {
    let token = regex::Regex::new(r"#\{([A-Za-z]+\.)?([^}]+)\}").expect("token pattern");
    let mut out = std::collections::BTreeSet::new();
    let mut scan = |text: &str| {
        for c in token.captures_iter(text) {
            out.insert((c.get(1).map(|k| k.as_str().trim_end_matches('.').to_string()), c[2].to_string()));
        }
    };
    let catalog = catalog.or_rails_default();
    for c in std::iter::once(catalog).chain(catalog.others.iter()) {
        for (key, text) in c.ordered_nodes() {
            if let Some(text) = text.filter(|_| key.starts_with("faker.")) {
                scan(text);
            }
        }
        for (key, value) in c.values.iter().filter(|(k, _)| k.starts_with("faker.")) {
            if let crate::i18n::Opaque::Array(items) = value {
                for item in items {
                    match item {
                        crate::i18n::OpaqueItem::Str(text) | crate::i18n::OpaqueItem::Sym(text) => scan(text),
                        crate::i18n::OpaqueItem::Nil => {}
                    }
                }
            }
        }
    }
    out
}

fn synthesized_def(source: &str, owner: &crate::ident::ClassId) -> Option<crate::dialect::MethodDef> {
    let parsed = ruby_prism::parse(source.as_bytes());
    let program = parsed.node().as_program_node()?;
    let node = program.statements().body().iter().next()?;
    let def = node.as_def_node()?;
    let (method, _) = super::prism::scope(|| super::library_class::ingest_library_method_with_keywords(&def, owner, "<faker parse>", true));
    method.ok()
}

fn synthesized_expr(source: &str) -> Option<Expr> {
    let parsed = ruby_prism::parse(source.as_bytes());
    let program = parsed.node().as_program_node()?;
    let node = program.statements().body().iter().next()?;
    let (expr, _) = super::prism::scope(|| super::expr::ingest_expr(&node, "<faker parse>"));
    expr.ok()
}

fn rewrite_faker_parse(e: &mut Expr, class_value: &Expr, responds: &Expr, send: &Expr, rewrote: &mut usize) {
    let local = |e: &Expr, name: &str| matches!(&*e.node, ExprNode::Var { name: n, .. } if n.as_str() == name);
    match &*e.node {
        ExprNode::Assign { target: LValue::Var { name, .. }, value } if name.as_str() == "cls"
            && matches!(&*value.node, ExprNode::If { .. }) && sends(value, "const_get") =>
        {
            if let ExprNode::Assign { value, .. } = &mut *e.node {
                *value = class_value.clone();
            }
            *rewrote += 1;
            return;
        }
        ExprNode::Send { recv: Some(r), method, args, .. }
            if local(r, "cls") && matches!(args.as_slice(), [a] if local(a, "meth"))
                && matches!(method.as_str(), "respond_to?" | "send") =>
        {
            let replacement = if method.as_str() == "send" { send } else { responds };
            let span = e.span;
            *e = replacement.clone();
            e.span = span;
            *rewrote += 1;
            return;
        }
        _ => {}
    }
    e.node.for_each_child_mut(&mut |c| rewrite_faker_parse(c, class_value, responds, send, rewrote));
}

fn calls_parse(e: &Expr) -> bool {
    let own = matches!(&*e.node, ExprNode::Send { recv, method, .. }
        if method.as_str() == "parse" && recv.as_ref().is_none_or(|r| matches!(&*r.node, ExprNode::SelfRef)));
    let mut found = own;
    e.node.for_each_child(&mut |c| found = found || calls_parse(c));
    found
}

fn respan_def(def: &mut crate::dialect::MethodDef, span: crate::span::Span) {
    def.name_span = span;
    respan(&mut def.body, span);
}

/// Not resolved by where it is written: the span is borrowed, and the source there names something else.
fn respan(e: &mut Expr, span: crate::span::Span) {
    e.span = span;
    if matches!(&*e.node, ExprNode::Const { .. }) {
        e.decisions |= crate::expr::GENERATED_CONST_REF;
    }
    e.node.for_each_child_mut(&mut |c| respan(c, span));
}

/// Whether each `AASM` the app's Ruby names is one of `includers`' own `include AASM`. A name anywhere else may be an
/// include this does not read (a controller's, `included do … end`'s, `Order.include(AASM)`), which hands aasm other records.
fn aasm_named_only_by(app: &App, includers: &[&str]) -> bool {
    let mut seen = 0;
    for file in &app.sources {
        if file.path.contains(super::source_gems::MOUNT) && file.path.contains("/aasm-") {
            continue;
        }
        let ident = |c: char| c.is_alphanumeric() || c == '_';
        let named = file.text.lines().filter(|line| !line.trim_start().starts_with('#')).flat_map(|line| line.match_indices("AASM").map(move |(at, _)| (line, at)));
        let count = named
            .filter(|(line, at)| {
                let (before, after) = (&line[..*at], &line[at + "AASM".len()..]);
                // Not `AASM::InvalidTransition`, but a class the record is handed to may be handed another value by the app.
                let another = after.starts_with("::") && !after.starts_with("::Core") && !after.starts_with("::InstanceBase");
                !before.ends_with(ident) && !after.starts_with(ident) && !another && before.trim() != "module"
            })
            .count();
        if count == 0 {
            continue;
        }
        let defines = |class: &&&str| {
            let leaf = class.rsplit("::").next().unwrap_or(class);
            file.text.lines().any(|line| {
                line.trim_start().strip_prefix("class ").is_some_and(|rest| rest.split([' ', '<', ';']).next().is_some_and(|name| name.rsplit("::").next() == Some(leaf)))
            })
        };
        if includers.iter().filter(defines).count() != count {
            return false;
        }
        seen += count;
    }
    seen == includers.len()
}

/// The class every record aasm is handed is an instance of: the one class that includes `AASM`, or the nearest class
/// all of them descend from. None where a module includes it, whose own includers are not all read here, or where
/// they share no class of the program.
fn aasm_record_class(app: &App) -> Option<String> {
    let named = |id: &crate::ident::ClassId| id.0.as_str().trim_start_matches("::") == "AASM";
    let models = app.models.iter().filter(|m| crate::analyze::model_includes(m).iter().any(named)).map(|m| m.name.0.as_str());
    let mut includers: Vec<&str> = models.collect();
    for lc in app.library_classes.iter().filter(|lc| lc.includes().any(named)) {
        if lc.is_module {
            return None;
        }
        includers.push(lc.name.0.as_str());
    }
    if !aasm_named_only_by(app, &includers) {
        return None;
    }
    let parents = app.class_parents();
    let lineage = |class: &str| {
        let mut out = vec![class.to_string()];
        while let Some(Some(parent)) = parents.get(out[out.len() - 1].as_str()) {
            if out.iter().any(|seen| seen == parent) {
                break;
            }
            out.push(parent.to_string());
        }
        out
    };
    let (first, rest) = includers.split_first()?;
    let rest: Vec<Vec<String>> = rest.iter().map(|class| lineage(class)).collect();
    lineage(first).into_iter().find(|class| parents.contains_key(class.as_str()) && rest.iter().all(|line| line.contains(class)))
}

/// What a gem's `owner` holds that no call site types, as [`aasm_held_types`] gives it, each only where the app's own
/// code says so: Spinel trusts a declared type without a check.
pub(crate) fn held_types(app: &App, owner: &str) -> Vec<(&'static str, Option<&'static str>, crate::ty::Ty)> {
    if owner == "ViewComponent::Slot" {
        let component = crate::ty::Ty::Class { id: crate::ident::ClassId(crate::ident::Symbol::from("ViewComponent::Base")), args: vec![].into() };
        return if slots_hold_components_alone(app) { vec![("__vc_component_instance=", Some("value"), component)] } else { Vec::new() };
    }
    aasm_held_types(app, owner)
}

/// Whether every slot of the app's components that holds an object with a `render_in` holds a component. view_component
/// takes any such object from a lambda slot, and builds any class a slot names as it runs.
fn slots_hold_components_alone(app: &App) -> bool {
    // An app that writes the variable itself, or reopens the slot.
    let named = |file: &crate::span::SourceFile| {
        let gem = file.path.contains(super::source_gems::MOUNT) && file.path.contains("/view_component-");
        !gem && !file.path.starts_with("(roundhouse)/")
            && file.text.contains("__vc_component_instance")
    };
    if app.sources.iter().any(named) {
        return false;
    }
    // Not the class a slot names, where `new` may answer another object: a component's own, or a module's it may extend.
    let another_new = app.library_classes.iter().any(|class| {
        class.methods().any(|m| {
            m.name.as_str() == "new" && (class.is_module || (m.receiver == crate::dialect::MethodReceiver::Class && renders_as_component(app, &class.name)))
        })
    });
    if another_new {
        return false;
    }
    app.library_classes.iter().filter(|c| !c.is_module && renders_as_component(app, &c.name)).all(|class| {
        let written = |name: &str| class.methods().any(|m| m.name.as_str() == name);
        // Not a slot whose methods `view_component_slots` did not write: what it holds is not read here.
        let read = class.calls().all(|call| match &*call.node {
            ExprNode::Send { method, args, .. } if matches!(method.as_str(), "renders_one" | "renders_many") => match args.as_slice() {
                [name] => matches!(&*name.node, ExprNode::Lit { value: Literal::Sym { .. } }),
                [name, _] => match &*name.node {
                    ExprNode::Lit { value: Literal::Sym { value } } => {
                        written(&format!("_call_{}", value.as_str())) || written(&format!("__vc_build_{}", value.as_str()))
                    }
                    _ => false,
                },
                _ => false,
            },
            ExprNode::Send { method, .. } => !matches!(method.as_str(), "register_slot" | "register_polymorphic_slot"),
            _ => true,
        });
        read && class.methods().all(|m| {
            if m.name.as_str().starts_with("__vc_build_") {
                builds_component(app, &m.body)
            } else if m.name.as_str().starts_with("_call_") {
                !returns_early(&m.body) && answers_text_or_component(app, &m.body)
            } else {
                true
            }
        })
    })
}

/// `::Ui::Link.new(…)`, of a component.
fn builds_component(app: &App, e: &Expr) -> bool {
    match &*e.node {
        ExprNode::Seq { exprs } if exprs.len() == 1 => builds_component(app, &exprs[0]),
        ExprNode::Send { recv: Some(recv), method, .. } if method.as_str() == "new" => match &*recv.node {
            ExprNode::Const { path } => {
                let name = path.iter().map(|p| p.as_str()).filter(|p| !p.is_empty()).collect::<Vec<_>>().join("::");
                renders_as_component(app, &crate::ident::ClassId(crate::ident::Symbol::from(name.as_str())))
            }
            _ => false,
        },
        _ => false,
    }
}

fn returns_early(e: &Expr) -> bool {
    let mut found = false;
    visit(e, &mut |e| found |= matches!(&*e.node, ExprNode::Return { .. }));
    found
}

/// Whether `e` is known to answer a String, nil or a component, none of which is another object with a `render_in`.
fn answers_text_or_component(app: &App, e: &Expr) -> bool {
    let text = |ty: &crate::ty::Ty| match ty {
        crate::ty::Ty::Str | crate::ty::Ty::Nil | crate::ty::Ty::Int | crate::ty::Ty::Bool | crate::ty::Ty::Sym => true,
        crate::ty::Ty::Class { id, .. } => id.0.as_str() == "ActiveSupport::SafeBuffer" || renders_as_component(app, id),
        _ => false,
    };
    let typed = match &e.ty {
        Some(crate::ty::Ty::Union { variants }) => variants.iter().all(text),
        Some(ty) => text(ty),
        None => false,
    };
    typed
        || match &*e.node {
            ExprNode::Seq { exprs } => exprs.last().is_some_and(|last| answers_text_or_component(app, last)),
            ExprNode::If { then_branch, else_branch, .. } => answers_text_or_component(app, then_branch) && answers_text_or_component(app, else_branch),
            ExprNode::StringInterp { .. } => true,
            ExprNode::Lit { value } => matches!(value, Literal::Str { .. } | Literal::Nil),
            // `content_tag(…)` as the view lowering writes it, with no type of its own.
            ExprNode::Send { recv: Some(recv), method, args, .. } if method.as_str() == "html_safe" && args.is_empty() => {
                matches!(&*recv.node, ExprNode::StringInterp { .. } | ExprNode::Lit { value: Literal::Str { .. } })
            }
            _ => builds_component(app, e),
        }
}

/// What aasm's `owner` holds that no call site types, as (method, parameter, type), the parameter `None` for what a
/// reader answers. aasm hands the record its machine belongs to from method to method (`event.fire(self)`, `Invoker.new(code, record, args)`) and sends it,
/// and its configuration, names only the run knows: with the receiver unknown too, each such send may reach any class.
pub(crate) fn aasm_held_types(app: &App, owner: &str) -> Vec<(&'static str, Option<&'static str>, crate::ty::Ty)> {
    let Some(aasm) = owner.strip_prefix("AASM::") else { return Vec::new() };
    let class = |name: &str| crate::ty::Ty::Class { id: crate::ident::ClassId(crate::ident::Symbol::from(name)), args: vec![].into() };
    let record: &[(&str, Option<&str>)] = match aasm {
        "InstanceBase" => &[("initialize", Some("instance"))],
        "Core::Event" => &[
            ("may_fire?", Some("obj")), ("fire", Some("obj")), ("_fire", Some("obj")), ("fire_transition_callbacks", Some("obj")),
            ("fire_global_callbacks", Some("record")), ("fire_callbacks", Some("record")), ("invoke_callbacks", Some("record")),
        ],
        "Core::Transition" => &[
            ("allowed?", Some("obj")), ("execute", Some("obj")), ("invoke_success_callbacks", Some("obj")),
            ("invoke_callbacks_compatible_with_guard", Some("record")), ("_fire_callbacks", Some("record")),
        ],
        "Core::State" => &[("fire_callbacks", Some("record")), ("_fire_callbacks", Some("record"))],
        "Core::Invoker" | "Core::Invokers::BaseInvoker" => &[("initialize", Some("record")), ("record", None)],
        "Base" => {
            let machine = class("AASM::StateMachine");
            return vec![("initialize", Some("state_machine"), machine.clone()), ("state_machine", None, machine)];
        }
        "StateMachine" => return vec![("config=", Some("value"), class("AASM::Configuration"))],
        _ => return Vec::new(),
    };
    let Some(shared) = aasm_record_class(app) else { return Vec::new() };
    record.iter().map(|(method, param)| (*method, *param, class(&shared))).collect()
}
