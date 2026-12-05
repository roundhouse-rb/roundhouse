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

/// A direct dependency that depends on a gem compiled from source is Bundler's to require, and it
/// extends that gem as it loads (devise_invitable's `Devise.add_module`): it is compiled with it, though
/// the app names nothing of its own.
#[test]
fn a_gem_that_extends_a_compiled_gem_comes_with_it() {
    let (emitted, errors) = auto_source_gem::overlay()
        .edit("Gemfile.lock", "    greetings (1.0)\n      exclaim\n", "    greetings (1.0)\n      exclaim\n    greetings_loud (1.0)\n      greetings\n")
        .edit("Gemfile.lock", "DEPENDENCIES\n", "DEPENDENCIES\n  greetings_loud\n")
        .write(
            "vendor/bundle/ruby/3.4.0/gems/greetings_loud-1.0/lib/greetings_loud.rb",
            "module Greetings\n  class Formatter\n    def self.loud(text)\n      shout(text) + \"!!\"\n    end\n  end\nend\n",
        )
        .edit("app/models/article.rb", "  def shouted_title\n", "  def loud_title\n    Greetings::Formatter.loud(title)\n  end\n\n  def shouted_title\n")
        .emit(BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:#?}");
    assert!(mentions(&emitted, "def self.loud(text)"), "the extending gem is not in the Spinel tree");
}

/// A gem's bare read of a constant it defines only in another class is the
/// NameError Ruby raises there, not an unsupported constant.
#[test]
fn a_gem_s_bare_read_of_a_constant_nested_elsewhere_is_ruby_s_name_error() {
    let (_emitted, errors) = auto_source_gem::misnamed_overlay().emit(BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:#?}");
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
    const GEMS: &str = "vendor/bundle/ruby/3.4.0/gems";
    let (emitted, errors) = auto_source_gem::overlay()
        .edit("Gemfile.lock", "    greetings (1.0)\n      exclaim\n", "    greetings (1.0)\n      exclaim\n    openssl (3.3.1)\n")
        .edit("Gemfile.lock", "DEPENDENCIES\n", "DEPENDENCIES\n  openssl (>= 3.3.1)\n")
        .write(&format!("{GEMS}/openssl-3.3.1/lib/openssl.rb"), "require \"openssl.so\"\n")
        .write(&format!("{GEMS}/openssl-3.3.1/ext/openssl/extconf.rb"), "require \"mkmf\"\ncreate_makefile(\"openssl\")\n")
        .edit(&format!("{GEMS}/greetings-1.0/lib/greetings.rb"), "require \"greetings/card\"\n", "require \"greetings/card\"\nrequire \"greetings/digests\"\n")
        .write(
            &format!("{GEMS}/greetings-1.0/lib/greetings/digests.rb"),
            "require \"greetings/digests/plain\"\nrequire \"greetings/digests/short\"\n\nmodule Greetings::Digests\n  MAP = { \"plain\" => Plain, \"short\" => Short }\n\n  def self.length_of(name)\n    MAP.fetch(name).new.mac_length\n  end\nend\n",
        )
        .write(
            &format!("{GEMS}/greetings-1.0/lib/greetings/digests/abstract.rb"),
            "require \"openssl\"\n\nmodule Greetings\n  module Digests\n    class Abstract\n      def self.mac_length(*v)\n        @mac_length = v.first unless v.empty?\n        @mac_length\n      end\n\n      def mac_length\n        self.class.mac_length\n      end\n    end\n  end\nend\n",
        )
        .write(
            &format!("{GEMS}/greetings-1.0/lib/greetings/digests/plain.rb"),
            "require \"greetings/digests/abstract\"\n\nmodule Greetings::Digests\n  class Plain < Abstract\n    mac_length 16\n  end\nend\n",
        )
        .write(
            &format!("{GEMS}/greetings-1.0/lib/greetings/digests/short.rb"),
            "require \"greetings/digests/abstract\"\n\nmodule Greetings::Digests\n  class Short < Abstract\n    mac_length 12\n  end\nend\n",
        )
        .edit("app/models/article.rb", "  def shouted_title\n", "  def digest_length\n    Greetings::Digests.length_of(\"short\")\n  end\n\n  def shouted_title\n")
        .emit(BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:#?}");
    let digests = emitted.join("app/models/greetings/digests");
    let base = std::fs::read_to_string(digests.join("abstract.rb")).unwrap_or_default();
    assert!(base.contains("class Abstract"), "the base class's file is not in the Spinel tree:\n{base}");
    for sub in ["plain.rb", "short.rb"] {
        let text = std::fs::read_to_string(digests.join(sub)).unwrap_or_else(|e| panic!("{sub} is not in the Spinel tree: {e}"));
        assert!(text.contains("< Greetings::Digests::Abstract"), "{sub}'s superclass does not resolve to the gem's base:\n{text}");
    }
}
