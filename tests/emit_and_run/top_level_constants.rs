//! A constant a file writes outside its classes is `Object`'s, whichever class carries it to the emit.
use super::emit_and_run::real_blog;

fn passes(files: &[(&str, &str)], script: &str) {
    files.iter().fold(real_blog(), |app, (path, source)| app.write(path, source)).run_ruby(script).assert_passes();
}

const OUTER: &str = "class Outer\n  LIMIT = 1\n\n  def run\n    LIMIT\n  end\nend\n";

#[test]
fn the_files_constant_leaves_the_classs_own_alone() {
    passes(&[("app/services/outer.rb", &format!("{OUTER}LIMIT = 2\n"))], "raise [Outer.new.run, ::LIMIT].inspect unless [Outer.new.run, ::LIMIT] == [1, 2]\n");
    passes(&[("app/services/outer.rb", &format!("LIMIT = 2\n{OUTER}"))], "raise [Outer.new.run, ::LIMIT].inspect unless [Outer.new.run, ::LIMIT] == [1, 2]\n");
}

// `Shop::Order` written compactly is not nested in `Shop` in Ruby, and is in the emit.
#[test]
fn a_read_the_emits_nesting_would_hide_is_from_the_top_level() {
    passes(
        &[
            ("app/services/shop.rb", "class Shop\n  LIMIT = 1\n\n  def run\n    LIMIT\n  end\nend\n"),
            ("app/services/shop/order.rb", "LIMIT = 2\nclass Shop::Order\n  CAP = LIMIT + 10\n\n  def run(least = LIMIT)\n    [least, LIMIT, CAP]\n  end\nend\n"),
        ],
        "raise [Shop.new.run, Shop::Order.new.run].inspect unless [Shop.new.run, Shop::Order.new.run] == [1, [2, 2, 12]]\n",
    );
}

#[test]
fn a_subclass_reads_the_classs_own() {
    passes(
        &[("app/services/outer.rb", &format!("{OUTER}LIMIT = 2\n")), ("app/services/inner.rb", "class Inner < Outer\n  def cap\n    Outer::LIMIT + LIMIT\n  end\nend\n")],
        "raise Inner.new.cap.inspect unless Inner.new.cap == 2\n",
    );
}

#[test]
fn another_file_reads_the_files_constant() {
    passes(
        &[
            ("app/services/outer.rb", &format!("{OUTER}LIMIT = 2\nWAIT = 2.minutes\n")),
            ("app/services/reader.rb", "class Reader\n  def self.go\n    [LIMIT, ::LIMIT, Outer::LIMIT, WAIT.to_i]\n  end\nend\n"),
        ],
        "raise Reader.go.inspect unless Reader.go == [2, 2, 1, 120]\n",
    );
}

#[test]
fn the_files_constants_read_the_class_and_each_other() {
    passes(
        &[("app/services/outer.rb", "class Outer\n  LIMIT = 1\n\n  def self.up\n    LIMIT + 1\n  end\nend\nLIMIT = Outer.up * 10\nTOP = LIMIT + Outer::LIMIT\n")],
        "raise [Outer.up, ::LIMIT, ::TOP].inspect unless [Outer.up, ::LIMIT, ::TOP] == [2, 20, 21]\n",
    );
}

// The block runs in the includer, and its bare names are still the Concern's file's.
#[test]
fn a_concerns_block_reads_the_files_constant() {
    passes(
        &[
            ("app/models/concerns/carry.rb", "LIMIT = 2\nmodule Carry\n  extend ActiveSupport::Concern\n\n  included do\n    @cap = LIMIT\n  end\n\n  def lim\n    LIMIT\n  end\nend\n"),
            ("app/services/holder.rb", "class Holder\n  include Carry\n\n  def self.cap\n    @cap\n  end\nend\n"),
        ],
        "raise [Holder.cap, Holder.new.lim].inspect unless [Holder.cap, Holder.new.lim] == [2, 2]\n",
    );
}

#[test]
fn a_data_class_keeps_its_own_beside_its_blocks() {
    passes(
        &[("app/services/pt.rb", "Pt = Data.define(:x) do\n  LIMIT = 5\n\n  def lim\n    LIMIT\n  end\nend\nPt::LIMIT = 3\n")],
        "raise [Pt.new(x: 1).lim, Pt::LIMIT, ::LIMIT].inspect unless [Pt.new(x: 1).lim, Pt::LIMIT, ::LIMIT] == [5, 3, 5]\n",
    );
}

// Copied into a class with a constant of the same name, a Concern's method still reads its own file's.
#[test]
fn a_method_copied_from_a_concern_reads_the_concerns_file() {
    passes(
        &[
            ("app/models/concerns/carry.rb", "LIMIT = 2\nmodule Carry\n  extend ActiveSupport::Concern\n\n  class_methods do\n    def cap(least = LIMIT)\n      [least, LIMIT]\n    end\n  end\n\n  included do\n    alias_method :other, :base\n  end\n\n  def base\n    LIMIT\n  end\nend\n"),
            ("app/services/holder.rb", "class Holder\n  LIMIT = 1\n  include Carry\nend\n"),
        ],
        "raise [Holder.cap, Holder.new.other].inspect unless [Holder.cap, Holder.new.other] == [[2, 2], 2]\n",
    );
}

// `LIMIT` waits for the method it calls, so `TOP` does too; the class's own `LIMIT` does not.
#[test]
fn a_constant_reading_one_that_waits_for_the_methods_waits_too() {
    passes(
        &[
            ("app/services/shop.rb", "class Shop\n  LIMIT = 1\nend\n"),
            ("app/services/shop/order.rb", "class Shop::Order\n  LIMIT = 5\n  TWICE = LIMIT * 2\n\n  def self.up\n    TWICE\n  end\nend\nLIMIT = Shop::Order.up\nTOP = LIMIT\n"),
        ],
        "raise [Shop::Order.up, ::TOP].inspect unless [Shop::Order.up, ::TOP] == [10, 10]\n",
    );
}

// `Outer::Inner` is written in `Outer`'s file, so that is the one to require.
#[test]
fn a_nested_classs_file_constant_is_required_from_its_owners_file() {
    passes(
        &[
            ("app/services/outer.rb", "class Outer\nend\n"),
            ("app/services/outer/inner.rb", "CAP = 3\nclass Outer::Inner\n  def cap\n    CAP\n  end\nend\n"),
            ("app/services/reader.rb", "class Reader\n  MAX = CAP + 1\nend\n"),
        ],
        "raise Reader::MAX.inspect unless Reader::MAX == 4\n",
    );
}

// The alias stands outside `Host`, so it is not `Host::Target`'s.
#[test]
fn a_files_alias_names_a_top_level_module() {
    passes(
        &[
            ("app/services/target.rb", "module Target\n  def who\n    \"top\"\n  end\nend\n"),
            ("app/services/host.rb", "class Host\n  module Target\n    def who\n      \"host\"\n    end\n  end\nend\nAlias = Target\n"),
            ("app/services/holder.rb", "class Holder\n  include Alias\nend\n"),
        ],
        "raise Holder.new.who unless Holder.new.who == \"top\"\n",
    );
}

// `Alias` is `Holder`'s own module and `::Alias` the file's, and both arrive as `Alias`: refused, not guessed.
#[test]
fn a_files_alias_does_not_stand_in_for_the_classs_own_module() {
    const TARGET: &str = "module Target\n  def who\n    \"top\"\n  end\nend\nAlias = Target\n";
    let holder = |own: &str, include: &str| format!("class Holder\n  module {own}\n    def who\n      \"own\"\n    end\n  end\n  include Comparable\n  include {include}\nend\n");
    for include in ["Alias, Alias", "::Alias"] {
        let (_, errors) = real_blog()
            .write("app/services/target.rb", TARGET)
            .write("app/services/holder.rb", &holder("Alias", include))
            .emit(roundhouse::project::BuildTarget::Ruby);
        assert!(format!("{errors:?}").contains("Holder includes unresolved Alias"), "{include}: {errors:?}");
    }
    passes(
        &[("app/services/target.rb", TARGET), ("app/services/holder.rb", &holder("Target", "::Target"))],
        "raise Holder.new.who unless Holder.new.who == \"top\"\n",
    );
}

// Ruby raises `TypeError` for what `Alias` holds last.
#[test]
fn an_alias_written_again_as_a_value_names_no_module() {
    let (_, errors) = real_blog()
        .write("app/services/target.rb", "module Target\n  def who\n    \"top\"\n  end\nend\nAlias = Target\nAlias = 2\n")
        .write("app/services/holder.rb", "class Holder\n  include Alias\nend\n")
        .emit(roundhouse::project::BuildTarget::Ruby);
    assert!(format!("{errors:?}").contains("Holder includes unresolved Alias"), "{errors:?}");
}

#[test]
fn a_dry_types_module_keeps_a_plain_constant_read_from_the_file() {
    passes(
        &[("app/services/types.rb", "LABEL = \"hello\"\nmodule Types\n  include Dry.Types()\n  TITLE = LABEL\nend\n")],
        "raise Types::TITLE.inspect unless Types::TITLE == \"hello\"\n",
    );
}

#[test]
fn a_files_dry_schema_is_lowered() {
    passes(
        &[("app/services/check.rb", "class Check\n  def self.ok(input)\n    CHECKED.call(input).success?\n  end\nend\nCHECKED = Dry::Schema.Params do\n  required(:name).filled(:string)\nend\n")],
        "raise \"schema\" unless Check.ok({ \"name\" => \"a\" }) && !Check.ok({ \"name\" => \"\" })\n",
    );
}

// Compiled, a `::LIMIT` written in a class's body and another file's read of it answer the same.
#[test]
#[ignore = "requires the Spinel toolchain"]
fn the_files_constant_is_the_top_levels_on_spinel() {
    [
        ("app/services/outer.rb", format!("{OUTER}LIMIT = 2\n")),
        ("app/services/reader.rb", "class Reader\n  def self.go\n    LIMIT + Outer::LIMIT * 10\n  end\nend\n".to_string()),
    ]
    .iter()
    .fold(real_blog(), |app, (path, source)| app.write(path, source))
    .run_spinel_slim(&[], "raise \"own #{Outer.new.run}\" unless Outer.new.run == 1\nraise \"read #{Reader.go}\" unless Reader.go == 12\n")
    .assert_passes();
}
