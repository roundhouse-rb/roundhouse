//! `alias` of a method an earlier `delegate` of the same body defines: the
//! alias is a forwarder of its own to the same method.

use super::alias_delegated_method_app::{SCRIPT, app};

#[test]
fn an_alias_of_a_delegated_method_forwards_as_ruby_does() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("probe passed"), "{}", run.stdout);
}

/// An alias the body makes private (`private :hidden_size`): the forwarder `delegate` expands is public, so the alias
/// stays refused rather than emitted public.
#[test]
fn a_private_alias_of_a_delegated_method_stays_refused() {
    let source = "class Vault\n  delegate :size, to: :items\n  alias hidden_size size\n  private :hidden_size\nend\n";
    let err = roundhouse::ingest::ingest_library_classes(source.as_bytes(), "vault.rb").err().map(|e| e.to_string()).unwrap_or_default();
    assert!(err.contains("alias names a method this body has not defined"), "{err}");
    // Nor where the body defines the alias's name before it: the marker lands on that definition.
    let redefined = "class Vault\n  delegate :size, to: :items\n  def hidden_size; end\n  alias hidden_size size\n  private :hidden_size\nend\n";
    let err = roundhouse::ingest::ingest_library_classes(redefined.as_bytes(), "vault.rb").err().map(|e| e.to_string()).unwrap_or_default();
    assert!(err.contains("alias names a method this body has not defined"), "{err}");
    let public = source.replace("  private :hidden_size\n", "");
    assert!(roundhouse::ingest::ingest_library_classes(public.as_bytes(), "vault.rb").is_ok());
}

/// The `alias_method` spelling reaches the delegate expansion as a body call: one a later `private :name` marks is a
/// private forwarder, as Ruby's marker makes the alias; an alias of it copies the source's visibility as of its own
/// line (`saved` stays public); and one whose source a later `def` replaced copies that `def`. Plain Ruby with
/// ActiveSupport passes the probe.
#[test]
fn a_private_alias_method_of_a_delegated_method_is_not_public() {
    let run = app().write("app/models/vault.rb", VAULT).run_ruby(VAULT_PROBE);
    run.assert_passes();
    assert!(run.stdout.contains("probe passed"), "{}", run.stdout);
    // Over a definition of its name above it, the alias stays refused at the class ingest, as the keyword's does.
    let safe = "class Safe\n  delegate :size, to: :items\n\n  def hidden_size\n    0\n  end\n  alias_method :hidden_size, :size\n  private :hidden_size\nend\n";
    let err = roundhouse::ingest::ingest_library_classes(safe.as_bytes(), "safe.rb").err().map(|e| e.to_string()).unwrap_or_default();
    assert!(err.contains("alias names a method this body has not defined"), "{err}");
}

const VAULT: &str = r#"class Vault
  delegate :size, to: :items
  alias_method :hidden_size, :size
  private :hidden_size

  alias_method :shown, :size
  alias_method :saved, :shown
  private :shown

  attr_reader :items

  def initialize(items)
    @items = items
  end

  def peek
    hidden_size
  end
end

class Counter
  delegate :size, to: :items

  def size
    99
  end

  def count
    0
  end
  alias_method :count, :size

  attr_reader :items

  def initialize(items)
    @items = items
  end
end
"#;

const VAULT_PROBE: &str = r#"vault = Vault.new([1, 2])
got = [vault.respond_to?(:hidden_size), vault.peek, vault.respond_to?(:shown), vault.respond_to?(:saved), vault.saved, Counter.new([1]).count]
raise got.inspect unless got == [false, 2, false, true, 2, 99]
puts "probe passed"
"#;

/// An alias to a name no `def` can spell is left unexpanded, as an `alias_method` of a forwarder was before, and the
/// class's other forwarders still expand: `size` answers as Ruby's.
#[test]
fn an_alias_to_an_unspellable_name_keeps_the_other_forwarders() {
    let run = app()
        .write("app/models/odd_bag.rb", "class OddBag\n  delegate :size, to: :items\n  alias_method :\"odd-size\", :size\n\n  attr_reader :items\n\n  def initialize(items)\n    @items = items\n  end\nend\n")
        .run_ruby("got = OddBag.new([1, 2]).size\nraise got.inspect unless got == 2\nputs \"probe passed\"\n");
    run.assert_passes();
    assert!(run.stdout.contains("probe passed"), "{}", run.stdout);
}
