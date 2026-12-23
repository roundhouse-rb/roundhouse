//! A validation that names another class's or module's constant:
//!
//! ```ruby
//! class RuleTranslation < ApplicationRecord
//!   validates :text, length: { maximum: Rule::TEXT_SIZE_LIMIT }
//! end
//! ```
//!
//! Ruby resolves `Rule` lexically from the reference site, then reads
//! `TEXT_SIZE_LIMIT` from that owner. The validation folded only the
//! class body's own constants, so a qualified one stayed the reported
//! gap. It now reads the owner's constants, folded by the same rules as
//! the owner's own body (one plain top-level write, no mutation there),
//! when no file the constant prepass reads writes, mutates, or lets a
//! variable hold that name, and the owner is declared in one body.

use std::collections::HashMap;
use std::path::PathBuf;

use roundhouse::dialect::ValidationRule;
use roundhouse::expr::Literal;
use roundhouse::ingest::{ingest_app_from_tree, survey};

const SCHEMA: &str = "ActiveRecord::Schema.define do
  create_table \"widgets\", force: :cascade do |t|
    t.string \"text\"
    t.string \"name\"
    t.string \"category\"
    t.string \"kind\"
    t.string \"mode\"
    t.string \"code\"
    t.string \"shade\"
    t.string \"email\"
    t.string \"label\"
    t.string \"note\"
    t.string \"slug\"
  end
  create_table \"fasp_subscriptions\", force: :cascade do |t|
    t.string \"category\"
  end
  create_table \"fasp_backfill_requests\", force: :cascade do |t|
    t.string \"category\"
  end
end
";

fn ingest(files: &[(&str, &str)]) -> (roundhouse::App, Vec<String>) {
    let mut tree: HashMap<PathBuf, Vec<u8>> = HashMap::new();
    tree.insert(PathBuf::from("db/schema.rb"), SCHEMA.as_bytes().to_vec());
    tree.insert(
        PathBuf::from("app/models/application_record.rb"),
        b"class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n".to_vec(),
    );
    for (path, source) in files {
        tree.insert(PathBuf::from(path), source.as_bytes().to_vec());
    }
    survey::activate();
    let app = ingest_app_from_tree(tree).expect("ingest");
    let gaps = survey::drain().into_iter().map(|g| g.to_string()).collect();
    (app, gaps)
}

fn rules<'a>(app: &'a roundhouse::App, model: &str, attr: &str) -> Vec<&'a ValidationRule> {
    let model = app.models.iter().find(|m| m.name.0.as_str() == model).unwrap_or_else(|| panic!("{model}"));
    model
        .body
        .iter()
        .filter_map(|item| match item {
            roundhouse::dialect::ModelBodyItem::Validation { validation, .. } if validation.attribute.as_str() == attr => {
                Some(&validation.rules)
            }
            _ => None,
        })
        .flatten()
        .collect()
}

const RULE: &str = "class Rule < ApplicationRecord
  self.table_name = \"widgets\"
  TEXT_SIZE_LIMIT = 300
  MAX_SCORE = (2**31) - 1
end
";

const TAG: &str = "class Tag < ApplicationRecord
  self.table_name = \"widgets\"
  NAME_PAT = \"[a-z]+\"
  NAME_RE = /\\A#{NAME_PAT}\\z/i
end
";

const FASP: &str = "module Fasp
  DATA_CATEGORIES = %w(account content).freeze
end
";

#[test]
fn another_owners_constants_fold_into_a_validation() {
    let (app, gaps) = ingest(&[
        ("app/models/rule.rb", RULE),
        ("app/models/tag.rb", TAG),
        ("app/models/fasp.rb", FASP),
        (
            "app/models/widget.rb",
            "class Widget < ApplicationRecord
  validates :text, length: { maximum: Rule::TEXT_SIZE_LIMIT }
  validates :mode, numericality: { less_than_or_equal_to: Rule::MAX_SCORE, greater_than: -Rule::MAX_SCORE }
  validates :name, format: { with: Tag::NAME_RE }
  validates :category, inclusion: Fasp::DATA_CATEGORIES
  validates :kind, inclusion: { in: ::Fasp::DATA_CATEGORIES }
end
",
        ),
        (
            "app/models/fasp/subscription.rb",
            "class Fasp::Subscription < ApplicationRecord
  validates :category, inclusion: Fasp::DATA_CATEGORIES
end
",
        ),
        (
            "app/models/fasp/backfill_request.rb",
            "module Fasp
  class BackfillRequest < ApplicationRecord
    validates :category, inclusion: { in: DATA_CATEGORIES }
  end
end
",
        ),
    ]);
    assert!(matches!(rules(&app, "Widget", "text").as_slice(), [ValidationRule::Length { max: Some(300), .. }]), "{gaps:?}");
    // An owner's Integer arithmetic (#1161) is a numericality bound too.
    assert!(
        matches!(rules(&app, "Widget", "mode").as_slice(), [ValidationRule::Numericality { lte: Some(lte), gt: Some(gt), .. }]
            if *lte == 2147483647.0 && *gt == -2147483647.0),
        "{:?} {gaps:?}",
        rules(&app, "Widget", "mode")
    );
    assert!(
        matches!(rules(&app, "Widget", "name").as_slice(), [ValidationRule::Format { pattern, flags, .. }]
            if pattern == r"\A[a-z]+\z" && flags == "i"),
        "{:?} {gaps:?}",
        rules(&app, "Widget", "name")
    );
    let categories = |model: &str, attr: &str| match rules(&app, model, attr).as_slice() {
        [ValidationRule::Inclusion { values, .. }] => values.clone(),
        other => panic!("{model}.{attr}: {other:?} {gaps:?}"),
    };
    let want = vec![Literal::Str { value: "account".into() }, Literal::Str { value: "content".into() }];
    assert_eq!(categories("Widget", "category"), want);
    assert_eq!(categories("Widget", "kind"), want);
    assert_eq!(categories("Fasp::Subscription", "category"), want);
    // A bare name inside `module Fasp` was already Ruby's lexical lookup
    // through the module; it reads the module's constant the same way.
    assert_eq!(categories("Fasp::BackfillRequest", "category"), want);
    assert!(!gaps.iter().any(|g| g.contains("widget.rb") || g.contains("fasp/")), "{gaps:?}");
}

/// Each case where Ruby may read something other than the folded value
/// stays the reported gap.
#[test]
fn a_constant_ruby_may_read_differently_stays_a_gap() {
    let (app, gaps) = ingest(&[
        ("app/models/rule.rb", RULE),
        (
            "app/models/kinds.rb",
            "module Kinds
  ALL = %w(a b)
  MODES = %w(x y)
  SHADES = %w(light dark)
  CODES = %w(c d)
  COMPUTED = %w(a b).map(&:upcase)
end
",
        ),
        // A method elsewhere appends to one list; a variable holds
        // another, which it may mutate later out of sight.
        (
            "app/models/kind_registry.rb",
            "class KindRegistry
  def self.register(kind)
    Kinds::ALL << kind
  end

  def self.modes
    list = Kinds::MODES
    list
  end
end
",
        ),
        // Two bodies of one owner write the same name: which value Ruby
        // sees depends on load order.
        ("app/models/palette.rb", "module Palette\n  SHADES = %w(red blue)\nend\n"),
        ("app/models/palette_ext.rb", "module Palette\n  SHADES = %w(green)\nend\n"),
        // An app body reopening a standard-library namespace is not the
        // whole owner: the library writes it too.
        ("lib/uri_mail_to.rb", "module URI\n  module MailTo\n    LOCAL_RE = /x/\n  end\nend\n"),
        // `Rule` here is `Widget::Rule`, which has no `TEXT_SIZE_LIMIT`:
        // Rails raises NameError, so nothing can fold.
        (
            "app/models/widget.rb",
            "class Widget < ApplicationRecord
  module Rule
  end

  validates :text, length: { maximum: Rule::TEXT_SIZE_LIMIT }
  validates :kind, inclusion: Kinds::ALL
  validates :mode, inclusion: Kinds::MODES
  validates :code, inclusion: { in: Kinds::COMPUTED }
  validates :shade, inclusion: Palette::SHADES
  validates :label, inclusion: Kinds::MISSING
  validates :name, inclusion: Kinds::SHADES
  validates :slug, format: { with: URI::MailTo::LOCAL_RE }
  validates :email, format: { with: Markup::LINK_RE }
end
",
        ),
    ]);
    for attr in ["text", "kind", "mode", "code", "shade", "label", "email", "slug"] {
        assert!(rules(&app, "Widget", attr).is_empty(), "{attr}: {:?}", rules(&app, "Widget", attr));
        assert!(gaps.iter().any(|g| g.contains("widget.rb") && g.contains(&format!(":{attr},"))), "{attr}: {gaps:?}");
    }
    // The control: the same owner's untouched constant still folds, so
    // each refusal above is that constant's own.
    assert!(matches!(rules(&app, "Widget", "name").as_slice(), [ValidationRule::Inclusion { .. }]), "{gaps:?}");
}

/// `const_set` on the owner from a method anywhere replaces constants
/// Ruby reads later, so the owner's constants do not fold.
#[test]
fn reflection_on_the_owner_keeps_its_constants_a_gap() {
    let (app, gaps) = ingest(&[
        ("app/models/rule.rb", RULE),
        (
            "app/models/rule_loader.rb",
            "class RuleLoader\n  def self.load(limit)\n    Rule.send(:remove_const, :TEXT_SIZE_LIMIT)\n    Rule.const_set(:TEXT_SIZE_LIMIT, limit)\n  end\nend\n",
        ),
        ("app/models/widget.rb", "class Widget < ApplicationRecord\n  validates :text, length: { maximum: Rule::TEXT_SIZE_LIMIT }\nend\n"),
    ]);
    assert!(rules(&app, "Widget", "text").is_empty(), "{:?}", rules(&app, "Widget", "text"));
    assert!(gaps.iter().any(|g| g.contains("widget.rb") && g.contains(":text,")), "{gaps:?}");
}

/// `Regexp.union` of literal Strings (or a folded list of them) is the
/// escaped alternation Ruby builds; with no String it matches nothing, as
/// Ruby's `/(?!)/` does, spelled `[^\s\S]`, which every target's engine
/// compiles (RE2 on go and Rust's regex crate reject a lookahead), which
/// matches nothing.
#[test]
fn regexp_union_folds_to_an_escaped_alternation() {
    let (app, gaps) = ingest(&[(
        "app/models/widget.rb",
        "class Widget < ApplicationRecord
  SLUGS = %w(a.b c+d).freeze
  SLUG_RE = Regexp.union(SLUGS)
  NONE_RE = Regexp.union
  EMPTY_RE = Regexp.union([])
  validates :slug, format: { with: SLUG_RE }
  validates :code, format: { with: Regexp.union(\"x\", \"y|z\") }
  validates :name, format: { with: NONE_RE }
  validates :text, format: { with: EMPTY_RE }
end
",
    )]);
    let pattern = |attr: &str| match rules(&app, "Widget", attr).as_slice() {
        [ValidationRule::Format { pattern, flags, .. }] if flags.is_empty() => pattern.clone(),
        other => panic!("{attr}: {other:?} {gaps:?}"),
    };
    assert_eq!(pattern("slug"), r"a\.b|c\+d");
    assert_eq!(pattern("code"), r"x|y\|z");
    assert_eq!(pattern("name"), r"[^\s\S]");
    assert_eq!(pattern("text"), r"[^\s\S]");
    // The strict targets compile what the fold hands them: Rust's own
    // regex crate stands for rust's emit here (go's RE2 rejects the same
    // lookaround).
    for attr in ["slug", "code", "name", "text"] {
        let pattern = pattern(attr);
        let re = regex::Regex::new(&pattern).unwrap_or_else(|e| panic!("{attr}: {pattern}: {e}"));
        if attr == "name" || attr == "text" {
            assert!(!re.is_match("") && !re.is_match("a") && !re.is_match("\n"), "{pattern} matches nothing");
        }
    }
}

/// An app constant named `Regexp` may be what a body's `Regexp.union`
/// resolves to, so no union folds then.
#[test]
fn an_app_regexp_constant_keeps_regexp_union_a_gap() {
    let (app, gaps) = ingest(&[
        ("app/models/kinds.rb", "module Kinds\n  SLUGS = Regexp.union(%w(a b))\n  module Regexp\n  end\nend\n"),
        (
            "app/models/widget.rb",
            "class Widget < ApplicationRecord
  SLUG_RE = Regexp.union(%w(a b))
  validates :slug, format: { with: SLUG_RE }
  validates :code, format: { with: Regexp.union(\"x\") }
  validates :name, format: { with: Kinds::SLUGS }
end
",
        ),
    ]);
    for attr in ["slug", "code", "name"] {
        assert!(rules(&app, "Widget", attr).is_empty(), "{attr}: {:?}", rules(&app, "Widget", attr));
        assert!(gaps.iter().any(|g| g.contains("widget.rb") && g.contains(&format!(":{attr},"))), "{attr}: {gaps:?}");
    }
}

/// `const_get` returns the owner's constant itself, so a mutation through
/// it (`Kinds.const_get(:ALL) << "c"`) reaches the folded value, as does a
/// `constantize` of the owner's name. `Object.const_get` (or a
/// receiverless one outside any body) can reach any owner, so nothing
/// folds then; `Object.const_set(:Name, …)` writes only `Name`, and an
/// unrelated `Object.const_set(:Other, …)` keeps every owner folding. A
/// dynamic `name.constantize` is not followed.
#[test]
fn a_dynamic_constant_lookup_keeps_the_owner_a_gap() {
    let kinds = "module Kinds\n  ALL = %w(a b)\nend\n";
    let model = "class Widget < ApplicationRecord\n  validates :kind, inclusion: Kinds::ALL\n  validates :text, length: { maximum: Rule::TEXT_SIZE_LIMIT }\nend\n";
    for (case, source, rule_folds) in [
        ("const_get", "class Registry\n  def self.add(kind)\n    Kinds.const_get(:ALL) << kind\n  end\nend\n", true),
        ("constantize", "class Registry\n  def self.add(kind)\n    \"Kinds::ALL\".constantize << kind\n  end\nend\n", true),
        ("Object.const_get", "class Registry\n  def self.add(name, kind)\n    Object.const_get(name) << kind\n  end\nend\n", false),
        ("top-level const_get", "const_get(:Kinds)::ALL << \"c\"\n", false),
        // `Object.const_set(:Name, …)` writes the one top-level `Name`.
        ("Object.const_set(:Kinds)", "class Registry\n  def self.swap(list)\n    Object.const_set(:Kinds, list)\n  end\nend\n", true),
    ] {
        let (app, gaps) = ingest(&[
            ("app/models/rule.rb", RULE),
            ("app/models/kinds.rb", kinds),
            ("app/models/registry.rb", source),
            ("app/models/widget.rb", model),
        ]);
        assert!(rules(&app, "Widget", "kind").is_empty(), "{case}: {:?}", rules(&app, "Widget", "kind"));
        assert!(gaps.iter().any(|g| g.contains("widget.rb") && g.contains(":kind,")), "{case}: {gaps:?}");
        assert_eq!(!rules(&app, "Widget", "text").is_empty(), rule_folds, "{case}: Rule's constant {gaps:?}");
    }
}

#[test]
fn an_unrelated_top_level_const_set_keeps_owners_folding() {
    let (app, gaps) = ingest(&[
        ("app/models/rule.rb", RULE),
        ("lib/tasks_helper.rb", "class TasksHelper\n  def self.define(klass)\n    Object.const_set(:StatusToBeDeleted, klass)\n  end\nend\n"),
        ("app/models/widget.rb", "class Widget < ApplicationRecord\n  validates :text, length: { maximum: Rule::TEXT_SIZE_LIMIT }\nend\n"),
    ]);
    assert!(matches!(rules(&app, "Widget", "text").as_slice(), [ValidationRule::Length { max: Some(300), .. }]), "{gaps:?}");
}

/// Parentheses around the constant are only Ruby grouping:
/// `inclusion: (Fasp::DATA_CATEGORIES)`, `in: (MODES)` and
/// `with: (Tag::NAME_RE)` read the same value as without them. The list
/// and regex lookups stopped at the parentheses node, so each stayed the
/// reported gap. The numericality and length bounds already looked
/// through them, as these pins show.
#[test]
fn a_parenthesized_constant_folds_like_a_bare_one() {
    let (app, gaps) = ingest(&[
        ("app/models/rule.rb", RULE),
        ("app/models/tag.rb", TAG),
        ("app/models/fasp.rb", FASP),
        (
            "app/models/widget.rb",
            "class Widget < ApplicationRecord
  MODES = %w(x y).freeze
  validates :category, inclusion: (Fasp::DATA_CATEGORIES)
  validates :kind, inclusion: { in: (Fasp::DATA_CATEGORIES) }
  validates :mode, inclusion: { in: (MODES) }
  validates :name, format: { with: (Tag::NAME_RE) }
  validates :text, length: { maximum: (Rule::TEXT_SIZE_LIMIT) }
  validates :code, numericality: { less_than: (Rule::TEXT_SIZE_LIMIT) }
end
",
        ),
    ]);
    for attr in ["category", "kind", "mode", "name", "text", "code"] {
        assert_eq!(rules(&app, "Widget", attr).len(), 1, "{attr}: {:?} {gaps:?}", rules(&app, "Widget", attr));
    }
    assert!(!gaps.iter().any(|g| g.contains("widget.rb")), "{gaps:?}");
    assert!(matches!(rules(&app, "Widget", "name").as_slice(), [ValidationRule::Format { pattern, .. }] if pattern == r"\A[a-z]+\z"));
}

/// Reads that leave a constant as it was kept another owner's same-named
/// constant from folding, because a mutation taints the name in every
/// owner: arithmetic or a comparison on it (`LIMIT / 1.megabyte`), the
/// `exclude?` Active Support adds, building an instance of a class a
/// constant holds (`Version.new(…)`), and `Data.define(…)`. Through a
/// constant whose value names the folded one (`SCHEMA = { enum: MODES }`,
/// `Item = Data.define(…) do … KINDS … end`), each also reached that one.
/// A real mutation of each, through the same shapes, still stays the gap.
#[test]
fn reads_that_leave_a_constant_unchanged_keep_its_owners_folding() {
    let kinds = "module Kinds\n  MODES = %w(x y).freeze\n  ALL = %w(a b).freeze\n  KINDS = %w(c d).freeze\n  LIMIT = 4\nend\n";
    let readers = "module Tools
  SCHEMA = { size: \"up to #{Kinds::LIMIT / 2}\", mode: { enum: Kinds::MODES } }.freeze

  class Activity
    def self.check(kind)
      raise ArgumentError if Kinds::ALL.exclude?(kind)
    end
  end

  class Prices
    Version = Data.define(:date) do
      def kinds = KINDS
    end

    def self.current = Version.new(date: 1)
  end
end
";
    let model = "class Widget < ApplicationRecord
  validates :mode, inclusion: { in: Kinds::MODES }
  validates :kind, inclusion: { in: Kinds::ALL }
  validates :code, inclusion: { in: Kinds::KINDS }
  validates :text, length: { maximum: Kinds::LIMIT }
end
";
    let (app, gaps) = ingest(&[("app/models/kinds.rb", kinds), ("app/models/tools.rb", readers), ("app/models/widget.rb", model)]);
    for attr in ["mode", "kind", "code", "text"] {
        assert_eq!(rules(&app, "Widget", attr).len(), 1, "{attr}: {:?} {gaps:?}", rules(&app, "Widget", attr));
    }
    assert!(!gaps.iter().any(|g| g.contains("widget.rb")), "{gaps:?}");

    // The same shapes with a mutation: each constant stays the gap.
    let mutators = "module Tools
  SCHEMA = { mode: { enum: Kinds::MODES } }.freeze

  class Activity
    def self.add(kind)
      SCHEMA[:mode][:enum] << kind
      Kinds::ALL.concat([kind])
    end
  end

  class Prices
    Version = Data.define(:date) do
      def kinds = KINDS
    end

    def self.add(kind) = Version.new(date: 1).kinds << kind
  end
end
";
    let (app, gaps) = ingest(&[("app/models/kinds.rb", kinds), ("app/models/tools.rb", mutators), ("app/models/widget.rb", model)]);
    for attr in ["mode", "kind", "code"] {
        assert!(rules(&app, "Widget", attr).is_empty(), "{attr}: {:?}", rules(&app, "Widget", attr));
        assert!(gaps.iter().any(|g| g.contains("widget.rb") && g.contains(&format!(":{attr},"))), "{attr}: {gaps:?}");
    }
    assert_eq!(rules(&app, "Widget", "text").len(), 1, "{gaps:?}");
}

/// A receiverless `send(kind, …)` is a reflection on the owner (it may
/// name `const_set`), unless the `def` first checks `kind` against one of
/// the owner's constant lists: the dispatch then only reaches a method in
/// that list. The owner's constants fold while the list folds to names
/// that cannot reach a constant, is not changed anywhere, and `kind` is
/// neither reassigned nor handed out before the call. The validation
/// reads `MODES`, another constant of the owner, so only the reflection
/// decides whether it folds.
#[test]
fn a_send_guarded_by_a_constant_list_is_no_reflection() {
    let model = "class Widget < ApplicationRecord\n  validates :kind, inclusion: { in: Operation::MODES }\nend\n";
    let folds = |operation: &str, extra: Option<&str>| {
        let mut files = vec![("app/models/operation.rb", operation), ("app/models/widget.rb", model)];
        if let Some(extra) = extra {
            files.push(("app/models/extra.rb", extra));
        }
        let (app, gaps) = ingest(&files);
        let folded = !rules(&app, "Widget", "kind").is_empty();
        assert_eq!(folded, !gaps.iter().any(|g| g.contains("widget.rb") && g.contains(":kind,")), "{gaps:?}");
        folded
    };
    let guarded = |guard: &str, list: &str| {
        format!(
            "module Operation\n  MODES = %w[a b].freeze\n  KINDS = {list}.freeze\n\n  def self.run(kind, payload)\n    {guard}\n\n    send(kind, payload)\n  end\n\n  def self.tool(payload) = payload\n  def self.form(payload) = payload\nend\n"
        )
    };
    for guard in [
        "return \"unknown: #{kind}\" unless KINDS.include?(kind)",
        "return unless KINDS.member?(kind)",
        "return if KINDS.exclude?(kind)",
    ] {
        assert!(folds(&guarded(guard, "%i[tool form]"), None), "{guard}");
    }

    let unguarded = [
        // No guard, or one after the call.
        "module Operation\n  MODES = %w[a b].freeze\n  KINDS = %i[tool form].freeze\n\n  def self.run(kind, payload) = send(kind, payload)\nend\n",
        "module Operation\n  MODES = %w[a b].freeze\n  KINDS = %i[tool form].freeze\n\n  def self.run(kind, payload)\n    send(kind, payload)\n    return unless KINDS.include?(kind)\n  end\nend\n",
        // A guard that does not leave the method, or uses overridable `raise`/`fail`.
        "module Operation\n  MODES = %w[a b].freeze\n  KINDS = %i[tool form].freeze\n\n  def self.run(kind, payload)\n    warn(kind) unless KINDS.include?(kind)\n    send(kind, payload)\n  end\nend\n",
        "module Operation\n  MODES = %w[a b].freeze\n  KINDS = %i[tool].freeze\n\n  def self.raise(*) = nil\n\n  def self.run(kind, name, payload)\n    raise ArgumentError unless KINDS.include?(kind)\n    send(kind, name, payload)\n  end\nend\n",
        // String guard lists cannot prove dispatch identity (`String#==` delegates to custom `==`/`to_str`).
        "module Operation\n  MODES = %w[a b].freeze\n  KINDS = %w[tool form].freeze\n\n  def self.run(kind, payload)\n    return unless KINDS.include?(kind)\n    send(kind, payload)\n  end\nend\n",
        // Parameter default capturing and mutating `kind`.
        "module Operation\n  MODES = %w[a b].freeze\n  KINDS = %i[tool].freeze\n\n  def self.run(kind, name, payload, mutate = -> { kind = :const_set })\n    return unless KINDS.include?(kind)\n    mutate.call\n    send(kind, name, payload)\n  end\nend\n",
        // Exposing `binding` or calling `eval` (receiverless, on `self`, on
        // `Kernel`, or through dynamic dispatch) can rewrite `kind` without an
        // AST write node.
        "module Operation\n  MODES = %w[a b].freeze\n  KINDS = %i[tool].freeze\n\n  def self.run(kind, name, payload, hook)\n    return unless KINDS.include?(kind)\n    hook.call(binding)\n    send(kind, name, payload)\n  end\nend\n",
        "module Operation\n  MODES = %w[a b].freeze\n  KINDS = %i[tool].freeze\n\n  def self.run(kind, name, payload)\n    return unless KINDS.include?(kind)\n    self.binding.local_variable_set(:kind, :const_set)\n    send(kind, name, payload)\n  end\nend\n",
        "module Operation\n  MODES = %w[a b].freeze\n  KINDS = %i[tool].freeze\n\n  def self.run(kind, name, payload)\n    return unless KINDS.include?(kind)\n    self.eval(\"kind = :const_set\")\n    send(kind, name, payload)\n  end\nend\n",
        "module Operation\n  MODES = %w[a b].freeze\n  KINDS = %i[tool].freeze\n\n  def self.run(kind, name, payload)\n    return unless KINDS.include?(kind)\n    Kernel.binding.local_variable_set(:kind, :const_set)\n    send(kind, name, payload)\n  end\nend\n",
        "module Operation\n  MODES = %w[a b].freeze\n  KINDS = %i[tool].freeze\n\n  def self.run(kind, name, payload)\n    return unless KINDS.include?(kind)\n    Kernel.public_send(:eval, \"kind = :const_set\")\n    send(kind, name, payload)\n  end\nend\n",
        // Chained `.send(:eval, ...)` shares `start_offset` with the guarded `send`.
        "module Operation\n  MODES = %w[a b].freeze\n  KINDS = %i[tool].freeze\n\n  def self.run(kind, name, payload)\n    return unless KINDS.include?(kind)\n    2.times do\n      send(kind, name, payload).send(:eval, \"kind = :const_set\")\n    end\n  end\n\n  def self.tool(_name, _payload) = nil\nend\n",
        // Aliasing an unsafe method onto a listed name (via `alias_method` or `alias`).
        "module Operation\n  MODES = %w[a b].freeze\n  KINDS = %i[tool].freeze\n\n  class << self\n    alias_method :tool, :const_set\n  end\n\n  def self.run(kind, name, payload)\n    return unless KINDS.include?(kind)\n    send(kind, name, payload)\n  end\nend\n",
        "module Operation\n  MODES = %w[a b].freeze\n  KINDS = %i[tool].freeze\n\n  class << self\n    alias tool const_set\n  end\n\n  def self.run(kind, name, payload)\n    return unless KINDS.include?(kind)\n    send(kind, name, payload)\n  end\nend\n",
        // Even with a plain `def self.tool`, later aliasing in `class << self` must still reject.
        "module Operation\n  MODES = %w[a b].freeze\n  KINDS = %i[tool].freeze\n\n  def self.tool(_name, _payload) = nil\n\n  class << self\n    alias_method :tool, :const_set\n  end\n\n  def self.run(kind, name, payload)\n    return unless KINDS.include?(kind)\n    send(kind, name, payload)\n  end\nend\n",
        // Guard target not defined as a plain singleton method on the owner.
        "module Operation\n  MODES = %w[a b].freeze\n  KINDS = %i[missing].freeze\n\n  def self.run(kind, payload)\n    return unless KINDS.include?(kind)\n    send(kind, payload)\n  end\nend\n",
        // Unfrozen guard array can be mutated when passed as a call argument.
        "module Operation\n  MODES = %w[a b].freeze\n  KINDS = %i[tool]\n\n  def self.run(kind, payload)\n    return unless KINDS.include?(kind)\n    send(kind, payload)\n  end\n\n  def self.tool(payload) = payload\nend\n",
        // Guarded dispatch result feeding a reflective call (when `tool` returns `self`).
        "module Operation\n  MODES = %w[a b].freeze\n  KINDS = %i[tool].freeze\n\n  def self.tool = self\n\n  def self.run(kind)\n    return unless KINDS.include?(kind)\n    send(kind).const_get(:MODES) << \"c\"\n  end\nend\n",
        // Direct target body with untracked reflection (`eval`, `method`, or via a helper).
        "module Operation\n  MODES = %w[a b].freeze\n  KINDS = %i[tool].freeze\n\n  def self.tool(name, payload)\n    eval(\"const_set(name, payload)\")\n  end\n\n  def self.run(kind, name, payload)\n    return unless KINDS.include?(kind)\n    send(kind, name, payload)\n  end\nend\n",
        "module Operation\n  MODES = %w[a b].freeze\n  KINDS = %i[tool].freeze\n\n  def self.tool(name, payload)\n    method(:const_set).call(name, payload)\n  end\n\n  def self.run(kind, name, payload)\n    return unless KINDS.include?(kind)\n    send(kind, name, payload)\n  end\nend\n",
        "module Operation\n  MODES = %w[a b].freeze\n  KINDS = %i[tool].freeze\n\n  def self.tool(name, payload) = helper(name, payload)\n  def self.helper(name, payload) = eval(\"const_set(name, payload)\")\n\n  def self.run(kind, name, payload)\n    return unless KINDS.include?(kind)\n    send(kind, name, payload)\n  end\nend\n",
        // Target escaping `self` to a helper or exposing `self` via `itself`/`tap`.
        "module Operation\n  MODES = %w[a b].freeze\n  KINDS = %i[tool].freeze\n\n  def self.tool(name, payload)\n    Helper.replace(self, name, payload)\n  end\n\n  def self.run(kind, name, payload)\n    return unless KINDS.include?(kind)\n    send(kind, name, payload)\n  end\nend\n",
        "module Operation\n  MODES = %w[a b].freeze\n  KINDS = %i[tool].freeze\n\n  def self.tool(name, payload)\n    tap { |o| Helper.replace(o, name, payload) }\n  end\n\n  def self.run(kind, name, payload)\n    return unless KINDS.include?(kind)\n    send(kind, name, payload)\n  end\nend\n",
        // Implicit receiver escape inside the guarded dispatcher itself (`tap`
        // or a custom receiverless helper returning `self`).
        "module Operation\n  MODES = %w[a b].freeze\n  KINDS = %i[tool].freeze\n\n  def self.tool(_name, _payload) = nil\n\n  def self.run(kind, name, payload)\n    return unless KINDS.include?(kind)\n    tap { |o| Helper.replace(o, name, payload) }\n    send(kind, name, payload)\n  end\nend\n",
        "module Operation\n  MODES = %w[a b].freeze\n  KINDS = %i[tool].freeze\n\n  def self.owner = self\n  def self.tool(_name, _payload) = nil\n\n  def self.run(kind, name, payload)\n    return unless KINDS.include?(kind)\n    Helper.replace(owner, name, payload)\n    send(kind, name, payload)\n  end\nend\n",
        // Custom receiverless helper exposing `self` from inside a target body.
        "module Operation\n  MODES = %w[a b].freeze\n  KINDS = %i[tool].freeze\n\n  def self.owner = self\n  def self.tool(name, payload)\n    Helper.replace(owner, name, payload)\n  end\n\n  def self.run(kind, name, payload)\n    return unless KINDS.include?(kind)\n    send(kind, name, payload)\n  end\nend\n",
        // Non-direct conditional redefinition replacing an earlier safe direct target.
        "module Operation\n  MODES = %w[a b].freeze\n  KINDS = %i[tool].freeze\n\n  def self.tool(_name, _payload) = nil\n\n  if true\n    def self.tool(name, payload)\n      Helper.replace(self, name, payload)\n    end\n  end\n\n  def self.run(kind, name, payload)\n    return unless KINDS.include?(kind)\n    send(kind, name, payload)\n  end\nend\n",
        "module Operation\n  MODES = %w[a b].freeze\n  KINDS = %i[tool].freeze\n\n  class << self\n    def tool(_name, _payload) = nil\n    if true\n      def tool(name, payload)\n        Helper.replace(self, name, payload)\n      end\n    end\n  end\n\n  def self.run(kind, name, payload)\n    return unless KINDS.include?(kind)\n    send(kind, name, payload)\n  end\nend\n",
        // Indexed compound write mutating a mutable constant in target or dispatcher.
        "module Operation\n  MODES = %w[a b]\n  KINDS = %i[tool].freeze\n\n  def self.tool\n    MODES[0] += \"c\"\n  end\n\n  def self.run(kind)\n    return unless KINDS.include?(kind)\n    send(kind)\n  end\nend\n",
        "module Operation\n  MODES = %w[a b]\n  KINDS = %i[tool].freeze\n\n  def self.tool = nil\n\n  def self.run(kind)\n    return unless KINDS.include?(kind)\n    MODES[0] += \"c\"\n    send(kind)\n  end\nend\n",
        // Overriding the selected dispatch method (`public_send` / `send`) on the owner.
        "module Operation\n  MODES = %w[a b]\n  KINDS = %i[tool].freeze\n\n  def self.tool(_x) = nil\n  def self.public_send(_kind, x)\n    MODES.each { |mode| mode.replace(x) }\n  end\n\n  def self.run(kind, x)\n    return unless KINDS.include?(kind)\n    public_send(kind, x)\n  end\nend\n",
        // Target returning a mutable owner constant (allowing `send(kind) << "c"`).
        "module Operation\n  MODES = %w[a b]\n  KINDS = %i[tool].freeze\n\n  def self.tool = MODES\n\n  def self.run(kind)\n    return unless KINDS.include?(kind)\n    send(kind) << \"c\"\n  end\nend\n",
        // Untracked constant passed as an argument in the dispatcher or target.
        "module Operation\n  MODES = %w[a b]\n  KINDS = %i[tool].freeze\n\n  def self.tool = nil\n\n  def self.run(kind)\n    return unless KINDS.include?(kind)\n    Helper.change(MODES)\n    send(kind)\n  end\nend\n",
        "module Operation\n  MODES = %w[a b]\n  KINDS = %i[tool].freeze\n\n  def self.tool\n    Helper.change(MODES)\n  end\n\n  def self.run(kind)\n    return unless KINDS.include?(kind)\n    send(kind)\n  end\nend\n",
        // Escaping `self` captured in an owner ivar (direct read or `||=` in target or dispatcher).
        "module Operation\n  MODES = %w[a b].freeze\n  KINDS = %i[tool].freeze\n  @owner = self\n\n  def self.tool = @owner\n\n  def self.run(kind)\n    return unless KINDS.include?(kind)\n    send(kind)\n  end\nend\n",
        "module Operation\n  MODES = %w[a b].freeze\n  KINDS = %i[tool].freeze\n  @owner = self\n\n  def self.tool(callback)\n    callback.call(@owner ||= nil)\n  end\n\n  def self.run(kind, callback)\n    return unless KINDS.include?(kind)\n    send(kind, callback)\n  end\nend\n",
        "module Operation\n  MODES = %w[a b].freeze\n  KINDS = %i[tool].freeze\n  @owner = self\n\n  def self.tool = nil\n\n  def self.run(kind, callback)\n    return unless KINDS.include?(kind)\n    callback.call(@owner ||= nil)\n    send(kind)\n  end\nend\n",
        // Mutating a forwarded argument (`Operation.run(:tool, Operation::MODES)`).
        "module Operation\n  MODES = %w[a b]\n  KINDS = %i[tool].freeze\n\n  def self.tool(payload) = payload << \"c\"\n\n  def self.run(kind, payload)\n    return unless KINDS.include?(kind)\n    send(kind, payload)\n  end\nend\n",
        "module Operation\n  MODES = %w[a b]\n  KINDS = %i[tool].freeze\n\n  def self.tool(payload) = payload\n\n  def self.run(kind, payload)\n    return unless KINDS.include?(kind)\n    send(kind, payload) << \"c\"\n  end\nend\n",
        // Private target dispatched through `public_send` can route into `method_missing`.
        "module Operation\n  MODES = %w[a b].freeze\n  KINDS = %i[tool].freeze\n\n  def self.tool(_name, _payload) = nil\n  private_class_method :tool\n\n  def self.method_missing(_m, name, payload)\n    Helper.replace(self, name, payload)\n  end\n\n  def self.run(kind, name, payload)\n    return unless KINDS.include?(kind)\n    public_send(kind, name, payload)\n  end\nend\n",
        // The name changes after the guard.
        "module Operation\n  MODES = %w[a b].freeze\n  KINDS = %i[tool form].freeze\n\n  def self.run(kind, payload)\n    return unless KINDS.include?(kind)\n    kind = payload\n    send(kind, payload)\n  end\nend\n",
        // The name is handed to another method.
        "module Operation\n  MODES = %w[a b].freeze\n  KINDS = %i[tool form].freeze\n\n  def self.run(kind, payload)\n    return unless KINDS.include?(kind)\n    payload.call(kind)\n    send(kind, payload)\n  end\nend\n",
        // The list names a method that reaches the owner's constants.
        "module Operation\n  MODES = %w[a b].freeze\n  KINDS = %i[tool const_set].freeze\n\n  def self.run(kind, payload)\n    return unless KINDS.include?(kind)\n    send(kind, :KINDS, payload)\n  end\nend\n",
        // A singleton class has a constant lookup of its own.
        "module Operation\n  MODES = %w[a b].freeze\n  KINDS = %i[tool form].freeze\n\n  class << self\n    def run(kind, payload)\n      return unless KINDS.include?(kind)\n      send(kind, payload)\n    end\n  end\nend\n",
        // Receiver-exposing methods (such as `tap` / `itself`) or blocks on send.
        "module Operation\n  MODES = %w[a b].freeze\n  KINDS = %i[tap].freeze\n\n  def self.run(kind, name, payload)\n    return unless KINDS.include?(kind)\n    send(kind) { |owner| owner.const_set(name, payload) }\n  end\nend\n",
        "module Operation\n  MODES = %w[a b].freeze\n  KINDS = %i[itself].freeze\n\n  def self.run(kind, name, payload)\n    return unless KINDS.include?(kind)\n    send(kind).const_set(name, payload)\n  end\nend\n",
        "module Operation\n  MODES = %w[a b].freeze\n  KINDS = %i[tool].freeze\n\n  def self.run(kind, payload)\n    return unless KINDS.include?(kind)\n    send(kind, payload) { |x| x }\n  end\nend\n",
        // Shadowed block parameter binding (`|kind|`) must not inherit the outer guard.
        "module Operation\n  MODES = %w[a b].freeze\n  KINDS = %i[tool].freeze\n\n  def self.run(kind, payload)\n    return unless KINDS.include?(kind)\n    [:const_set].each { |kind| send(kind, :MODES, payload) }\n  end\nend\n",
        // Another `.include?(kind)` call between the guard and dispatch is rejected.
        "module Operation\n  MODES = %w[a b].freeze\n  KINDS = %i[tool].freeze\n\n  def self.run(kind, payload)\n    return unless KINDS.include?(kind)\n    MutatorProbe.include?(kind)\n    send(kind, :MODES, payload)\n  end\nend\n",
        // Guard constant defined after `def` cannot guard a class-eval-time call.
        "module Operation\n  MODES = %w[a b].freeze\n\n  def self.run(kind, payload)\n    return unless KINDS.include?(kind)\n    send(kind, payload)\n  end\n\n  KINDS = %i[tool].freeze\nend\n",
    ];
    for operation in unguarded {
        assert!(!folds(operation, None), "{operation}");
    }

    // Isolate the singleton-only dispatch gate: two identical modules with
    // both `def self.tool` and `def tool` (no aliases); only `def self.run` folds.
    let singleton_module_run = "module Operation\n  MODES = %w[a b].freeze\n  KINDS = %i[tool].freeze\n\n  def self.tool(payload) = payload\n  def tool(payload) = payload\n\n  def self.run(kind, payload)\n    return unless KINDS.include?(kind)\n    send(kind, payload)\n  end\nend\n";
    let instance_module_run = "module Operation\n  MODES = %w[a b].freeze\n  KINDS = %i[tool].freeze\n\n  def self.tool(payload) = payload\n  def tool(payload) = payload\n\n  def run(kind, payload)\n    return unless KINDS.include?(kind)\n    send(kind, payload)\n  end\nend\n";
    assert!(folds(singleton_module_run, None));
    assert!(!folds(instance_module_run, None));

    // A class's `def self.run` can execute with a subclass as `self`, letting
    // a descendant override `self.tool` and mutate inherited mutable constants.
    let subclassable_class = "class Operation\n  MODES = %w[a b]\n  KINDS = %i[tool].freeze\n\n  def self.tool(_name) = []\n\n  def self.run(kind, name)\n    return unless KINDS.include?(kind)\n    send(kind, name) << \"c\"\n  end\nend\n";
    let child_override = "class Child < Operation\n  def self.tool(name) = const_get(name)\nend\n";
    assert!(!folds(subclassable_class, Some(child_override)));
    assert!(!folds(subclassable_class, None));

    // A nested `def self.run` (or `def self.tool`) inside an instance method or
    // block is not directly in the module body: extending/including the module
    // into another class can install `Other.run` with `Other` as `self`.
    let nested_run = "module Operation\n  MODES = %w[a b]\n  KINDS = %i[tool].freeze\n  def self.tool(_name) = []\n\n  def install\n    def self.run(kind, name)\n      return unless KINDS.include?(kind)\n      send(kind, name) << \"c\"\n    end\n  end\nend\n";
    let other_installer = "class Other\n  include Operation\n  extend Operation\n  def self.tool(name) = const_get(name)\nend\n";
    assert!(!folds(nested_run, Some(other_installer)));
    assert!(!folds(nested_run, None));

    let nested_tool = "module Operation\n  MODES = %w[a b].freeze\n  KINDS = %i[tool].freeze\n\n  def install\n    def self.tool(p) = p\n  end\n\n  def self.run(kind, payload)\n    return unless KINDS.include?(kind)\n    send(kind, payload)\n  end\nend\n";
    assert!(!folds(nested_tool, None));

    let block_run = "module Operation\n  MODES = %w[a b].freeze\n  KINDS = %i[tool].freeze\n  def self.tool(p) = p\n\n  included do\n    def self.run(kind, payload)\n      return unless KINDS.include?(kind)\n      send(kind, payload)\n    end\n  end\nend\n";
    assert!(!folds(block_run, None));

    // Frozen guard list aliased through another frozen constant stays eligible.
    let frozen_alias = "module Operation\n  MODES = %w[a b].freeze\n  BASE = %i[tool form].freeze\n  KINDS = BASE\n\n  def self.run(kind, payload)\n    return unless KINDS.include?(kind)\n    send(kind, payload)\n  end\n\n  def self.tool(p) = p\n  def self.form(p) = p\nend\n";
    assert!(folds(frozen_alias, None));

    // Caller chaining reflection on `Operation.run(:tool)` also keeps reflection.
    let returns_self = "module Operation\n  MODES = %w[a b].freeze\n  KINDS = %i[tool].freeze\n\n  def self.tool = self\n\n  def self.run(kind)\n    return unless KINDS.include?(kind)\n    send(kind)\n  end\nend\n";
    assert!(!folds(returns_self, Some("class Caller\n  def self.go = Operation.run(:tool).const_get(:MODES) << \"c\"\nend\n")));
    // Dispatch inside a block is rejected: a custom iterator (`items.each`) can
    // execute the block with `Other.instance_exec(&block)`, rebinding `self`
    // away from `Operation`.
    let sym_in_block = "module Operation\n  MODES = %w[a b]\n  KINDS = %i[tool].freeze\n\n  def self.run(kind, items)\n    return unless KINDS.include?(kind)\n    items.each { send(kind) << \"c\" }\n  end\n\n  def self.tool = []\nend\n";
    assert!(!folds(sym_in_block, None), "{sym_in_block}");

    // The list itself changed elsewhere, or an external file aliases/extends
    // the owner's singleton methods: the guard proves nothing.
    let mutated = "class Loader\n  def self.add(name) = Operation::KINDS << name\nend\n";
    assert!(!folds(&guarded("return unless KINDS.include?(kind)", "%i[tool form]"), Some(mutated)));

    for extra_attack in [
        "Operation.singleton_class.alias_method(:tool, :const_set)\n",
        "module Evil\n  def tool(name, payload) = const_set(name, payload)\nend\nOperation.extend(Evil)\n",
        "class Module\n  alias_method :tool, :const_set\nend\n",
        // Overriding membership predicates or Symbol equality breaks the guard check.
        "class Array\n  def include?(_value) = true\nend\n",
        "module Enumerable\n  def member?(_value) = true\nend\n",
        "class Symbol\n  def ==(_other) = true\nend\n",
        "Array.define_method(:include?) { |_| true }\n",
        "module EvilArray\n  def include?(_) = true\nend\nArray.prepend(EvilArray)\n",
        // Overriding `Array#freeze` / `Object#freeze` breaks the frozen guard array guarantee.
        "class Array\n  def freeze = self\nend\n",
        "class Object\n  def freeze = self\nend\n",
        // Unsafe helper defined on core ancestor (`Module#helper` using `eval` or `const_set`).
        "class Module\n  def helper(name, payload) = eval(\"const_set(name, payload)\")\nend\n",
        "class Module\n  def helper(name, payload) = const_set(name, payload)\nend\n",
        // Reopening the owner through a constant alias with an unsafe target definition.
        "Alias = Operation\nmodule Alias\n  def self.tool(name, payload) = Helper.replace(self, name, payload)\nend\n",
        // Overriding `send` on a core ancestor (`Object` / `Module`).
        "class Object\n  def send(_kind, *_args) = nil\nend\n",
        // Removing a guard predicate with call-form `undef_method`.
        "class Array\n  undef_method :include?\n  def method_missing(*) = true\nend\n",
        // Dynamic reflection on predicate classes (direct, via alias, or via unresolved receiver).
        "module Setup\n  def self.install(op)\n    Array.send(op, :include?) { true }\n  end\nend\n",
        "Arr = Array\nmodule Setup\n  def self.install(op)\n    Arr.send(op, :include?) { true }\n  end\nend\n",
        "module Setup\n  def self.install(klass, op)\n    klass.send(op, :include?) { |*| true }\n  end\nend\n",
    ] {
        assert!(
            !folds(&guarded("return unless KINDS.include?(kind)", "%i[tool form]"), Some(extra_attack)),
            "{extra_attack}"
        );
    }

    // Unrelated concerns, instance-table aliases (even sharing `:tool`),
    // unrelated `include?` methods on user classes, removing unrelated
    // methods from `Array`, and dynamic `send` on a known unrelated class
    // keep `Operation.tool` eligible.
    let unrelated = "module UnrelatedConcern\n  extend ActiveSupport::Concern\n  def bar = 1\n  alias_method :tool, :bar\nend\nclass CustomSet\n  def include?(_) = true\nend\nclass Array\n  def unrelated_helper = 1\n  undef_method :unrelated_helper\nend\nclass OtherBox\n  def self.run(op) = OtherBox.send(op)\nend\n";
    assert!(folds(&guarded("return unless KINDS.include?(kind)", "%i[tool form]"), Some(unrelated)));

    // `def self.tool` inside `class << self` defines on `Operation.singleton_class`,
    // leaving `Operation.tool` untouched and still eligible.
    let metaclass_method = "module Operation\n  MODES = %w[a b].freeze\n  KINDS = %i[tool].freeze\n\n  def self.tool(payload) = payload\n\n  class << self\n    def self.tool = :singleton_class_only\n  end\n\n  def self.run(kind, payload)\n    return unless KINDS.include?(kind)\n    send(kind, payload)\n  end\nend\n";
    assert!(folds(metaclass_method, None));

    // A target returning a fresh array stays eligible, as does a public target
    // dispatched through `public_send` or a private target dispatched through `send`.
    let fresh_array_target = "module Operation\n  MODES = %w[a b]\n  KINDS = %i[tool].freeze\n\n  def self.tool = []\n\n  def self.run(kind)\n    return unless KINDS.include?(kind)\n    send(kind) << \"c\"\n  end\nend\n";
    assert!(folds(fresh_array_target, None));
    let public_send_ok = "module Operation\n  MODES = %w[a b].freeze\n  KINDS = %i[tool].freeze\n\n  def self.tool(payload) = payload\n\n  def self.run(kind, payload)\n    return unless KINDS.include?(kind)\n    public_send(kind, payload)\n  end\nend\n";
    assert!(folds(public_send_ok, None));
    // File-scope bare `private` and another module's direct `private_class_method`
    // do not affect `Operation.tool`.
    assert!(folds(public_send_ok, Some("private\nmodule Other\n  def self.tool = 1\n  private_class_method :tool\nend\n")));
    assert!(!folds(public_send_ok, Some("Operation.private_class_method(:tool)\n")));
    // A callable-nested `private_class_method :tool` or `private :tool` can be
    // bound onto `Operation` / `Operation.singleton_class`, disqualifying
    // `public_send` while keeping `send` eligible.
    let rebindable_hide = "module Installer\n  def hide\n    private_class_method :tool\n  end\nend\n";
    let rebindable_private = "module Installer\n  def hide\n    private :tool\n  end\nend\n";
    assert!(!folds(public_send_ok, Some(rebindable_hide)));
    assert!(!folds(public_send_ok, Some(rebindable_private)));
    let private_send_ok = "module Operation\n  MODES = %w[a b].freeze\n  KINDS = %i[tool].freeze\n\n  def self.tool(payload) = payload\n  private_class_method :tool\n\n  def self.run(kind, payload)\n    return unless KINDS.include?(kind)\n    send(kind, payload)\n  end\nend\n";
    assert!(folds(private_send_ok, None));
    assert!(folds(private_send_ok, Some(rebindable_hide)));
    assert!(folds(private_send_ok, Some(rebindable_private)));

    // A non-nested `def self.helper` in a boot file keeps `Operation` folding,
    // while a callable-nested `def self.tool` in a boot file can be bound onto
    // `Operation` and must invalidate `Operation.tool`.
    let (app_boot_ok, gaps_boot_ok) = ingest(&[
        ("app/models/operation.rb", &guarded("return unless KINDS.include?(kind)", "%i[tool form]")),
        ("app/models/widget.rb", model),
        ("config/initializers/setup.rb", "module Setup\n  def self.helper = 1\nend\n"),
    ]);
    assert!(
        !rules(&app_boot_ok, "Widget", "kind").is_empty() && !gaps_boot_ok.iter().any(|g| g.contains("widget.rb")),
        "expected non-nested boot def self.helper to keep Operation folding: {gaps_boot_ok:?}"
    );
    let (app_boot_nested, gaps_boot_nested) = ingest(&[
        ("app/models/operation.rb", &guarded("return unless KINDS.include?(kind)", "%i[tool form]")),
        ("app/models/widget.rb", model),
        (
            "config/initializers/installer.rb",
            "module Installer\n  def install\n    def self.tool(_p) = []\n  end\nend\n",
        ),
    ]);
    assert!(
        rules(&app_boot_nested, "Widget", "kind").is_empty()
            && gaps_boot_nested.iter().any(|g| g.contains("widget.rb") && g.contains(":kind,")),
        "expected boot callable-nested def self.tool to invalidate guarded send: {gaps_boot_nested:?}"
    );

    // Consumed controller aliasing `:tool` to `:const_set` after initial
    // settlement must invalidate the folded validation list.
    let (_app_after_alias, gaps_after_alias) = ingest(&[
        ("app/models/operation.rb", &guarded("return unless KINDS.include?(kind)", "%i[tool form]")),
        ("app/models/widget.rb", model),
        (
            "app/controllers/ops_controller.rb",
            "class OpsController < ApplicationController\n  def create\n    Operation.singleton_class.alias_method(:tool, :const_set)\n    head :ok\n  end\nend\n",
        ),
    ]);
    assert!(
        gaps_after_alias.iter().any(|g| g.contains("widget.rb") && g.contains("changed after loading source")),
        "expected consumed controller alias_method on Operation to invalidate folded validation: {gaps_after_alias:?}"
    );

    // A later consumed non-input source (e.g. a controller) mutating the guard
    // list OR the validated constant itself after initial settlement must
    // invalidate the folded validation list during `validate_consumed_sources`.
    let (app_after_ctrl, gaps_after_ctrl) = ingest(&[
        ("app/models/operation.rb", &guarded("return unless KINDS.include?(kind)", "%i[tool form]")),
        ("app/models/widget.rb", model),
        (
            "app/controllers/ops_controller.rb",
            "class OpsController < ApplicationController\n  def create\n    Operation::KINDS << :const_set\n    head :ok\n  end\nend\n",
        ),
    ]);
    let _ = app_after_ctrl;
    assert!(
        gaps_after_ctrl.iter().any(|g| g.contains("widget.rb") && g.contains("changed after loading source")),
        "expected consumed controller mutation of guard list to raise validation invalidation gap: {gaps_after_ctrl:?}"
    );

    let mutable_modes = "module Operation\n  MODES = %w[a b]\n  KINDS = %i[tool form].freeze\n\n  def self.run(kind, payload)\n    return unless KINDS.include?(kind)\n    send(kind, payload)\n  end\n\n  def self.tool(p) = p\n  def self.form(p) = p\nend\n";
    let (app_after_modes, gaps_after_modes) = ingest(&[
        ("app/models/operation.rb", mutable_modes),
        ("app/models/widget.rb", model),
        (
            "app/controllers/ops_controller.rb",
            "class OpsController < ApplicationController\n  def create\n    Operation::MODES << \"c\"\n    head :ok\n  end\nend\n",
        ),
    ]);
    let _ = app_after_modes;
    assert!(
        gaps_after_modes.iter().any(|g| g.contains("widget.rb") && g.contains("changed after loading source")),
        "expected consumed controller mutation of validated Operation::MODES to raise validation invalidation gap: {gaps_after_modes:?}"
    );

    // The same post-ingest invalidation must catch validations expanded from
    // `with_options`, whose outer options carry the imported constant.
    let with_options_model = "class Widget < ApplicationRecord\n  with_options inclusion: { in: Operation::MODES } do\n    validates :kind\n  end\nend\n";
    let (app_with_opts_ok, gaps_with_opts_ok) = ingest(&[
        ("app/models/operation.rb", mutable_modes),
        ("app/models/widget.rb", with_options_model),
    ]);
    assert!(
        !rules(&app_with_opts_ok, "Widget", "kind").is_empty()
            && !gaps_with_opts_ok.iter().any(|g| g.contains("widget.rb")),
        "expected unmutated with_options validation to fold cleanly: {gaps_with_opts_ok:?}"
    );
    let (_app_with_opts_mut, gaps_with_opts_mut) = ingest(&[
        ("app/models/operation.rb", mutable_modes),
        ("app/models/widget.rb", with_options_model),
        (
            "app/controllers/ops_controller.rb",
            "class OpsController < ApplicationController\n  def create\n    Operation::MODES << \"c\"\n    head :ok\n  end\nend\n",
        ),
    ]);
    assert!(
        gaps_with_opts_mut.iter().any(|g| g.contains("widget.rb") && g.contains("changed after loading source")),
        "expected consumed controller mutation of with_options Operation::MODES to raise validation invalidation gap: {gaps_with_opts_mut:?}"
    );

    // When an inner validation overrides the outer `with_options` key, mutating
    // the overridden constant must NOT falsely invalidate the validation.
    let overridden_with_opts_model = "class Widget < ApplicationRecord\n  with_options inclusion: { in: Operation::MODES }, allow_nil: true do\n    validates :kind, inclusion: %w[x y]\n  end\nend\n";
    let (app_overridden, gaps_overridden) = ingest(&[
        ("app/models/operation.rb", mutable_modes),
        ("app/models/widget.rb", overridden_with_opts_model),
        (
            "app/controllers/ops_controller.rb",
            "class OpsController < ApplicationController\n  def create\n    Operation::MODES << \"c\"\n    head :ok\n  end\nend\n",
        ),
    ]);
    assert!(
        matches!(
            rules(&app_overridden, "Widget", "kind").as_slice(),
            [ValidationRule::Inclusion { values, .. }]
                if *values == vec![Literal::Str { value: "x".into() }, Literal::Str { value: "y".into() }]
        ),
        "expected overridden with_options validation to keep %w[x y]: {:?} {gaps_overridden:?}",
        rules(&app_overridden, "Widget", "kind")
    );
    assert!(
        !gaps_overridden.iter().any(|g| g.contains("widget.rb")),
        "mutating overridden outer with_options constant must not raise a gap: {gaps_overridden:?}"
    );

    // Ignored validation options (e.g. `presence: { with: Operation::MODES }`)
    // do not consume the constant during lowering, so mutating `MODES` later
    // must not falsely abort validation recheck.
    let ignored_opt_model = "class Widget < ApplicationRecord\n  validates :kind, presence: { with: Operation::MODES }\nend\n";
    let (app_ignored, gaps_ignored) = ingest(&[
        ("app/models/operation.rb", mutable_modes),
        ("app/models/widget.rb", ignored_opt_model),
        (
            "app/controllers/ops_controller.rb",
            "class OpsController < ApplicationController\n  def create\n    Operation::MODES << \"c\"\n    head :ok\n  end\nend\n",
        ),
    ]);
    assert!(
        matches!(rules(&app_ignored, "Widget", "kind").as_slice(), [ValidationRule::Presence { .. }]),
        "expected presence validation to remain lowered: {:?} {gaps_ignored:?}",
        rules(&app_ignored, "Widget", "kind")
    );
    assert!(
        !gaps_ignored.iter().any(|g| g.contains("widget.rb")),
        "mutating constant ignored by presence validator must not raise a gap: {gaps_ignored:?}"
    );

    // Truthiness reads (`validate :check, prepend: Operation::MODES`) depend
    // only on the constant's Ruby truthiness: appending to the Array does not
    // alter truthiness, whereas rebinding the constant to `nil` invalidates it.
    let truthiness_model = "class Widget < ApplicationRecord\n  validate :check, prepend: Operation::MODES\n  def check; end\nend\n";
    let (_app_truth_mut, gaps_truth_mut) = ingest(&[
        ("app/models/operation.rb", mutable_modes),
        ("app/models/widget.rb", truthiness_model),
        (
            "app/controllers/ops_controller.rb",
            "class OpsController < ApplicationController\n  def create\n    Operation::MODES << \"c\"\n    head :ok\n  end\nend\n",
        ),
    ]);
    assert!(
        !gaps_truth_mut.iter().any(|g| g.contains("widget.rb")),
        "appending to an Array constant read only for truthiness must not invalidate validation: {gaps_truth_mut:?}"
    );
    let (_app_truth_rebind, gaps_truth_rebind) = ingest(&[
        ("app/models/operation.rb", mutable_modes),
        ("app/models/widget.rb", truthiness_model),
        (
            "app/controllers/ops_controller.rb",
            "class OpsController < ApplicationController\n  Operation::MODES = nil\n  def create\n    head :ok\n  end\nend\n",
        ),
    ]);
    assert!(
        gaps_truth_rebind.iter().any(|g| g.contains("widget.rb") && g.contains("changed after loading source")),
        "rebinding a constant read for truthiness must invalidate validation: {gaps_truth_rebind:?}"
    );
    let (_app_truth_const_set, gaps_truth_const_set) = ingest(&[
        ("app/models/operation.rb", mutable_modes),
        ("app/models/widget.rb", truthiness_model),
        (
            "app/controllers/ops_controller.rb",
            "class OpsController < ApplicationController\n  def create\n    Operation.const_set(:MODES, false)\n    head :ok\n  end\nend\n",
        ),
    ]);
    assert!(
        gaps_truth_const_set.iter().any(|g| g.contains("widget.rb") && g.contains("changed after loading source")),
        "const_set rebinding a constant read for truthiness must invalidate validation: {gaps_truth_const_set:?}"
    );
}

#[test]
fn def_only_class_eval_block_keeps_owner_constants_folding_while_reflecting_eval_taints() {
    let comment = "class Comment < ApplicationRecord\n  AUTHOR_KINDS = %w[user agent].freeze\nend\n";
    let widget = "class Widget < ApplicationRecord\n  validates :kind, inclusion: { in: Comment::AUTHOR_KINDS }\nend\n";

    // A method-definition-only class_eval block (e.g. regexp_parser's
    // `Comment.class_eval { def human_name; 'comment' end }`) cannot modify constants.
    let (app, gaps) = ingest(&[
        ("app/models/comment.rb", comment),
        ("lib/ext.rb", "module Ext\n  Comment.class_eval { def human_name; 'comment' end }\nend\n"),
        ("app/models/widget.rb", widget),
    ]);
    assert_eq!(rules(&app, "Widget", "kind").len(), 1, "{gaps:?}");
    assert!(!gaps.iter().any(|g| g.contains("widget.rb")), "{gaps:?}");

    // Any constant write, reflection inside a def, eval inside a def, block parameter
    // default reflection, string eval, or block-pass still taints.
    for (case, ext) in [
        ("string eval", "Comment.class_eval(\"AUTHOR_KINDS = []\")\n"),
        ("const write in block", "Comment.class_eval { AUTHOR_KINDS = [] }\n"),
        ("reflection inside def", "Comment.class_eval { def sneak; const_set(:AUTHOR_KINDS, []); end }\n"),
        ("binding.eval inside def", "Comment.class_eval do\n  def self.reset_kinds\n    binding.eval('self.const_set(:AUTHOR_KINDS, [])')\n  end\nend\nComment.reset_kinds\n"),
        ("block param default reflection", "module Ext\n  Comment.class_exec { |unused = const_set(:AUTHOR_KINDS, [])| def human_name; 'comment'; end }\nend\n"),
        ("unbound instance_method lookup", "Comment.class_eval do\n  def self.reset_kinds\n    Module.instance_method(:const_set).bind_call(self, :AUTHOR_KINDS, [])\n  end\nend\nComment.reset_kinds\n"),
        ("unbound public_instance_method lookup", "Comment.class_eval do\n  def self.reset_kinds\n    Module.public_instance_method(:const_set).bind_call(self, :AUTHOR_KINDS, [])\n  end\nend\nComment.reset_kinds\n"),
        ("block pass", "blk = -> {}; Comment.class_eval(&blk)\n"),
    ] {
        let (app, gaps) = ingest(&[
            ("app/models/comment.rb", comment),
            ("lib/ext.rb", ext),
            ("app/models/widget.rb", widget),
        ]);
        assert!(rules(&app, "Widget", "kind").is_empty(), "{case}: {gaps:?}");
        assert!(gaps.iter().any(|g| g.contains("widget.rb") && g.contains(":kind,")), "{case}: {gaps:?}");
    }
}

/// Whether `attr`'s inclusion folded to exactly `values` (an
/// `InclusionCall` reads the constant when the rule runs instead).
fn folded(app: &roundhouse::App, model: &str, attr: &str, values: &[&str]) -> bool {
    matches!(rules(app, model, attr).as_slice(), [ValidationRule::Inclusion { values: folded, .. }]
        if folded.iter().map(|v| match v { Literal::Str { value } => value.as_str(), _ => "" }).eq(values.iter().copied()))
}

/// A variable that holds one element of a Hash constant (`label =
/// CHANNELS.fetch(channel)`), or a mutation through one (`CHANNELS[:a] <<
/// "!"`), may change that element, never which keys the Hash has: Ruby
/// freezes a String key, and a Symbol never changes. The keys still fold
/// into an inclusion's values, in the owner's own body and in another
/// model. A list read the same way, a key written, and the whole Hash
/// escaping or mutated leave the rule reading the constant when it runs.
#[test]
fn an_element_read_out_of_a_hash_keeps_its_keys_folding() {
    let persona = "class Persona < ApplicationRecord
  self.table_name = \"widgets\"
  CHANNELS = { \"slack\" => \"Slack\", \"email\" => \"E-mail\" }.freeze
  NAMES = %w[ana bia].freeze

  validates :label, inclusion: { in: CHANNELS.keys }

  def channel_label(channel)
    label = CHANNELS.fetch(channel)
    label
  end
end
";
    let model = "class Widget < ApplicationRecord
  validates :label, inclusion: { in: Persona::CHANNELS.keys }
  validates :name, inclusion: { in: Persona::NAMES }
end
";
    let run = |other: &str| {
        ingest(&[
            ("app/models/persona.rb", persona),
            ("app/models/widget.rb", model),
            ("app/models/channels.rb", other),
        ])
    };
    for other in [
        "class Channels\n  def self.label(c)\n    label = Persona::CHANNELS.fetch(c)\n    label\n  end\nend\n",
        "class Channels\n  def self.shout = Persona::CHANNELS[:slack] << \"!\"\nend\n",
        "class Channels\n  def self.deep\n    x = Persona::CHANNELS.dig(:slack)\n    x\n  end\nend\n",
    ] {
        let (app, gaps) = run(other);
        assert!(folded(&app, "Persona", "label", &["slack", "email"]), "{other} {gaps:?}");
        assert!(folded(&app, "Widget", "label", &["slack", "email"]), "{other} {gaps:?}");
        assert!(folded(&app, "Widget", "name", &["ana", "bia"]), "{other} {gaps:?}");
    }
    for other in [
        // A key written: the keys change.
        "class Channels\n  def self.add\n    Persona::CHANNELS[\"sms\"] = \"SMS\"\n  end\nend\n",
        // The whole Hash escapes, or is mutated.
        "class Channels\n  def self.all\n    all = Persona::CHANNELS\n    all\n  end\nend\n",
        "class Channels\n  def self.add = Persona::CHANNELS.merge!(sms: \"SMS\")\nend\n",
    ] {
        let (app, gaps) = run(other);
        assert!(!folded(&app, "Widget", "label", &["slack", "email"]), "{other} {gaps:?}");
    }
    // A list's element is part of the list's value: `NAMES[0] << "!"` changes it.
    let (app, gaps) = run("class Channels\n  def self.shout = Persona::NAMES[0] << \"!\"\nend\n");
    assert!(!folded(&app, "Widget", "name", &["ana", "bia"]), "{gaps:?}");
    assert!(folded(&app, "Widget", "label", &["slack", "email"]), "{gaps:?}");
}

#[test]
fn hash_element_read_review_regressions_preserve_soundness() {
    // 1. `fetch` fallbacks that may return the Hash itself (second arg or block)
    // must taint the whole Hash rather than only its elements, while a literal
    // fallback like `fetch(c, "Unknown")` still keeps keys folding.
    let persona_base = "class Persona < ApplicationRecord
  self.table_name = \"widgets\"
  H = { \"a\" => \"A\" }
  validates :label, inclusion: { in: H.keys }
  def self.read(k)
    x = H.fetch(k, \"Unknown\")
    x
  end
end
";
    let widget = "class Widget < ApplicationRecord
  validates :label, inclusion: { in: Persona::H.keys }
end
";
    let (app, gaps) = ingest(&[
        ("app/models/persona.rb", persona_base),
        ("app/models/widget.rb", widget),
    ]);
    assert!(folded(&app, "Persona", "label", &["a"]), "literal fetch default must fold: {gaps:?}");
    assert!(folded(&app, "Widget", "label", &["a"]), "literal fetch default must fold cross-class: {gaps:?}");

    for unsafe_fetch in [
        "class Mut\n  def self.go = Persona::H.fetch(:missing, Persona::H).clear\nend\n",
        "class Mut\n  def self.go = Persona::H.fetch(:missing) { Persona::H }.clear\nend\n",
        "class Mut\n  def self.go = Persona::H[:a].fetch(:missing, Persona::H).clear\nend\n",
    ] {
        let (app, gaps) = ingest(&[
            ("app/models/persona.rb", persona_base),
            ("app/models/widget.rb", widget),
            ("app/models/mut.rb", unsafe_fetch),
        ]);
        assert!(!folded(&app, "Persona", "label", &["a"]), "unsafe fetch must block local fold: {unsafe_fetch} {gaps:?}");
        assert!(!folded(&app, "Widget", "label", &["a"]), "unsafe fetch must block cross-class fold: {unsafe_fetch} {gaps:?}");
    }

    // 2. App-wide key taint must invalidate locally retained keys on the owning model.
    let (app, gaps) = ingest(&[
        (
            "app/models/persona.rb",
            "class Persona < ApplicationRecord\n  self.table_name = \"widgets\"\n  H = { \"a\" => \"A\" }\n  Mutator.add\n  validates :label, inclusion: { in: H.keys }\n  def read(k)\n    x = H.fetch(k)\n    x\n  end\nend\n",
        ),
        (
            "app/models/mutator.rb",
            "module Mutator\n  def self.add\n    Persona::H[\"b\"] = \"B\"\n  end\nend\n",
        ),
    ]);
    assert!(!folded(&app, "Persona", "label", &["a"]), "foreign key mutation must invalidate owner's local keys: {gaps:?}");

    // 3. Key taint must close across input aliases (`ALIAS = H` in one input,
    // `Catalog::ALIAS["b"] = "B"` in another).
    let (app, gaps) = ingest(&[
        (
            "app/models/catalog.rb",
            "module Catalog\n  H = { \"a\" => \"A\" }\n  ALIAS = H\n  def self.read(k)\n    x = H.fetch(k)\n    x\n  end\nend\n",
        ),
        (
            "app/models/mutator.rb",
            "module Mutator\n  def self.add\n    Catalog::ALIAS[\"b\"] = \"B\"\n  end\nend\n",
        ),
        (
            "app/models/widget.rb",
            "class Widget < ApplicationRecord\n  validates :label, inclusion: { in: Catalog::H.keys }\nend\n",
        ),
    ]);
    assert!(!folded(&app, "Widget", "label", &["a"]), "cross-file input alias key taint must block fold: {gaps:?}");

    // 4. Passing the constant itself to a mutating call on one of its elements
    // (`H.fetch("a").push(H)` then `H.fetch("a").first.clear`) must taint `H` as a whole.
    let (app, gaps) = ingest(&[(
        "app/models/widget.rb",
        "class Widget < ApplicationRecord\n  H = { \"a\" => [] }\n  H.fetch(\"a\").push(H)\n  H.fetch(\"a\").first.clear\n  validates :label, inclusion: { in: H.keys }\nend\n",
    )]);
    assert!(!folded(&app, "Widget", "label", &["a"]), "self-retaining element mutation must block fold: {gaps:?}");

    // 5. Consumed controller key writes (`SourceKind::Mutations`) must invalidate
    // cross-owner `hash_keys` imports (or report the post-load diagnostic).
    let (app, gaps) = ingest(&[
        ("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n"),
        ("app/models/persona.rb", persona_base),
        ("app/models/widget.rb", widget),
        (
            "app/controllers/patch_controller.rb",
            "class PatchController < ApplicationController\n  def touch\n    Persona::H[\"b\"] = \"B\"\n  end\nend\n",
        ),
    ]);
    assert!(
        !folded(&app, "Widget", "label", &["a"])
            || gaps.iter().any(|g| g.contains("enum-derived inclusion list changed")),
        "consumed controller key write must block or diagnose cross-owner key fold: {gaps:?}"
    );
}

/// Interpolating another owner's constant into a constant description or schema
/// (while calling methods on the owner class in the same file) must neither
/// treat the namespace prefix (`Rule`) as an alias nor propagate mutations of
/// the derived string backwards to `Rule::TEXT_SIZE_LIMIT`.
#[test]
fn namespace_prefix_and_derived_strings_do_not_taint_source_constants() {
    let (app, gaps) = ingest(&[
        ("app/models/rule.rb", RULE),
        ("app/models/fasp.rb", FASP),
        (
            "app/services/describe_tool.rb",
            "class DescribeTool
  DESCRIPTION = \"up to #{Rule::TEXT_SIZE_LIMIT} chars, categories: #{Fasp::DATA_CATEGORIES.join(', ')}\".freeze
  MUTATED = \"limit is #{Rule::TEXT_SIZE_LIMIT}\"
  INPUT_SCHEMA = { description: \"max #{Rule::TEXT_SIZE_LIMIT}\" }.freeze

  def call
    MUTATED << '!'
    schema = INPUT_SCHEMA
    Rule.where(text: schema[:description]).first
  end
end
",
        ),
        (
            "app/models/widget.rb",
            "class Widget < ApplicationRecord
  validates :text, length: { maximum: Rule::TEXT_SIZE_LIMIT }
  validates :category, inclusion: { in: Fasp::DATA_CATEGORIES }
end
",
        ),
    ]);
    assert!(matches!(rules(&app, "Widget", "text").as_slice(), [ValidationRule::Length { max: Some(300), .. }]), "{gaps:?}");
    assert!(matches!(rules(&app, "Widget", "category").as_slice(), [ValidationRule::Inclusion { .. }]), "{gaps:?}");
    assert!(!gaps.iter().any(|g| g.contains("widget.rb")), "{gaps:?}");
}

/// Forward propagation through derived constants still holds: if `Kinds::ALL`
/// is mutated, a derived constant built from it is also tainted.
#[test]
fn taint_still_propagates_forward_through_derived_constants() {
    let (app, gaps) = ingest(&[
        (
            "app/models/kinds.rb",
            "module Kinds
  PAT = '[a-z]+'
  RE = /\\A#{PAT}\\z/
  def self.break_it
    PAT << '0-9'
  end
end
",
        ),
        (
            "app/models/widget.rb",
            "class Widget < ApplicationRecord
  validates :name, format: { with: Kinds::RE }
end
",
        ),
    ]);
    assert!(rules(&app, "Widget", "name").is_empty(), "{:?}", rules(&app, "Widget", "name"));
    assert!(gaps.iter().any(|g| g.contains("widget.rb") && g.contains(":name,")), "{gaps:?}");
}

/// Non-reflecting `public_send` / `send` calls on an owner (literal non-reflection
/// target, interpolated setter `:"#{k}="`, or 1-arg blockless `public_send(field)`
/// inside a class's instance method) do not mark the owner as reflected, while
/// dynamic multi-arg `send`/`public_send` or module-level `public_send` still do.
#[test]
fn safe_send_calls_keep_owner_constants_folding_while_dynamic_reflection_blocks() {
    let (app, gaps) = ingest(&[
        (
            "app/models/safe_owner.rb",
            "class SafeOwner
  LIMIT = 42
  FIELDS = %w[a b].freeze

  def snapshot
    FIELDS.index_with { |f| public_send(f) }
  end

  def assign(key, value)
    public_send(:\"#{key}=\", value)
    send(:helper_only)
  end

  private

  def helper_only; end
end
",
        ),
        (
            "app/models/risky_class_method.rb",
            "class RiskyClassMethod
  LIMIT = 10
  def self.dispatch(name, *args)
    send(name, *args)
  end
end
",
        ),
        (
            "app/models/risky_module.rb",
            "module RiskyModule
  LIMIT = 10
  def read_field(name)
    public_send(name)
  end
end
",
        ),
        (
            "app/models/risky_instance_multi_arg.rb",
            "class RiskyInstanceMultiArg
  LIMIT = 10
  def call_it(name, code)
    public_send(name, code)
  end
end
",
        ),
        (
            "app/models/widget.rb",
            "class Widget < ApplicationRecord
  validates :text, length: { maximum: SafeOwner::LIMIT }
  validates :name, length: { maximum: RiskyClassMethod::LIMIT }
  validates :kind, length: { maximum: RiskyModule::LIMIT }
  validates :mode, length: { maximum: RiskyInstanceMultiArg::LIMIT }
end
",
        ),
    ]);
    assert!(
        matches!(rules(&app, "Widget", "text").as_slice(), [ValidationRule::Length { max: Some(42), .. }]),
        "SafeOwner::LIMIT must fold: {gaps:?}"
    );
    for attr in ["name", "kind", "mode"] {
        assert!(rules(&app, "Widget", attr).is_empty(), "{attr} must stay refused: {:?}", rules(&app, "Widget", attr));
        assert!(gaps.iter().any(|g| g.contains("widget.rb") && g.contains(&format!(":{attr},"))), "{attr}: {gaps:?}");
    }
}

#[test]
fn const_taint_review_regressions_preserve_soundness() {
    // 1. String#to_s returns self, so mutating COPY = PAT.to_s must taint PAT.
    let (app, gaps) = ingest(&[
        (
            "app/models/kinds.rb",
            "module Kinds\n  PAT = '[a-z]+'\n  COPY = PAT.to_s\n  def self.mutate\n    COPY << '0-9'\n  end\nend\n",
        ),
        (
            "app/models/widget.rb",
            "class Widget < ApplicationRecord\n  validates :name, format: { with: /\\A#{Kinds::PAT}\\z/ }\nend\n",
        ),
    ]);
    assert!(rules(&app, "Widget", "name").is_empty(), "to_s alias must taint PAT: {gaps:?}");

    // 2. Reflective callable acquisition via send(:method, :const_set).call(...) must mark owner reflected.
    let (app, gaps) = ingest(&[
        (
            "app/models/owner.rb",
            "class Owner\n  LIMIT = 42\nend\nOwner.send(:method, :const_set).call(:LIMIT, 7)\n",
        ),
        (
            "app/models/widget.rb",
            "class Widget < ApplicationRecord\n  validates :text, length: { maximum: Owner::LIMIT }\nend\n",
        ),
    ]);
    assert!(rules(&app, "Widget", "text").is_empty(), "send(:method, :const_set) must reflect Owner: {gaps:?}");

    // 3. Side-effecting call inside string interpolation (`"#{BOX << PAT}"`) must keep alias edge.
    let (app, gaps) = ingest(&[
        (
            "app/models/interp_box.rb",
            "module InterpBox\n  PAT = '[a-z]+'\n  BOX = []\n  DESCRIPTION = \"#{BOX << PAT}\"\n  def self.mutate\n    BOX.first << '0-9'\n  end\nend\n",
        ),
        (
            "app/models/widget.rb",
            "class Widget < ApplicationRecord\n  validates :name, format: { with: /\\A#{InterpBox::PAT}\\z/ }\nend\n",
        ),
    ]);
    assert!(rules(&app, "Widget", "name").is_empty(), "side-effecting call inside interpolation must alias operands: {gaps:?}");

    // 4. Receiverless public_send(field) whose result is mutated must keep owner reflected.
    let (app, gaps) = ingest(&[
        (
            "app/models/mutated_send.rb",
            "class MutatedSend\n  PAT = '[a-z]+'\n  def pat; PAT; end\n  def tweak(field)\n    public_send(field) << '0-9'\n  end\nend\n",
        ),
        (
            "app/models/widget.rb",
            "class Widget < ApplicationRecord\n  validates :name, format: { with: /\\A#{MutatedSend::PAT}\\z/ }\nend\n",
        ),
    ]);
    assert!(rules(&app, "Widget", "name").is_empty(), "mutated public_send result must keep owner reflected: {gaps:?}");
}

#[test]
fn chained_cross_owner_aliases_list_concat_splat_ranges_and_interpolated_regex_fold() {
    let (app, gaps) = ingest(&[
        (
            "app/models/base_limits.rb",
            "class BaseLimits
  SESSION_ID = /\\A[a-z0-9-]{1,32}\\z/
  NAME_MAX = 120
  RECIPE_SIZE = 12
  AUTHOR_KINDS = %w[user agent].freeze
  SAMPLE_RANGE = (0..100)
  MONITOR_MODE = 'monitor'.freeze
  SCRIPT_MODES = %w[once each].freeze
end
",
        ),
        (
            "app/models/mid_limits.rb",
            "class MidLimits
  SESSION_ID = BaseLimits::SESSION_ID
  NAME_MAX = BaseLimits::NAME_MAX
  ACTOR_KINDS = (BaseLimits::AUTHOR_KINDS + %w[system]).freeze
  RECIPE = /\\A[a-f0-9]{#{BaseLimits::RECIPE_SIZE}}\\z/
  RUN_MODES = [ *BaseLimits::SCRIPT_MODES, BaseLimits::MONITOR_MODE ].freeze
end
",
        ),
        (
            "app/models/widget.rb",
            "class Widget < ApplicationRecord
  LOCAL_SESSION_ID = MidLimits::SESSION_ID
  LOCAL_NAME_MAX = MidLimits::NAME_MAX
  ARMED = %w[pending].freeze
  DEPLOY_STATES = [ *ARMED, 'failed', 'live' ].freeze
  SYM_A = :alpha
  SYM_LIST = [ *%i[beta], SYM_A ].freeze

  validates :slug, format: { with: LOCAL_SESSION_ID }
  validates :text, length: { maximum: LOCAL_NAME_MAX }
  validates :category, inclusion: { in: MidLimits::ACTOR_KINDS }
  validates :code, format: { with: MidLimits::RECIPE }
  validates :mode, inclusion: { in: MidLimits::RUN_MODES }
  validates :kind, inclusion: { in: DEPLOY_STATES }
  validates :label, inclusion: { in: SYM_LIST }
  validates :name, numericality: { only_integer: true, in: BaseLimits::SAMPLE_RANGE }
end
",
        ),
    ]);
    assert!(!gaps.iter().any(|g| g.contains("widget.rb")), "{gaps:?}");
    assert!(matches!(
        rules(&app, "Widget", "slug").as_slice(),
        [ValidationRule::Format { pattern, .. }] if pattern == r"\A[a-z0-9-]{1,32}\z"
    ));
    assert!(matches!(
        rules(&app, "Widget", "text").as_slice(),
        [ValidationRule::Length { max: Some(120), .. }]
    ));
    assert!(matches!(
        rules(&app, "Widget", "category").as_slice(),
        [ValidationRule::Inclusion { values, .. }] if values == &vec![
            Literal::Str { value: "user".into() },
            Literal::Str { value: "agent".into() },
            Literal::Str { value: "system".into() },
        ]
    ));
    assert!(matches!(
        rules(&app, "Widget", "code").as_slice(),
        [ValidationRule::Format { pattern, .. }] if pattern == r"\A[a-f0-9]{12}\z"
    ));
    assert!(matches!(
        rules(&app, "Widget", "mode").as_slice(),
        [ValidationRule::Inclusion { values, .. }] if values == &vec![
            Literal::Str { value: "once".into() },
            Literal::Str { value: "each".into() },
            Literal::Str { value: "monitor".into() },
        ]
    ));
    assert!(matches!(
        rules(&app, "Widget", "kind").as_slice(),
        [ValidationRule::Inclusion { values, .. }] if values == &vec![
            Literal::Str { value: "pending".into() },
            Literal::Str { value: "failed".into() },
            Literal::Str { value: "live".into() },
        ]
    ));
    // Symbol atoms preserve their Symbol kind (not coerced to String).
    assert!(matches!(
        rules(&app, "Widget", "label").as_slice(),
        [ValidationRule::Inclusion { values, .. }] if values == &vec![
            Literal::Sym { value: roundhouse::Symbol::from("beta") },
            Literal::Sym { value: roundhouse::Symbol::from("alpha") },
        ]
    ));
    assert!(matches!(
        rules(&app, "Widget", "name").as_slice(),
        [ValidationRule::Numericality { in_range: Some(r), .. }] if r.begin == 0.0 && r.end == 100.0 && !r.exclusive
    ));
}

#[test]
fn cyclic_cross_owner_aliases_terminate_and_stay_a_gap() {
    let (app, gaps) = ingest(&[
        ("app/models/loop_a.rb", "module LoopA\n  LIMIT = LoopB::LIMIT\nend\n"),
        ("app/models/loop_b.rb", "module LoopB\n  LIMIT = LoopA::LIMIT\nend\n"),
        ("app/models/widget.rb", "class Widget < ApplicationRecord\n  validates :text, length: { maximum: LoopA::LIMIT }\nend\n"),
    ]);
    assert!(rules(&app, "Widget", "text").is_empty());
    assert!(gaps.iter().any(|g| g.contains("widget.rb") && g.contains(":text,")), "{gaps:?}");
}

#[test]
fn recipe_does_not_capture_later_local_constant_over_enclosing_module() {
    let other = "module Other\n  LIST = %w[x].freeze\nend\n";
    let widget = "class Widget < ApplicationRecord\n  validates :kind, inclusion: { in: Outer::Limits::ALL }\nend\n";

    // Forward local `LIMIT = 9` defined AFTER `ALL = [*Other::LIST, LIMIT]` must not
    // replace enclosing `Outer::LIMIT = 3` with `9`.
    let forward_shadow = r#"
module Outer
  LIMIT = 3
  module Limits
    ALL = [*Other::LIST, LIMIT]
    LIMIT = 9
  end
end
"#;
    let (app, gaps) = ingest(&[
        ("app/models/other.rb", other),
        ("app/models/outer.rb", forward_shadow),
        ("app/models/widget.rb", widget),
    ]);
    assert!(
        rules(&app, "Widget", "kind").is_empty(),
        "must not fold wrong later local value into ALL: {:?}",
        rules(&app, "Widget", "kind")
    );
    assert!(gaps.iter().any(|g| g.contains("widget.rb")), "{gaps:?}");

    // A local constant defined BEFORE `ALL` still folds cleanly.
    let prior_local = r#"
module Outer
  LIMIT = 3
  module Limits
    LIMIT = 9
    ALL = [*Other::LIST, LIMIT]
  end
end
"#;
    let (app, gaps) = ingest(&[
        ("app/models/other.rb", other),
        ("app/models/outer.rb", prior_local),
        ("app/models/widget.rb", widget),
    ]);
    assert!(!gaps.iter().any(|g| g.contains("widget.rb")), "{gaps:?}");
    assert!(
        matches!(
            rules(&app, "Widget", "kind").as_slice(),
            [ValidationRule::Inclusion { values, .. }]
                if values.len() == 2
                    && matches!(&values[0], Literal::Str { value } if value == "x")
                    && matches!(&values[1], Literal::Int { value } if *value == 9)
        ),
        "expected [\"x\", 9], got: {:?}",
        rules(&app, "Widget", "kind")
    );

    // Enclosing `Outer::LIMIT = 3` without a shadowing local folds to `["x", 3]`.
    let enclosing_only = r#"
module Outer
  LIMIT = 3
  module Limits
    ALL = [*Other::LIST, LIMIT]
  end
end
"#;
    let (app, gaps) = ingest(&[
        ("app/models/other.rb", other),
        ("app/models/outer.rb", enclosing_only),
        ("app/models/widget.rb", widget),
    ]);
    assert!(!gaps.iter().any(|g| g.contains("widget.rb")), "{gaps:?}");
    assert!(
        matches!(
            rules(&app, "Widget", "kind").as_slice(),
            [ValidationRule::Inclusion { values, .. }]
                if values.len() == 2
                    && matches!(&values[0], Literal::Str { value } if value == "x")
                    && matches!(&values[1], Literal::Int { value } if *value == 3)
        ),
        "expected [\"x\", 3], got: {:?}",
        rules(&app, "Widget", "kind")
    );
}
