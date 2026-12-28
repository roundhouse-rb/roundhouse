//! An Array's (or a Hash's) `as_json` maps each element of an app class
//! through the element's own `as_json`, whether its class writes it, its
//! superclass does, or a module its superclass includes does, as
//! ActiveSupport's `as_json` asks each value. A direct call of an
//! inherited `as_json` already answers it here. The
//! expected values are ActiveRecord 8.1.4's answers.

use super::emit_and_run;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/models/shape.rb", r##"class Shape
  def initialize(sides)
    @sides = sides
  end

  def as_json(options = nil)
    { "sides" => @sides }
  end
end
"##)
        .write("app/models/legacy.rb", r##"class Legacy
  def to_json(*)
    '{"old":true}'
  end
end
"##)
        .write("app/models/modern.rb", r##"class Modern < Legacy
  def as_json(*)
    { "new" => true }
  end
end
"##)
        .write("app/models/wrapper.rb", r##"class Wrapper
  def as_json(*)
    Modern.new
  end
end
"##)
        .write("app/models/box.rb", r##"class Box
  def initialize(shape)
    @shape = shape
  end

  def as_json(*)
    { holds: @shape }
  end
end
"##)
        .write("app/models/square.rb", r##"class Square < Shape
  def area
    4
  end
end
"##)
        .write("app/models/labelled.rb", r##"module Labelled
  def as_json(options = nil)
    { "label" => label }
  end
end
"##)
        .write("app/models/marker.rb", r##"class Marker
  include Labelled

  def label
    "plain"
  end
end
"##)
        .write("app/models/flag_marker.rb", r##"class FlagMarker < Marker
  def label
    "flag"
  end
end
"##)
        .write("app/models/probe.rb", r##"module Probe
  def self.check(label, ok)
    raise "#{label} differs from Rails" unless ok
  end

  def self.run
    # Rails: [{"sides"=>5}, {"sides"=>3}, {"label"=>"flag"}]
    list = [Shape.new(5), Square.new(3), FlagMarker.new].as_json
    check("array elements", list == [{ "sides" => 5 }, { "sides" => 3 }, { "label" => "flag" }])
    # Rails: {"shapes"=>[{"sides"=>4}]}
    check("hash values", { "shapes" => [Square.new(4)] }.as_json == { "shapes" => [{ "sides" => 4 }] })
    check("an object's to_json", Square.new(5).to_json == '{"sides":5}')
    check("through a module", FlagMarker.new.to_json == '{"label":"flag"}')
    check("an array's to_json", [Shape.new(5), FlagMarker.new].to_json == '[{"sides":5},{"label":"flag"}]')
    check("a hash's to_json", { shapes: [Square.new(4)], n: 1 }.to_json == '{"shapes":[{"sides":4}],"n":1}')
    check("a list's as_json asks each once", [Wrapper.new].as_json.first.class == Modern)
    check("an inherited to_json stands", Modern.new.to_json == '{"old":true}')
    check("inside a list as_json is asked", [Modern.new].to_json == '[{"new":true}]')
    check("an object answered by as_json", Wrapper.new.to_json == '{"new":true}')
    check("what as_json answers is asked again", { box: Box.new(Shape.new(6)) }.to_json == '{"box":{"holds":{"sides":6}}}')
  end
end
"##)
}

pub const SCRIPT: &str = "Probe.run\nputs \"probe passed\"\n";
