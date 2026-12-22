//! A `default_scope` that builds on the relation it is given: an SQL
//! condition, `where.not`, an order, a chain, a call of the model's own
//! scope, under a guard or not, and several of them on one model. Rails
//! folds them over each relation as it is built. They were a reported gap,
//! so a model that hides rows this way could not be compiled at all.
//!
//! Answers are Rails 8.1.4.1's for the same models and rows
//! (`SCRIPT` run under `rails runner`).

use super::emit_and_run;

const SCHEMA: &str = r##"ActiveRecord::Schema[8.1].define(version: 1) do
  create_table "albums", force: :cascade do |t|
    t.string "name"
    t.integer "year"
  end
  create_table "songs", force: :cascade do |t|
    t.string "name"
    t.string "language", default: "en"
    t.integer "seconds"
    t.integer "album_id"
    t.datetime "aired_at"
  end
  create_table "plays", force: :cascade do |t|
    t.integer "song_id"
    t.integer "album_id"
    t.string "listener"
  end
end
"##;

const CURRENT: &str = r##"class Current < ActiveSupport::CurrentAttributes
  attribute :listener #: String
  attribute :favorite #: Integer
end
"##;

/// An SQL condition with a bind, and an order.
const ALBUM: &str = r##"class Album < ApplicationRecord
  has_many :songs
  default_scope { where("albums.year > ?", 1990).order(:year) }

  def self.song_names_of_each = all.includes(:songs).map { |album| album.songs.map(&:name) }
end
"##;

/// A scope of its own, chained on, and two chains it is not in.
const SONG: &str = r##"class Song < ApplicationRecord
  belongs_to :album, optional: true
  scope :audible, -> { where.not(seconds: 0) }
  default_scope { audible.where(language: "en") }

  def self.in_french = unscoped.where(language: "fr")
  def self.in_any_language = unscope(where: :language)
end
"##;

/// Two declarations, one of them under a guard.
const PLAY: &str = r##"class Play < ApplicationRecord
  belongs_to :song, optional: true
  default_scope { where("plays.song_id IS NOT NULL") }
  default_scope { where(listener: Current.listener) if Current.listener }
end
"##;

/// A table for the pair below (a model with a scope and an STI child of
/// it), written over the line that opens `plays`, which it ends with.
const PARTS: &str = r##"  create_table "parts", force: :cascade do |t|
    t.string "name"
    t.string "kind"
    t.string "type"
  end
  create_table "plays""##;

const PART: &str = r##"class Part < ApplicationRecord
  default_scope { where(name: "visible").order(:id) }
end
"##;

const PART_ROWS: &str = r##"Part.unscoped.create!(name: "visible", kind: "spare", type: "Spare")
Part.unscoped.create!(name: "hidden", kind: "spare", type: "Spare")
Part.unscoped.create!(name: "visible", kind: "other", type: "Spare")
Part.unscoped.create!(name: "visible", kind: "spare", type: nil)
"##;

fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write("db/schema.rb", SCHEMA)
        .write("app/models/current.rb", CURRENT)
        .write("app/models/album.rb", ALBUM)
        .write("app/models/song.rb", SONG)
        .write("app/models/play.rb", PLAY)
}

const ROWS: &str = r##"old = Album.create!(name: "old", year: 1980)
new = Album.create!(name: "new", year: 2001)
mid = Album.create!(name: "mid", year: 1995)
hum = Song.create!(name: "hum", seconds: 60, album_id: new.id)
drum = Song.create!(name: "drum", seconds: 90, album_id: mid.id)
hush = Song.create!(name: "hush", seconds: 0, album_id: new.id)
chant = Song.create!(name: "chant", seconds: 30, language: "fr", album_id: old.id)
first = Play.create!(song_id: drum.id, listener: "ann")
Play.create!(song_id: hum.id, listener: "bob")
Play.create!(song_id: hush.id, listener: "bob")
Play.create!(listener: "ann")
"##;

const SCRIPT: &str = r##"looked_up = begin
  Song.find(hush.id)
  "found"
rescue ActiveRecord::RecordNotFound
  "not found"
end
got = []
got << [Album.pluck(:name), Album.first.name, Album.reorder(:name).map(&:name), Album.unscoped.count, Album.exists?(old.id)]
got << [Song.count, Song.order(:name).map(&:name), looked_up, Song.find_by(name: "chant").nil?, Song.where(name: "hush").count]
got << [Song.in_french.map(&:name), Song.in_any_language.order(:name).pluck(:name), Song.unscoped { Song.count }]
got << [Song.new.language, Song.new(language: "nl").language, Song.new.id.nil?, hush.reload.name]
got << [new.songs.map(&:name), old.songs.count, Album.song_names_of_each]
got << [Play.count, Play.new.listener, Play.find(first.id).song.name, Play.unscoped.where(listener: "bob").map { |play| play.song.nil? }.sort_by(&:to_s)]
built = Play.order(:id)
Current.listener = "ann"
got << [Play.count, Play.new.listener, Play.where(listener: "bob").count, Play.unscoped.count, built.pluck(:listener)]
Play.update_all(listener: "cat")
Current.listener = nil
got << Play.unscoped.order(:id).pluck(:listener)
Current.listener = "cat"
Play.delete_all
Current.listener = nil
got << Play.unscoped.order(:id).pluck(:listener)
"##;

const WANT: &str = r##"[[["mid", "new"], "mid", ["mid", "new"], 3, false], [2, ["drum", "hum"], "not found", true, 0], [["chant"], ["chant", "drum", "hum"], 4], ["en", "nl", true, "hush"], [["hum"], 0, [["drum"], ["hum"]]], [3, nil, "drum", [false, true]], [1, "ann", 0, 4, ["ann", "bob", "bob"]], ["cat", "bob", "bob", "ann"], ["bob", "bob", "ann"]]"##;

#[test]
fn default_scopes_that_build_on_the_relation_apply_like_rails() {
    app()
        .run_ruby(&format!("{ROWS}{SCRIPT}want = {WANT}\nraise \"got: #{{got.inspect}}\" unless got == want\nputs \"relation default scopes passed\"\n"))
        .assert_passes();
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn default_scopes_that_build_on_the_relation_apply_on_spinel() {
    app()
        .run_spinel_with_db(&format!("{ROWS}{SCRIPT}want = {WANT}\nraise \"got: #{{got.inspect}}\" unless got.inspect == want.inspect\nputs \"relation default scopes passed\"\n"))
        .assert_passes();
}

/// A join into the scoped model narrows by the scope as it stands when the
/// query is built, in the ON clause: the left join keeps every
/// album, also one with no song left. In the models, since a script's own
/// joins are not compiled.
#[test]
fn a_join_into_a_relation_built_default_scope_narrows_like_rails() {
    app()
        .write(
            "app/models/album.rb",
            r##"class Album < ApplicationRecord
  has_many :songs

  def self.song_names = joins(:songs).order("songs.name").pluck("songs.name")
  def self.with_or_without = left_joins(:songs).order(:id).map(&:name)
  def self.holding(name) = joins(:songs).where(songs: { name: name }).pluck(:name)
  def self.bare_join_count = Song.unscoped { joins(:songs).count }
end
"##,
        )
        .write(
            "app/models/song.rb",
            r##"class Song < ApplicationRecord
  belongs_to :album, optional: true
  has_many :plays
  default_scope { where("songs.seconds > 0") }

  def self.heard = joins(:plays).order(:seconds).pluck(:name)
  def self.heard_from = joins(:plays, :album).order(:seconds).pluck("albums.name")
  def self.heard_by(name) = joins(:plays).where(plays: { listener: name }).count
end
"##,
        )
        .run_ruby(&format!(
            r##"{ROWS}got = []
got << [Album.song_names, Album.with_or_without, Album.holding("drum"), Album.holding("hush"), Album.bare_join_count]
got << [Song.heard, Song.heard_from, Song.heard_by("ann"), Song.heard_by("bob")]
Current.listener = "ann"
got << [Song.heard, Song.heard_from, Song.heard_by("ann"), Song.heard_by("bob")]
got << Song.where(name: "hum").scoping {{ Album.song_names }}
want = [[["chant", "drum", "hum"], ["old", "new", "mid"], ["mid"], [], 4], [["hum", "drum"], ["new", "mid"], 1, 1], [["drum"], ["mid"], 1, 0], ["chant", "drum", "hum"]]
raise "got: #{{got.inspect}}" unless got == want
puts "joins into relation default scopes passed"
"##
        ))
        .assert_passes();
}

/// A default scope that only orders has no condition for a join: one that
/// goes through its model, one over an association's own scope and an eager
/// load are written as if it were not there.
#[test]
fn a_default_scope_that_only_orders_leaves_joins_alone() {
    app()
        .write(
            "app/models/album.rb",
            r##"class Album < ApplicationRecord
  has_many :songs
  has_many :plays
  has_many :heard_songs, through: :plays, source: :song

  def self.heard = joins(:heard_songs).distinct.count
  def self.heard_in(language) = joins(:heard_songs).where(songs: { language: language }).pluck(:name)
end
"##,
        )
        .write(
            "app/models/song.rb",
            "class Song < ApplicationRecord\n  belongs_to :album, optional: true\n  has_many :plays\n  default_scope { order(:name) }\nend\n",
        )
        .write(
            "app/models/play.rb",
            r##"class Play < ApplicationRecord
  belongs_to :song, optional: true
  belongs_to :french_song, -> { where(language: "fr") }, class_name: "Song", foreign_key: :song_id, optional: true
  default_scope { order(listener: :desc) }

  def self.of_song(name) = all.includes(:song).where(songs: { name: name }).map { |play| "#{play.listener} #{play.song.name}" }
  def self.in_french = joins(:french_song).count
end
"##,
        )
        .run_ruby(&format!(
            r##"{ROWS}Play.create!(song_id: chant.id, album_id: old.id, listener: "cat")
Play.where(listener: "bob").update_all(album_id: new.id)
got = [Album.heard, Album.heard_in("fr"), old.heard_songs.map(&:name), Play.of_song("hum"), Play.in_french, Play.pluck(:listener), new.songs.map(&:name)]
want = [2, ["old"], ["chant"], ["bob hum"], 1, ["cat", "bob", "bob", "ann", "ann"], ["hum", "hush"]]
raise "got: #{{got.inspect}}" unless got == want
puts "orders passed"
"##
        ))
        .assert_passes();
}

/// An eager load with a condition on the association's table joins it, and
/// the scope goes into that join too: a row it hides is not found through
/// its owner. By the association's name Rails joins the table under that
/// name, where a scope that names the table in SQL is an error of its own.
#[test]
fn a_joined_eager_load_narrows_by_the_default_scope_like_rails() {
    for (scope, hidden, by) in [("where(\"songs.seconds > 0\")", "hush", "opened_by"), ("where(language: \"en\")", "chant", "with_opener")] {
        app()
            .write(
                "app/models/album.rb",
                r##"class Album < ApplicationRecord
  has_one :opener, class_name: "Song"

  def self.opened_by(name) = all.includes(:opener).where(songs: { name: name }).map(&:name)
  def self.with_opener(name) = all.includes(:opener).where(opener: { name: name }).map(&:name)
  def self.unopened = all.includes(:opener).where(songs: { id: nil }).order(:id).map(&:name)
end
"##,
            )
            .write(
                "app/models/song.rb",
                &format!("class Song < ApplicationRecord\n  belongs_to :album, optional: true\n  default_scope {{ {scope} }}\nend\n"),
            )
            .run_ruby(&format!(
                r##"shut = Album.create!(name: "shut")
open = Album.create!(name: "open")
Album.create!(name: "bare")
Song.create!(name: "drum", seconds: 90, album_id: open.id)
hidden = Song.create!(name: "{hidden}", seconds: 90, album_id: shut.id)
Song.unscoped.where(id: hidden.id).update_all(seconds: 0, language: "fr")
got = ["drum", "{hidden}"].map {{ |name| [Album.opened_by(name), Album.{by}(name)] }} << Album.unopened
want = [[["open"], ["open"]], [[], []], ["shut", "bare"]]
raise "got: #{{got.inspect}}" unless got == want
puts "joined eager loads passed"
"##
            ))
            .assert_passes();
    }
}

/// `readonly` has no condition for a join either, but an eager load has to
/// keep it: the song would be saved.
#[test]
fn an_eager_load_keeps_a_read_only_default_scope() {
    app()
        .write("app/models/song.rb", "class Song < ApplicationRecord\n  has_many :plays\n  default_scope { order(:name).readonly }\nend\n")
        .write(
            "app/models/play.rb",
            "class Play < ApplicationRecord\n  belongs_to :song, optional: true\n\n  def self.songs = all.includes(:song).order(:id).map(&:song)\nend\n",
        )
        .run_ruby(
            "2.times { |i| Play.create!(song_id: Song.create!(name: \"s#{i}\").id) }\ngot = Play.songs.map(&:readonly?) << Play.first.song.readonly?\nraise got.inspect unless got == [true, true, true]\nputs \"read-only songs passed\"\n",
        )
        .assert_passes();
}

/// A default scope that calls a class method which answers nil hides
/// nothing (Rails' `scope || relation`), and keeps what the scope before it
/// hid.
#[test]
fn a_default_scope_that_answers_nil_leaves_the_relation() {
    app()
        .write(
            "app/models/song.rb",
            r##"class Song < ApplicationRecord
  default_scope { order(:name) }
  default_scope { within_reach }

  class << self
    attr_accessor :longest

    def within_reach = (where("songs.seconds <= ?", longest) if longest)
  end
end
"##,
        )
        .run_ruby(
            "[ [ \"long\", 300 ], [ \"brief\", 20 ] ].each { |name, seconds| Song.create!(name: name, seconds: seconds) }\ngot = [Song.pluck(:name)]\nSong.longest = 60\ngot << Song.pluck(:name)\nraise got.inspect unless got == [[\"brief\", \"long\"], [\"brief\"]]\nputs \"a scope of nothing passed\"\n",
        )
        .assert_passes();
}

/// A named scope that ends in a guard answers the relation when the guard
/// is off (Rails' `scope || self`). It answered nil, and nothing said so.
#[test]
fn a_named_scope_whose_guard_is_off_answers_the_relation() {
    app()
        .write(
            "app/models/play.rb",
            "class Play < ApplicationRecord\n  scope :of, ->(id) { where(song_id: id) if id }\n  scope :among, ->(way) { if way == 1 then where(listener: \"ann\") elsif way == 2 then none end }\nend\n",
        )
        .run_ruby(
            "Play.create!(song_id: 1, listener: \"ann\")\nPlay.create!(song_id: 2, listener: \"bob\")\ngot = [Play.of(1).count, Play.of(nil).count, Play.where(listener: \"bob\").of(nil).count, Play.among(1).count, Play.among(2).count, Play.among(3).count]\nraise got.inspect unless got == [1, 2, 1, 1, 0, 2]\nputs \"guarded scopes passed\"\n",
        )
        .assert_passes();
}

/// `new` takes the values of the scope, the given attributes win over them,
/// and an owner given as the association is given: the scope's own foreign
/// key replaced it.
const OWNED: &str = r##"one = Song.create!(name: "one", seconds: 1)
two = Song.create!(name: "two", seconds: 2)
Current.favorite = one.id
got = [Play.new.song_id == one.id, Play.new(song_id: two.id).song_id == two.id, Play.new(song: two).song_id == two.id]
got << Play.new(song: nil).song_id
got << (Play.create!(song: two, listener: "ann").reload_unscoped.song_id == two.id)
raise got.inspect unless got == [true, true, true, nil, true]
puts "owners passed"
"##;

#[test]
fn an_owner_given_to_new_wins_over_a_relation_built_scope_like_rails() {
    app()
        .write(
            "app/models/play.rb",
            r##"class Play < ApplicationRecord
  belongs_to :song, optional: true
  default_scope { where(song_id: Current.favorite).order(:listener) }

  def reload_unscoped = Play.unscoped.find(id)
end
"##,
        )
        .run_ruby(OWNED)
        .assert_passes();
}

/// Loading rows does not build the scope once more per row, in a model with
/// a subclass too, whose loaded rows keep their column defaults: here the
/// scope loads rows of the model itself, which would never end.
const LOADED: &str = r##"4.times { |i| Part.create!(name: "p#{i}") }
Spare.create!(name: "s")
Current.favorite = 0
got = [Part.all.map(&:name), Current.favorite, Part.all.map(&:class).uniq.length]
raise got.inspect unless got == [["p0", "p1", "p2", "p3", "s"], 1, 2]
puts "loading passed"
"##;

#[test]
fn loading_a_row_does_not_build_the_scope_again() {
    app()
        .edit(
            "db/schema.rb",
            "  create_table \"plays\"",
            "  create_table \"parts\", force: :cascade do |t|\n    t.string \"type\"\n    t.string \"name\"\n  end\n  create_table \"plays\"",
        )
        .write(
            "app/models/part.rb",
            r##"class Part < ApplicationRecord
  default_scope { where("parts.id IN (?)", known_ids).order(:id) }

  def self.known_ids
    Current.favorite = Current.favorite.to_i + 1
    unscoped.order(:id).to_a.map(&:id)
  end
end
"##,
        )
        .write("app/models/spare.rb", "class Spare < Part\nend\n")
        .run_ruby(LOADED)
        .assert_passes();
}

/// A block that does not build on the relation, and one that applies to
/// writes too, stay reported. So does one on an abstract class: the SQL of
/// the models below it is written without it.
#[test]
fn a_default_scope_of_another_shape_stays_an_error() {
    for scope in ["default_scope { Album.all }", "default_scope -> { where(name: \"a\") }, all_queries: true"] {
        let run = app()
            .write("app/models/play.rb", &format!("class Play < ApplicationRecord\n  {scope}\nend\n"))
            .run_ruby("puts 1\n");
        assert!(run.errors.iter().any(|e| e.contains("default_scope")), "{scope}: {:#?}", run.errors);
    }
    let run = app()
        .write("app/models/kept.rb", "class Kept < ApplicationRecord\n  self.abstract_class = true\n  default_scope { where(\"listener IS NOT NULL\") }\nend\n")
        .write("app/models/play.rb", "class Play < Kept\nend\n")
        .run_ruby("puts 1\n");
    assert!(run.errors.iter().any(|e| e.contains("default_scope")), "{:#?}", run.errors);
}

/// The models whose scope cannot be lowered keep the error main reports:
/// Rails hands a custom `new` the scope's values, a second model on the
/// table would lose its own scope while this one runs, and a concern's
/// declaration is spliced in unqualified and in source order.
#[test]
fn a_model_the_scope_cannot_be_lowered_for_stays_an_error() {
    let own_new = app()
        .write(
            "app/models/play.rb",
            "class Play < ApplicationRecord\n  default_scope { order(:listener) }\n\n  def self.new = super(listener: \"ann\")\nend\n",
        )
        .run_ruby("puts 1\n");
    assert!(own_new.errors.iter().any(|e| e.contains("default_scope")), "{:#?}", own_new.errors);

    let two_models = app()
        .write("app/models/archived_play.rb", "class ArchivedPlay < ApplicationRecord\n  self.table_name = \"plays\"\nend\n")
        .run_ruby("puts 1\n");
    assert!(two_models.errors.iter().any(|e| e.contains("default_scope")), "{:#?}", two_models.errors);

    let from_a_concern = app()
        .write(
            "app/models/concerns/listened.rb",
            "module Listened\n  extend ActiveSupport::Concern\n\n  included do\n    default_scope { order(:listener) }\n  end\nend\n",
        )
        .write("app/models/play.rb", "class Play < ApplicationRecord\n  include Listened\nend\n")
        .run_ruby("puts 1\n");
    assert!(from_a_concern.errors.iter().any(|e| e.contains("default_scope")), "{:#?}", from_a_concern.errors);

    let a_childs_own = app()
        .edit("db/schema.rb", "  create_table \"plays\"", PARTS)
        .write("app/models/part.rb", PART)
        .write("app/models/spare.rb", "class Spare < Part\n  default_scope { where(kind: \"spare\") }\nend\n")
        .run_ruby("puts 1\n");
    assert!(a_childs_own.errors.iter().any(|e| e.contains("default_scope")), "{:#?}", a_childs_own.errors);
}

/// A `def self.unscoped` of the app's own names what its body answers, as
/// it does on main, and the chain after it reads that.
#[test]
fn a_models_own_unscoped_is_its_own_method() {
    const SCRIPT: &str = r##"raise "picked" unless Play.picked == ["x"]
raise "taken" unless Play.taken == ["x", "y"]
puts "the model's own unscoped"
"##;
    let run = app()
        .write(
            "app/models/play.rb",
            "class Play < ApplicationRecord\n  def self.unscoped = [\"x\", \"y\", \"z\"]\n\n  def self.picked = unscoped.first(1)\n  def self.taken = Play.unscoped.first(2)\nend\n",
        )
        .run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("the model's own unscoped"), "{}", run.stdout);
}

/// A scope that names a temporal column seeds `new` through the writer
/// that formats it, as Rails' scope attributes do: the column's storage
/// slot holds the DB text, and its reader parses that.
#[test]
fn a_scope_that_names_a_time_seeds_it_through_the_writer() {
    const SCRIPT: &str = r##"song = Song.new(name: "hum")
raise "no time" if song.aired_at.nil?
raise "another year" unless song.aired_at.year == Time.now.year
puts "a seeded time"
"##;
    let run = app()
        .write(
            "app/models/song.rb",
            "class Song < ApplicationRecord\n  belongs_to :album, optional: true\n  default_scope { where(aired_at: Time.now).order(:name) }\nend\n",
        )
        .run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("a seeded time"), "{}", run.stdout);
}

/// An STI child of a model whose `default_scope` builds a relation is
/// narrowed by it, as Rails narrows it, and by its own type: the parent's
/// hook is the child's too. (A child that declares one of its own is the
/// error above, so the two can never both apply here.)
#[test]
fn an_sti_child_is_narrowed_by_its_parents_scope() {
    const SCRIPT: &str = r##"got = []
got << Spare.pluck(:name, :kind)
got << Spare.count
got << Part.pluck(:name, :kind)
got << [Spare.new.name, Spare.new.kind]
want = [[["visible", "spare"], ["visible", "other"]], 2, [["visible", "spare"], ["visible", "other"], ["visible", "spare"]], ["visible", nil]]
raise "got: #{got.inspect}" unless got == want
puts "an STI child keeps its parent's scope"
"##;
    let run = app()
        .edit("db/schema.rb", "  create_table \"plays\"", PARTS)
        .write("app/models/part.rb", PART)
        .write("app/models/spare.rb", "class Spare < Part\nend\n")
        .run_ruby(&format!("{PART_ROWS}{SCRIPT}"));
    run.assert_passes();
    assert!(run.stdout.contains("keeps its parent's scope"), "{}", run.stdout);
}
