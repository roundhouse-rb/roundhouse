//! The app and script `emit_and_run::paperclip` and its Spinel lane share. Every expected answer is kt-paperclip 8.0.0's
//! own, from the same declarations over Active Record 8.1.

use super::emit_and_run;

const LOCK: &str = "GEM\n  remote: https://rubygems.org/\n  specs:\n    kt-paperclip (8.0.0)\n\nPLATFORMS\n  ruby\n\nDEPENDENCIES\n  kt-paperclip\n";

pub(crate) fn app() -> emit_and_run::Overlay {
    let table = |name: &str| {
        format!("  create_table \"{name}\", force: :cascade do |t|\n    t.string \"photo_file_name\"\n    t.string \"photo_content_type\"\n    t.integer \"photo_file_size\"\n    t.datetime \"photo_updated_at\"\n  end\n")
    };
    let schema = format!("ActiveRecord::Schema.define do\n{}{}{}{}{}end\n", table("pics"), table("scans"), table("remotes"), table("uploads"), table("papers") + &table("strays"));
    emit_and_run::empty_app()
        .write("Gemfile.lock", LOCK)
        .write("db/schema.rb", &schema)
        .write(
            "config/application.rb",
            "require_relative \"boot\"\nrequire \"rails/all\"\nmodule Shop\n  class Application < Rails::Application\n    config.paperclip_defaults = { hash_secret: \"other\", default_url: \"/none.png\" }\n    unless Rails.env.development?\n      if ENV[\"NO_SUCH_SETTING\"].present?\n        config.paperclip_defaults = { url: \"/unset\" }\n      end\n    end\n  end\nend\n",
        )
        .write("config/environments/test.rb", "Rails.application.configure do\n  if ENV[\"NO_SUCH_SETTING\"]\n    config.paperclip_defaults = { url: \"/unset\" }\n  else\n    config.paperclip_defaults = { hash_secret: \"s\" }\n  end\nend\n")
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write(
            "app/models/pic.rb",
            "class Pic < ApplicationRecord\n  has_attached_file :photo, styles: { medium: \"300x300>\", thumb: [\"100x100>\", :png] }, default_url: \"/images/:style/missing.png\"\n  validates :photo, presence: true, if: -> { photo_file_size == 0 }\n\n  def asks\n    [photo.blank?, photo.present?, photo.presence.nil?, photo.file?, photo.nil?, (photo.blank? ? \"none\" : \"one\"), photo.try(:url, :thumb), photo&.url(:thumb)]\n  end\n\n  def self.first_asks\n    pic = order(:id).first\n    [pic&.photo&.present?, pic.photo.presence&.original_filename]\n  end\nend\n",
        )
        .write(
            "app/models/scan.rb",
            "class Scan < ApplicationRecord\n  scan_styles = { thumb: \"100x100>\" }\n  scan_path = \"/#{\"base\"}/:attachment/:style/:hash.:extension\"\n  has_attached_file :photo, styles: scan_styles, path: scan_path, url: \"/f/:hash.:extension\"\nend\n",
        )
        .write(
            "app/models/upload.rb",
            "class Upload < ApplicationRecord\n  LIMIT = 40\n  has_attached_file :photo\n  validates_attachment_content_type :photo, content_type: /\\Aimage\\/.*\\Z/\n  validates_attachment_size :photo, less_than: LIMIT, unless: :huge?\n  validates_attachment_size :photo, in: 1..10.kilobytes, message: \"is no size\", if: -> { huge? }\n\n  def huge?\n    photo_file_name == \"huge.png\"\n  end\nend\n",
        )
        .write(
            "app/models/stray.rb",
            r#"class Stray < ApplicationRecord
  has_attached_file :photo
  validates_attachment_content_type :photo, content_type: ["image/png"], not: ["text/plain"], message: "is no %{attribute}, only %{types}", if: ->(r) { r.photo_file_name == "both" }
  validates_attachment_content_type :photo, content_type: [], if: ->(r) { r.photo_file_name == "any" }
  validates_attachment_size :photo, greater_than: 50, less_than: 40, message: "%{count} of %{min} to %{max}, not %{value}", if: -> { photo_file_name == "size" }
  range_message = "under %{count}"
  validates_attachment_size :photo, less_than: 1..40, message: range_message, if: -> { photo_file_name == "range" }
  validates_attachment :photo, presence: { if: :never? }, if: :missing?

  def never?
    false
  end

  def missing?
    photo_content_type == "none"
  end
end
"#,
        )
        .write(
            "app/models/paper.rb",
            "class Paper < ApplicationRecord\n  has_attached_file :photo\n  validates_attachment :photo, presence: true, content_type: { content_type: [\"application/pdf\", /text/], message: \"is no paper\" }, size: { in: 1..10.kilobytes }\nend\n",
        )
        .write(
            "app/models/remote.rb",
            "class Remote < ApplicationRecord\n  has_attached_file :photo, storage: :s3, bucket: \"b\", s3_host_name: \"h.example.com\", s3_region: \"x\", s3_protocol: \"https\", path: \"k/:id/:style/:filename\"\nend\n",
        )
}

pub(crate) const SCRIPT: &str = r##"def check(what, got, want)
  raise "#{what}: #{got.inspect}, want #{want.inspect}" unless got == want
end
at = Time.utc(2026, 1, 2, 3, 4, 5)
pic = Pic.create!(photo_file_name: "my cat (1).JPG", photo_content_type: "image/jpeg", photo_file_size: 9, photo_updated_at: at)
photo = pic.photo
check "url", photo.url, "/system/pics/photos/000/000/001/original/my%20cat%20%281%29.JPG?1767323045"
check "a style with a format", photo.url(:thumb), "/system/pics/photos/000/000/001/thumb/my%20cat%20%281%29.png?1767323045"
check "without the timestamp", photo.url(:medium, timestamp: false), "/system/pics/photos/000/000/001/medium/my%20cat%20%281%29.JPG"
check "the old way to say so", photo.url(:medium, false), "/system/pics/photos/000/000/001/medium/my%20cat%20%281%29.JPG"
check "html options do nothing", photo.url(:original, { align: "top" }), photo.url
check "path", photo.path(:thumb).end_with?("/public/system/pics/photos/000/000/001/thumb/my cat (1).png"), true
check "columns", [photo.original_filename, photo.content_type, photo.size, photo.updated_at], ["my cat (1).JPG", "image/jpeg", 9, 1767323045]
check "present", [pic.photo?, photo.present?, photo.blank?], [true, true, false]

none = Pic.create!
check "nothing attached", [none.photo.url(:thumb), none.photo.path, none.photo?, none.photo.blank?], ["/images/thumb/missing.png", nil, false, true]

check "asked in the app's code", pic.asks, [false, true, false, true, false, "one", photo.url(:thumb), photo.url(:thumb)]
check "with nothing there", none.asks, [true, false, true, false, false, "none", "/images/thumb/missing.png", "/images/thumb/missing.png"]
check "off a class method", Pic.first_asks, [true, "my cat (1).JPG"]

needed = Pic.new(photo_file_size: 0)
check "presence asks for the file", [needed.valid?, needed.errors.to_a], [false, ["Photo can't be blank"]]
needed.photo_file_name = "a.png"
check "and is met by one", needed.valid?, true

errors = ->(record) { record.valid? ? [] : record.errors.to_a }
upload = ->(type, size, name = "a.png") { Upload.new(photo_file_name: name, photo_content_type: type, photo_file_size: size) }
check "a type that matches", errors.call(upload.call("image/png", 39)), []
check "one that does not", errors.call(upload.call("text/plain", 39)), ["Photo content type is invalid", "Photo is invalid"]
check "an empty type", errors.call(upload.call("", 39)).length, 2
check "no type, no size", errors.call(upload.call(nil, nil)), []
check "a size", errors.call(upload.call("image/png", 40)), ["Photo must be less than 40 Bytes", "Photo file size must be less than 40 Bytes"]
check "under a condition", errors.call(upload.call("image/png", 50, "huge.png")), []
check "with a message", errors.call(upload.call("image/png", 20_480, "huge.png")), ["Photo is no size", "Photo file size is no size"]
paper = ->(**given) { Paper.new(**given) }
check "several at once", errors.call(paper.call(photo_file_name: "a", photo_content_type: "image/png", photo_file_size: 0)), ["Photo content type is no paper", "Photo is no paper", "Photo must be in between 1 Byte and 10 KB", "Photo file size must be in between 1 Byte and 10 KB"]
check "nothing attached", errors.call(paper.call), ["Photo can't be blank"]
check "a good one", errors.call(paper.call(photo_file_name: "a", photo_content_type: "text/csv", photo_file_size: 1)), []

stray = ->(name, type, size) { errors.call(Stray.new(photo_file_name: name, photo_content_type: type, photo_file_size: size)) }
check "allowed and refused each say so", stray.call("both", "text/plain", 1), ["Photo content type is no Photo content type, only image/png", "Photo content type is no Photo content type, only text/plain", "Photo is no Photo content type, only image/png", "Photo is no Photo content type, only text/plain"]
check "an empty list allows all", stray.call("any", "text/plain", 1), []
check "both bounds, in the gem's order", stray.call("size", "a/b", 45), ["Photo 40 Bytes of 50 Bytes to 40 Bytes, not 45", "Photo file size 40 Bytes of 50 Bytes to 40 Bytes, not 45", "Photo 50 Bytes of 50 Bytes to 40 Bytes, not 45", "Photo file size 50 Bytes of 50 Bytes to 40 Bytes, not 45"]
check "a Range's end is the bound", [stray.call("range", "a/b", 39), stray.call("range", "a/b", 40)], [[], ["Photo under 40 Bytes", "Photo file size under 40 Bytes"]]
check "the outer condition is the one", stray.call(nil, "none", 1), ["Photo can't be blank"]

scan = Scan.create!(photo_file_name: "a.tar.gz", photo_updated_at: at)
digest = OpenSSL::HMAC.hexdigest("SHA1", "s", "scans/photos/1/thumb/1767323045")
check "hash, by the environment's secret", scan.photo.url(:thumb, timestamp: false), "/f/#{digest}.gz"
check "a path from the class body's locals", scan.photo.path(:thumb), "/base/photos/thumb/#{digest}.gz"
check "the gem's own default, not application.rb's", Scan.create!.photo.url, "/photos/original/missing.png"

remote = Remote.create!(photo_file_name: "写真.png", photo_updated_at: at)
check "a bucket's URL", remote.photo.url(:thumb), "https://h.example.com/b/k/1/thumb/%E5%86%99%E7%9C%9F.png?1767323045"
"##;
