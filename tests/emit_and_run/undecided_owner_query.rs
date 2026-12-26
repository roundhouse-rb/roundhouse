//! The Ruby lane of `support/undecided_owner_query_app.rs`.

use roundhouse::project::BuildTarget;
use super::undecided_owner_query_app::{SCRIPT, app};

#[test]
fn a_query_on_an_untyped_owners_association_reads_the_owners_own_rows() {
    app().run_ruby(SCRIPT).assert_passes();
}

/// The Spinel reader answers an Array, so the emitted call must not be a query on it.
#[test]
fn an_untyped_owners_association_query_picks_the_owners_model() {
    let (emitted, errors) = app().emit(BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:#?}");
    let room = std::fs::read_to_string(emitted.join("app/models/room.rb")).expect("room.rb");
    let voted = room.split("def voted?").nth(1).and_then(|rest| rest.split("\n  end\n").next()).expect("voted?");
    for arm in ["when Player", "where(player_id: current.id)", "when Round", "where(round_id: current.id)"] {
        assert!(voted.contains(arm), "{arm} in {voted}");
    }
}

/// A subclass that defines the reader itself answers with its own.
#[test]
fn a_subclass_s_own_reader_answers_its_query() {
    let script = r#"captain = Captain.create!
player = Player.create!
Vote.create!(player_id: captain.id, weight: 3)
Vote.create!(player_id: player.id, weight: 3)
room = Room.create!(name: "r")
got = [room.total(captain), captain.votes.class.name]
raise got.inspect unless got == [40, "Ballots"]
"#;
    app()
        .write("app/models/ballots.rb", "class Ballots\n  def sum(column)\n    40\n  end\nend\n")
        .write("app/models/captain.rb", "class Captain < Player\n  def votes\n    Ballots.new\n  end\nend\n")
        .run_ruby(script)
        .assert_passes();
}
