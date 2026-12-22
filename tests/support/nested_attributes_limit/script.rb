out = []
a = Article.new(title: "t", body: "A body long enough to validate.")
begin
  a.comments_attributes = [{ commenter: "c", body: "1" }, { commenter: "c", body: "2" }, { commenter: "c", body: "3" }]
rescue ActiveRecord::NestedAttributes::TooManyRecords => e
  out << e.message
end
a.comments_attributes = { "0" => { commenter: "c", body: "1" }, "1" => { commenter: "c", body: "2" } }
out << a.save
begin
  a.notes_attributes = [{ commenter: "c", body: "n1" }, { commenter: "c", body: "n2" }]
rescue ActiveRecord::NestedAttributes::TooManyRecords => e
  out << e.message
end
out << Comment.count
p out
