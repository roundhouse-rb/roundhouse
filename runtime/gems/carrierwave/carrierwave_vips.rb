# frozen_string_literal: true
require "vips"
# carrierwave's `Vips` processing module, ported for the Spinel tree over the `Vips::Image` subset the
# spinel-ruby-vips package carries (and ruby-vips on CRuby). Loaded after `carrierwave.rb`, and only for an app that
# names `CarrierWave::Vips` (`project::apply_gem_packages`): see the header there.
#
# Needs `carrierwave.rb` loaded first, which the tree's boot does.
#
# NOT HERE: the module's other processors (`convert`, `quality`, `resize_and_pad`, …).
module CarrierWave
  # `include CarrierWave::Vips` in an uploader: the gem's processors, each a `process :name => [args]` of the class.
  module Vips
    # The image at the cached file's path, being processed: `custom { |image| … }` replaces it with the block's value,
    # and the result is written back over the file when the builder is done.
    class Builder
      attr_reader :image

      def initialize(path)
        @path = path
        # From the bytes, not the path: libvips caches a file load by its name, so a second processor reading the path
        # the first one wrote would be handed the image as it was before.
        @image = ::Vips::Image.new_from_buffer(File.binread(path), "")
      end

      def resize_to_fit(width, height)
        @image = @image.thumbnail_image(width, height: height, size: :both)
        self
      end

      def resize_to_limit(width, height)
        @image = @image.thumbnail_image(width, height: height, size: :down)
        self
      end

      def resize_to_fill(width, height)
        @image = @image.thumbnail_image(width, height: height, size: :both, crop: :centre)
        self
      end

      def custom
        @image = yield @image
        self
      end

      # Encoded in the file's own format, then written over it: the bytes are already read, so nothing is cut short.
      def write
        File.binwrite(@path, @image.write_to_buffer(File.extname(@path)))
        nil
      end
    end

    def resize_to_fit(width, height)
      vips! { |builder| builder.resize_to_fit(width, height) }
    end

    def resize_to_limit(width, height)
      vips! { |builder| builder.resize_to_limit(width, height) }
    end

    def resize_to_fill(width, height)
      vips! { |builder| builder.resize_to_fill(width, height) }
    end

    # `vips! { |builder| builder.custom { |image| … } }`: the block edits, the file takes the result.
    def vips!
      builder = Builder.new(current_path)
      yield builder
      builder.write
      nil
    rescue ::Vips::Error
      # A file that is not an image makes the record invalid, as in the gem.
      raise ProcessingError, "Failed to manipulate, maybe it is not an image?"
    end
  end
end
