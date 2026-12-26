LINES = []
user = User.create!(name: "u", status: "active")
LINES << [user.sync_action, user.sync_state, user.sync_note].inspect
user.update!(status: "inactive", updated_at: Time.utc(2025, 1, 2))
LINES << [user.sync_action, user.sync_state, user.sync_note].inspect
user = User.find(user.id)
user.update!(name: "v", updated_at: Time.utc(2025, 1, 3))
LINES << user.sync_action.inspect
item = Item.create!(name: "i")
LINES << [item.sync_action, item.sync_state, item.sync_note].inspect
item.update!(name: "j", updated_at: Time.utc(2025, 1, 2))
LINES << item.sync_action.inspect
LINES << [Post.create!(title: "p").sync_note, RankedPost.create!(title: "r").sync_note].inspect
LINES << Post.asked.inspect
LINES << [Item.create!(name: "k").sync_mark, User.create!(name: "l", status: "active").sync_mark].inspect
LINES << [Item.create!(name: "m").sync_last, User.create!(name: "o", status: "active").sync_last, Post.create!(title: "q").sync_notes, Item.create!(name: "p").sync_notes].inspect
LINES << Note.new.secret.inspect
LINES << Post.create!(title: "s", notes: [Note.new(user: User.create!(name: "t"))]).marked.inspect
LINES << DeepPost.create!(title: "d").marked.inspect
