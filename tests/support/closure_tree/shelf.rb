class Shelf < ApplicationRecord
  has_closure_tree parent_column_name: "above_id", dependent: :destroy
  default_scope { where.not(label: "hidden") }
  # `<<` gives a record the key alone, and nothing of the scope.
  has_many :books, -> { where(kind: "new").order(:title) }
  has_many :sorted_books, -> { order(:title) }, class_name: "Book"

  def self.filled
    shelf = create!(label: "books")
    shelf.books << Book.new(title: "b", kind: "old")
    shelf.sorted_books << [Book.new(title: "a"), Book.new(title: "c", kind: "new")]
    shelf.books << Book.new(title: "d", kind: "new") << Book.new(title: "e", kind: "new")
    held = new(label: "held")
    held.sorted_books << Book.new(title: "z") << Book.new(title: "y")
    held.save!
    found = find(shelf.id)
    [found.books.map(&:title), found.sorted_books.map { |book| [book.title, book.kind] }, find(held.id).sorted_books.map(&:title)].to_s
  end

  # Only the rows of nodes that are gone are dropped first: a tree the default scope hides keeps its own.
  def self.rebuilt
    hidden = create!(label: "hidden")
    gone = create!(label: "gone")
    shown = create!(label: "shown")
    ShelfHierarchy.where(ancestor_id: shown.id).delete_all
    where(id: gone.id).delete_all
    rebuild!
    [hidden, gone, shown].map { |shelf| ShelfHierarchy.where(ancestor_id: shelf.id).count }.to_s
  end

  def self.asked
    top = create!(label: "top")
    mid = create!(label: "mid", parent: top)
    low = create!(label: "low", parent: mid)
    before = [low.depth, low.above_id == mid.id, low.root.label, mid.leaf?, ShelfHierarchy.count]
    mid.destroy
    [before, ShelfHierarchy.count, pluck(:label)].to_s
  end
end
