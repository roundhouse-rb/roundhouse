//! The app and script `emit_and_run::paperclip_store` and its Spinel lane share: files kept on this machine. Every
//! expected answer is kt-paperclip 8.0.0's, from the same steps. The styles are asked for only
//! where ImageMagick is.

use super::emit_and_run;

const LOCK: &str = "GEM\n  remote: https://rubygems.org/\n  specs:\n    kt-paperclip (8.0.0)\n\nPLATFORMS\n  ruby\n\nDEPENDENCIES\n  kt-paperclip\n";

pub(crate) fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("Gemfile.lock", LOCK)
        .write(
            "db/schema.rb",
            "ActiveRecord::Schema.define do\n  create_table \"docs\", force: :cascade do |t|\n    t.string \"name\"\n    t.string \"file_file_name\"\n    t.string \"file_content_type\"\n    t.integer \"file_file_size\"\n    t.datetime \"file_updated_at\"\n  end\n  create_table \"stamps\", force: :cascade do |t|\n    t.string \"name\"\n    t.string \"file_file_name\"\n    t.string \"file_content_type\"\n    t.integer \"file_file_size\"\n    t.datetime \"file_updated_at\"\n  end\nend\n",
        )
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write(
            "app/models/stamp.rb",
            r#"class Stamp < ApplicationRecord
  has_attached_file :file, path: ":rails_root/tmp/store_probe/stamps/:style.:extension", styles: { small: ->(stamp) { stamp.name == "big" ? "8x8>" : "4x4>" }, crop: "4x4#", jpg: ["", :jpg] }
  validates_attachment_content_type :file, content_type: /\Aimage/
end
"#,
        )
        .write(
            "app/models/doc.rb",
            r#"class Doc < ApplicationRecord
  has_attached_file :file, path: ":rails_root/tmp/store_probe/:id/:style/:filename"
  validates_attachment_content_type :file, content_type: ["text/plain", "image/png"]
  validates :name, length: { maximum: 3 }

  def self.keep(name, text)
    create!(file: upload(name, text))
  end

  def self.upload(name, text)
    ActionDispatch::Http::UploadedFile.new(text, name, "application/x-anything")
  end

  def swap(name, text)
    self.file = self.class.upload(name, text)
    save
  end

  def take_temporary(text)
    file = Tempfile.new(["note", ".txt"])
    file.write(text)
    file.flush
    self.file = file
    save!
    [file_file_name == File.basename(file.path), File.binread(self.file.path)]
  end

  def waiting
    held = file.queued_for_write[:original]
    return [] if held.nil?
    [held.read, held.read.to_s, held.rewind, held.read, held.size, held.original_filename, held.content_type]
  end

  def waiting_path
    held = file.queued_for_write[:original]
    held.nil? ? nil : [File.binread(held.path), File.extname(held.path), held.path == file.queued_for_write[:original].path]
  end

  def drop_file
    self.file = nil
    save!
  end
end
"#,
        )
}

pub(crate) const SCRIPT: &str = r##"def check(what, got, want)
  raise "#{what}: #{got.inspect}, want #{want.inspect}" unless got == want
end
root = Rails.root.to_s + "/tmp/store_probe"
tree = -> { Dir.glob(root + "/**/*").select { |f| File.file?(f) }.map { |f| f.sub(root, "") }.sort }

doc = Doc.new(file: Doc.upload("my notes?.txt", "hello"))
check "the columns at once", [doc.file_file_name, doc.file_content_type, doc.file_file_size, doc.file_updated_at.nil?], ["my_notes_.txt", "text/plain", 5, false]
check "the file not yet", [doc.file.dirty?, tree.call], [true, []]
check "the file that waits", doc.waiting, ["hello", "", 0, "hello", 5, "my notes?.txt", "text/plain"]
check "by its path", doc.waiting_path, ["hello", ".txt", true]
check "every one that waits", [doc.file.queued_for_write.keys, doc.file.queued_for_write[:small].nil?], [[:original], true]
doc.save!
check "none after the save", [doc.file.queued_for_write.empty?, doc.waiting, doc.waiting_path], [true, [], nil]
check "with the save", [tree.call, File.binread(doc.file.path), doc.file.dirty?], [["/1/original/my_notes_.txt"], "hello", false]
check "a replacement", [doc.swap("b.txt", "bye"), tree.call, File.binread(doc.file.path)], [true, ["/1/original/b.txt"], "bye"]
check "a save that fails", [(doc.name = "toolong"; doc.swap("c.txt", "no")), tree.call], [false, ["/1/original/b.txt"]]

doc = Doc.find(doc.id)
check "a type that is refused", [doc.swap("x.pdf", "%PDF-1.4 x"), doc.errors.to_a, tree.call], [false, ["File content type is invalid", "File is invalid"], ["/1/original/b.txt"]]
doc = Doc.find(doc.id)
check "bytes that are not the name's", [doc.swap("x.txt", "\x89PNG\r\n\x1A\n0000"), doc.errors.to_a], [false, ["File has contents that are not what they are reported to be"]]
doc = Doc.find(doc.id)
doc.file = Doc.upload("y.txt", "one")
doc.file = Doc.upload("z.txt", "other")
check "the last one given", doc.waiting.first, "other"
doc.file = ""
check "an empty field after it, read on from where it stopped", doc.waiting.values_at(0, 3), ["", "other"]
doc.file = nil
check "nil after it", doc.waiting, []
doc = Doc.find(doc.id)
doc.file = ""
check "an empty field", [doc.file?, doc.file.dirty?], [true, false]
copy = Doc.create!(file: doc.file)
check "another's file", [copy.file_file_name, File.binread(copy.file.path)], ["b.txt", "bye"]
doc.drop_file
check "nil", [doc.file?, tree.call], [false, ["/2/original/b.txt"]]
Doc.transaction do
  copy.destroy
  raise ActiveRecord::Rollback
end
check "a destroy rolled back", tree.call, ["/2/original/b.txt"]
Doc.find(copy.id).destroy
check "a destroy", [tree.call, Dir.exist?(root + "/2")], [[], false]
kept = Doc.keep("k.txt", "k")
check "through create!", File.binread(kept.file.path), "k"
check "a temporary file", Doc.new.take_temporary("t"), [true, "t"]
long = Doc.keep("n" * 251 + ".txt", "l")
check "a name as long as one may be", File.binread(long.file.path), "l"
check "with nothing beside it", Dir.children(File.dirname(long.file.path)).length, 1
long.destroy
empty = Doc.create!
taker = Doc.keep("k.txt", "k")
taker.file = empty.file
taker.save!
check "another's that has none", taker.file?, false
Doc.find(kept.id).destroy

if ENV["PATH"].to_s.split(":").any? { |folder| File.executable?(folder + "/identify") }
  png = "iVBORw0KGgoAAAANSUhEUgAAAAoAAAAUAQMAAACOID4VAAAAA1BMVEX/AAAZ4gk3AAAADElEQVQI12NgIB8AAAA8AAE+8fENAAAAAElFTkSuQmCC".unpack1("m").to_s
  stamp = Stamp.create!(file: Doc.upload("s.png", png))
  sides = ->(style) { File.binread(stamp.file.path(style)).unpack("@16NN") }
  check "the styles", [sides.call(:small), sides.call(:crop), File.binread(stamp.file.path(:jpg)).getbyte(0)], [[2, 4], [4, 4], 255]
  check "a geometry the record picks", (big = Stamp.new(name: "big"); big.file = Doc.upload("s.png", png); big.save!; File.binread(big.file.path(:small)).unpack("@16NN")), [4, 8]
  waits = Stamp.new(file: Doc.upload("s.png", png)).file.queued_for_write
  check "each style waits", [waits.keys.sort, waits[:small].read.unpack("@16NN"), File.extname(waits[:jpg].path), waits[:jpg].content_type], [[:crop, :jpg, :original, :small], [2, 4], ".jpg", "image/jpeg"]
  fake = Stamp.new(file: Doc.upload("s.png", "\x89PNG\r\n\x1A\n0000"))
  check "a picture that is none", [fake.valid?, fake.errors.to_a.uniq], [false, ["File Could not identify image size"]]
end
"##;
