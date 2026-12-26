use super::emit_and_run;

const SCHEMA: &str = "ActiveRecord::Schema[8.1].define(version: 1) do\n  create_table \"widgets\", force: :cascade do |t|\n    t.string \"name\"\n    t.string \"type\"\n  end\nend\n";

const FILES: &[(&str, &str)] = &[
    ("db/schema.rb", SCHEMA),
    ("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n"),
    ("app/models/real_base.rb", "class RealBase\n  def self.who = \"real\"\nend\n"),
    ("app/models/alias_base.rb", "AliasBase = RealBase\n"),
    ("app/models/alias_base/child.rb", "class AliasBase::Child\n  def self.ping = \"pong\"\nend\n"),
    ("app/models/grand.rb", "class Grand < AliasBase::Child\nend\n"),
    ("app/models/real_ns.rb", "module RealNs\n  def self.word = \"ns\"\nend\n"),
    ("app/models/alias_ns.rb", "AliasNs = RealNs\n"),
    ("app/models/alias_ns/kid.rb", "module AliasNs\n  class Kid\n    def self.word = RealNs.word\n  end\nend\n"),
    ("app/models/widget.rb", "class Widget < ApplicationRecord\n  include OldMarks\nend\n"),
    ("app/models/legacy_widget.rb", "LegacyWidget = Widget\n"),
    ("app/models/older_widget.rb", "OlderWidget = LegacyWidget\n"),
    ("app/models/special_widget.rb", "class SpecialWidget < LegacyWidget\n  def tag\n    \"special:#{name}\"\n  end\nend\n"),
    ("app/models/rare_widget.rb", "class RareWidget < ::OlderWidget\n  def tag\n    \"rare:#{name}\"\n  end\nend\n"),
    ("app/models/shop.rb", "module Shop\nend\n"),
    ("app/models/shop/real_base.rb", "module Shop\n  class RealBase\n    def self.who = \"shop\"\n  end\nend\n"),
    ("app/models/shop/item.rb", "module Shop\n  class Item < AliasBase\n  end\nend\n"),
    ("app/models/named.rb", "module Named\nend\n"),
    ("app/models/named/gizmo.rb", "class Named::Gizmo\n  def self.who = \"gizmo\"\nend\n"),
    ("app/models/admin/old_thing.rb", "module Admin\n  OldThing = Named::Gizmo\nend\n"),
    ("app/models/admin/user.rb", "module Admin\n  class User < OldThing\n  end\nend\n"),
    ("app/models/boss.rb", "class Boss < Admin::OldThing\nend\n"),
    ("app/models/concerns/trackable.rb", "module Trackable\n  extend ActiveSupport::Concern\n\n  included do\n    def self.tracked?\n      true\n    end\n  end\n\n  class_methods do\n    def track_tag\n      \"trk\"\n    end\n  end\nend\n"),
    ("app/models/concerns/old_trackable.rb", "OldTrackable = Trackable\n"),
    ("app/models/item.rb", "class Item\n  include OldTrackable\nend\n"),
    ("app/models/concerns/marks.rb", "module Marks\n  extend ActiveSupport::Concern\n\n  included do\n    scope :marked, -> { where(name: \"m\") }\n  end\n\n  def mark\n    \"mk:#{name}\"\n  end\nend\n"),
    ("app/models/concerns/old_marks.rb", "OldMarks = Marks\n"),
    ("app/models/ext.rb", "module Ext\n  def tag = \"ext\"\nend\n"),
    ("app/models/old_ext.rb", "OldExt = Ext\n"),
    ("app/models/prep.rb", "module Prep\n  def label = \"prep:#{super}\"\nend\n"),
    ("app/models/old_prep.rb", "OldPrep = Prep\n"),
    ("app/models/alias_host.rb", "class AliasHost\n  extend OldExt\n  prepend OldPrep\n\n  def label = \"base\"\nend\n"),
    ("app/models/both_host.rb", "class BothHost\n  include Prep, OldExt\n\n  class << self\n    include Object::OldExt\n  end\nend\n"),
    ("app/models/base_ext.rb", "class BaseExt\n  module OldExt\n    def tag = \"inner\"\n  end\nend\n"),
    ("app/models/kid_ext.rb", "class KidExt < BaseExt\n  include OldExt\nend\n"),
    ("app/models/held.rb", "Held = Ext\n"),
    ("app/models/holder.rb", "module Holder\n  module Held\n    def tag = \"held\"\n  end\nend\n"),
    ("app/models/holder_first.rb", "class HolderFirst\n  include Holder\n  include Held\nend\n"),
    ("app/models/holder_last.rb", "class HolderLast\n  include Held\n  include Holder\nend\n"),
    ("app/models/alpha.rb", "class Alpha\n  X = Object::Zeta\n  Y = Object::Zulu\nend\n"),
    ("app/models/zeta.rb", "Zeta = 99\n"),
    ("app/models/zulu.rb", "class Zulu\n  def self.who = \"zulu\"\nend\n"),
];

const SCRIPT: &str = r##"p [AliasBase::Child.ping, RealBase::Child.ping, AliasBase::Child.name, Grand.ping, AliasNs::Kid.word, RealNs::Kid.name]
special = SpecialWidget.create!(name: "x").id
rare = RareWidget.create!(name: "y").id
p [Widget.find(special).tag, LegacyWidget.find(rare).tag, SpecialWidget.superclass.name, RareWidget.superclass.name, Widget.count, RareWidget.count]
p [Shop::Item.who, Shop::Item.superclass.name, Admin::User.who, Boss.superclass.name]
Widget.create!(name: "m")
p [Item.tracked?, Item.track_tag, Widget.marked.count, Widget.new(name: "n").mark, Widget.include?(Marks)]
p [AliasHost.tag, AliasHost.new.label, BothHost.new.tag, BothHost.tag, KidExt.new.tag]
p [Alpha::X, Alpha::Y.who]
p [HolderFirst.new.tag, HolderLast.new.tag]
"##;

const RAILS: &str = r##"["pong", "pong", "RealBase::Child", "pong", "ns", "RealNs::Kid"]
["special:x", "rare:y", "Widget", "Widget", 2, 1]
["real", "RealBase", "gizmo", "Named::Gizmo"]
[true, "trk", 1, "mk:n", true]
["ext", "prep:base", "ext", "ext", "inner"]
[99, "zulu"]
["held", "ext"]"##;

fn app() -> emit_and_run::Overlay {
    FILES.iter().fold(
        emit_and_run::empty_app()
            .write("roundhouse.yml", "test_paths:\n  - test\n")
            .write("test/test_helper.rb", "require \"active_support/test_case\"\n"),
        |app, (path, source)| app.write(path, source),
    )
}

#[test]
fn a_file_alias_is_the_class_or_module_it_holds() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert_eq!(run.stdout.trim_end(), RAILS, "{}", run.stdout);
}

#[test]
fn the_emitted_files_name_what_the_alias_holds() {
    let (emitted, errors) = app().emit(roundhouse::project::BuildTarget::Ruby);
    assert!(errors.is_empty(), "{errors:?}");
    let read = |name: &str| std::fs::read_to_string(emitted.join(format!("app/models/{name}.rb"))).unwrap_or_else(|e| panic!("{name}: {e}"));
    assert!(read("special_widget").contains("class SpecialWidget < Widget\n"), "{}", read("special_widget"));
    assert!(read("legacy_widget").contains("LegacyWidget = Widget\n"), "{}", read("legacy_widget"));
    assert!(read("alpha").contains("require_relative \"zeta\"\n"), "{}", read("alpha"));
}

/// Each mixin's name was asked of all the others, so the time grew as a power of their number.
#[test]
fn a_class_of_many_mixins_is_read_in_time() {
    let mixins: Vec<String> = (0..24).map(|n| format!("Part{n}")).collect();
    let includes: String = mixins.iter().map(|m| format!("  include {m}\n")).collect();
    let app = mixins.iter().enumerate().fold(app(), |app, (n, m)| {
        app.write(&format!("app/models/part{n}.rb"), &format!("module {m}\n  def part_{n} = {n}\nend\n"))
    });
    let run = app
        .write("app/models/many_host.rb", &format!("class ManyHost\n{includes}  include OldExt\nend\n"))
        .run_ruby("p [ManyHost.new.part_0, ManyHost.new.part_23, ManyHost.new.tag]\n");
    run.assert_passes();
    assert_eq!(run.stdout.trim_end(), "[0, 23, \"ext\"]", "{}", run.stdout);
}
