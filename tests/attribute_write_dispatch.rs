use std::collections::HashMap;
use std::path::PathBuf;

use roundhouse::analyze::{Analyzer, diagnose};
use roundhouse::diagnostic::{DiagnosticKind, Severity};
use roundhouse::ingest::ingest_app_from_tree;

const SCHEMA: &str = "ActiveRecord::Schema.define do
  create_table :widgets do |t|
    t.string :name
    t.string :type
    t.integer :maker_id
    t.string :password_digest
  end
  create_table :makers do |t|
    t.string :name
  end
end
";

const RECORD: &str = "class ApplicationRecord < ActiveRecord::Base
  self.abstract_class = true
end
";

fn analyzed(files: &[(&str, &str)]) -> roundhouse::App {
    let mut tree: HashMap<PathBuf, Vec<u8>> =
        [("db/schema.rb", SCHEMA), ("app/models/application_record.rb", RECORD), ("app/models/maker.rb", "class Maker < ApplicationRecord\nend\n")]
            .iter()
            .chain(files)
            .map(|(p, c)| (PathBuf::from(p), c.as_bytes().to_vec()))
            .collect();
    tree.retain(|_, text| !text.is_empty());
    let mut app = ingest_app_from_tree(tree).expect("ingest");
    Analyzer::new(&app).analyze(&mut app);
    app
}

fn missing(files: &[(&str, &str)]) -> Vec<String> {
    let app = analyzed(files);
    let mut found: Vec<(u32, String)> = diagnose(&app)
        .into_iter()
        .filter(|d| d.severity == Severity::Error)
        .filter_map(|d| match &d.kind {
            DiagnosticKind::SendDispatchFailed { method, .. } if method.as_str().ends_with('=') => {
                let source = &app.sources[d.span.file.0 as usize - 1];
                Some((source.line_col(d.span.start).0, method.as_str().to_string()))
            }
            _ => None,
        })
        .collect();
    found.sort();
    found.into_iter().map(|(line, method)| format!("{line}:{method}")).collect()
}

fn missing_in(service: &str) -> Vec<String> {
    missing(&[("app/services/counter.rb", service)])
}

#[test]
fn a_writer_the_class_lacks_is_reported_in_every_form_of_assignment() {
    let source = "class Counter
  attr_reader :total
  attr_accessor :label

  def run
    self.total = 1
    self.total += 1
    self.total ||= 2
    self.label = \"x\"
    self.label += \"y\"
    other = Counter.new
    other.total = 3
    other.total, other.label = 4, \"z\"
    [1].each { |n| other.total = n }
  end
end
";
    assert_eq!(missing_in(source), ["6:total=", "7:total=", "8:total=", "12:total=", "13:total=", "14:total="]);
}

#[test]
fn a_record_writes_what_its_table_and_its_macros_declare_and_nothing_else() {
    let model = "class Widget < ApplicationRecord
  belongs_to :maker
  has_secure_password
  attr_accessor :fresh, :reopened
  alias_attribute :title, :name
  attribute :score, :integer
  validates :name, confirmation: true
  before_save { self.name = name.to_s.strip }

  def fill(maker)
    self.name = \"a\"
    self.title = \"b\"
    self.maker = maker
    self.maker_id = 1
    self.password = \"c\"
    self.password_confirmation = \"c\"
    self.name_confirmation = \"a\"
    self.fresh = true
    self.score = 2
    self.id = 3
    self.attributes = { name: \"d\" }
    self.nmae = \"e\"
  end
end
";
    let service = "class Counter\n  def run\n    Widget.find(1).nmae = \"x\"\n    Widget.table_name = \"widgets\"\n    ActiveRecord::Base.logger = nil\n  end\nend\n";
    assert_eq!(missing(&[("app/models/widget.rb", model)]), ["22:nmae="]);
    assert_eq!(missing(&[("app/models/widget.rb", "class Widget < ApplicationRecord\nend\n"), ("app/services/counter.rb", service)]), ["3:nmae="]);
}

#[test]
fn a_class_whose_writers_the_program_does_not_show_whole_is_left_alone() {
    let run = "  def run\n    self.total = 1\n    Counter.new.total = 2\n  end\n";
    assert_eq!(missing_in(&format!("class Counter\n{run}end\n")).len(), 2);
    for (body, outside) in [
        ("  include Totals\n", "module Totals\n  def self.included(base) = base.attr_accessor(:total)\nend\n"),
        ("  include Comparable\n", ""),
        ("  extend Forwardable\n  def_delegators :@inner, :total=\n", ""),
        ("  %w[total].each { |n| define_method(\"#{n}=\") { |v| v } }\n", ""),
        ("  class_eval \"attr_accessor :total\"\n", ""),
        ("  has_money :total\n", ""),
        ("  attr_accessor(*FIELDS)\n", ""),
        ("  private attr_accessor :total\n", ""),
        ("  attr_accessor :total if RUBY_VERSION > \"1\"\n", ""),
        ("  delegate :total=, to: :inner\n  def inner = nil\n", ""),
        ("  def method_missing(name, *args) = args.first\n  def respond_to_missing?(*) = true\n", ""),
        ("  def initialize = singleton_class.attr_accessor(:total)\n", ""),
        ("", "Counter.class_eval do\n  attr_accessor :total\nend\n"),
        ("", "Counter.include(Module.new)\n"),
        ("", "module Totals\n  def add(counter) = counter.define_singleton_method(:total=) { |v| v }\nend\n"),
        ("", "class SubCounter < Counter\n  attr_accessor :total\nend\n"),
        ("", "class SubCounter < Counter\n  has_money :total\nend\n"),
    ] {
        let class = format!("class Counter\n{body}{run}end\n");
        let found = missing(&[("app/services/counter.rb", &class), ("config/initializers/totals.rb", outside), ("app/services/sub_counter.rb", outside)]);
        assert_eq!(found, Vec::<String>::new(), "{body}{outside}");
    }
    for parent in ["Struct.new(:total)", "Vendor::Base", "OpenStruct"] {
        assert_eq!(missing_in(&format!("class Counter < {parent}\n{run}end\n")), Vec::<String>::new(), "{parent}");
    }
}

#[test]
fn a_write_whose_receiver_is_not_known_is_left_alone() {
    let source = "class Counter
  def self.build(&block)
    new.instance_eval(&block)
  end

  def run(other)
    other.total = 1
    Counter.build { self.total = 2 }
    counter = Counter.new
    counter.total = 3 if counter.respond_to?(:total=)
  end
end
";
    assert_eq!(missing_in(source), Vec::<String>::new());
}

#[test]
fn a_record_may_hold_what_the_schema_file_or_a_select_names() {
    let schema = SCHEMA.replace("    t.string :type\n", "    t.string :type\n    # t.halfvec :embedding\n");
    let model = "class Widget < ApplicationRecord\n  def fill\n    self.embedding = [1]\n    self.hits = 2\n    self.hitz = 3\n  end\n  def self.hot = select(\"count(*) AS hits\")\nend\n";
    assert_eq!(missing(&[("db/schema.rb", &schema), ("app/models/widget.rb", model)]), ["5:hitz="]);
}

#[test]
fn a_write_in_a_view_and_through_a_safe_call_are_checked() {
    let counter = "class Counter\n  attr_reader :total\n  def self.make = new.tap { |c| c.total = 1 }\n  def add(other) = other&.total = 2\n  def run = add(Counter.new)\nend\n";
    assert_eq!(missing_in(counter), ["3:total=", "4:total="]);
    let view = "<% Counter.new.total = 1 %>\n";
    let files = [("app/services/counter.rb", "class Counter\n  attr_reader :total\nend\n"), ("app/views/widgets/show.html.erb", view)];
    assert_eq!(missing(&files), ["1:total="]);
}

#[test]
fn a_gem_macro_and_a_class_of_the_same_last_name_are_no_misses() {
    let files = [
        ("app/models/widget.rb", "class Widget < ApplicationRecord\n  mount_uploader :image, ImageUploader\n  def fill(url)\n    self.remote_image_url = \"u\"\n    self.anything = 1\n  end\nend\n"),
        ("app/models/post.rb", "class Post < ApplicationRecord\n  self.table_name = \"makers\"\nend\n"),
        ("app/services/counter.rb", "require \"net/http\"\nclass Counter\n  def run(uri)\n    request = Net::HTTP::Post.new(uri)\n    request.body = \"x\"\n    request.body_stream = nil\n  end\nend\n"),
    ];
    assert_eq!(missing(&files), Vec::<String>::new());
}

#[test]
fn a_controllers_and_a_helpers_framework_writers_are_no_misses() {
    let files = [(
        "app/controllers/widgets_controller.rb",
        "class WidgetsController < ActionController::Base\n  def show\n    self.status = 404\n    self.response_body = \"x\"\n    self.formats = [:html]\n    Rails.cache = nil\n  end\nend\n",
    ), ("app/helpers/widgets_helper.rb", "module WidgetsHelper\n  def as_html\n    self.formats = [:html]\n  end\nend\n")];
    assert_eq!(missing(&files), Vec::<String>::new());
}

#[test]
fn code_the_compiler_generates_is_not_checked() {
    let files = [("app/models/maker.rb", "class Maker < ApplicationRecord\n  has_many :parts, class_name: \"Widget\", foreign_key: :factory_id\nend\n"), ("app/models/widget.rb", "class Widget < ApplicationRecord\nend\n")];
    assert_eq!(missing(&files), Vec::<String>::new());
}

#[test]
fn a_writer_an_object_is_given_from_outside_its_class_is_no_miss() {
    let totals = "module Totals\n  attr_accessor :total\nend\n";
    let extended = "class Counter\n  attr_reader :total\nend\nclass Adder\n  def run\n    c = Counter.new\n    c.extend(Totals)\n    c.total = 1\n    c.totl = 1\n  end\nend\n";
    assert_eq!(missing(&[("app/services/totals.rb", totals), ("app/services/counter.rb", extended)]), ["9:totl="]);
    let object = "class Object\n  attr_accessor :total\nend\nclass Counter < Object\n  attr_reader :total\n  def self.make\n    Counter.new.total = 1\n  end\nend\n";
    assert_eq!(missing_in(object), Vec::<String>::new());
}

#[test]
fn a_record_bases_writer_is_a_records_alone_and_a_sent_macro_may_name_any() {
    let base = "class ActiveRecord::Base\n  attr_accessor :total\nend\n";
    let counter = "class Counter\n  attr_reader :total\n  def self.make\n    Counter.new.total = 1\n  end\nend\n";
    assert_eq!(missing(&[("lib/base.rb", base), ("app/services/counter.rb", counter)]), ["4:total="]);
    let sent = "class Counter\n  attr_reader :total\n  def initialize\n    self.class.public_send(:attr_accessor, :total)\n    self.total = 1\n  end\nend\n";
    assert_eq!(missing_in(sent), Vec::<String>::new());
}
