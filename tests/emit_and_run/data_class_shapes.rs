//! Shapes of `Data`: one in a class whose block delegates to a method it
//! writes, with what the call was given; a second one kept under the first
//! (`Loaf::Oven = Data.define(…)` beside `Loaf = Data.define(…)`); a frozen
//! literal beside one (`Crate::LABEL`); and one whose block reads `Note` where
//! its namespace has a `Note` too, which is the top level's. The script runs
//! unchanged in the generated blog on Rails 8.1 (`bin/rails runner`).

use super::emit_and_run;

const LOAF: &str = r##"Loaf = Data.define(:flour) do
  def heavy? = flour > 500
end

Loaf::Oven = Data.define(:degrees)
"##;

const CRATE: &str = r##"Crate = Data.define(:weight)

Crate::LABEL = "this side up".freeze
"##;

const GARDEN: &str = r##"class Garden
  Bed = Data.define(:plants) do
    delegate :first, :size, :include?, :each, to: :in_order

    def in_order
      plants.sort
    end
  end
end
"##;

const LAGOON: &str = r##"class Lagoon
  Water = Data.define(:degrees) do
    def warmed(by, twice: false) = degrees + (twice ? by * 2 : by)
    def cooled(by = 1) = degrees - by
    def told = yield(degrees)
  end

  Basin = Data.define(:liters) do
    delegate :warmed, :cooled, :told, to: :water

    def water = Water.new(degrees: liters * 10)
  end
end
"##;

const PAGE: &str = r##"Shelf::Page = Data.define(:words) do
  def self.open = new(words: Note.words)
  def self.shelved = new(words: Shelf::Note.words)
end
"##;

const SCRIPT: &str = r##"def check(label, ok)
  raise "#{label} differs from Ruby" unless ok
end
bed = Garden::Bed.new(plants: %w[rose iris fern])
check("delegate to a written method", [ bed.first, bed.size ] == [ "fern", 3 ])
check("arguments of a list", [ bed.first(2), bed.include?("rose") ] == [ [ "fern", "iris" ], true ])
seen = []
bed.each { |plant| seen << plant }
check("a block", seen == [ "fern", "iris", "rose" ])
basin = Lagoon::Basin.new(liters: 3)
check("arguments", [ basin.warmed(2), basin.warmed(2, twice: true), basin.cooled, basin.cooled(5) ] == [ 32, 34, 29, 25 ])
check("a block that is yielded to", basin.told { |degrees| degrees + 1 } == 31)
check("a Data under a Data", Loaf.new(flour: 600).heavy? && Loaf::Oven.new(degrees: 230).degrees == 230)
check("a frozen literal", Crate::LABEL == "this side up" && Crate::LABEL.frozen? && Crate.new(weight: 4).weight == 4)
check("the top level's Note", Shelf::Page.open.words == "a note")
check("the shelf's Note", Shelf::Page.shelved.words == "a shelved note")
puts "data classes passed"
"##;

#[test]
fn data_classes_that_delegate_and_nest_run() {
    let run = emit_and_run::empty_app()
        .write("app/models/loaf.rb", LOAF)
        .write("app/models/crate.rb", CRATE)
        .write("app/models/garden.rb", GARDEN)
        .write("app/models/lagoon.rb", LAGOON)
        .write("app/models/note.rb", "class Note\n  def self.words = \"a note\"\nend\n")
        .write("app/models/shelf.rb", "module Shelf\nend\n")
        .write("app/models/shelf/note.rb", "class Shelf::Note\n  def self.words = \"a shelved note\"\nend\n")
        .write("app/models/shelf/page.rb", PAGE)
        .run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("data classes passed"), "{}", run.stdout);
}
