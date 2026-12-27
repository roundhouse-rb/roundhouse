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
