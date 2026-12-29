//! What `ActiveModel::Naming` and `ActiveModel::Conversion` give a class of the app's own, and the broadcasts of one that
//! includes `Turbo::Broadcastable`. The answers are activemodel 8.1.4's and turbo-rails 2.0.23's.

use super::emit_and_run;

pub fn overlay() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .write(
            "app/models/ticket.rb",
            r##"class Ticket
  extend ActiveModel::Naming
  include ActiveModel::Conversion
  include Turbo::Broadcastable

  attr_reader :id

  def initialize(id, saved)
    @id = id
    @saved = saved
  end

  def persisted?
    @saved
  end

  def label
    "#{model_name.human} #{to_param}"
  end
end
"##,
        )
        .write("app/models/season_pass.rb", "class SeasonPass < Ticket\nend\n")
        .write(
            "app/models/desk/stamp.rb",
            "module Desk\n  class Stamp\n    extend ActiveModel::Naming\n    include ActiveModel::Conversion\n\n    def to_key\n      [\"a_b\", \"2\"]\n    end\n\n    def persisted?\n      true\n    end\n  end\nend\n",
        )
        .write("app/models/pair.rb", "class Pair\n  include ActiveModel::Conversion\n\n  def id\n    [7, 9]\n  end\nend\n")
        .write("app/models/bare.rb", "class Bare\n  include ActiveModel::Conversion\nend\n")
        .write("app/models/bell.rb", "class Bell\n  include Turbo::Broadcastable\n\n  def to_param\n    \"bell\"\n  end\nend\n")
        // The app's own code: a script beside the tree is not compiled with it.
        .write(
            "app/services/box_office.rb",
            r##"class BoxOffice
  def self.run
    ticket = Ticket.new(3, true)
    blank = Ticket.new(nil, true)
    bell = Bell.new
    ticket.broadcast_remove_to "s"
    ticket.broadcast_append_to "s", html: "x"
    ticket.broadcast_replace
    ticket.broadcast_update_to "s", target: [ticket, :row], html: "y"
    blank.broadcast_remove_to "s"
    bell.broadcast_refresh_to "s"
    bell.broadcast_refresh
  end
end
"##,
        )
        .write("app/views/tickets/_ticket.html.erb", "<i><%= ticket.id %></i>\n")
}

pub const SCRIPT: &str = r##"
ticket = Ticket.new(3, true)
unsaved = Ticket.new(3, false)
blank = Ticket.new(nil, true)
season = SeasonPass.new(4, true)
stamp = Desk::Stamp.new
bare = Bare.new
puts ticket.to_key.inspect, ticket.to_param.inspect, ticket.to_partial_path, ticket.to_model.equal?(ticket), ticket.label
puts unsaved.to_key.inspect, unsaved.to_param.inspect
puts blank.to_key.inspect, blank.to_param.inspect
puts season.to_key.inspect, season.to_param.inspect, season.to_partial_path
puts stamp.to_param.inspect, stamp.to_partial_path
puts bare.to_key.inspect, bare.to_partial_path
puts Pair.new.to_key.inspect
[Ticket.model_name, SeasonPass.model_name, Desk::Stamp.model_name].each do |name|
  puts [name.name, name.singular, name.plural, name.element, name.human].join(",")
end
puts season.model_name.name
"##;

pub const EXPECTED: &str = r##"[3]
"3"
tickets/ticket
true
Ticket 3
[3]
nil
nil
nil
[4]
"4"
season_passes/season_pass
"a_b-2"
desk/stamps/stamp
nil
bares/bare
[7, 9]
Ticket,ticket,tickets,ticket,Ticket
SeasonPass,season_pass,season_passes,season_pass,Season pass
Desk::Stamp,desk_stamp,desk_stamps,stamp,Stamp
SeasonPass
"##;

pub const BROADCASTS: &str = r##"
BoxOffice.run
Broadcasts.log.each do |sent|
  puts sent[:stream].to_s + " " + Broadcasts.render_fragment(action: sent[:action], target: sent[:target], html: sent[:html], attributes: sent[:attributes])
end
"##;

pub const SENT: &str = r##"s <turbo-stream action="remove" target="ticket_3"></turbo-stream>
s <turbo-stream action="append" target="tickets"><template>x</template></turbo-stream>
3 <turbo-stream action="replace" target="ticket_3"><template><i>3</i>
</template></turbo-stream>
s <turbo-stream action="update" target="row_ticket_3"><template>y</template></turbo-stream>
s <turbo-stream action="remove" target="new_ticket"></turbo-stream>
s <turbo-stream action="refresh"></turbo-stream>
bell <turbo-stream action="refresh"></turbo-stream>
"##;
