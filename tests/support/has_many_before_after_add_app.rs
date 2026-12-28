//! A has_many's `before_add:` and `after_add:` run around each record its owner is given: built, created, pushed or
//! assigned. The expected lines are ActiveRecord 8.1.4's.

use super::emit_and_run;

pub const SCRIPT: &str = "Probe.run\nputs \"probe passed\"\n";

pub const EXPECTED: &str = r##"build: before "a" false true 0; after a false true 1
new: before "n" false true 1; after n false true 2
create!: before "b" false true 0; after b true true 1
create: before "c" false true 1; after c true true 2
create invalid: before "" false true 2; after  false true 3
create! invalid: before "" false true 3 raised ActiveRecord::RecordInvalid
push: before "d" false false 2; after d true true 3
push two: before "e" false false 3; after e true true 4; before "f" false false 4; after f true true 5
banned: before "banned" false true 5 raised ArgumentError
after banned 5 0
delete: 
destroy: 
replace: before "x" false false 0; after x true true 1
clear: 
destroy_all: 
new owner build: before "q" false true 0; after q false true 1
new owner push: before "r" false false 1; after r false true 2
new owner save: 
limit: before "l0" false true 2; after l0 false true 3; before "l1" false true 3; after l1 false true 4; before "l2" false true 4; after l2 false true 5
["Tracks too many", "Tracks too many"]
new owner assign: before "one" false false 0; after one false true 1; before "two" false false 1; after two false true 2
new owner assign again: before "three" false false 1; after three false true 2
assigned save: 
["one", "three"]
["one", "three"]
new with: before "w" false false 0; after w false true 1
loaded create: before "lc" false true 2; after lc true true 3
["one", "three", "lc"]
loaded build: before "lb" false true 3; after lb false true 4
push invalid: before "" false false 4; after  false true 5
push detach: before "detach" false false 5; after detach true true 6
create detach: before "detach" false true 6; after detach true true 7
2
after raises: before "late" false true 7 raised ArgumentError
0
same row: before "kept" true false 0; after kept true true 1
same row again: 
[]
scoped create!: before "sc" false true 0; after sc true true 1
scoped create: before "over" false true 1; after over true true 2
scoped build: before "sb" false true 2; after sb false true 3
scoped new: before "sn" false true 3; after sn false true 4
scoped new given: before "given" false true 4; after given false true 5
scoped block: before "blk" false true 5; after blk true true 6
scoped block banned: before "banned" false true 6 raised ArgumentError
["sc", "over", "blk"]
list with a bad one: before "g1" false false 3; after g1 true true 4; before "" false false 4; after  false true 5; before "g2" false false 5; after g2 false true 6
0
append: before "ap" false false 3; after ap true true 4
concat: before "c1" false false 4; after c1 true true 5; before "c2" false false 5; after c2 true true 6
splat: before "s1" false false 6; after s1 true true 7; before "s2" false false 7; after s2 true true 8
["sc", "over", "blk", "ap", "c1", "c2", "s1", "s2"]
["p1", "p2", "p3"]
found owner: 
6
load: 
owner destroy: 
"##;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write(
            "app/models/application_record.rb",
            r##"class ApplicationRecord < ActiveRecord::Base
  self.abstract_class = true
end
"##,
        )
        .write(
            "app/models/playlist.rb",
            r##"class Playlist < ApplicationRecord
  has_many :tracks, dependent: :destroy,
    before_add: [:note_before, :limit, :detach], after_add: [:refuse_late, ->(owner, track) { owner.events << "after #{track.title} #{track.persisted?} #{track.playlist.equal?(owner)} #{owner.tracks.size}" }]

  def events
    @events ||= []
  end

  def drain
    out = events.join("; ")
    events.clear
    out
  end

  def note_before(track)
    events << "before #{track.title.inspect} #{track.persisted?} #{track.playlist.equal?(self)} #{tracks.size}"
  end

  def limit(track)
    errors.add(:tracks, "too many") if tracks.size >= 3
    raise ArgumentError, "banned" if track.title == "banned"
  end

  def detach(track)
    track.playlist_id = nil if track.title == "detach"
  end

  def refuse_late(track)
    raise ArgumentError, "late" if track.title == "late"
  end
end
"##,
        )
        .write(
            "app/models/track.rb",
            r##"class Track < ApplicationRecord
  belongs_to :playlist, optional: true
  validates :title, presence: true
end
"##,
        )
        .write(
            "app/models/mixtape.rb",
            r##"class Mixtape < ApplicationRecord
  has_many :songs, before_add: :note
  has_many :songs

  def note(song)
    log << song.title
  end

  def log
    @log ||= []
  end
end
"##,
        )
        .write(
            "app/models/song.rb",
            r##"class Song < ApplicationRecord
  belongs_to :mixtape, optional: true
end
"##,
        )
        .write(
            "app/models/probe.rb",
            r##"class Probe
  def self.show(label, list)
    yield
    puts "#{label}: #{list.drain}"
  rescue StandardError => e
    puts "#{label}: #{list.drain} raised #{e.class}"
  end

  def self.run
    p = Playlist.create!(name: "late")
    show("build", p) { p.tracks.build(title: "a") }
    show("new", p) { p.tracks.new(title: "n") }
    p = Playlist.find(p.id)
    b = nil
    show("create!", p) { b = p.tracks.create!(title: "b") }
    show("create", p) { p.tracks.create(title: "c") }
    show("create invalid", p) { p.tracks.create(title: "") }
    show("create! invalid", p) { p.tracks.create!(title: "") }
    p = Playlist.find(p.id)
    show("push", p) { p.tracks << Track.new(title: "d") }
    show("push two", p) { p.tracks.push(Track.new(title: "e"), Track.new(title: "f")) }
    p = Playlist.find(p.id)
    show("banned", p) { p.tracks.build(title: "banned") }
    puts "after banned #{p.tracks.size} #{Track.where(title: "banned").count}"
    p = Playlist.find(p.id)
    show("delete", p) { p.tracks.delete(b) }
    show("destroy", p) { p.tracks.destroy(p.tracks.find_by(title: "c")) }
    show("replace", p) { p.tracks = [Track.new(title: "x")] }
    show("clear", p) { p.tracks.clear }
    p.tracks.create!(title: "y")
    p.drain
    show("destroy_all", p) { p.tracks.destroy_all }
    q = Playlist.new(name: "new")
    show("new owner build", q) { q.tracks.build(title: "q") }
    show("new owner push", q) { q.tracks << Track.new(title: "r") }
    show("new owner save", q) { q.save! }
    show("limit", q) { 3.times { |i| q.tracks.build(title: "l#{i}") } }
    puts q.errors.full_messages.inspect
    r = Playlist.new(name: "assigned")
    one = Track.new(title: "one")
    show("new owner assign", r) { r.tracks = [one, Track.new(title: "two")] }
    show("new owner assign again", r) { r.tracks = [one, Track.new(title: "three")] }
    show("assigned save", r) { r.save! }
    puts r.tracks.map(&:title).inspect, Track.where(playlist_id: r.id).order(:id).map(&:title).inspect
    show("new with", Playlist.new(name: "w", tracks: [Track.new(title: "w")])) { nil }
    r = Playlist.find(r.id)
    r.tracks.to_a
    show("loaded create", r) { r.tracks.create!(title: "lc") }
    puts r.tracks.map(&:title).inspect
    show("loaded build", r) { r.tracks.build(title: "lb") }
    show("push invalid", r) { r.tracks << Track.new(title: "") }
    show("push detach", r) { r.tracks << Track.new(title: "detach") }
    show("create detach", r) { r.tracks.create!(title: "detach") }
    puts Track.where(title: "detach", playlist_id: r.id).count
    show("after raises", r) { r.tracks.create!(title: "late") }
    puts Track.where(title: "late").count
    kept = Track.create!(title: "kept")
    o = Playlist.new(name: "same row")
    show("same row", o) { o.tracks = [kept] }
    show("same row again", o) { o.tracks = [Track.find(kept.id)] }
    m = Mixtape.create!(name: "again")
    m.songs.create!(title: "s")
    puts m.log.inspect
    v = Playlist.create!(name: "more")
    show("scoped create!", v) { v.tracks.where(title: "sc").create! }
    show("scoped create", v) { v.tracks.where(title: "sc").create(title: "over") }
    show("scoped build", v) { v.tracks.where(title: "sb").build }
    show("scoped new", v) { v.tracks.where(title: "sn").new }
    show("scoped new given", v) { v.tracks.where(title: "sn").new(title: "given") }
    show("scoped block", v) { v.tracks.where(title: "sb").create! { |track| track.title = "blk" } }
    show("scoped block banned", v) { v.tracks.where(title: "sb").create! { |track| track.title = "banned" } }
    puts Track.where(playlist_id: v.id).order(:id).map(&:title).inspect
    v = Playlist.find(v.id)
    show("list with a bad one", v) { v.tracks.push(Track.new(title: "g1"), Track.new(title: ""), Track.new(title: "g2")) }
    puts Track.where(title: ["g1", "g2"]).count
    v = Playlist.find(v.id)
    show("append", v) { v.tracks.append(Track.new(title: "ap")) }
    show("concat", v) { v.tracks.concat([Track.new(title: "c1"), Track.new(title: "c2")]) }
    show("splat", v) { v.tracks.push(*[Track.new(title: "s1"), Track.new(title: "s2")]) }
    puts Track.where(playlist_id: v.id).order(:id).map(&:title).inspect
    x = Mixtape.create!(name: "plain")
    x.songs.push(Song.new(title: "p1"), Song.new(title: "p2"))
    x.songs.concat(Song.new(title: "p3"))
    puts Song.where(mixtape_id: x.id).order(:id).map(&:title).inspect
    show("found owner", r) { Playlist.find(r.id).tracks.create!(title: "fo") }
    puts Track.where(playlist_id: r.id).count
    show("load", q) { Playlist.find(q.id).tracks.to_a }
    show("owner destroy", q) { q.destroy }
  end
end
"##,
        )
        .write(
            "db/schema.rb",
            r##"ActiveRecord::Schema.define do
  create_table "playlists", force: :cascade do |t|
    t.string "name"
  end
  create_table "tracks", force: :cascade do |t|
    t.string "title"
    t.integer "playlist_id"
  end
  create_table "mixtapes", force: :cascade do |t|
    t.string "name"
  end
  create_table "songs", force: :cascade do |t|
    t.string "title"
    t.integer "mixtape_id"
  end
end
"##,
        )
}

/// Adds by a list, of a record held already, past the association, and to an owner not saved.
pub const NEAR_EXPECTED: &str = r##"list create!: before "l1" false true 0; after l1 true true 1; before "l2" false true 1; after l2 true true 2
list create: before "l3" false true 2; after l3 true true 3; before "" false true 3; after  false true 4
["l1", "l2", "l3"]
push held: before "x" false true 1; after x false true 1
1
reorder: 
["a", "b"]
bad list: before "g1" false false 0; after g1 true true 1; before "" false false 1; after  false true 2; before "g2" false false 2; after g2 false true 3
3
["g1", "", "g2"]
0
other association: 
through a local: 
["n1", "n3"]
2
unsaved scoped create!:  raised ActiveRecord::RecordNotSaved
unsaved create!:  raised ActiveRecord::RecordNotSaved
0
0
scoped order: before "ol" false true 1; after ol true true 2
"##;

pub fn near_app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write("app/models/playlist.rb", r##"class Playlist < ApplicationRecord
  has_many :tracks, dependent: :destroy,
    before_add: [:note_before, :limit, :detach], after_add: [:refuse_late, ->(owner, track) { owner.events << "after #{track.title} #{track.persisted?} #{track.playlist.equal?(owner)} #{owner.tracks.size}" }]

  def events
    @events ||= []
  end

  def drain
    out = events.join("; ")
    events.clear
    out
  end

  def note_before(track)
    events << "before #{track.title.inspect} #{track.persisted?} #{track.playlist.equal?(self)} #{tracks.size}"
  end

  def limit(track)
    errors.add(:tracks, "too many") if tracks.size >= 3
    raise ArgumentError, "banned" if track.title == "banned"
  end

  def detach(track)
    track.playlist_id = nil if track.title == "detach"
  end

  def refuse_late(track)
    raise ArgumentError, "late" if track.title == "late"
  end
end
"##)
        .write("app/models/track.rb", r##"class Track < ApplicationRecord
  belongs_to :playlist, optional: true
  has_many :notes
  validates :title, presence: true
end
"##)
        .write("app/models/note.rb", r##"class Note < ApplicationRecord
  belongs_to :track, optional: true
end
"##)
        .write("app/models/probe.rb", r##"class Probe
  def self.show(label, list)
    yield
    puts "#{label}: #{list.drain}"
  rescue StandardError => e
    puts "#{label}: #{list.drain} raised #{e.class}"
  end

  def self.run
    p = Playlist.create!(name: "a")
    show("list create!", p) { p.tracks.create!([{ title: "l1" }, { title: "l2" }]) }
    show("list create", p) { p.tracks.create([{ title: "l3" }, { title: "" }]) }
    puts Track.where(playlist_id: p.id).order(:id).map(&:title).inspect
    n = Playlist.new(name: "n")
    t = n.tracks.build(title: "x")
    n.drain
    show("push held", n) { n.tracks << t }
    puts n.tracks.size
    a = Track.new(title: "a")
    b = Track.new(title: "b")
    n = Playlist.new(name: "n2", tracks: [a, b])
    n.drain
    show("reorder", n) { n.tracks = [b, a] }
    puts n.tracks.map(&:title).inspect
    q = Playlist.create!(name: "q")
    show("bad list", q) { q.tracks.push(Track.new(title: "g1"), Track.new(title: ""), Track.new(title: "g2")) }
    puts q.tracks.size, q.tracks.map(&:title).inspect, Track.where(playlist_id: q.id).count
    q = Playlist.create!(name: "q2")
    q.tracks.create!(title: "first")
    q.drain
    show("other association", q) { q.tracks.first.notes.create!(text: "n1") }
    first = q.tracks.first
    show("through a local", q) { first.notes.where(text: "n3").create! }
    puts Note.order(:id).map(&:text).inspect, Note.where(track_id: first.id).count
    u = Playlist.new(name: "u")
    show("unsaved scoped create!", u) { u.tracks.where(title: "us").create! }
    show("unsaved create!", u) { u.tracks.create!(title: "us") }
    puts Track.where(title: "us").count, u.tracks.size
    show("scoped order", q) { q.tracks.order(:id).limit(3).create!(title: "ol") }
  end
end
"##)
        .write("db/schema.rb", r##"ActiveRecord::Schema.define do
  create_table "playlists", force: :cascade do |t|
    t.string "name"
  end
  create_table "tracks", force: :cascade do |t|
    t.string "title"
    t.integer "playlist_id"
  end
  create_table "mixtapes", force: :cascade do |t|
    t.string "name"
  end
  create_table "songs", force: :cascade do |t|
    t.string "title"
    t.integer "mixtape_id"
  end
  create_table "notes", force: :cascade do |t|
    t.string "text"
    t.integer "track_id"
  end
end
"##)
}

/// The adds a relation makes when it finds none, `replace`, and an owner of no known type.
pub const FOUND_EXPECTED: &str = r##"foc miss: before "f1" false true 0; after f1 true true 1
foc hit: 
foc!: before "f2" false true 1; after f2 true true 2
foi: before "f3" false true 2; after f3 false true 3
cof: before "f4" false true 3; after f4 true true 4
where foc: before "w1" false true 4; after w1 true true 5
where foc!: before "w2" false true 5; after w2 true true 6
where foi: before "w3" false true 6; after w3 false true 7
["f1", "f2", "f4", "w1", "w2"]
two: before "o" true false 1; after o true true 2
["t", "o"]
replace: before "r" true false 0; after r true true 1
["r"]
untyped: before "ub" false true 1; after ub true true 2
untyped plain: before "up" false true 2; after up true true 3
"##;

pub fn found_app() -> emit_and_run::Overlay {
    near_app().write("app/models/probe.rb", r##"class Probe
  def self.show(label, list)
    yield
    puts "#{label}: #{list.drain}"
  rescue StandardError => e
    puts "#{label}: #{list.drain} raised #{e.class}"
  end

  def self.run
    p = Playlist.create!(name: "a")
    show("foc miss", p) { p.tracks.find_or_create_by(title: "f1") }
    show("foc hit", p) { p.tracks.find_or_create_by(title: "f1") }
    show("foc!", p) { p.tracks.find_or_create_by!(title: "f2") }
    show("foi", p) { p.tracks.find_or_initialize_by(title: "f3") }
    show("cof", p) { p.tracks.create_or_find_by(title: "f4") }
    show("where foc", p) { p.tracks.where(title: "w1").first_or_create }
    show("where foc!", p) { p.tracks.where(title: "w2").first_or_create! }
    show("where foi", p) { p.tracks.where(title: "w3").first_or_initialize }
    puts Track.where(playlist_id: p.id).order(:id).map(&:title).inspect
    q = Playlist.create!(name: "q")
    t = q.tracks.create!(title: "t")
    q.drain
    q = Playlist.find(q.id)
    q.tracks.to_a
    o = Track.create!(title: "o")
    show("two", q) { q.tracks = [t, o] }
    puts Track.where(playlist_id: q.id).order(:id).map(&:title).inspect
    r = Track.create!(title: "r")
    show("replace", q) { q.tracks.replace([r]) }
    puts Track.where(playlist_id: q.id).order(:id).map(&:title).inspect
    show("untyped", q) { Probe.any(q).tracks.create!(title: "u") { |track| track.title = "ub" } }
    show("untyped plain", q) { Probe.any(q).tracks.create!(title: "up") }
  end

  def self.any(value)
    [value, 1].first
  end
end
"##)
}

/// A controller's own spellings of the add, whose attributes are its permitted params.
pub fn controller_app(create: &str) -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "app/models/article.rb",
            "has_many :comments, dependent: :destroy",
            "has_many :comments, dependent: :destroy, before_add: :sign\n\n  def self.signed\n    @signed ||= []\n  end\n\n  def sign(comment)\n    Article.signed << comment.persisted?\n    comment.commenter = \"signed #{comment.commenter} #{comment.persisted?}\"\n  end",
        )
        .edit("app/controllers/comments_controller.rb", "@comment = @article.comments.build(comment_params)\n    if @comment.save", create)
}

pub const POST: &str = r##"
ActionController::Base.allow_forgery_protection = false
article = Article.create!(title: "Hello", body: "A body long enough for validation.")
body = "comment[commenter]=ann&comment[body]=hi"
env = { "REQUEST_METHOD" => "POST", "PATH_INFO" => "/articles/#{article.id}/comments", "CONTENT_LENGTH" => body.bytesize.to_s,
        "CONTENT_TYPE" => "application/x-www-form-urlencoded", "HTTP_ACCEPT" => "text/html" }
status, _ = Main.dispatch_core(env, StringIO.new(body))
raise status.to_s unless status == 302
raise Comment.all.map(&:commenter).inspect unless Comment.all.map(&:commenter) == ["signed ann false"]
raise Article.signed.inspect unless Article.signed == [false]
puts "signed"
"##;

/// What Spinel answers with NoMethodError, callbacks or none: a list given to `build`, and a scope on what a record read in the same expression has.
pub const RUBY_ONLY_EXPECTED: &str = r##"list build: before "l4" false true 0; after l4 false true 1
other association where: 
["n2"]
"##;

pub fn ruby_only_app() -> emit_and_run::Overlay {
    near_app().write("app/models/probe.rb", r##"class Probe
  def self.run
    p = Playlist.create!(name: "a")
    p.tracks.build([{ title: "l4" }])
    puts "list build: #{p.drain}"
    q = Playlist.create!(name: "q")
    q.tracks.create!(title: "first")
    q.drain
    q.tracks.first.notes.where(text: "n2").create!
    puts "other association where: #{q.drain}"
    puts Note.order(:id).map(&:text).inspect
  end
end
"##)
}

/// A list beside a record in one push, whose records are added one by one.
pub const PUSHED_EXPECTED: &str = r##"before "1" false false 0; after 1 true true 1; before "2" false false 1; after 2 true true 2; before "3" false false 2; after 3 true true 3
before "4" false false 3; after 4 true true 4; before "5" false false 4; after 5 true true 5
before "6" false false 5; after 6 true true 6; before "7" false false 6; after 7 true true 7
before "8" false false 0; after 8 false true 1; before "9" false false 1; after 9 false true 2
["8", "9"]
["1", "2", "3", "4", "5", "6", "7"]
"##;

pub fn pushed_app() -> emit_and_run::Overlay {
    near_app().write("app/models/probe.rb", r##"class Probe
  def self.run
    p = Playlist.create!(name: "a")
    first = Track.new(title: "1")
    more = [Track.new(title: "2"), Track.new(title: "3")]
    p.tracks.push(first, more)
    puts p.drain
    p.tracks.concat(Track.new(title: "4"), [Track.new(title: "5")])
    puts p.drain
    p.tracks << [Track.new(title: "6"), Track.new(title: "7")]
    puts p.drain
    q = Playlist.new(name: "q")
    q.tracks.push(Track.new(title: "8"), [Track.new(title: "9")])
    puts q.drain, q.tracks.map(&:title).inspect
    puts Track.order(:id).map(&:title).inspect
  end
end
"##)
}
