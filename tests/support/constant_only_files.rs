//! App files that hold constants and no class or module declaration,
//! shared by the CRuby lane (`constant_only_files_run.rs`) and the Spinel
//! lane (`spinel_toolchain/constant_only_files.rs`).
//!
//! Two shapes Rails apps keep in app/models: a class alias kept for old
//! references (`RemoteThing = Thing`) and a computed value
//! (`Labels = LabelFactory.build(...)`). Rails' autoloader maps each file
//! to its constant by name, so a reader anywhere in the app finds it.

use super::emit_and_run;

pub const THING: &str = r##"class Thing
  def self.kind
    "thing"
  end

  def initialize(name = "t")
    @name = name
  end

  def name
    @name
  end
end
"##;

const NAMED: &str = r##"module Named
  class Widget
    def self.kind
      "widget"
    end
  end
end
"##;

const LABEL_FACTORY: &str = r##"class LabelFactory
  def self.build(names)
    names.map(&:upcase).freeze
  end
end
"##;

/// A class alias of an app class.
pub const REMOTE_THING: &str = "# frozen_string_literal: true\n\nRemoteThing = Thing\n";

/// A class alias of a namespaced app class.
const OLD_WIDGET: &str = "OldWidget = Named::Widget\n";

/// A value computed from another app class.
const LABELS: &str = "Labels = LabelFactory.build(%w[a b])\n";

/// Another file, reading every one of them.
const READER: &str = r##"class Reader
  def self.read
    [
      RemoteThing.kind,
      RemoteThing.new("r").name,
      OldWidget.kind,
      Labels.join(","),
      Labels.size,
      RemoteThing.name,
    ]
  end
end
"##;

pub const FILES: [(&str, &str); 7] = [
    ("app/models/thing.rb", THING),
    ("app/models/named.rb", NAMED),
    ("app/models/label_factory.rb", LABEL_FACTORY),
    ("app/models/remote_thing.rb", REMOTE_THING),
    ("app/models/old_widget.rb", OLD_WIDGET),
    ("app/models/labels.rb", LABELS),
    ("app/models/reader.rb", READER),
];

pub const SCRIPT: &str = r##"def seen(label)
  value = begin
    yield
  rescue StandardError => e
    [e.class.name, e.message]
  end
  puts "#{label}: #{value.inspect}"
end
seen("reader") { Reader.read }
seen("alias") { [RemoteThing.equal?(Thing), RemoteThing.name, OldWidget.name, Labels.frozen?] }
"##;

pub const EXPECTED: [&str; 2] = [
    "reader: [\"thing\", \"r\", \"widget\", \"A,B\", 2, \"Thing\"]",
    "alias: [true, \"Thing\", \"Named::Widget\", true]",
];

pub fn app() -> emit_and_run::Overlay {
    files(&FILES)
}

/// An app of `files` alone.
pub fn files(files: &[(&str, &str)]) -> emit_and_run::Overlay {
    let mut app = emit_and_run::empty_app()
        .write("roundhouse.yml", "test_paths:\n  - test\n")
        .write("test/test_helper.rb", "require \"active_support/test_case\"\n");
    for (path, source) in files {
        app = app.write(path, source);
    }
    app
}

/// Aliases read and called, which the Spinel tree carries: an app
/// exception's alias raised and rescued, a module's alias called, an
/// alias of an alias, and a plain value.
pub const ACCEPTED: [(&str, &str); 8] = [
    ("app/models/thing.rb", "class Thing\n  def self.kind\n    \"thing\"\n  end\nend\n"),
    ("app/models/remote_thing.rb", "RemoteThing = Thing\n"),
    ("app/models/second_thing.rb", "SecondThing = RemoteThing\n"),
    ("app/models/named.rb", "module Named\n  def self.x\n    1\n  end\nend\n"),
    ("app/models/old_named.rb", "OldNamed = Named\n"),
    ("app/models/app_error.rb", "class AppError < StandardError\nend\n"),
    ("app/models/old_error.rb", "OldError = AppError\n"),
    ("app/models/limit.rb", "Limit = 3\n"),
];

pub const ACCEPTED_SCRIPT: &str = r##"rescued = begin
  raise OldError, "old"
rescue AppError => e
  [e.class.name, e.message]
end
p [rescued, OldNamed.x, SecondThing.equal?(Thing), SecondThing.kind, Limit]
"##;

pub const ACCEPTED_EXPECTED: &str = "[[\"AppError\", \"old\"], 1, true, \"thing\", 3]";

/// Uses of a file constant the Spinel tree does not carry, each with the
/// file and line it is refused at and what the refusal says. Each runs on
/// Rails as the comment says; the Spinel tree compiled a different
/// program or none (and the CRuby tree of the first one runs).
#[allow(dead_code)] // the CRuby lane's; the Spinel lane needs no toolchain to refuse
pub const REFUSED_ON_SPINEL: [(&str, &[(&str, &str)], &str, &str); 12] = [
    // Rails: `["StandardError", ["CustomErr", "ok"]]`; Spinel raised TypeError for `raise CustomErr`.
    (
        "a subclass of a builtin exception's alias",
        &[
            ("app/models/my_err.rb", "MyErr = StandardError\n"),
            ("app/models/custom_err.rb", "class CustomErr < MyErr\nend\n"),
        ],
        "app/models/custom_err.rb:1:",
        "`CustomErr` inherits from `MyErr`, which a file of constants alone assigns",
    ),
    // The same superclass spelled through `Object::`.
    (
        "a subclass of the alias spelled Object::",
        &[
            ("app/models/my_err.rb", "MyErr = StandardError\n"),
            ("app/models/custom_err.rb", "class CustomErr < Object::MyErr\nend\n"),
        ],
        "app/models/custom_err.rb:1:",
        "`CustomErr` inherits from `MyErr`, which a file of constants alone assigns",
    ),
    // Rails: `"thing"`; Spinel's C compile fails, with or without the sidecar.
    (
        "a value choosing a class",
        &[
            ("app/models/thing.rb", "class Thing\n  def self.kind\n    \"thing\"\n  end\nend\n"),
            ("app/models/other_thing.rb", "class OtherThing\n  def self.kind\n    \"other\"\n  end\nend\n"),
            ("app/models/dynamic_cls.rb", "DynamicCls = (1 == 1 ? Thing : OtherThing)\n"),
        ],
        "app/models/dynamic_cls.rb:1:",
        "`DynamicCls = 1 == 1 ? Thing : OtherThing` computes an app class or its instance",
    ),
    // Rails: `"pong"`; the tree dropped `AliasBase::Child`.
    (
        "a class declared under an alias",
        &[
            ("app/models/real_base.rb", "class RealBase\nend\n"),
            ("app/models/alias_base.rb", "AliasBase = RealBase\n"),
            ("app/models/alias_base/child.rb", "class AliasBase::Child\n  def self.ping\n    \"pong\"\n  end\nend\n"),
        ],
        "app/models/alias_base/child.rb:1:",
        "`AliasBase::Child` is declared under `AliasBase`, which a file of constants alone assigns",
    ),
    // Rails: `"special:x"` from an STI row; the tree lost the STI subclass.
    (
        "an STI subclass of a model's alias",
        &[
            ("db/schema.rb", "ActiveRecord::Schema[8.1].define(version: 1) do\n  create_table \"widgets\", force: :cascade do |t|\n    t.string \"name\", null: false\n    t.string \"type\"\n  end\nend\n"),
            ("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n"),
            ("app/models/widget.rb", "class Widget < ApplicationRecord\nend\n"),
            ("app/models/legacy_widget.rb", "LegacyWidget = Widget\n"),
            ("app/models/special_widget.rb", "class SpecialWidget < LegacyWidget\n  def tag\n    \"special:#{name}\"\n  end\nend\n"),
        ],
        "app/models/special_widget.rb:1:",
        "`SpecialWidget` inherits from `LegacyWidget`, which a file of constants alone assigns",
    ),
    // Rails: `[true, "trk"]`; the tree dropped the concern's `included` and `class_methods`.
    (
        "a concern included through an alias",
        &[
            ("app/models/concerns/trackable.rb", "module Trackable\n  extend ActiveSupport::Concern\n  included do\n    def self.tracked?\n      true\n    end\n  end\n  class_methods do\n    def track_tag\n      \"trk\"\n    end\n  end\nend\n"),
            ("app/models/concerns/old_trackable.rb", "OldTrackable = Trackable\n"),
            ("app/models/item.rb", "class Item\n  include OldTrackable\nend\n"),
        ],
        "app/models/item.rb:2:",
        "`Item` calls `include OldTrackable`",
    ),
    // The same, into a model: Rails' `Widget.tracked?` is `true`.
    (
        "a concern included in a model through an alias",
        &[
            ("db/schema.rb", "ActiveRecord::Schema[8.1].define(version: 1) do\n  create_table \"widgets\", force: :cascade do |t|\n    t.string \"name\"\n  end\nend\n"),
            ("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n"),
            ("app/models/concerns/trackable.rb", "module Trackable\n  extend ActiveSupport::Concern\n  included do\n    def self.tracked?\n      true\n    end\n  end\nend\n"),
            ("app/models/concerns/old_trackable.rb", "OldTrackable = Trackable\n"),
            ("app/models/widget.rb", "class Widget < ApplicationRecord\n  include OldTrackable\nend\n"),
        ],
        "app/models/widget.rb:2:",
        "`Widget` calls `include OldTrackable`",
    ),
    // Rails: `"ext"`; the tree dropped `extend OldExt`.
    (
        "a module extended through an alias",
        &[
            ("app/models/ext_mod.rb", "module ExtMod\n  def tag\n    \"ext\"\n  end\nend\n"),
            ("app/models/old_ext.rb", "OldExt = ExtMod\n"),
            ("app/models/alias_host.rb", "class AliasHost\n  extend OldExt\nend\n"),
        ],
        "app/models/alias_host.rb:2:",
        "`AliasHost` calls `extend OldExt`",
    ),
    // Rails: `"prep:base"`; the tree dropped `prepend OldPrep`.
    (
        "a module prepended through an alias",
        &[
            ("app/models/prep_mod.rb", "module PrepMod
  def tag
    \"prep:\" + super
  end
end
"),
            ("app/models/old_prep.rb", "OldPrep = PrepMod
"),
            ("app/models/prep_host.rb", "class PrepHost
  prepend OldPrep

  def tag
    \"base\"
  end
end
"),
        ],
        "app/models/prep_host.rb:2:",
        "`PrepHost` calls `prepend OldPrep`",
    ),
    // Rails: `99`; the tree loads `alpha.rb` before `zeta.rb`.
    (
        "a load-time Object:: read",
        &[
            ("app/models/alpha.rb", "class Alpha\n  X = Object::Zeta\nend\n"),
            ("app/models/zeta.rb", "Zeta = 99\n"),
        ],
        "app/models/alpha.rb:2:",
        "`Alpha` reads `Object::Zeta` as it loads",
    ),
    // The same, in a class-body call the tree replays: Rails' `Alpha.registered` is `"legacy"`.
    (
        "a load-time Object:: read in a class-body call",
        &[
            ("app/models/alpha.rb", "class Alpha\n  def self.register(name)\n    @registered = name\n  end\n\n  def self.registered\n    @registered\n  end\n\n  register Object::Legacy\nend\n"),
            ("app/models/legacy.rb", "Legacy = \"legacy\"\n"),
        ],
        "app/models/alpha.rb:10:",
        "`Alpha` reads `Object::Legacy` as it loads",
    ),
    // The same, in a controller body, which boot loads before app/models: Rails' `PagesController::X` is `"z"`.
    (
        "a load-time Object:: read in a controller body",
        &[
            ("app/models/zeta.rb", "Zeta = \"z\"\n"),
            ("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n"),
            ("app/controllers/pages_controller.rb", "class PagesController < ApplicationController\n  X = Object::Zeta\n\n  def index\n    render plain: X\n  end\nend\n"),
            ("config/routes.rb", "Rails.application.routes.draw do\n  get \"pages\", to: \"pages#index\"\nend\n"),
        ],
        "app/controllers/pages_controller.rb:2:",
        "`PagesController` reads `Object::Zeta` as it loads",
    ),
];
