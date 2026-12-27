use roundhouse::build_target::BuildTarget;

use super::auto_source_gem_contract as auto_source_gem;

fn mentions(tree: &std::path::Path, needle: &str) -> bool {
    walkdir(tree).iter().any(|p| std::fs::read_to_string(p).is_ok_and(|text| text.contains(needle)))
}

fn walkdir(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            out.extend(walkdir(&path));
        } else if path.extension().is_some_and(|e| e == "rb") {
            out.push(path);
        }
    }
    out
}

#[test]
fn the_spinel_tree_compiles_the_installed_gem_and_its_dependency() {
    let (emitted, errors) = auto_source_gem::overlay().emit(BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:#?}");
    assert!(mentions(&emitted, "module Greetings"), "greetings is not in the Spinel tree");
    assert!(mentions(&emitted, "module Exclaim"), "exclaim is not in the Spinel tree");
    // Spelled whole: runtime/multipart.rb has `def self.boundary`.
    assert!(!mentions(&emitted, "class Bindings\n"), "an unreached gem class is in the Spinel tree");
    assert!(!mentions(&emitted, "def self.bound(values)"), "an unreached gem method is in the Spinel tree");
    assert!(mentions(&emitted, "@width = value.to_i * 2"), "a writer reached by a built name is not in the Spinel tree");
}

#[test]
fn the_ruby_tree_loads_the_real_gem_instead() {
    let (emitted, errors) = auto_source_gem::overlay().emit(BuildTarget::Ruby);
    assert!(errors.is_empty(), "{errors:#?}");
    assert!(!mentions(&emitted, "module Greetings"), "greetings is compiled into the Ruby tree");
    assert!(!mentions(&emitted, "module Exclaim"), "exclaim is compiled into the Ruby tree");
    let gemfile = std::fs::read_to_string(emitted.join("Gemfile")).expect("Gemfile");
    assert!(gemfile.contains("gem \"greetings\""), "{gemfile}");
}

fn loud_overlay() -> super::emit_and_run::Overlay {
    auto_source_gem::overlay()
        .edit("Gemfile.lock", "    greetings (1.0)\n      exclaim\n", "    greetings (1.0)\n      exclaim\n    greetings_loud (1.0)\n      greetings\n")
        .edit("Gemfile.lock", "DEPENDENCIES\n", "DEPENDENCIES\n  greetings_loud\n")
        .write(
            "vendor/bundle/ruby/3.4.0/gems/greetings_loud-1.0/lib/greetings_loud.rb",
            "module Greetings\n  class Formatter\n    def self.loud(text)\n      shout(text) + \"!!\"\n    end\n  end\nend\n",
        )
}

/// A direct dependency that depends on a gem compiled from source is Bundler's to require, and it
/// extends that gem as it loads (devise_invitable's `Devise.add_module`): it is compiled with it, though
/// the app names nothing of its own.
#[test]
fn a_gem_that_extends_a_compiled_gem_comes_with_it() {
    let (emitted, errors) = loud_overlay()
        .edit("app/models/article.rb", "  def shouted_title\n", "  def loud_title\n    Greetings::Formatter.loud(title)\n  end\n\n  def shouted_title\n")
        .emit(BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:#?}");
    assert!(mentions(&emitted, "def self.loud(text)"), "the extending gem is not in the Spinel tree");
}

/// One in a group a deployed app never requires is left out (#2637).
#[test]
fn a_development_gem_that_extends_a_compiled_gem_stays_out() {
    let compiled = |groups: &str| {
        let source = "source \"https://rubygems.org\"\n";
        let (_emitted, app, _errors) = loud_overlay().edit("Gemfile", source, &format!("{source}{groups}")).emit_with_app(BuildTarget::Spinel);
        app.auto_source_gems.contains(&"greetings_loud".to_string())
    };
    assert!(!compiled("group :development, :test do\n  gem \"greetings_loud\"\nend\n"));
    assert!(!compiled("gem \"greetings_loud\", group: :test\n"));
    assert!(compiled("gem \"greetings_loud\"\n"));
    assert!(compiled("gem \"greetings_loud\", groups: [:test, :production]\n"));
}

/// Its group says nothing where a gem the deployed app requires loads it.
#[test]
fn a_test_gem_a_production_gem_depends_on_comes_with_what_it_extends() {
    let source = "source \"https://rubygems.org\"\n";
    let app = |wrapper: &str| {
        let gemfile = format!("{source}gem \"greetings_loud\", group: :test\n{wrapper}\n");
        let (_emitted, app, _errors) = loud_overlay()
            .edit("Gemfile.lock", "    greetings_loud (1.0)\n", "    wrapper (1.0)\n      greetings_loud\n    greetings_loud (1.0)\n")
            .edit("Gemfile.lock", "DEPENDENCIES\n", "DEPENDENCIES\n  wrapper\n")
            .edit("Gemfile", source, &gemfile)
            .emit_with_app(BuildTarget::Spinel);
        app.auto_source_gems.contains(&"greetings_loud".to_string())
    };
    assert!(app("gem \"wrapper\""));
    assert!(!app("gem \"wrapper\", group: :test"));
}

/// A gem that hands another gem's loader a feature of its own (devise_invitable's `Devise.add_module :invitable,
/// model: "devise_invitable/models"`, which Devise autoloads under `Devise::Models`) has that file compiled:
/// the constant the loader registers is defined there and nowhere else.
#[test]
fn a_feature_handed_to_a_compiled_gem_s_loader_is_compiled() {
    let (emitted, errors) = auto_source_gem::overlay()
        .edit("Gemfile.lock", "    greetings (1.0)\n      exclaim\n", "    greetings (1.0)\n      exclaim\n    greetings_loud (1.0)\n      greetings\n")
        .edit("Gemfile.lock", "DEPENDENCIES\n", "DEPENDENCIES\n  greetings_loud\n")
        .edit(
            "vendor/bundle/ruby/3.4.0/gems/greetings-1.0/lib/greetings.rb",
            "require \"greetings/card\"\n",
            "require \"greetings/card\"\nrequire \"greetings/styles\"\n",
        )
        .write(
            "vendor/bundle/ruby/3.4.0/gems/greetings-1.0/lib/greetings/styles.rb",
            "module Greetings\n  module Styles\n    def self.add(name, path)\n      Styles.send(:autoload, name.to_s.capitalize.to_sym, path)\n    end\n  end\nend\n",
        )
        .write(
            "vendor/bundle/ruby/3.4.0/gems/greetings_loud-1.0/lib/greetings_loud.rb",
            "require \"greetings\"\n\nGreetings::Styles.add :loud, \"greetings_loud/style\"\n",
        )
        .write(
            "vendor/bundle/ruby/3.4.0/gems/greetings_loud-1.0/lib/greetings_loud/style.rb",
            "module Greetings\n  module Styles\n    module Loud\n      def self.apply(text)\n        text.upcase + \"!!\"\n      end\n    end\n  end\nend\n",
        )
        .edit("app/models/article.rb", "  def shouted_title\n", "  def styled_title\n    Greetings::Styles::Loud.apply(title)\n  end\n\n  def shouted_title\n")
        .emit(BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:#?}");
    assert!(mentions(&emitted, "def self.apply(text)"), "the handed feature's file is not in the Spinel tree");
}

/// A gem's bare read of a constant it defines only in another class is the
/// NameError Ruby raises there, not an unsupported constant.
#[test]
fn a_gem_s_bare_read_of_a_constant_nested_elsewhere_is_ruby_s_name_error() {
    let (_emitted, errors) = auto_source_gem::misnamed_overlay().emit(BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:#?}");
}

/// A gem's read whose root is only another namespace's last segment is Ruby's NameError where it runs.
#[test]
fn a_gem_s_read_of_a_root_only_nested_elsewhere_is_ruby_s_name_error() {
    let (_emitted, errors) = auto_source_gem::nested_leaf_overlay().emit(BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:#?}");
}

/// A gem class that mixes in a module named relatively (`include Shared` inside `module Greetings`) reads that
/// module's `Rules::Check` through its ancestors, as Ruby does: plain Ruby answers 7, not a NameError.
#[test]
fn a_gem_s_read_through_a_relatively_named_mixin_is_not_absent() {
    let run = auto_source_gem::misnamed_overlay()
        .write(
            "vendor/bundle/ruby/3.4.0/gems/greetings-1.0/lib/greetings/shared.rb",
            "module Greetings\n  module Shared\n    module Rules\n      Check = 7\n    end\n  end\n\n  module Codec\n    class Reader\n      include Shared\n\n      def check\n        Rules::Check\n      end\n    end\n  end\nend\n",
        )
        .edit("vendor/bundle/ruby/3.4.0/gems/greetings-1.0/lib/greetings.rb", "require \"greetings/codec\"\n", "require \"greetings/codec\"\nrequire \"greetings/shared\"\n")
        .write("app/models/widgets.rb", "module Widgets\n  module Rules\n    LIMIT = 1\n  end\nend\n")
        .edit("app/models/article.rb", "  def shouted_title\n", "  def mixed_check\n    Greetings::Codec::Reader.new.check\n  end\n\n  def shouted_title\n")
        .emit(BuildTarget::Spinel);
    let (emitted, errors) = run;
    let raised = |dir: &std::path::Path| -> bool {
        walk(dir).iter().any(|f| std::fs::read_to_string(f).is_ok_and(|t| t.contains("uninitialized constant Greetings::Codec::Reader::Rules")))
    };
    assert!(errors.is_empty(), "{errors:#?}");
    assert!(!raised(&emitted), "the mixin's Rules::Check was rewritten to a NameError: {errors:#?}");
}

fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() { out.extend(walk(&path)); } else { out.push(path); }
    }
    out
}

/// A gem's `const_set` of a name built with a literal prefix (aasm's `klass.const_set("STATE_#{name.upcase}", …)`,
/// through a local) makes only names with that prefix, so the constants nothing defines stay Ruby's NameError; a name
/// of no known shape may be any, and the read stays unsupported.
#[test]
fn a_gem_s_const_set_hides_only_the_names_it_may_make() {
    let state_const_set = "module Greetings\n  module States\n    def self.define(klass, name)\n      const_name = name.nil? ? \"STATE_#{name}\" : \"STATE_#{name.upcase}\"\n      klass.const_set(const_name, name)\n    end\n  end\nend\n";
    let with = |text: &str| {
        auto_source_gem::misnamed_overlay()
            .write("vendor/bundle/ruby/3.4.0/gems/greetings-1.0/lib/greetings/states.rb", text)
            .edit("vendor/bundle/ruby/3.4.0/gems/greetings-1.0/lib/greetings.rb", "require \"greetings/codec\"\n", "require \"greetings/codec\"\nrequire \"greetings/states\"\n")
            .emit(BuildTarget::Spinel)
            .1
    };
    let errors = with(state_const_set);
    assert!(errors.is_empty(), "{errors:#?}");
    let errors = with(&state_const_set.replace("klass.const_set(const_name, name)", "klass.const_set(name, name)"));
    assert!(errors.iter().any(|e| e.ends_with("constant not supported (all targets): MustImplement")), "{errors:#?}");
}

/// active_hash's `enum_accessor` calls `const_set` with no receiver, so it writes into the class that took the gem's
/// module: a class that did not still raises Ruby's NameError for a class nested elsewhere, and one that did may find it.
#[test]
fn a_gem_s_const_set_on_self_reaches_only_the_classes_with_its_module() {
    let names = "module Greetings\n  module Named\n    def self.included(base)\n      base.extend(Methods)\n    end\n\n    module Methods\n      def name_all(names)\n        names.each { |name| const_set(name, Class.new(StandardError)) }\n      end\n    end\n  end\nend\n";
    let with = |head: &str, gem: &str| {
        auto_source_gem::misnamed_overlay()
            .write("vendor/bundle/ruby/3.4.0/gems/greetings-1.0/lib/greetings/named.rb", gem)
            .edit("vendor/bundle/ruby/3.4.0/gems/greetings-1.0/lib/greetings.rb", "require \"greetings/codec\"\n", "require \"greetings/codec\"\nrequire \"greetings/named\"\n")
            .write("app/models/gate.rb", "class Gate\n  class Refused < StandardError; end\nend\n")
            // Another class's extend is not the teller's.
            .write("app/models/other.rb", "class Other\n  extend Greetings::Named::Methods\nend\n")
            .write("app/models/namer.rb", "module Namer\n  include Greetings::Named::Methods\nend\n")
            .write("app/models/teller.rb", &format!("class Teller\n{head}  def tell = raise(Refused.new(\"no\"))\nend\n"))
            .emit(BuildTarget::Spinel)
            .1
    };
    let refused = |errors: &[String]| errors.iter().any(|e| e.ends_with("constant not supported (all targets): Refused"));
    let errors = with("", names);
    assert!(!refused(&errors), "{errors:#?}");
    for head in ["  include Greetings::Named\n", "  extend Greetings::Named::Methods\n", "  send(:extend, ::Greetings::Named::Methods)\n", "  extend Namer\n", "  extend Class.new.singleton_class\n"] {
        let errors = with(head, names);
        assert!(refused(&errors), "{head}: {errors:#?}");
    }
    // The classes around, and the ones every class has above it.
    let taught = |other: &str| {
        auto_source_gem::misnamed_overlay()
            .write("vendor/bundle/ruby/3.4.0/gems/greetings-1.0/lib/greetings/named.rb", names)
            .edit("vendor/bundle/ruby/3.4.0/gems/greetings-1.0/lib/greetings.rb", "require \"greetings/codec\"\n", "require \"greetings/codec\"\nrequire \"greetings/named\"\n")
            .write("app/models/gate.rb", "class Gate\n  class Refused < StandardError; end\nend\n")
            .write("app/models/outer.rb", &format!("{other}class Outer\n  class Inner\n    def tell = raise(Refused.new(\"no\"))\n  end\nend\n"))
            .emit(BuildTarget::Spinel)
            .1
    };
    assert!(!refused(&taught("")), "{:#?}", taught(""));
    for other in [
        "class Outer\n  extend Greetings::Named::Methods\nend\n",
        "class Object\n  extend Greetings::Named::Methods\nend\n",
        "module Admin\n  class ::Outer\n    extend Greetings::Named::Methods\n  end\nend\n",
    ] {
        let errors = taught(other);
        assert!(refused(&errors), "{other}: {errors:#?}");
    }
    let installed = "module Greetings\n  module Named\n    def self.install(klass)\n      klass.define_singleton_method(:make) { |name| const_set(name, Class.new(StandardError)) }\n    end\n  end\nend\n";
    let errors = with("", installed);
    assert!(refused(&errors), "{errors:#?}");
    let errors = with("", &names.replace("const_set(name", "Object.const_set(name"));
    assert!(refused(&errors), "{errors:#?}");
    let errors = with("", &names.replace("names.each { |name| const_set(name, Class.new(StandardError)) }", "names.each { |name| Object.class_eval { const_set(name, 1) } }"));
    assert!(refused(&errors), "{errors:#?}");
}

/// A constant a gem assigns into another class (`MessageBus::BACKENDS = {}` at a file's top level, redis-client's
/// `CommandError::ERRORS = { … }` in `class RedisClient`) is that class's, as Ruby defines it.
#[test]
fn a_gem_s_constant_write_into_another_class_is_that_class_s() {
    let (_emitted, errors) = auto_source_gem::top_level_constant_overlay().emit(BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:#?}");
}

/// A gem file's top-level `Klass.prepend(Mod)` is Module#prepend, run as the file loads.
#[test]
fn a_gem_file_s_top_level_prepend_is_module_s() {
    let (_emitted, errors) = auto_source_gem::top_level_prepend_overlay().emit(BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:#?}");
}

/// A platform constant read in the load-time branch that tests `Socket` for it runs only where it exists; read
/// anywhere else it stays reported.
#[test]
fn a_gem_s_platform_constant_read_under_its_test_is_typed() {
    let (_emitted, errors) = auto_source_gem::platform_constant_overlay().emit(BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:#?}");
    let errors = auto_source_gem::platform_constant_overlay()
        .edit("vendor/bundle/ruby/3.4.0/gems/greetings-1.0/lib/greetings/keep_alive.rb", "[Socket::IPPROTO_TCP, Socket::TCP_KEEPINTVL]", "[Socket::SOL_TCP, Socket::TCP_KEEPINTVL]")
        .check_errors();
    assert!(errors.iter().any(|e| e.ends_with("constant not supported (all targets): Socket::SOL_TCP")), "{errors:#?}");
}

/// A rooted `::Absent` read in a gem class under a Rails framework's namespace is Ruby's NameError, which the gem
/// rescues; the framework may define only a relative read there.
#[test]
fn a_gem_s_rooted_read_in_a_framework_namespace_is_ruby_s_name_error() {
    let (_emitted, errors) = auto_source_gem::rooted_in_framework_overlay().emit(BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:#?}");
}

/// A gem file that requires a standard-library feature the Gemfile pins as a gem with a C extension
/// (`gem "openssl"`) is compiled as it is when the gem is left implicit: the Spinel side supplies the
/// feature either way. net-ssh's `HMAC::Abstract` requires `openssl`, and its subclasses are written
/// `module Net::SSH::Transport::HMAC; class MD5 < Abstract`; dropping the base left each subclass with a
/// bare superclass nothing defines.
#[test]
fn a_gem_file_requiring_a_pinned_standard_library_extension_is_compiled() {
    let (emitted, errors) = auto_source_gem::pinned_stdlib_extension_overlay().emit(BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:#?}");
    let digests = emitted.join("app/models/greetings/digests");
    let base = std::fs::read_to_string(digests.join("abstract.rb")).unwrap_or_default();
    assert!(base.contains("class Abstract"), "the base class's file is not in the Spinel tree:\n{base}");
    for sub in ["plain.rb", "short.rb"] {
        let text = std::fs::read_to_string(digests.join(sub)).unwrap_or_else(|e| panic!("{sub} is not in the Spinel tree: {e}"));
        assert!(text.contains("< Greetings::Digests::Abstract"), "{sub}'s superclass does not resolve to the gem's base:\n{text}");
    }
}

/// A gem's namespace under the runtime's `Net` that only nests other modules (net-ssh's `Net::SSH::Transport`)
/// is declared before the compound headers that name it: Ruby looks each outer constant of
/// `class Net::Widget::Parts::Gadget` up, and nothing else defines `Net::Widget::Parts`.
#[test]
fn a_gem_namespace_with_no_body_under_a_runtime_namespace_is_declared() {
    let (emitted, errors) = auto_source_gem::runtime_namespace_overlay().emit(BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:#?}");
    let parts = emitted.join("app/models/net/widget/parts");
    // Each file loads alone under CRuby, in either order: no NameError on the compound header.
    for file in ["gadget.rb", "base.rb"] {
        let out = super::emit_and_run::ruby()
            .arg("-e")
            .arg(format!("require_relative {:?}\np Net::Widget::Parts.class", parts.join(file).display().to_string()))
            .output()
            .expect("spawn ruby");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && stdout.trim() == "Module", "{file} does not load on Ruby: {stdout}{}", String::from_utf8_lossy(&out.stderr));
    }
    for file in ["base.rb", "gadget.rb"] {
        let text = std::fs::read_to_string(parts.join(file)).unwrap_or_else(|e| panic!("{file} is not in the Spinel tree: {e}"));
        let declared = text.find("module Net::Widget::Parts\n").unwrap_or_else(|| panic!("{file} does not declare its namespace:\n{text}"));
        let header = text.find("class Net::Widget::Parts::").unwrap_or_else(|| panic!("{file} has no compound header:\n{text}"));
        assert!(declared < header, "{file} declares its namespace after the header that looks it up:\n{text}");
    }
    assert!(!mentions(&emitted, "module Net::Widget\nend"), "a namespace with a file of its own is declared again");
}

/// With a class owning the namespace (`class Net::Widget`), its nested classes go into its file, where the nesting
/// opens `Parts`: the declaration a standalone file needs is not spliced into the class body.
#[test]
fn a_gem_namespace_with_no_body_under_a_runtime_class_namespace_loads() {
    let (emitted, errors) = auto_source_gem::runtime_class_namespace_overlay().emit(BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:#?}");
    let widget = emitted.join("app/models/net/widget.rb");
    let text = std::fs::read_to_string(&widget).unwrap_or_else(|e| panic!("widget.rb is not in the Spinel tree: {e}"));
    let out = super::emit_and_run::ruby()
        .arg("-e")
        .arg(format!("require_relative {:?}\np Net::Widget.gadget_size", widget.display().to_string()))
        .output()
        .expect("spawn ruby");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success() && stdout.trim() == "16", "widget.rb does not load on Ruby: {stdout}{}\n{text}", String::from_utf8_lossy(&out.stderr));
}

/// The `sig/` of an installed gem, whose `lib/greetings/formatter.rb` is readable or is not text (so the gem cannot be compiled).
fn gem_with_sig(readable: bool) -> roundhouse::App {
    const GEMS: &str = "vendor/bundle/ruby/3.4.0/gems";
    let overlay = auto_source_gem::overlay()
        .write(&format!("{GEMS}/greetings-1.0/sig/greetings.rbs"), "module Greetings\n  class Formatter\n    def self.shout: (String text) -> Symbol\n  end\nend\n");
    let overlay = if readable {
        overlay
    } else {
        overlay.write_bytes(&format!("{GEMS}/greetings-1.0/lib/greetings/formatter.rb"), b"module Greetings\n  class Formatter\n    def self.shout(text)\n      \xff\n    end\n  end\nend\n")
    };
    let (_emitted, app, _errors) = overlay.emit_with_app(BuildTarget::Spinel);
    app
}

fn declares_shout(app: &roundhouse::App) -> bool {
    app.rbs_signatures
        .get(&roundhouse::ident::ClassId(roundhouse::ident::Symbol::from("Greetings::Formatter")))
        .is_some_and(|methods| methods.contains_key(&roundhouse::ident::Symbol::from("shout")))
}

/// The `sig/` of a gem the compiler takes automatically is read, as a listed source gem's is.
#[test]
fn an_automatic_source_gems_shipped_sig_is_read() {
    let app = gem_with_sig(true);
    assert!(app.auto_source_gems.iter().any(|g| g == "greetings"), "greetings was not compiled: {:?}", app.auto_source_gems);
    assert!(declares_shout(&app), "the gem's sig was not read");
}

/// A candidate that fails to resolve (a file it requires is not text) is not compiled, so its sig is not read.
#[test]
fn a_candidate_that_fails_to_resolve_ships_no_sig() {
    let app = gem_with_sig(false);
    assert!(!app.auto_source_gems.iter().any(|g| g == "greetings"), "greetings was compiled: {:?}", app.auto_source_gems);
    assert!(!declares_shout(&app), "the sig of a gem that was not compiled was read");
}

/// Campfire's Gemfile names kredis and nothing uses it (#2726): redis, which resque brings in, is what it depends on.
#[test]
fn a_rails_gem_nothing_names_is_not_compiled_into_the_ruby_tree() {
    let app = |line: &str| {
        auto_source_gem::overlay()
            .edit("Gemfile.lock", "    greetings (1.0)\n      exclaim\n", "    greetings (1.0)\n      exclaim\n    greetings_rails (1.0)\n      activemodel\n      exclaim\n")
            .edit("Gemfile.lock", "DEPENDENCIES\n", "DEPENDENCIES\n  greetings_rails\n")
            .write(
                "vendor/bundle/ruby/3.4.0/gems/greetings_rails-1.0/lib/greetings_rails.rb",
                "require \"exclaim\"\n\nmodule GreetingsRails\n  def self.word\n    \"rails\"\n  end\nend\n",
            )
            .edit("app/models/article.rb", "  def shouted_title\n", &format!("{line}  def shouted_title\n"))
    };
    let (unused, errors) = app("").emit(BuildTarget::Ruby);
    assert!(errors.is_empty(), "{errors:#?}");
    assert!(!mentions(&unused, "module GreetingsRails") && !mentions(&unused, "module Exclaim"));
    // Named, it is compiled; not the gem the real greetings requires for itself.
    let (used, errors) = app("  def rails_word\n    GreetingsRails.word\n  end\n\n").emit(BuildTarget::Ruby);
    assert!(errors.is_empty(), "{errors:#?}");
    assert!(mentions(&used, "module GreetingsRails") && !mentions(&used, "module Exclaim"));
}
