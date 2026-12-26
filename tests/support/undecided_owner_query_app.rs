//! A query on `<owner>.votes` where the owner has no type and two models declare `votes`: each owner's own rows, by its
//! class at run time (roundhouse#2692). Expected values are activerecord 8.1.4's. Shared by
//! `emit_and_run::undecided_owner_query` (ruby) and `spinel_toolchain::undecided_owner_query`.

use super::emit_and_run;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write("app/models/round.rb", "class Round < ApplicationRecord\n  has_many :votes\nend\n")
        .write("app/models/player.rb", "class Player < ApplicationRecord\n  has_many :votes\nend\n")
        .write("app/models/captain.rb", "class Captain < Player\nend\n")
        .write("app/models/vote.rb", "class Vote < ApplicationRecord\n  belongs_to :round, optional: true\n  belongs_to :player, optional: true\n  scope :strong, -> { where(\"weight > 1\") }\nend\n")
        .write(
            "app/models/room.rb",
            r##"class Room < ApplicationRecord
  def voted?(current, player)
    current.votes.exists?(player: player)
  end

  def heaviest(current)
    current.votes.strong.order(weight: :desc).pluck(:weight)
  end

  def aliased(current)
    votes = current.votes
    votes.where(weight: 1).count
  end

  def weights(current)
    current.votes.map(&:weight).sort
  end

  def once(current, log)
    current.votes.where(weight: (log << 1).size).count
  end

  def total(current)
    current.votes.sum(:weight)
  end

  def shares(current)
    current.votes.sum(:share)
  end

  def heavy_shares(current)
    current.votes.where("weight > 1").order(:id).sum(:share)
  end

  def handed
    @hands = (@hands || 0) + 1
    @hands.odd? ? Round.first : Player.last
  end

  def handed_weights
    handed.votes.where("weight > 0").pluck(:weight)
  end

  def draft(current)
    vote = current.votes.new(weight: 9)
    [vote.round_id, vote.player_id, vote.weight]
  end

  def cast(current, weight)
    current.votes.create!(weight: weight)
  end
end
"##,
        )
        .write(
            "db/schema.rb",
            r##"ActiveRecord::Schema.define do
  create_table "rooms", force: :cascade do |t|
    t.string "name"
  end
  create_table "rounds", force: :cascade do |t|
    t.string "name"
  end
  create_table "players", force: :cascade do |t|
    t.string "type"
  end
  create_table "votes", force: :cascade do |t|
    t.integer "round_id"
    t.integer "player_id"
    t.integer "weight"
    t.decimal "share", precision: 8, scale: 2
  end
end
"##,
        )
}

pub const SCRIPT: &str = r##"room = Room.create!(name: "r")
round = Round.create!(name: "one")
Round.create!(name: "two")
Player.create!
player = Player.create!
captain = Captain.create!
Vote.create!(round_id: round.id, player_id: player.id, weight: 1, share: "0.1")
Vote.create!(round_id: round.id, player_id: captain.id, weight: 3, share: "0.2")
Vote.create!(round_id: 2, player_id: player.id, weight: 5)
Vote.create!(weight: 1)

got = [room.voted?(round, player), room.voted?(player, player), room.voted?(captain, player), room.voted?(Round.new, player)]
raise "voted? #{got.inspect}" unless got == [true, true, false, false]
got = [room.heaviest(round), room.heaviest(player), room.heaviest(captain)]
raise "heaviest #{got.inspect}" unless got == [[3], [5], [3]]
got = [room.aliased(round), room.aliased(player), room.aliased(captain)]
raise "aliased #{got.inspect}" unless got == [1, 1, 0]
got = [room.weights(round), room.weights(player)]
raise "weights #{got.inspect}" unless got == [[1, 3], [1, 5]]
log = []
got = [room.once(player, log), log.size]
raise "once #{got.inspect}" unless got == [1, 1]
got = [room.total(round), room.total(player)]
raise "total #{got.inspect}" unless got.inspect == "[4, 6]"
got = [room.shares(round), room.shares(player)].map { |sum| [sum.class.name, sum.to_s] }
raise "shares #{got.inspect}" unless got == [["BigDecimal", "0.3"], ["BigDecimal", "0.1"]]
got = [room.heavy_shares(round), room.heavy_shares(captain)].map { |sum| [sum.class.name, sum.to_s] }
raise "heavy shares #{got.inspect}" unless got == [["BigDecimal", "0.2"], ["BigDecimal", "0.2"]]
got = room.handed_weights
raise "handed #{got.inspect}" unless got == [1, 3]
got = [room.draft(round), room.draft(player)]
raise "draft #{got.inspect}" unless got == [[1, nil, 9], [nil, 2, 9]]
room.cast(round, 7)
room.cast(captain, 8)
got = [Vote.find_by(weight: 7).round_id, Vote.find_by(weight: 8).player_id, Vote.count]
raise "cast #{got.inspect}" unless got == [1, 3, 6]
"##;
