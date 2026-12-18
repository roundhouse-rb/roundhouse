//! The app behind the loaded-framework branch contract: a class body
//! `if Object.const_defined?(:ActiveModel) … else … end` whose taken branch
//! holds more than `def`s (active_hash's `ActiveHash::Base`). Bundler loads
//! the frameworks `config/application.rb` requires before any gem or app
//! file, so Ruby takes the first branch; plain Ruby with ActiveModel passes
//! the probe. Shared by the Ruby lane (emit_and_run) and the Spinel lane
//! (spinel_toolchain).

use super::emit_and_run;

#[allow(dead_code)]
pub const SCRIPT: &str = r#"got = [ShelfItem.new(1).label, ShelfItem.new(1) < ShelfItem.new(2), [ShelfItem.new(3), ShelfItem.new(1)].min.rank, ShelfItem.describe]
raise got.inspect unless got == ["model", true, 1, "described"]
puts "probe passed"
"#;

#[allow(dead_code)]
pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog().write("app/models/shelf_item.rb", r#"module Describing
  def describe
    "described"
  end
end

class ShelfItem
  if Object.const_defined?(:ActiveModel)
    extend Describing
    include Comparable

    def label
      "model"
    end
  else
    def label
      "plain"
    end
  end

  attr_reader :rank

  def initialize(rank)
    @rank = rank
  end

  def <=>(other)
    rank <=> other.rank
  end
end
"#)
}
