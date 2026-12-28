//! `class X < Data.define(:a, :b)` (#2690): the form Ruby's docs show for a
//! Data with methods. The probe's expected values are Ruby 4.0.9's.

use super::emit_and_run;

const CARD: &str = r##"class Card < Data.define(:face, :suit)
  SUITS = %w[hearts spades].freeze

  def self.parse(text) = new(*text.split("-"))
  def label = "card #{face}"
  def suit = super.upcase
  def flipped = with(face: face.reverse)
  def ranked = SUITS.index(self.to_h.fetch(:suit))
  def inspect = "#<Card #{label}>"
  alias_method :to_s, :inspect
end
"##;

const PROFILE: &str = r##"module Shop
  class Profile < Data.define(
    :locale, :country, :notes
  )
    DEFAULT = "pt"

    def initialize(notes: nil, **fields) = super(notes: notes, **fields)

    def self.fetch(locale) = PROFILES.fetch(locale.to_s) { fallback }
    def self.fallback = PROFILES.fetch(DEFAULT)
    private_class_method :fallback

    def home? = country == "BR"

    PROFILES = [
      new(locale: "pt", country: "BR"),
      new(locale: "en", country: "US", notes: "six zones")
    ].to_h { |profile| [profile.locale, profile] }.freeze
  end

  class Wide < Profile
    def wide = "wide #{locale}"
  end

  class Blank < Data.define
    def label = "blank"
  end
end
"##;

const SCRIPT: &str = r##"
check = ->(got, want) { raise "got #{got.inspect}, want #{want.inspect}" unless got == want }
card = Card.new(face: "ab", suit: "spades")
check.(card.label, "card ab")
check.(card.suit, "SPADES")
check.(card.flipped.label, "card ba")
check.(card.flipped.class, Card)
check.(card.ranked, 1)
check.(card.to_s, "#<Card card ab>")
check.(card, Card.parse("ab-spades"))
check.(card.frozen?, true)
check.(Card.members, [:face, :suit])
check.((Card.new(face: "a") rescue $!.class), ArgumentError)
check.(Shop::Profile.fetch(:en).notes, "six zones")
check.(Shop::Profile.fetch("xx").home?, true)
check.((Shop::Profile.fallback rescue $!.class), NoMethodError)
check.(Shop::Wide.new(locale: "fr", country: "FR").with(locale: "it").wide, "wide it")
check.(Shop::Blank.new.label, "blank")
check.(Desk.top, ["card ba", "wide fr", "BR"])
puts "data superclass passed"
"##;

/// Reads the values from another file, so what `new` and `with` answer is typed as the subclass.
const DESK: &str = r##"class Desk
  def self.top
    [Card.new(face: "ab", suit: "hearts").with(suit: "spades").flipped.label,
     Shop::Wide.new(locale: "fr", country: "FR").wide,
     Shop::Profile.fetch("pt").country]
  end
end
"##;

#[test]
fn a_class_that_inherits_from_data_define_runs() {
    for dir in ["app/models", "lib"] {
        let run = emit_and_run::empty_app()
            .write(&format!("{dir}/card.rb"), CARD)
            .write(&format!("{dir}/shop/profile.rb"), PROFILE)
            .write("app/models/desk.rb", DESK)
            .run_ruby(SCRIPT);
        run.assert_passes();
        assert!(run.stdout.contains("data superclass passed"), "{dir}: {}", run.stdout);
    }
}

#[test]
fn the_probe_s_values_are_native_ruby_s() {
    let program = format!("{CARD}{PROFILE}{DESK}{SCRIPT}");
    let out = std::process::Command::new("ruby").args(["-e", &program]).output().expect("ruby runs");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
}

/// The base is `CardData`, unless the app has one; and a class nested in a model keeps its base.
#[test]
fn the_generated_base_takes_a_free_name_and_nests_in_a_model() {
    let run = emit_and_run::empty_app()
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write("app/models/deck.rb", "class Deck < ApplicationRecord\n  class Card < Data.define(:face)\n    def label = \"card #{face}\"\n  end\n\n  class CardData\n    def label = \"mine\"\n  end\nend\n")
        .run_ruby("got = [Deck::Card.new(face: 1).label, Deck::CardData.new.label]\nraise got.inspect unless got == [\"card 1\", \"mine\"]\n");
    run.assert_passes();
}

#[test]
fn other_data_superclasses_stay_reported() {
    for source in [
        "class Card < Data.define(*MEMBERS)\nend\n",
        "class Card < Data.define(:face, :face)\nend\n",
        "class Card < factory::Data.define(:face)\nend\n",
        "module Shop\n  class Data\n    def self.define(*) = Class.new\n  end\n\n  class Card < Data.define(:face)\n  end\nend\n",
        "class Card < (Data.define(:face) { def label = face })\nend\n",
    ] {
        let (_, errors) = emit_and_run::empty_app().write("app/models/card.rb", source).emit(roundhouse::project::BuildTarget::Ruby);
        assert!(errors.iter().any(|error| error.contains("superclass")), "{source}: {errors:#?}");
    }
}

/// `Shop::Data` loads before the generated base, which still inherits from the built-in `Data`.
#[test]
fn a_rooted_data_is_the_built_in_one_beside_an_app_s_own() {
    let run = emit_and_run::empty_app()
        .write("app/models/shop/data.rb", "module Shop\n  class Data\n    def label = \"mine\"\n  end\nend\n")
        .write("app/models/shop/card.rb", "module Shop\n  class Card < ::Data.define(:face)\n    def label = \"card #{face}\"\n  end\nend\n")
        .run_ruby("Shop::Data.new\ngot = [Shop::Card.new(face: 1).label, Shop::Data.new.label]\nraise got.inspect unless got == [\"card 1\", \"mine\"]\n");
    run.assert_passes();
}

/// `new` and `with` answer the class that receives them, at any depth.
#[test]
fn a_subclass_of_a_data_subclass_keeps_its_own_type() {
    use roundhouse::{ident::{ClassId, Symbol}, ty::Ty};
    let source = "class Profile < Data.define(:locale)\nend\nclass Wide < Profile\n  def self.made = Wide.new(locale: 1)\n  def self.moved = Wide.new(locale: 1).with(locale: 2)\nend\n";
    let tree = [(std::path::PathBuf::from("app/models/profile.rb"), source.as_bytes().to_vec())].into_iter().collect();
    let mut app = roundhouse::ingest::ingest_app_from_tree(tree).expect("ingest");
    roundhouse::analyze::Analyzer::new(&app).analyze(&mut app);
    let wide = app.library_classes.iter().find(|class| class.name.0.as_str() == "Wide").expect("Wide");
    for method in wide.methods() {
        assert_eq!(method.body.ty, Some(Ty::Class { id: ClassId(Symbol::from("Wide")), args: vec![].into() }), "{}", method.name);
    }
}
