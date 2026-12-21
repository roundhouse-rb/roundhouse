a = Article.new(title: "STI", body: "A body long enough to validate.",
  special_comments_attributes: [{ commenter: "s1", body: "one" }, { commenter: "s2", body: "two" }],
  pinned_comment_attributes: { commenter: "p", body: "pinned" })
out = []
out << a.save
found = Article.find(a.id)
out << found.special_comments.map { |c| [c.class.name, c.type, c.commenter] }
out << [found.pinned_comment.class.name, found.pinned_comment.type, found.pinned_comment.body]
first = found.special_comments.first
found.update(special_comments_attributes: [{ id: first.id, body: "edited" }, { id: found.special_comments.last.id, _destroy: "1" }])
again = Article.find(a.id)
out << again.special_comments.map { |c| [c.commenter, c.body] }
out << Comment.where(article_id: a.id).count
puts out.inspect
