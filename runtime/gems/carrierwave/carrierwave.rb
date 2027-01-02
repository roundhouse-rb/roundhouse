# frozen_string_literal: true
# carrierwave 3.1, ported for the Spinel tree: what an app's uploader and a
# model's `mount_uploader` reach for. The ruby family runs the gem itself.
#
# The gem's shapes this cannot keep, and what stands in for them:
#
# - the uploader's twenty mixins (`extend ClassMethods`, `included`) are one
#   class, `Uploader::Base`, with the class settings read through methods
#   that walk to the superclass (a mixin hook is not a shape Spinel carries);
# - `version :thumb do … end` records the version's name, its `if:`/`unless:`
#   predicate and the processors its block declares (the block runs once, as
#   the class loads, with `process` filing each call under that version); a
#   version is the uploader's own class made with a `version_name`, so it
#   keeps the uploader's `store_dir`, as the gem's subclass does. It is made
#   from the processed original and stored under the original's identifier;
# - `process :a, :b` / `process name: [a, b], if: :pred?` names methods of the
#   uploader, run on the cached file (the original's, or the version's own)
#   with up to four arguments; a processor module such as `Vips` is
#   an ordinary module of that name the uploader includes;
# - the per-version reader (`image.thumb`) is `versions[:thumb]`, written as
#   a method of the uploader by `lower::mount_uploader`;
# - the model's mounted methods are written by `lower::mount_uploader` over
#   `Mounter`, so no `define_method` is needed.
#
# - `include CarrierWave::Vips` is the gem's processing module over the `Vips::Image` the app brings
#   (the spinel-ruby-vips package on this tree, ruby-vips on CRuby): `resize_to_fit`, `resize_to_limit`,
#   `resize_to_fill` and the `vips!` builder with `custom`, each on the cached file's path. It is its own
#   file, `carrierwave_vips.rb`, which the tree loads only for an app that names `CarrierWave::Vips`: Spinel
#   refuses a `Vips::Image` call in a program with no vips package, reachable or not.
#
# As in the gem: an upload the uploader refuses or fails to process makes the record invalid (the lowered model
# asks `integrity_message` and `processing_message`), the cache is emptied as the file is stored, a replaced file is
# deleted once the update commits, and a destroyed record's files with it. A String assigned to the column is never
# a path to read: only the name of a file already in the cache, or the one the record has.
#
# NOT HERE. What an uploader's body can ask for is refused as the app is compiled, by name
# (`lower::mount_uploader::uploader_refusals`): a storage other than `:file`, a processor argument that is not an
# Integer, a Proc condition, `from_version:`, a version block with anything but `process` in it, nested versions,
# `before`/`after` callbacks, the content-type, size and dimension lists, and the `MiniMagick`/`RMagick` modules.
# Nor `remote_*_url` and `Uploader::Base#download!`, or the rest of the `Vips` module's processors
# (`convert`, `quality`, …), which are undefined methods here.
require "fileutils"
require "securerandom"

module CarrierWave
  class UploadError < StandardError
  end

  class IntegrityError < UploadError
  end

  class ProcessingError < UploadError
  end

  class InvalidParameter < UploadError
  end

  # A String handed to `cache!`: a form that is not multipart sends the file's name, and a path from a request must
  # not be opened.
  class FormNotMultipart < UploadError
  end

  class Configuration
    attr_reader :root
    attr_accessor :base_path, :storage, :enable_processing, :cache_dir, :store_dir

    def initialize
      @root = "public"
      @base_path = nil
      @storage = :file
      @enable_processing = true
      @cache_dir = "uploads/tmp"
      @store_dir = "uploads"
    end

    # A String, whatever is given (`Rails.root.join("public")`).
    def root=(value)
      @root = value.to_s
    end
  end

  @configuration = nil

  def self.configuration
    @configuration ||= Configuration.new
  end

  def self.configure
    yield configuration
  end

  def self.root
    configuration.root
  end

  # The file an uploader holds: a path on disk and the name it is known by.
  # `new` takes what the gem's takes that a path or a form upload is:
  # a String path, a Hash of `tempfile:` and `filename:`, or an object
  # with `path` (and `original_filename`).
  class SanitizedFile
    attr_reader :path

    def initialize(file)
      @path = nil
      @original = nil
      if file.is_a?(Hash)
        tempfile = file[:tempfile]
        @path = tempfile.is_a?(String) ? tempfile : tempfile.path
        @original = file[:filename]
      elsif file.is_a?(String)
        @path = file
      elsif file.is_a?(SanitizedFile)
        @path = file.path
        @original = file.original_filename
      else
        @path = file.path
        @original = file.original_filename if file.respond_to?(:original_filename)
      end
    end

    def original_filename
      @original || (@path.nil? ? nil : File.basename(@path))
    end

    # The name with what a file system or a URL would trip on replaced, as the gem's `sanitize_regexp`.
    def filename
      name = original_filename
      return nil if name.nil?
      name = name.tr("\\", "/")
      name = name.split("/").last.to_s
      name = name.gsub(/[^[:word:]\.\-\+]/, "_")
      name = "_#{name}" if name.match?(/\A\.+\z/)
      name = "unnamed" if name.empty?
      name
    end

    def extension
      split_extension(filename.to_s)[1]
    end

    # The name split into its base and its extension, as the gem's (`tar.gz` is one extension, `tar.png` is not).
    def split_extension(name)
      return [$1.to_s, $2.to_s] if name =~ /\A(.+)\.(tar\.([glx]?z|bz2))\z/
      return [$1.to_s, $2.to_s] if name =~ /\A(.+)\.([^\.]+)\z/
      [name, ""]
    end

    # A readable file at the path, as the gem's `to_file`.
    def to_file
      exists? ? File.open(@path, "rb") : nil
    end

    def exists?
      !@path.nil? && File.exist?(@path)
    end

    def empty?
      !exists? || size.zero?
    end

    def size
      exists? ? File.size(@path) : 0
    end

    def read
      File.binread(@path)
    end

    def copy_to(new_path)
      FileUtils.mkdir_p(File.dirname(new_path))
      FileUtils.cp(@path, new_path)
      SanitizedFile.new({ tempfile: new_path, filename: filename })
    end

    def delete
      File.delete(@path) if exists?
    end
  end

  module Uploader
    class Base
      attr_reader :model, :mounted_as, :version_name, :file, :cache_id

      # Class settings: this class's own, else its superclass's.
      def self.storage(kind = nil)
        if kind.nil?
          @storage || (superclass.respond_to?(:storage) ? superclass.storage : :file)
        else
          raise NotImplementedError, "CarrierWave storage #{kind.inspect} is not carried on this target" unless kind == :file
          @storage = kind
        end
      end

      # One processor: the uploader method to call, its arguments, and the predicate that decides whether it runs
      # (`if_method` or `unless_method`, each a method of the uploader given the file, or nil).
      class Processor
        attr_reader :name, :params, :if_method, :unless_method

        def initialize(name, params, if_method, unless_method)
          @name = name
          @params = params
          @if_method = if_method
          @unless_method = unless_method
        end
      end

      # A version's `if:` or `unless:`, as a processor's.
      class VersionCondition
        attr_reader :if_method, :unless_method

        def initialize(if_method, unless_method)
          @if_method = if_method
          @unless_method = unless_method
        end
      end

      def self.processors
        @processors ||= []
      end

      def self.version_processors
        @version_processors ||= {}
      end

      def self.all_processors
        inherited = superclass.respond_to?(:all_processors) ? superclass.all_processors : []
        inherited + processors
      end

      def self.all_version_processors(name)
        inherited = superclass.respond_to?(:all_version_processors) ? superclass.all_version_processors(name) : []
        inherited + (version_processors[name] || [])
      end

      def self.version_conditions
        @version_conditions ||= {}
      end

      def self.version_condition(name)
        own = version_conditions[name]
        return own unless own.nil?
        superclass.respond_to?(:version_condition) ? superclass.version_condition(name) : nil
      end

      def self.version_names
        @version_names ||= []
      end

      # `process :resize_to_fit => [250, 250]`, in the class body or in a `version` block: each Symbol a processor
      # without arguments, each pair of the Hash one with its arguments, all under the call's `if:` or `unless:`.
      def self.process(*args)
        if_method = nil
        unless_method = nil
        args.each do |arg|
          if arg.is_a?(Hash)
            if_method = arg[:if] if arg.key?(:if)
            unless_method = arg[:unless] if arg.key?(:unless)
          end
        end
        # One processor for a name given twice in a call, with the later arguments.
        named = {}
        args.each do |arg|
          if arg.is_a?(Hash)
            arg.each do |name, value|
              next if name == :if || name == :unless
              named[name] = value.is_a?(Array) ? value : [value]
            end
          else
            named[arg] = []
          end
        end
        named.each { |name, params| record_processor(Processor.new(name, params, if_method, unless_method)) }
        nil
      end

      def self.record_processor(processor)
        if @collecting.nil?
          processors << processor
        else
          (version_processors[@collecting] ||= []) << processor
        end
        nil
      end

      def self.version(name, options = {})
        version_names << name unless version_names.include?(name)
        version_processors[name] ||= []
        if options.key?(:if) || options.key?(:unless)
          version_conditions[name] = VersionCondition.new(options[:if], options[:unless])
        end
        @collecting = name
        yield if block_given?
        @collecting = nil
        nil
      end

      def self.all_version_names
        inherited = superclass.respond_to?(:all_version_names) ? superclass.all_version_names : []
        inherited + version_names.reject { |n| inherited.include?(n) }
      end

      def initialize(model = nil, mounted_as = nil, version_name = nil)
        @model = model
        @mounted_as = mounted_as
        @version_name = version_name
        @file = nil
        @cache_id = nil
        @original_filename = nil
        @filename = nil
        @identifier = nil
        @duplicate = 0
        @versions = nil
      end

      def original_filename
        @original_filename
      end

      def root
        CarrierWave.root
      end

      def store_dir
        CarrierWave.configuration.store_dir
      end

      def cache_dir
        CarrierWave.configuration.cache_dir
      end

      def base_path
        CarrierWave.configuration.base_path
      end

      def extension_allowlist
        nil
      end

      def extension_denylist
        nil
      end

      def default_url
        nil
      end

      # What the file is stored under: the upload's own name, as the gem's default. An uploader's own `filename`
      # answers over `original_filename`, which is nil once the file is stored.
      def filename
        @filename
      end

      def full_filename(for_file)
        @version_name.nil? ? for_file : "#{@version_name}_#{for_file}"
      end

      # A file waiting in the cache, not yet stored.
      def cached?
        !@file.nil? && !@cache_id.nil?
      end

      def cache_name
        cached? ? "#{@cache_id}/#{@original_filename}" : nil
      end

      def cache!(new_file)
        return nil if new_file.nil?
        if new_file.is_a?(String) || new_file.class.name == "Pathname"
          raise FormNotMultipart, "You tried to assign a String or a Pathname to an uploader, for security reasons, this is not allowed."
        end
        sanitized = new_file.is_a?(SanitizedFile) ? new_file : SanitizedFile.new(new_file)
        return nil if sanitized.empty?
        check_extension!(sanitized)
        id = CarrierWave.generate_cache_id
        begin
          cache_as(sanitized, id, sanitized.filename.to_s)
        rescue ProcessingError
          # Nothing half made stays behind.
          FileUtils.rm_rf(cache_path(id))
          @file = nil
          @cache_id = nil
          raise
        end
        nil
      end

      # The file copied into the cache and processed, then each version from the result. A version takes the
      # original's cache id.
      def cache_as(source, id, name)
        @cache_id = id
        @identifier = nil
        @original_filename = name
        @filename = name
        @file = source.copy_to(File.join(cache_path(id), cached_filename(name)))
        run_processors
        made = @file
        versions.each { |version, uploader| uploader.cache_as(made, id, name) if version_active?(version) }
        nil
      end

      # The upload a form carries over a failed validation, by its `cache_name`.
      def retrieve_from_cache!(name)
        parts = name.split("/", 2)
        id = parts[0].to_s
        file = parts[1].to_s
        raise InvalidParameter, "invalid cache id" unless id.match?(/\A-?\d+-\d+-\d{4}-\d{4}\z/)
        raise InvalidParameter, "invalid filename" if file.empty? || file.match?(/[^[:word:]\.\-\+]/) || file.match?(/\A\.+\z/)
        raise InvalidParameter, "no such cached file" unless File.exist?(File.join(cache_path(id), cached_filename(file)))
        take_cached(id, file)
        nil
      end

      def take_cached(id, name)
        path = File.join(cache_path(id), cached_filename(name))
        return nil unless File.exist?(path)
        @cache_id = id
        @identifier = nil
        @original_filename = name
        @filename = name
        @file = SanitizedFile.new({ tempfile: path, filename: name })
        versions.each_value { |v| v.take_cached(id, name) }
        nil
      end

      def store!(new_file = nil)
        cache!(new_file) unless new_file.nil?
        return nil unless cached?
        id = @cache_id
        store_as(identifier)
        FileUtils.rm_rf(cache_path(id))
        nil
      end

      # The cached file, and each version's, stored under the original's identifier. The versions' first: an
      # uploader's `store_dir` or `full_filename` may read the cached file.
      def store_as(name)
        return nil unless cached?
        versions.each_value { |v| v.store_as(name) }
        @file = @file.copy_to(File.expand_path(File.join(store_dir.to_s, full_filename(name)), root.to_s))
        @identifier = name
        @original_filename = nil
        @cache_id = nil
        @duplicate = 0
        nil
      end

      def retrieve_from_store!(identifier)
        @file = SanitizedFile.new(File.expand_path(File.join(store_dir.to_s, full_filename(identifier)), root.to_s))
        @identifier = identifier
        versions.each { |version, uploader| uploader.retrieve_from_store!(identifier) if version_active?(version) }
        nil
      end

      def remove!
        @file.delete unless @file.nil?
        versions.each_value { |v| v.remove! }
        FileUtils.rm_rf(cache_path(@cache_id)) if @version_name.nil? && !@cache_id.nil?
        @file = nil
        @cache_id = nil
        @identifier = nil
        nil
      end

      # The name the model's column keeps: the stored file's own, or what the cached one will be stored as.
      def identifier
        return @identifier unless @identifier.nil?
        return nil if @file.nil?
        name = filename
        return name if name.nil? || @duplicate < 2
        parts = name.split(".")
        base = parts[0].to_s.sub(/ ?\(\d+\)\z/, "")
        "#{base}(#{@duplicate})#{name[parts[0].to_s.length..]}"
      end

      # A name none of `taken` has: `a.png` as `a(2).png`, so a replacement does not write over the file it replaces.
      def deduplicate(taken)
        @duplicate = 0
        while taken.include?(identifier) && @duplicate <= taken.length + 1
          @duplicate = @duplicate == 0 ? 2 : @duplicate + 1
        end
        nil
      end

      def path
        @file.nil? ? nil : @file.path
      end

      def current_path
        path
      end

      def size
        @file.nil? ? 0 : @file.size
      end

      def present?
        !blank?
      end

      def blank?
        @file.nil? || !@file.exists?
      end

      def read
        @file.nil? ? nil : @file.read
      end

      # A URL under the root's own directory, `/uploads/…`; a version is its prefixed file.
      def url(*args)
        wanted = args.first
        if wanted.is_a?(Symbol) || wanted.is_a?(String)
          version = versions[wanted.to_sym]
          raise ArgumentError, "Version #{wanted} doesn't exist!" if version.nil?
          return version.url
        end
        return default_url if @file.nil?
        path = File.expand_path(@file.path)
        top = File.expand_path(root.to_s)
        relative = path.start_with?(top) ? path[top.length..].to_s : path
        relative = "/#{relative}" unless relative.start_with?("/")
        relative = encode_path(relative)
        base_path.nil? ? relative : "#{base_path}#{relative}"
      end

      # `{thumb: <the thumb version>}`, each an uploader of this class with a `version_name`.
      def versions
        if @versions.nil?
          @versions = {}
          if @version_name.nil?
            self.class.all_version_names.each do |name|
              @versions[name] = self.class.new(@model, @mounted_as, name)
            end
          end
        end
        @versions
      end

      # Whether the version's `if:` or `unless:` lets it be made from the file held.
      def version_active?(name)
        condition = self.class.version_condition(name)
        return true if condition.nil?
        allowed?(condition.if_method, condition.unless_method)
      end

      def to_s
        url.to_s
      end

      private

      def cache_path(id)
        File.expand_path(File.join(cache_dir.to_s, id), root.to_s)
      end

      def cached_filename(name)
        @version_name.nil? ? name : "#{@version_name}_#{name}"
      end

      def allowed?(if_method, unless_method)
        return false if !if_method.nil? && !call_condition(if_method)
        return false if !unless_method.nil? && call_condition(unless_method)
        true
      end

      # Every byte a URL path does not take as it is, percent-encoded, as the gem's `encode_path`.
      def encode_path(path)
        out = +""
        path.each_char do |c|
          if c.match?(/[A-Za-z0-9\-_.!~*'()\/]/)
            out << c
          else
            c.bytes.each { |b| out << "%" << b.to_s(16).upcase.rjust(2, "0") }
          end
        end
        out
      end

      # The class's processors, or this version's: each a method of the uploader, called on the cached file.
      def run_processors
        return nil unless CarrierWave.configuration.enable_processing
        list = @version_name.nil? ? self.class.all_processors : self.class.all_version_processors(@version_name)
        list.each do |processor|
          call_processor(processor.name, processor.params) if allowed?(processor.if_method, processor.unless_method)
        end
        nil
      end

      # The method a processor or a condition names. A compiled uploader has its own of these two, which write each call
      # out (`lower::mount_uploader`): there a `send` of a name only known at run time takes a stack frame of every
      # method it might reach, more than a request's thread has.
      def call_processor(name, params)
        case params.length
        when 0 then send(name)
        when 1 then send(name, params[0])
        when 2 then send(name, params[0], params[1])
        when 3 then send(name, params[0], params[1], params[2])
        else send(name, params[0], params[1], params[2], params[3])
        end
        nil
      end

      def call_condition(name)
        send(name, @file) ? true : false
      end

      def check_extension!(sanitized)
        ext = sanitized.extension
        allowed = extension_allowlist
        if !allowed.nil? && !lists_extension?(allowed, ext)
          raise IntegrityError, "You are not allowed to upload #{ext.inspect} files, allowed types: #{listed(allowed)}"
        end
        denied = extension_denylist
        if !denied.nil? && lists_extension?(denied, ext)
          raise IntegrityError, "You are not allowed to upload #{ext.inspect} files, prohibited types: #{listed(denied)}"
        end
      end

      # A list's entries, or its one entry, are each a String or a Regexp, matched whole and without case.
      def lists_extension?(list, ext)
        lowered = ext.downcase
        entries(list).any? { |entry| lowered.match?(/\A#{entry}\z/i) }
      end

      def listed(list)
        entries(list).map { |entry| entry.to_s }.join(", ")
      end

      def entries(list)
        list.is_a?(Array) ? list : [list]
      end
    end
  end

  def self.generate_cache_id
    @cache_counter = (@cache_counter || 0) + 1
    count = (@cache_counter % 10_000).to_s.rjust(4, "0")
    salt = SecureRandom.random_number(10_000).to_s.rjust(4, "0")
    "#{Time.now.to_i}-#{SecureRandom.random_number(1_000_000_000_000_000)}-#{count}-#{salt}"
  end

  # One mounted column of one record: `mount_uploader :image, ImageUploader`'s state.
  # The model's lowered methods call this; the column keeps the identifier.
  class Mounter
    attr_reader :column, :integrity_error, :processing_error, :remove

    def initialize(record, column, uploader_class)
      @record = record
      @column = column
      @uploader_class = uploader_class
      @uploader = nil
      @changed = false
      @remove = nil
      # The uploaders whose files the record no longer names, and the ones it stored since the last commit.
      @replaced = []
      @added = []
      @integrity_error = nil
      @processing_error = nil
    end

    def uploader
      if @uploader.nil?
        @uploader = @uploader_class.new(@record, @column)
        stored = @record.read_attribute(@column)
        @uploader.retrieve_from_store!(stored.to_s) unless stored.nil? || stored.to_s == ""
      end
      @uploader
    end

    # An assignment. Nil and "" (a file field left blank) change nothing. A String names a file in the cache, or the
    # one already held; any other empties the column, as in the gem. A refused file leaves the record without one,
    # and invalid.
    def cache(new_file)
      return nil if new_file.nil?
      if new_file.is_a?(String)
        return nil if new_file.strip.empty? || new_file == uploader.identifier
      end
      fresh = @uploader_class.new(@record, @column)
      @integrity_error = nil
      @processing_error = nil
      begin
        if new_file.is_a?(String)
          fresh.retrieve_from_cache!(new_file)
        else
          fresh.cache!(new_file)
        end
      rescue InvalidParameter
        fresh = @uploader_class.new(@record, @column)
      rescue IntegrityError => e
        @integrity_error = e
      rescue ProcessingError => e
        @processing_error = e
      end
      replace(fresh)
    end

    def cache_name
      uploader.cache_name
    end

    # A form's hidden `image_cache`: the upload of the request before, unless this one brought its own.
    def cache_name=(name)
      return nil if name.to_s.strip.empty? || uploader.cached?
      fresh = @uploader_class.new(@record, @column)
      begin
        fresh.retrieve_from_cache!(name.to_s)
      rescue InvalidParameter
        return nil
      end
      replace(fresh)
    end

    def identifier
      stored = @record.read_attribute(@column)
      stored.nil? || stored.to_s == "" ? nil : stored.to_s
    end

    def remove=(value)
      uploader
      @remove = value
    end

    def remove?
      text = @remove.to_s
      !text.strip.empty? && !text.start_with?("0") && !text.end_with?("false")
    end

    # What the record's validation says of the last assignment, "" for nothing.
    def integrity_message
      error = @integrity_error
      error.nil? ? "" : error_text(error.message, "CarrierWave::IntegrityError", "is not of an allowed file type")
    end

    def processing_message
      error = @processing_error
      error.nil? ? "" : error_text(error.message, "CarrierWave::ProcessingError", "failed to be processed")
    end

    # Before save: the column takes the new file's name, or loses the removed one's.
    def write_identifier
      clear if remove?
      return nil unless @changed
      if uploader.cached?
        uploader.deduplicate(@replaced.map { |u| u.identifier })
      end
      @record.write_attribute(@column, uploader.identifier)
      nil
    end

    # After save: the staged file moves from the cache into the store.
    def store!
      return nil unless @changed
      if uploader.cached?
        uploader.store!
        @added << uploader
      end
      @changed = false
      nil
    end

    # After the commit: the files the record no longer names go.
    def committed
      kept = uploader.path
      @replaced.each { |u| u.remove! unless u.path == kept }
      @replaced = []
      @added = []
      @remove = nil
      nil
    end

    # After a rollback: the files stored for it go, and what it replaced stays.
    def rolled_back
      @added.each { |u| u.remove! }
      @replaced = []
      @added = []
      nil
    end

    # After a destroy commits: the record's files go. Its column is left as it is, the row being gone.
    def destroyed
      uploader.remove!
      nil
    end

    def remove!
      uploader.remove!
      @uploader = @uploader_class.new(@record, @column)
      @changed = false
      @record.write_attribute(@column, nil)
      nil
    end

    # The mounter of `record`, a `dup` of this one's: a copy of the file staged for it, and no stored name.
    def for_dup(record)
      held = uploader
      copy = Mounter.new(record, @column, @uploader_class)
      record.write_attribute(@column, nil)
      copy.stage_copy(held.path) if held.present?
      copy
    end

    def stage_copy(path)
      cache({ tempfile: path, filename: File.basename(path) })
    end

    private

    def replace(fresh)
      held = @uploader
      held = uploader if held.nil?
      if held.cached?
        held.remove!
      elsif !held.path.nil?
        @replaced << held
      end
      @uploader = fresh
      @changed = true
      nil
    end

    def clear
      replace(@uploader_class.new(@record, @column))
      @remove = nil
    end

    def error_text(message, class_name, default)
      message.empty? || message == class_name ? default : message
    end
  end
end
