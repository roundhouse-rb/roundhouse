//! The calls a Concern's `included do` makes run at the `include`, among the
//! class's own. Every expected value is Ruby's with ActiveSupport 8.1.

use super::emit_and_run;
use emit_and_run::{Overlay, real_blog};

/// `Holder` with `body`, and `Carry`, a Concern whose `included do` is `block`.
fn holder(block: &str, body: &str) -> Overlay {
    real_blog()
        .write("app/services/alpha.rb", "class Alpha\n  def title = 'alpha'\nend\n")
        .write("app/services/beta.rb", "class Beta\n  def title = 'beta'\nend\n")
        .write("app/services/log.rb", "module Log\n  def seen = @seen ||= []\n  def add(x) = seen << x\nend\n")
        .write(
            "app/models/concerns/carry.rb",
            &format!("module Carry\n  extend ActiveSupport::Concern\n\n  included do\n    {block}\n  end\nend\n"),
        )
        .write(
            "app/services/holder.rb",
            &format!("class Holder\n  def first = Alpha.new\n  def second = Beta.new\n{body}end\n"),
        )
}

#[test]
fn the_classes_delegate_after_the_include_wins() {
    holder("delegate :title, to: :first", "  include Carry\n  delegate :title, to: :second\n")
        .run_ruby("raise Holder.new.title.inspect unless Holder.new.title == \"beta\"\nputs \"ALL OK\"\n")
        .assert_passes();
}

#[test]
fn a_concerns_call_runs_between_the_classes_own() {
    holder("add 2", "  extend Log\n  add 1\n  include Carry\n  add 3\n")
        .run_ruby("raise Holder.seen.inspect unless Holder.seen == [1, 2, 3]\nputs \"ALL OK\"\n")
        .assert_passes();
}

#[test]
fn an_alias_copies_the_concerns_delegator_in_force_at_its_line() {
    holder(
        "delegate :title, to: :first",
        "  include Carry\n  alias_method :name, :title\n  delegate :title, to: :second\n",
    )
    .run_ruby("got = [Holder.new.name, Holder.new.title]\nraise got.inspect unless got == [\"alpha\", \"beta\"]\nputs \"ALL OK\"\n")
    .assert_passes();
}

// Every call a `class_eval` loop's strings make is placed at the loop.
#[test]
fn a_macro_in_a_loop_leaves_the_calls_written_with_it() {
    real_blog()
        .write(
            "app/services/base.rb",
            "class Base\n  def self.seen = @seen ||= []\n  def self.note = seen << 'note'\n  def self.make(n)\n    define_method(n) { n }\n  end\nend\n",
        )
        .write("app/services/shop.rb", "class Shop < Base\n  %w[a b].each { |n| class_eval \"note; make :#{n}\" }\nend\n")
        .run_ruby("got = [Shop.seen, Shop.new.a, Shop.new.b]\nraise got.inspect unless got == [[\"note\", \"note\"], :a, :b]\nputs \"ALL OK\"\n")
        .assert_passes();
}

#[test]
fn a_repeated_extend_keeps_the_first_ones_place() {
    real_blog()
        .write(
            "app/services/marks.rb",
            "module A\n  def tag = 'a'\nend\nmodule B\n  def tag = 'b'\nend\nmodule Hook\n  def self.included(base)\n    base.instance_eval do\n      extend self\n    end\n  end\nend\nmodule Both\n  def self.included(base)\n    base.instance_eval do\n      extend A\n      extend B\n    end\n  end\nend\n",
        )
        .write("app/services/user.rb", "module User_\n  include Both\nend\n")
        .write(
            "app/models/concerns/carry.rb",
            "module Carry\n  extend ActiveSupport::Concern\n\n  included do\n    extend A\n  end\nend\n",
        )
        .write("app/services/parser.rb", "module Parser\n  include Hook\n  extend B\n  include Carry\n  extend B\nend\n")
        .run_ruby("raise Parser.tag.inspect unless Parser.tag == \"a\"\nputs \"ALL OK\"\n")
        .assert_passes();
}

#[test]
fn a_macro_comes_from_the_module_a_repeated_extend_leaves_nearest() {
    real_blog()
        .write(
            "app/services/marks.rb",
            "module A\n  def make(n) = define_method(n) { 'a' }\nend\nmodule B\n  def make(n) = define_method(n) { 'b' }\nend\n",
        )
        .write(
            "app/models/concerns/carry.rb",
            "module Carry\n  extend ActiveSupport::Concern\n\n  included do\n    extend A\n  end\nend\n",
        )
        .write("app/services/shop.rb", "class Shop\n  extend B\n  include Carry\n  extend B\n  make :tag\nend\n")
        .run_ruby("raise Shop.new.tag.inspect unless Shop.new.tag == \"a\"\nputs \"ALL OK\"\n")
        .assert_passes();
}
