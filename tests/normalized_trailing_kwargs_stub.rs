//! CRuby preserves bare trailing keyword arguments (`f(a: 1, b: 2)`) even when
//! `normalize_trailing_kwargs` flipped `kwargs: false` for strict-typed targets
//! because the callee's RBS signature declares a positional Hash parameter
//! (e.g. `ActiveRecord::Base.find_by`). On Ruby 3+, passing bare `k: v` satisfies
//! both positional-Hash methods and `->(*args, **options)` stubs in tests, while
//! wrapping in `{ ... }` breaks `**options` stubs.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

#[test]
fn cruby_preserves_bare_trailing_kwargs_for_stubs_and_positional_find_by() {
    emit_and_run::empty_app()
        .write(
            "db/schema.rb",
            "ActiveRecord::Schema[8.1].define(version: 1) do\n  create_table \"widgets\", force: :cascade do |t|\n    t.string \"name\"\n    t.string \"kind\"\n  end\nend\n",
        )
        .write(
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n",
        )
        .write(
            "app/models/widget.rb",
            r#"class Widget < ApplicationRecord
  def self.lookup(name, kind)
    find_by(name: name, kind: kind)
  end
end
"#,
        )
        .write(
            "config/application.rb",
            "require_relative \"boot\"\nrequire \"rails/all\"\n\nmodule Shop\n  class Application < Rails::Application\n    config.load_defaults 8.1\n    config.api_only = true\n  end\nend\n",
        )
        .write(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::API\nend\n",
        )
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .run_ruby(
            r#"
created = Widget.create!(name: "alpha", kind: "bolt")
found = Widget.lookup("alpha", "bolt")
raise "expected created widget, got #{found.inspect}" unless found&.id == created.id

captured = nil
orig = Widget.method(:find_by)
Widget.define_singleton_method(:find_by) do |*args, **options|
  captured = [args, options]
  created
end
begin
  res = Widget.lookup("alpha", "bolt")
  raise "expected stubbed result" unless res == created
ensure
  Widget.singleton_class.remove_method(:find_by)
end

raise "expected empty positional args and keyword options, got #{captured.inspect}" unless captured == [[], { name: "alpha", kind: "bolt" }]
raise "expected real find_by restored" unless Widget.lookup("alpha", "bolt")&.id == created.id
puts "ALL OK"
"#,
        )
        .assert_passes();
}
