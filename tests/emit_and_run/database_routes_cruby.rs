//! `connects_to shards:` on CRuby: the reports the native lane compares with Rails, up to the handles. A handle taken as
//! a class loads, before `Db.configure`, is the primary's here.

use super::database_routes_contract as contract;

const HELD: &str = r####"
held = ApplicationRecord.connection
ApplicationRecord.connected_to(role: :reading) do
  held.execute("INSERT INTO notes(tag) VALUES ('guarded')")
  raise "a handle wrote in a reading block"
rescue ActiveRecord::ReadOnlyError
end
ActiveRecord::Base.connected_to(shard: :right) do
  raise "the handle moved" unless held.select_value("SELECT tag FROM notes WHERE id = 1") == "left"
end
"####;

#[test]
fn shards_route_to_their_own_files_on_cruby() {
    let script = contract::SHARDS_SCRIPT.split("puts \"--\"\nRouteReport.handles").next().expect("the reports");
    let run = contract::app(contract::SHARDS, &contract::shards_report()).run_ruby(&format!("{}{script}{HELD}", contract::BOOT));
    run.assert_passes();
    let expected = [
        contract::TWO_FILES_EXPECTED,
        contract::SHARDS_EXPECTED,
        contract::ERRORS_EXPECTED,
        contract::EXITS_EXPECTED,
        contract::GUARDS_EXPECTED,
        contract::ISOLATION_EXPECTED,
    ];
    let sections: Vec<_> = run.stdout.split("--\n").collect();
    assert_eq!(sections.len(), expected.len(), "{}\n{}", run.stdout, run.stderr);
    let differing: Vec<_> = sections
        .iter()
        .zip(expected)
        .filter(|(got, want)| contract::comparable(got) != contract::comparable(want))
        .map(|(got, want)| format!("--- here\n{got}--- Rails\n{want}"))
        .collect();
    assert!(differing.is_empty(), "{}", differing.join("\n"));
}

#[test]
fn single_db_app_skips_secondary_pool_wrappers_until_secondary_pool_is_created() {
    let run = super::emit_and_run::real_blog().run_ruby(
        r#"
raise "expected single-DB app to skip SecondaryPoolQueryClassMethods" if ActiveRecord::Base.singleton_class.ancestors.include?(ActiveRecord::SecondaryPoolQueryClassMethods)
raise "expected single-DB app to skip SecondaryPoolInstanceMethods" if ActiveRecord::Base.ancestors.include?(ActiveRecord::SecondaryPoolInstanceMethods)
raise "expected single-DB app to skip SecondaryPoolRelationMethods" if ActiveRecord::Relation.ancestors.include?(ActiveRecord::SecondaryPoolRelationMethods)
raise "expected single-DB app to skip PrimaryConnectionPinMethods" if ActiveRecord::Connection.ancestors.include?(ActiveRecord::PrimaryConnectionPinMethods)
raise "expected wrappers_installed? false" if ActiveRecord._secondary_pool_wrappers_installed?

article = Article.create!(title: "hello", body: "hello world body")
raise "count mismatch" unless Article.where(id: article.id).count == 1
raise "find mismatch" unless Article.find(article.id).title == "hello"
raise "connection mismatch" unless Article.lease_connection.select_value("SELECT 1").to_i == 1
Article.transaction { article.update!(title: "updated") }
raise "update mismatch" unless Article.find(article.id).title == "updated"
ActiveRecord::Base.connection.create_table(:events) { |t| t.string :label }

pool = ActiveRecord::ConnectionAdapters::SecondaryDbPool.new(":memory:")
begin
  raise "expected wrappers_installed? true" unless ActiveRecord._secondary_pool_wrappers_installed?
  raise "expected SecondaryPoolQueryClassMethods prepended" unless ActiveRecord::Base.singleton_class.ancestors.include?(ActiveRecord::SecondaryPoolQueryClassMethods)
  raise "expected SecondaryPoolInstanceMethods prepended" unless ActiveRecord::Base.ancestors.include?(ActiveRecord::SecondaryPoolInstanceMethods)
  raise "expected SecondaryPoolRelationMethods prepended" unless ActiveRecord::Relation.ancestors.include?(ActiveRecord::SecondaryPoolRelationMethods)
  raise "expected PrimaryConnectionPinMethods prepended" unless ActiveRecord::Connection.ancestors.include?(ActiveRecord::PrimaryConnectionPinMethods)
  raise "post-install find mismatch" unless Article.find(article.id).title == "updated"
  raise "post-install count mismatch" unless Article.where(id: article.id).count == 1
  Db.register_secondary_pool(pool)
  pool.connection.create_table(:events) { |t| t.string :label }
  Db.exec("INSERT INTO events(label) VALUES ('primary_row')")
  raise "expected ambiguous table write to route to primary" unless ActiveRecord::Base.connection.select_value("SELECT label FROM events") == "primary_row"
  raise "expected secondary events table to stay empty" unless pool.connection.select_value("SELECT COUNT(*) FROM events").to_i == 0
ensure
  Db.unregister_secondary_pool(pool)
  pool.disconnect!
end
puts "lazy_wrappers_ok"
"#,
    );
    run.assert_passes();
    assert!(run.stdout.contains("lazy_wrappers_ok"), "{}", run.stdout);
}
