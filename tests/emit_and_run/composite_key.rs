//! `self.primary_key = %i[user_id team_id]` (`lower::composite_key`): every write names both columns, and the finders
//! take and answer the list (#2642).

use super::composite_key_app::{MEMBERSHIP, SCRIPT, app};
use roundhouse::project::BuildTarget;

#[test]
fn a_join_model_keyed_on_both_columns_runs_as_in_rails() {
    app().run_ruby(SCRIPT).assert_passes();
}

/// The same calls inside the app, where the compiler lowers them.
#[test]
fn the_apps_own_code_reads_and_writes_by_the_key() {
    let probe = r#"class Roster
  def self.run
    1.upto(2) { |u| User.create!(name: "u#{u}") }
    1.upto(2) { |t| Team.create!(name: "t#{t}") }
    Membership.create!(user_id: 2, team_id: 1, role: "c")
    Membership.create!(user_id: 1, team_id: 2, role: "b")
    Membership.create!(user_id: 1, team_id: 1, role: "a")
    out = [Membership.find([1, 2]).role, Membership.find([[2, 1], [1, 1]]).map(&:role).join, Membership.first.role, Membership.last.role]
    User.find(1).memberships.find([1, 2]).update!(role: "z")
    out << Membership.order(:user_id, :team_id).pluck(:role).join
    out << Membership.find_by(user_id: 1, team_id: 2).id.inspect
    out << User.eager_load(:memberships).order(:id).map { |u| u.memberships.map(&:role).join }.join("/")
    out << Membership.first(2).map(&:role).join
    out << Membership.delete([1, 2])
    Membership.where(user_id: 1).destroy_all
    out << Membership.ids.inspect
    out.join(" ")
  end
end
"#;
    app()
        .write("app/models/roster.rb", probe)
        .run_ruby("got = Roster.run\nraise got unless got == \"b ca a c azc [1, 2] az/c az 1 [[2, 1]]\"\n")
        .assert_passes();
}

/// Rails runs the join rows' callbacks where a `dependent: :destroy` on the `through:` takes them.
#[test]
fn a_join_row_is_destroyed_by_its_key_with_its_callbacks() {
    app()
        .write("app/models/user.rb", "class User < ApplicationRecord\n  has_many :memberships\n  has_many :teams, through: :memberships, dependent: :destroy\n\n  def leave(team)\n    teams.delete(team)\n  end\nend\n")
        .write("app/models/membership.rb", &MEMBERSHIP.replace("end\n", "  after_destroy { Rails.logger; Team.where(id: team_id).update_all(name: \"left\") }\nend\n"))
        .run_ruby(
            "u = User.create!(name: \"u\")\na = Team.create!(name: \"a\")\nb = Team.create!(name: \"b\")\nMembership.create!(user: u, team: a)\nMembership.create!(user: u, team: b)\nu.leave(b)\ngot = [Membership.ids, Team.order(:id).pluck(:name)]\nraise got.inspect unless got == [[[1, 1]], [\"a\", \"left\"]]\n",
        )
        .assert_passes();
}

/// A uniqueness check leaves out the record's own row, by the key it was read with, and an owner's `delete` takes the
/// row of the record it is given.
#[test]
fn a_uniqueness_check_and_an_owners_delete_know_the_row() {
    app()
        .write("app/models/membership.rb", &MEMBERSHIP.replace("end\n", "  validates :role, uniqueness: true, allow_nil: true\nend\n"))
        .write("app/models/team.rb", "class Team < ApplicationRecord\n  has_many :memberships, dependent: :delete_all\n\n  def drop(membership)\n    memberships.delete(membership)\n  end\nend\n")
        .run_ruby(
            r#"u = User.create!(name: "u")
a = Team.create!(name: "a")
b = Team.create!(name: "b")
m = Membership.create!(user: u, team: a, role: "x")
raise "its own row" unless m.valid?
raise "another's" if Membership.new(user: u, team: b, role: "x").valid?
m.team = b
raise "its own row, before the move" unless m.save
raise Membership.ids.inspect unless Membership.ids == [[1, 2]]
Membership.create!(user: User.create!(name: "v"), team: b)
b.drop(m)
raise Membership.ids.inspect unless Membership.ids == [[2, 2]]
"#,
        )
        .assert_passes();
}

/// An owner's `delete` keeps to its own rows, counts a row given twice once, and is one statement.
#[test]
fn an_owners_delete_leaves_another_owners_row() {
    app()
        .write("app/models/team.rb", "class Team < ApplicationRecord\n  has_many :memberships, dependent: :delete_all\n\n  def drop(*rows)\n    memberships.delete(*rows)\n  end\nend\n")
        .run_ruby(
            r#"u = User.create!(name: "u")
a = Team.create!(name: "a")
b = Team.create!(name: "b")
Membership.create!(user: u, team: a)
theirs = Membership.create!(user: u, team: b)
own = Membership.find([1, 1])
a.drop(theirs)
raise Membership.ids.inspect unless Membership.ids == [[1, 1], [1, 2]]
a.drop(own, own)
raise Membership.ids.inspect unless Membership.ids == [[1, 2]]
raise "marks in a statement of its own" if Membership._key_condition_sql([1, 2]).include?("\x01")
begin
  Membership.all.limit(0).find([1, 2])
  raise "found nothing and said nothing"
rescue ActiveRecord::RecordNotFound
end
raise "an empty list" unless Membership.all.find([]) == []
"#,
        )
        .assert_passes();
}

/// An app with no such model ships none of the runtime, and its models are as they were.
#[test]
fn an_app_without_one_carries_none_of_it() {
    let (emitted, _) = super::emit_and_run::real_blog().emit(BuildTarget::Ruby);
    assert!(!emitted.join("runtime/active_record/composite_key.rb").exists());
    let entry = std::fs::read_to_string(emitted.join("runtime/active_record.rb")).unwrap();
    assert!(!entry.contains("composite_key"), "{entry}");
    let article = std::fs::read_to_string(emitted.join("app/models/article.rb")).unwrap();
    assert!(!article.contains("composite_primary_key?"), "{article}");
}

#[test]
fn a_strict_target_reports_the_model() {
    for target in [BuildTarget::Rust, BuildTarget::Go, BuildTarget::Typescript, BuildTarget::Roda] {
        let (_, errors) = app().emit(target);
        assert!(errors.iter().any(|e| e.contains("`Membership` is keyed on several columns")), "{target:?}: {errors:#?}");
    }
}

/// What the key would have to be matched on elsewhere stays an error that names it.
#[test]
fn a_shape_the_runtime_does_not_carry_is_an_error() {
    let with = |body: &str| MEMBERSHIP.replace("  belongs_to :user\n", &format!("  belongs_to :user\n{body}"));
    let cases = [
        (with("  has_many :notes\n"), "`notes` is matched on the key"),
        (with("  has_one_attached :badge\n"), "`has_one_attached` stores or names a single key"),
        (MEMBERSHIP.replace("team_id]", "squad_id]"), "has no column `squad_id`"),
        (MEMBERSHIP.replace("team_id]", "created_at]"), "`created_at` is not a plain integer, text or uuid column"),
        (MEMBERSHIP.replace("%i[user_id team_id]", "KEY"), "`primary_key=` in the body of `Membership` is not modelled"),
    ];
    for (model, want) in cases {
        let (_, errors) = app().write("app/models/membership.rb", &model).emit(BuildTarget::Ruby);
        assert!(errors.iter().any(|e| e.contains(want)), "{model}\nwant {want}: {errors:#?}");
    }
    let (_, errors) = app()
        .write("app/models/note.rb", "class Note < ApplicationRecord\n  belongs_to :membership\nend\n")
        .emit(BuildTarget::Ruby);
    assert!(errors.iter().any(|e| e.contains("`membership` of `Note` holds its key in one column")), "{errors:#?}");
    let (_, errors) = app().write("app/models/captain.rb", "class Captain < Membership\nend\n").emit(BuildTarget::Ruby);
    assert!(errors.iter().any(|e| e.contains("a model inherits from or is inherited by it")), "{errors:#?}");
}

/// Rails sends the database a bare `"id"`, which the table has not: PostgreSQL refuses it and SQLite reads it as text, so
/// each query that names it is an error, on both targets that run the model, and the key's own columns are not (#2642).
#[test]
fn a_query_that_names_id_is_an_error() {
    let probe = |call: &str| format!("class Roster\n  def self.run(user)\n    {call}\n  end\nend\n");
    let refused = [
        "Membership.order(:id).to_a",
        "Membership.where(user_id: 1).reorder(id: :desc).to_a",
        "Membership.pluck(:id)",
        "Membership.pluck(:id, :role)",
        "Membership.order(:role).pick(:id)",
        "Membership.select(:id).to_a",
        "User.find(user).memberships.order(:role, :id).to_a",
    ];
    for target in [BuildTarget::Ruby, BuildTarget::Spinel] {
        for call in refused {
            let (_, errors) = app().write("app/models/roster.rb", &probe(call)).emit(target);
            assert!(errors.iter().any(|e| e.contains("its table has no `id`")), "{target:?} {call}: {errors:#?}");
        }
        for call in ["Membership.order(:user_id, :team_id).ids", "User.order(:id).pluck(:id)", "Membership.pluck(:user_id, :role)"] {
            let (_, errors) = app().write("app/models/roster.rb", &probe(call)).emit(target);
            assert!(errors.is_empty(), "{target:?} {call}: {errors:#?}");
        }
    }
    let scoped = MEMBERSHIP.replace("end\n", "  scope :sorted, -> { order(:id) }\nend\n");
    let (_, errors) = app().write("app/models/membership.rb", &scoped).emit(BuildTarget::Ruby);
    assert!(errors.iter().any(|e| e.contains("its table has no `id`")), "{errors:#?}");
}
