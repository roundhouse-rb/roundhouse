//! A record's error lists are made when one is first read, as Rails' `errors` is
//! (`@errors ||= Errors.new(self)`). Base's constructor made both on every record, and a page
//! builds many that are never validated: Campfire's room page loads about 130, two empty Arrays
//! each. On CRuby the constructor makes none; `errors` and `error_details` make theirs on first
//! read, and every way of reading and filling them answers as before.

use super::emit_and_run;

#[test]
fn a_record_makes_its_error_lists_on_first_read() {
    emit_and_run::empty_app()
        .write(
            "db/schema.rb",
            "ActiveRecord::Schema[8.1].define(version: 1) do\n  create_table \"widgets\", force: :cascade do |t|\n    t.string \"name\"\n  end\nend\n",
        )
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n")
        .write("app/models/widget.rb", "class Widget < ApplicationRecord\n  validates :name, presence: true\nend\n")
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::API\nend\n")
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .run_ruby(
            r##"
# What the constructors allocate beyond the object: `new` against `allocate`.
Widget.new
count = ->(&blk) { before = GC.stat(:total_allocated_objects); 100.times(&blk); GC.stat(:total_allocated_objects) - before }
bare = count.() { Widget.allocate }
built = count.() { Widget.new }
per = (built - bare) / 100.0
raise "building a Widget allocates #{per} objects beyond the record, want 0 (no error list until one is read)" if per > 0.5

# The constructor sets what the shared one sets, but for the two lists.
shared = Widget.allocate
ActiveRecord::Base.instance_method(:_shared_initialize).bind_call(shared)
mine = Widget.allocate
ActiveRecord::Base.instance_method(:initialize).bind_call(mine)
want = shared.instance_variables - %i[@errors @error_details]
raise "the constructor sets #{mine.instance_variables.inspect}, the shared one #{want.inspect} and the two lists" unless mine.instance_variables == want
want.each { |iv| raise "#{iv} differs" unless mine.instance_variable_get(iv).equal?(shared.instance_variable_get(iv)) }

w = Widget.create!(name: "a")
loaded = Widget.find(w.id)
[Widget.new, loaded].each do |r|
  raise "a record made an error list before one was read" if r.instance_variable_defined?(:@errors) || r.instance_variable_defined?(:@error_details)
end
raise "new record state changed" unless Widget.new.persisted? == false && Widget.new.new_record? == true && Widget.new.destroyed? == false
raise "loaded record state changed" unless loaded.persisted? == true && loaded.new_record? == false && loaded.destroyed? == false

# Read first, then filled through the readers: what was added is kept.
first = Widget.new.errors[:name]
raise "errors[] on a record's first read answered #{first.inspect}" unless first == []
fresh = Widget.new(name: "b")
raise "errors of a fresh record: #{fresh.errors.inspect}" unless fresh.errors.empty? && fresh.errors.is_a?(Array)
raise "errors is not the same list on a second read" unless fresh.errors.equal?(fresh.errors)
raise "error_details of a fresh record: #{fresh.error_details.inspect}" unless fresh.error_details == []
raise "error_details is not the same list on a second read" unless fresh.error_details.equal?(fresh.error_details)
fresh.errors << "Name is odd"
fresh.error_details << ActiveRecord::ErrorDetail.new("name", "invalid", "is odd", "Name is odd", true, true)
raise "an added error was lost: #{fresh.errors.inspect}" unless fresh.errors == ["Name is odd"]
raise "an added detail was lost" unless fresh.error_messages_for("name") == ["is odd"]
raise "errors[] lost the detail" unless fresh.errors[:name] == ["is odd"]

# Filled by a validation: the lists `valid?` makes are the ones read afterwards.
bad = Widget.new(name: "")
raise "an invalid record is valid" if bad.valid?
raise "the validation's error is not read: #{bad.errors.inspect}" unless bad.errors.length == 1 && bad.errors[:name].length == 1
raise "the validation's detail is not read" unless bad.error_details.length == 1
raise "save! of an invalid record did not raise" unless (begin; bad.save!; false; rescue ActiveRecord::RecordInvalid; true; end)
bad.name = "ok"
raise "a corrected record is invalid: #{bad.errors.inspect}" unless bad.valid? && bad.errors.empty? && bad.error_details.empty?
raise "a loaded record reads errors: #{loaded.errors.inspect}" unless loaded.errors.empty? && loaded.error_details.empty?
puts "ok"
"##,
        )
        .assert_passes();
}
