# frozen_string_literal: true

# In place of upstream's helper, which loads the gem: Active Record is the real one, since the specs rebuild their model
# as they run, and the attachments are runtime/gems/paperclip.
require "active_record"
require "active_support/all"
require "logger"
require "marcel"
require "openssl"
require "pathname"
require "tempfile"

ROOT = Pathname(File.expand_path("..", __dir__))
FIXTURES_DIR = File.join(__dir__, "support/fixtures")

require File.join(__dir__, "support/fake_rails")
Rails = FakeRails.new("test", ROOT.join("tmp"))

module ActiveStorage
  def self.content_type_for_filename(name) = Marcel::MimeType.for(name: name.to_s)
end

module ActionDispatch
  module Http
    class UploadedFile; end
  end
end

ActiveRecord::Base.establish_connection(adapter: "sqlite3", database: ":memory:")
ActiveRecord::Migration.verbose = false

runtime = File.join(ENV.fetch("UPSTREAM_SUITE_RUNTIME"), "gems/paperclip")
load File.join(runtime, "paperclip.rb")
load File.join(runtime, "storing.rb")

module Paperclip
  class Attachment
    def self.default_options = (@spec_options ||= DEFAULT_OPTIONS.dup).tap { |options| self.defaults = options }
  end

  def self.reset_duplicate_clash_check! = nil

  # What `src/ingest/paperclip.rs` writes for a declaration, made as the class body runs.
  module Glue
    def self.included(base) = base.extend(Declarations)

    module Declarations
      def schema_columns = column_names.map(&:to_sym)
      def do_not_validate_attachment_file_type(*) = nil

      def has_attached_file(name, options = {})
        define_method(name) { (@spec_attachments ||= {})[name] ||= Attachment.new(name.to_s, self, options) }
        define_method("#{name}?") { send(name).file? }
        define_method("#{name}=") do |upload|
          send(name).stage(upload)
          send(name).process if errors.empty?
        end
        validate { send(name).failures.each { |failure| errors.add(name, failure) } }
        after_save { send(name).save }
        before_destroy { send(name).queue_deletes }
        after_commit(on: :destroy) { send(name).flush_deletes }
      end
    end
  end
end

module ImageMagickTestHelper
  def imagemagick_identify_command = "identify"
end

Dir[File.join(__dir__, "support/**/*.rb")].sort.each { |file| require file }

# What a model answers of itself and this stand-in for one does not.
class FakeModel
  def self.schema_columns = %i[avatar_file_name avatar_file_size avatar_updated_at avatar_content_type avatar_fingerprint]
  def [](column) = public_send(column)
  def []=(column, value)
    public_send("#{column}=", value)
  end
end

RSpec.configure do |config|
  [Assertions, ModelReconstruction, TestData, Reporting, ImageMagickTestHelper].each { |mod| config.include mod }
  config.before(:all) { rebuild_model }
end
