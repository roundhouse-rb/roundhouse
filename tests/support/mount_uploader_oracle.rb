# What the real carrierwave gem does with the same app and script (`mount_uploader_lifecycle.rb`), over the real
# ActiveRecord: the output the compiled tree's is held to. Only what the script takes from the emitted tree is stood in for.
gem "carrierwave", "3.1.4"
require "logger"
require "active_record"
require "action_controller"
require "action_dispatch"
require "carrierwave"
require "carrierwave/orm/activerecord"
# What the gem's Railtie does in an app.
I18n.load_path += Dir[File.join(Gem.loaded_specs["carrierwave"].full_gem_path, "lib/carrierwave/locale/*.yml")]
ActiveRecord::Base.establish_connection(adapter: "sqlite3", database: ":memory:")
ActiveRecord::Schema.verbose = false
ActiveRecord::Schema.define { create_table("images") { |t| t.string "image" } }

class ApplicationRecord < ActiveRecord::Base
  primary_abstract_class
end

# The emitted `errors` is the list of messages.
class ActiveModel::Errors
  def join(separator) = full_messages.join(separator)
end

# The emitted tree's upload is made from the bytes of a part, not from the Tempfile Rack writes them to.
class PartUpload < ActionDispatch::Http::UploadedFile
  def initialize(bytes, name, type)
    file = Tempfile.new("part")
    file.write(bytes)
    file.rewind
    super(tempfile: file, filename: name, type: type)
  end
end
ActionDispatch::Http.send(:remove_const, :UploadedFile)
ActionDispatch::Http.const_set(:UploadedFile, PartUpload)

# The emitted params class of `params.require(:image).permit(…)`, and the two methods that take it.
module ImageParams
  def self.from_raw(params)
    ActionController::Parameters.new(params).require("image").permit(:image, :image_cache, :remove_image)
  end
end
module TakesImageParams
  def self.included(base) = base.extend(ClassMethods)
  def update_from_image_params(params) = update(params)
  module ClassMethods
    def from_params(params) = new(params)
  end
end
ApplicationRecord.include(TakesImageParams)
