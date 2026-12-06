//! A library body that adds methods to one of the program's own classes or
//! modules through `Const.class_eval { def … }` / `Const.instance_eval { def
//! … }` (#2519), as regexp_parser defines `terminal?` on its expression
//! classes. The receiver is looked up lexically from the body the statement
//! sits in. Shared by the Ruby lane and the Spinel lane; the answers are
//! Ruby's.

use super::emit_and_run;

/// The issue's shape: an instance method through a module's `class_eval`,
/// a singleton method through a subclass's `instance_eval`, which stands
/// over the one the subclass inherits.
pub const GADGET: &str = r##"module Gadget
  module Shared
    def name_tag
      "gadget"
    end
  end

  class Base
    include Shared
    def self.terminal?
      true
    end
  end

  class Group < Base
  end

  Shared.class_eval { def terminal?; self.class.terminal? end }
  Group.instance_eval { def terminal?; false end }
end
"##;

/// The other forms: `module_eval`, `class_exec` and a `def self.` in a
/// `class_eval` block, a receiver written with a path, and a later
/// `class_eval` that redefines a method an earlier one defined, as Ruby
/// runs them in order.
pub const FORMS: &str = r##"module Gizmo
  class Part
    def label
      "part"
    end
  end

  module Sub
    class Piece < Part
    end
  end

  Part.module_eval do
    def kind
      "first"
    end

    def self.family
      "parts"
    end
  end

  Sub::Piece.class_exec do
    def label
      "piece"
    end
  end

  Part.class_eval { def kind; "second" end }
end
"##;

/// `@@` that is only text in a string touches no class variable: the
/// block lifts.
pub const MARKER: &str = r##"module Knob
  class Tag
  end

  Tag.class_eval { def marker; "@@tag" end }
end
"##;

pub const PROBE: &str = r##"class Widget
  def self.report
    [
      Gadget::Base.new.terminal?, Gadget::Group.new.terminal?, Gadget::Base.new.name_tag,
      Gizmo::Part.new.kind, Gizmo::Part.family, Gizmo::Sub::Piece.new.label, Gizmo::Part.new.label,
      Knob::Tag.new.marker,
    ]
  end
end
"##;

pub const ASSERTIONS: &str = r##"got = Widget.report
raise got.inspect unless got == [true, false, "gadget", "second", "parts", "piece", "part", "@@tag"]
puts "const class_eval passed"
"##;

/// The two library files in the app's `lib/`, autoloaded.
pub fn lib_app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .write("lib/gadget.rb", GADGET)
        .write("lib/gizmo.rb", FORMS)
        .write("lib/knob.rb", MARKER)
        .write("app/models/widget.rb", PROBE)
}

pub const GEM_DIR: &str = "vendor/bundle/ruby/3.4.0/gems/gadget-1.0.0";

/// The same files as a gem compiled from source.
pub fn gem_app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit("Gemfile.lock", "    debug (1.11.1)\n", "    debug (1.11.1)\n    gadget (1.0.0)\n")
        .edit("Gemfile.lock", "DEPENDENCIES\n", "DEPENDENCIES\n  gadget\n")
        .edit("Gemfile", "gem \"rails\", \"~> 8.1.4\"\n", "gem \"rails\", \"~> 8.1.4\"\ngem \"gadget\"\n")
        .write(".bundle/config", "---\nBUNDLE_PATH: \"vendor/bundle\"\n")
        .write(&format!("{GEM_DIR}/lib/gadget.rb"), &format!("{GADGET}\nrequire \"gadget/gizmo\"\nrequire \"gadget/knob\"\n"))
        .write(&format!("{GEM_DIR}/lib/gadget/gizmo.rb"), FORMS)
        .write(&format!("{GEM_DIR}/lib/gadget/knob.rb"), MARKER)
        .write("roundhouse.yml", "extensions:\n  - config/roundhouse\n")
        .write("config/roundhouse/gems.yml", "source_gems:\n  - {gem: \"gadget\"}\n")
        .write("app/models/widget.rb", PROBE)
}

/// Statements the pass must leave dropped, each of which an opening of the
/// receiver would answer differently from Ruby: a `class_eval` inside the
/// receiver's own opening that a later `def` there overrides; a `def` on a
/// constant whose name merely ends in `self`; a `defined?` of a constant
/// the block's scope does not see but the receiver's does. The class's own
/// methods answer, as in Ruby.
pub const REFUSED: &str = r##"module Dial
  class Face
    def x
      "early"
    end

    Face.class_eval { def x; "eval" end }

    def x
      "late"
    end
  end

  class Other_self
  end

  class Target
    def self.m
      "target"
    end
  end

  Target.class_eval { def Other_self.m; "other" end }

  class Lever
    FLAG = true

    def flagged
      "no"
    end
  end

  module Panel
    Lever.class_eval { def flagged; defined?(FLAG) ? "yes" : "no" end }
  end
end
"##;

pub const REFUSED_PROBE: &str = r##"class Gauge
  def self.report
    [Dial::Face.new.x, Dial::Target.m, Dial::Lever.new.flagged]
  end
end
"##;

pub const REFUSED_ASSERTIONS: &str = r##"got = Gauge.report
raise got.inspect unless got == ["late", "target", "no"]
puts "const class_eval refusals passed"
"##;

/// What `check` reports for each statement left dropped.
pub const DROPPED: &str = "nested def";

pub fn refused_app() -> emit_and_run::Overlay {
    emit_and_run::real_blog().write("lib/dial.rb", REFUSED).write("app/models/gauge.rb", REFUSED_PROBE)
}
