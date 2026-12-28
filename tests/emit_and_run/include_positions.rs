//! Where each `include` runs when a pass drops one of a class's includes.
//! Expected values are Ruby's.

use super::emit_and_run;
use emit_and_run::real_blog;

// `include Sidekiq::Job` is dropped. `Hook` once took the dropped line's
// position, and ran its `included` ahead of the `add` above it.
#[test]
fn an_include_keeps_its_position_when_an_earlier_one_is_dropped() {
    real_blog()
        .write("app/services/hook.rb", "module Hook\n  def self.included(base)\n    base.add 2\n  end\nend\n")
        .write(
            "app/services/holder.rb",
            "class Holder\n  def self.seen = @seen ||= []\n  def self.add(x) = seen << x\n  include Sidekiq::Job\n  add 1\n  include Hook\n  add 3\n  def perform(x) = x\nend\n",
        )
        .run_ruby("raise Holder.seen.inspect unless Holder.seen == [1, 2, 3]\nputs \"ALL OK\"\n")
        .assert_passes();
}
