# frozen_string_literal: true
require "digest"
require "fileutils"
require "open3"
require "securerandom"
require "stringio"
require "tempfile"
# kt-paperclip's writing side for files kept on this machine: `record.photo = file` sets the columns and makes the
# styles, the save writes them, and a file that was replaced, cleared or destroyed goes with the save or the commit.
# The bytes are held, not temporary files; ImageMagick's `convert` and `identify` make the styles, as in the gem.
module Paperclip
  class Error < StandardError
  end

  module Errors
    class NotIdentifiedByImageMagickError < Paperclip::Error
    end

    class CommandNotFoundError < Paperclip::Error
    end
  end

  class AdapterRegistry
    class NoHandlerError < Paperclip::Error
    end
  end

  # What an assignment reads of the file it is given.
  class Source
    attr_reader :name, :data, :content_type

    alias original_filename name

    def size
      @data.bytesize
    end

    # What `Paperclip.io_adapters.for(photo)` is asked for.
    def read
      @io ||= StringIO.new(@data)
      @io.read.to_s
    end

    def rewind
      @io = nil
      0
    end

    # Written only when asked for: the bytes are held, and a file is for a reader that opens one by name.
    def path
      if @tempfile.nil?
        kept = Tempfile.new(["paperclip", File.extname(@name)])
        kept.binmode
        kept.write(@data)
        kept.flush
        @tempfile = kept
      end
      @tempfile.path.to_s
    end

    def initialize(name, data, content_type)
      @name = name
      @data = data
      @content_type = content_type
    end

    def self.of(file)
      if file.is_a?(Attachment)
        return Source.new(file.original_filename.to_s, file._original_data, file.content_type.to_s)
      end
      name = ""
      data = ""
      if file.is_a?(ActionDispatch::Http::UploadedFile)
        name = file.original_filename.to_s
        data = file.read.to_s
      elsif file.is_a?(StringIO)
        name = file.respond_to?(:original_filename) ? file.original_filename.to_s : "data"
        file.rewind
        data = file.read.to_s
      elsif file.is_a?(File) || file.is_a?(Tempfile)
        name = file.respond_to?(:original_filename) ? file.original_filename.to_s : File.basename(file.path.to_s)
        data = File.binread(file.path.to_s)
      else
        raise AdapterRegistry::NoHandlerError, "No handler found for #{file.inspect}"
      end
      data = data.b
      Source.new(name, data, Paperclip.detect(name, data))
    end
  end

  # `Paperclip.io_adapters.for(file)`: a file's bytes, name and type, wherever it is kept.
  class IoAdapters
    def for(target, _options = {})
      Source.of(target)
    end
  end

  def self.io_adapters
    @io_adapters ||= IoAdapters.new
  end

  EMPTY_TYPE = "inode/x-empty"

  # The kinds told by their first bytes, as Marcel's table has them.
  def self.kind_of_bytes(data)
    return "image/png" if data.start_with?("\x89PNG".b)
    return "image/jpeg" if data.start_with?("\xFF\xD8\xFF".b)
    return "image/gif" if data.start_with?("GIF87a".b) || data.start_with?("GIF89a".b)
    return "image/bmp" if data.start_with?("BM".b)
    return "image/tiff" if data.start_with?("II*\x00".b) || data.start_with?("MM\x00*".b)
    return "application/pdf" if data.start_with?("%PDF-".b)
    return "image/webp" if data.start_with?("RIFF".b) && data.byteslice(8, 4) == "WEBP".b
    return "video/mp4" if data.byteslice(4, 4) == "ftyp".b
    ""
  end

  # The type of what is in the file: its bytes' where they tell, else its name's. Not the one the browser sent.
  def self.detect(name, data)
    return EMPTY_TYPE if data.empty?
    kind = kind_of_bytes(data)
    return kind unless kind == ""
    named = ActiveStorage.content_type_for_filename(name)
    return named unless named == "application/octet-stream"
    found = _run(["file", "-b", "--mime", "-"], data).split(/[:;\s]+/).first.to_s
    found == "" ? named : found
  end

  # The answer of a command given `data`, "" where it fails.
  def self._run(command, data)
    out, _err, status = Open3.capture3(*command, stdin_data: data, binmode: true)
    status.success? ? out : ""
  rescue Errno::ENOENT
    ""
  end

  # ImageMagick 7 may come without the old names.
  def self._magick(command, arguments, data)
    begin
      return Open3.capture3(*([command] + arguments), stdin_data: data, binmode: true)
    rescue Errno::ENOENT
      command = command == "convert" ? "magick" : "magick " + command
    end
    begin
      Open3.capture3(*(command.split(" ") + arguments), stdin_data: data, binmode: true)
    rescue Errno::ENOENT
      raise Errors::CommandNotFoundError, "Could not run the `#{command}` command. Please install ImageMagick."
    end
  end

  class Attachment
    def assign(file)
      stage(file)
      process
      self
    end

    # The assignment up to its styles, which a record's writer makes once its checks of the file pass.
    def stage(file)
      @staged = false
      return self if file.is_a?(String) && file.empty?
      source = file.nil? || (file.is_a?(Attachment) && !file.file?) ? nil : Source.of(file)
      unless @instance.class.schema_columns.include?("#{@column}_file_name".to_sym)
        raise Paperclip::Error, "#{@instance.class} model missing required attr_accessor for '#{@column}_file_name'"
      end
      clear
      return self if source.nil?
      _queued["original"] = source.data
      @given_name = source.name.gsub(%r{[/:]}, "_")
      @waiting = {}
      @converted = ""
      _write("file_name", source.name.gsub(%r{[&$+,/:;=?@<>\[\]\{\}|\\^~%# ]}, "_"))
      _write("content_type", source.content_type.strip)
      _write("file_size", source.data.bytesize)
      _write("fingerprint", Digest::MD5.hexdigest(source.data))
      now = Time.now
      _write("created_at", now) if _read("created_at").nil?
      _write("updated_at", now)
      @dirty = true
      @spoofed = _spoofed?(source)
      @staged = true
      self
    end

    # Makes the styles, once the record's own checks of the file pass.
    def process
      # Not for a file already made into its styles: an empty field assigned after it changes nothing.
      return nil unless @staged && dirty? && _queued.key?("original")
      return nil if @spoofed && @options[:validate_media_type] != false
      @staged = false
      _make_styles
      @waiting = {}
      if styles.key?(:original)
        _write("file_size", _queued["original"].bytesize)
        _write("fingerprint", Digest::MD5.hexdigest(_queued["original"]))
      end
      nil
    end

    def dirty?
      @dirty ? true : false
    end

    # The files go with the next save, the columns now.
    def clear
      queue_deletes
      @queued = {}
      @waiting = {}
      @failures = []
      @spoofed = false
      nil
    end

    def destroy
      clear
      save
    end

    def save
      flush_deletes unless @options[:keep_old_files]
      _queued.each { |style, data| s3? ? _put_object(style, data) : _put_file(path(style).to_s, data) }
      @queued = {}
      @waiting = {}
      @dirty = false
      true
    end

    # Empty folders above the file go too, up to the first that holds something.
    def flush_deletes
      _deletes.uniq.each do |file|
        if s3?
          _delete_object(file)
        else
          _remove(file)
          _prune(File.dirname(file))
        end
      end
      @deletes = []
      nil
    end

    # What the record's validation adds: a file that is not what its name says, a style that could not be made.
    def failures
      found = (@failures || []).dup
      found.unshift("has contents that are not what they are reported to be") if @spoofed && dirty? && @options[:validate_media_type] != false
      found
    end

    # What the next save writes, by style. The same objects until the queue changes, so a read goes on where the last one stopped.
    def queued_for_write
      _queued.each do |style, data|
        name = @given_name.to_s
        name = File.basename(name, ".*") + "." + _extension(style) unless style == "original"
        _waiting[style.to_sym] ||= Source.new(name, data, Paperclip.detect(name, data))
      end
      _waiting
    end

    def _waiting
      @waiting ||= {}
    end

    def _waiting_size
      waiting = _queued["original"]
      waiting.nil? ? nil : waiting.bytesize
    end

    # Another record takes a file not saved yet too.
    def _original_data
      _queued["original"] || (s3? ? _get_object(:original) : File.binread(path(:original).to_s))
    end

    def _put_file(to, data)
      FileUtils.mkdir_p(File.dirname(to))
      # Not in place, where a server may read half of it, nor under a name made of its own, which may be as long as names go.
      part = File.join(File.dirname(to), ".#{SecureRandom.hex(16)}")
      begin
        File.binwrite(part, data)
        File.chmod(0o666 & ~File.umask, part)
        File.rename(part, to)
      ensure
        _remove(part)
      end
      nil
    end

    # `s3.rb` answers these for an app that keeps some attachment in a bucket.
    def _put_object(_style, _data)
      raise NotImplementedError, "Paperclip's S3 storage is not in this program"
    end

    def _get_object(_style)
      raise NotImplementedError, "Paperclip's S3 storage is not in this program"
    end

    def _delete_object(_key)
      raise NotImplementedError, "Paperclip's S3 storage is not in this program"
    end

    def _queued
      @queued ||= {}
    end

    def _deletes
      @deletes ||= []
    end

    # The record's columns go at once, but `created_at`, for a destroy too: a rolled back one leaves them empty.
    def queue_deletes
      return nil unless file?
      unless @options[:preserve_files]
        (["original"] + styles.keys.map { |style| style.to_s }).uniq.each do |style|
          file = path(style).to_s
          _deletes << file if exists?(style)
        end
      end
      ["file_name", "content_type", "file_size", "fingerprint", "updated_at"].each { |column| _write(column, nil) }
      nil
    end

    # Another process may have deleted it first.
    def _remove(file)
      File.delete(file) if File.exist?(file)
      nil
    rescue Errno::ENOENT
      nil
    end

    # Folders above a deleted file, as far as they are empty and may be removed: what stays is no failure.
    def _prune(folder)
      while Dir.exist?(folder) && Dir.empty?(folder)
        Dir.rmdir(folder)
        folder = File.dirname(folder)
      end
      nil
    rescue SystemCallError
      nil
    end

    def _write(attribute, value)
      column = "#{@column}_#{attribute}".to_sym
      @instance[column] = value if @instance.class.schema_columns.include?(column)
      nil
    end

    # The bytes' kind against the kind the name stands for; a name with no extension is not doubted.
    def _spoofed?(source)
      return true if source.content_type == EMPTY_TYPE
      extension = File.extname(source.name).downcase
      return false if extension == ""
      named = ActiveStorage.content_type_for_filename(source.name)
      # A name that stands for no type at all stands for none the bytes could be.
      return true if named == "application/octet-stream" && extension != ".bin"
      named.split("/").first != source.content_type.split("/").first
    end

    # `original`'s own style comes first, and the others are made from what it leaves.
    def _make_styles
      names = styles.keys.map { |style| style.to_s }
      (names.select { |name| name == "original" } + names.reject { |name| name == "original" }).each do |name|
        begin
          format = _extension(name)
          _queued[name] = _thumbnail(_queued["original"], styles[name.to_sym].geometry.to_s, format)
          @converted = format if name == "original"
        rescue Errors::NotIdentifiedByImageMagickError => e
          @failures << e.message
        end
      end
      nil
    end

    def _thumbnail(data, geometry, format)
      said, _err, status = Paperclip._magick("identify", ["-format", "%wx%h,%[exif:orientation],%m", "-[0]"], data)
      raise Errors::NotIdentifiedByImageMagickError, "Could not identify image size" if said == "" || !status.success?
      size, orientation, kind = said.split(",")
      # Every frame of a GIF that stays one, else the first alone.
      moving = kind == "GIF" && ["gif", ""].include?(format.downcase)
      arguments = moving ? ["-", "-coalesce", "-auto-orient"] : ["-[0]", "-auto-orient"]
      arguments += _transformation(size.to_s, orientation.to_i, geometry)
      arguments += ["-layers", "optimize"] if moving
      made, trouble, done = Paperclip._magick("convert", arguments + ["#{format}:-"], data)
      raise Paperclip::Error, "There was an error processing the thumbnail for #{_read("file_name")}:\n" + trouble unless done.success?
      made
    end

    # `64x64#` fills the box and cuts what is over; any other geometry is ImageMagick's own, and none keeps the size.
    def _transformation(size, orientation, geometry)
      asked = geometry.strip.match(/\b(\d*)x?(\d*)\b(?:,(\d?))?(@>|>@|[><#@%^!])?/i)
      return [] if asked.nil?
      wide = asked[1].to_i
      high = asked[2].to_i
      unless geometry.end_with?("#")
        scale = (wide > 0 ? wide.to_s : "") + (high > 0 ? "x#{high}" : "") + asked[4].to_s
        return scale == "" ? [] : ["-resize", scale]
      end
      width, height = size.split("x").map { |side| side.to_f }
      width, height = height, width if [5, 6, 7, 8].include?(orientation)
      across = wide / width
      down = high / height
      if down <= across
        return ["-resize", "#{wide}x", "-crop", "#{wide}x#{high}+0+#{((height * across - high) / 2).to_i}", "+repage"]
      end
      ["-resize", "x#{high}", "-crop", "#{wide}x#{high}+#{((width * down - wide) / 2).to_i}+0", "+repage"]
    end
  end
end
