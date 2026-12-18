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

/// A bare `KINDS` in a body that wrote its own `KINDS = …` before it is
/// Ruby's lexical lookup of that owner's constant: a variable holding it
/// (`fields = KINDS.fetch(kind)`) or a mutation of it may change that one
/// only, and another owner's `KINDS` still folds. Every other shape keeps
/// tainting the name: a body without its own write, a read before the
/// body's write, a singleton class, a qualified class inside another
/// body, a path, and a constant that aliases the owned one.
#[test]
fn a_bare_read_after_the_bodys_own_write_taints_only_that_owner() {
    let operation = "class Operation\n  KINDS = %w[tool form].freeze\nend\n";
    let model = "class Widget < ApplicationRecord\n  validates :kind, inclusion: { in: Operation::KINDS }\nend\n";
    let folds = |text: &str| {
        let (app, gaps) = ingest(&[
            ("app/models/operation.rb", operation),
            ("app/models/config_text.rb", text),
            ("app/models/widget.rb", model),
        ]);
        let folded = !rules(&app, "Widget", "kind").is_empty();
        assert_eq!(folded, !gaps.iter().any(|g| g.contains("widget.rb") && g.contains(":kind,")), "{gaps:?}");
        folded
    };
    let owned = [
        "class ConfigText\n  KINDS = { a: { fields: %w[x] } }.freeze\n\n  def fields(kind)\n    fields = KINDS.fetch(kind).fetch(:fields)\n    fields\n  end\nend\n",
        "module Admin\n  class ConfigText\n    KINDS = %w[a]\n\n    def self.add(kind) = KINDS << kind\n  end\nend\n",
    ];
    for text in owned {
        assert!(folds(text), "{text}");
    }
    let by_name = [
        // No write of its own: `KINDS` may be an ancestor's, or the top level's.
        "class ConfigText\n  def self.add(kind) = KINDS << kind\nend\n",
        // Read before the body's write: Ruby has not defined the body's yet.
        "class ConfigText\n  KINDS.push(\"a\")\n  KINDS = %w[a]\nend\n",
        // A singleton class's own lookup.
        "class ConfigText\n  KINDS = %w[a]\n\n  class << self\n    def add(kind) = KINDS << kind\n  end\nend\n",
        // A qualified class inside another body may reopen another owner.
        "module Wrapper\n  class Admin::ConfigText\n    KINDS = %w[a]\n\n    def self.add(kind) = KINDS << kind\n  end\nend\n",
        // A path is not resolved here.
        "class ConfigText\n  KINDS = %w[a]\n\n  def self.add(kind) = ConfigText::KINDS << kind\nend\n",
        // A constant whose value may be the owned one: a mutation through
        // it is a mutation of whatever it aliases.
        "class ConfigText\n  KINDS = Operation::KINDS\n\n  def self.add(kind) = KINDS << kind\nend\n",
    ];
    for text in by_name {
        assert!(!folds(text), "{text}");
    }
}

/// Reopening a class or module through a namespace alias (`ConfigText =
/// Operation; class ConfigText; KINDS = …; end`) writes and mutates the
/// target owner's constants, so neither the alias's own write nor its bare
/// read stays isolated to `ConfigText::KINDS`. Distinct non-aliased owners
/// (even when another namespace defines a constant with the same short name)
/// still keep narrowed taint.
#[test]
fn a_namespace_alias_keeps_name_wide_taint() {
    let operation = "class Operation\n  KINDS = %w[tool form].freeze\nend\n";
    let model = "class Widget < ApplicationRecord\n  validates :kind, inclusion: { in: Operation::KINDS }\nend\n";
    let folds = |extra: &[(&str, &str)]| {
        let mut files = vec![
            ("app/models/operation.rb", operation),
            ("app/models/widget.rb", model),
        ];
        files.extend_from_slice(extra);
        let (app, gaps) = ingest(&files);
        let folded = !rules(&app, "Widget", "kind").is_empty();
        assert_eq!(folded, !gaps.iter().any(|g| g.contains("widget.rb") && g.contains(":kind,")), "{gaps:?}");
        folded
    };

    // Same-file namespace alias with bare-read mutation.
    assert!(!folds(&[(
        "app/models/config_text.rb",
        "ConfigText = Operation\nclass ConfigText\n  KINDS = %w[changed]\n  def self.add(kind) = KINDS << kind\nend\n",
    )]));
    // Same-file namespace alias rewriting KINDS even without a mutation method.
    assert!(!folds(&[(
        "app/models/config_text.rb",
        "ConfigText = Operation\nclass ConfigText\n  KINDS = %w[changed].freeze\nend\n",
    )]));
    // Cross-file namespace alias written in another file.
    assert!(!folds(&[
        (
            "app/models/config_text.rb",
            "class ConfigText\n  KINDS = %w[changed]\n  def self.add(kind) = KINDS << kind\nend\n",
        ),
        ("app/models/aliases.rb", "ConfigText = Operation\n"),
    ]));
    // Unresolvable path alias (`Object::ConfigText = Operation`).
    assert!(!folds(&[
        (
            "app/models/config_text.rb",
            "class ConfigText\n  KINDS = %w[changed]\n  def self.add(kind) = KINDS << kind\nend\n",
        ),
        ("app/models/aliases.rb", "Object::ConfigText = Operation\n"),
    ]));
    // Reflective alias (`Object.const_set(:ConfigText, Operation)`).
    assert!(!folds(&[
        (
            "app/models/config_text.rb",
            "class ConfigText\n  KINDS = %w[changed]\n  def self.add(kind) = KINDS << kind\nend\n",
        ),
        ("app/models/aliases.rb", "Object.const_set(:ConfigText, Operation)\n"),
    ]));
    // Enclosing namespace alias (`AliasOuter = Outer`).
    let (app_enclosing, gaps_enclosing) = ingest(&[
        ("app/models/outer.rb", "module Outer\n  class Operation\n    KINDS = %w[tool form].freeze\n  end\nend\n"),
        (
            "app/models/alias_outer.rb",
            "AliasOuter = Outer\nmodule AliasOuter\n  class Operation\n    KINDS = %w[changed]\n    def self.add(kind) = KINDS << kind\n  end\nend\n",
        ),
        ("app/models/widget.rb", "class Widget < ApplicationRecord\n  validates :kind, inclusion: { in: Outer::Operation::KINDS }\nend\n"),
    ]);
    assert!(rules(&app_enclosing, "Widget", "kind").is_empty(), "{gaps_enclosing:?}");
    // Qualified open inheriting an intermediate namespace through a superclass (`C < P`).
    let (app_inherited, gaps_inherited) = ingest(&[
        ("app/models/p.rb", "class P\n  module Sub\n    class Leaf\n      KINDS = %w[tool form].freeze\n    end\n  end\nend\n"),
        ("app/models/c.rb", "class C < P\nend\nclass C::Sub::Leaf\n  KINDS = %w[changed]\n  def self.add(kind) = KINDS << kind\nend\n"),
        ("app/models/widget.rb", "class Widget < ApplicationRecord\n  validates :kind, inclusion: { in: P::Sub::Leaf::KINDS }\nend\n"),
    ]);
    assert!(rules(&app_inherited, "Widget", "kind").is_empty(), "{gaps_inherited:?}");

    // Control: an unrelated constant with the same short name in another
    // namespace does not alias `Admin::ConfigText`, so `Operation::KINDS` folds.
    assert!(folds(&[
        ("app/models/other.rb", "module Other\n  ConfigText = 42\nend\n"),
        (
            "app/models/admin_config_text.rb",
            "module Admin\n  class ConfigText\n    KINDS = %w[a]\n    def self.add(kind) = KINDS << kind\n  end\nend\n",
        ),
    ]));
}
