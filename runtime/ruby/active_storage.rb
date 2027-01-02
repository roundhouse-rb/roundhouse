# frozen_string_literal: true
# Active Storage — what a `has_one_attached` reader hands back, the
# blob it points at, and the identity "variant" of that blob.
#
# Sits beside `ActionText::Content` and for the same reason: the
# proxy has no table, so it is framework Ruby rather than a
# synthesized model. The ROWS (`active_storage_attachments`,
# `active_storage_blobs`) are read and written here with raw SQL
# through the adapter, the way `Relation` itself composes.
#
# # Three halves, and where each lives
#
# Active Storage is three things: attachment ROWS (which record, which
# blob, under which name), BLOBS (bytes in a service), and VARIANTS
# (derivatives produced by an image processor).
#
# * ROWS are fully modeled here, in the shared runtime: `attached?`,
#   `filename`, `content_type`, `attach`, `purge`, and the preload the
#   batch loader drives.
# * BLOB BYTES go through `ActiveStorage::Service`, whose methods here
#   RAISE: the shared runtime does no file I/O anywhere (grep it), so
#   a storage service is a per-target seam. The ruby family reopens the
#   class with a disk service (`runtime/spinel/active_storage_disk.rb`)
#   under Rails' own `storage/files/<xx>/<yy>/<key>` layout. `Blob
#   .create_and_upload!` and `Attached#attach` write the ROW here and
#   hand the bytes to the service, so a target that has one gets the
#   whole feature and a target that has none fails at the one named
#   seam.
# * VARIANTS are Rails' `VariantWithRecord`: the ROWS
#   (`active_storage_variant_records` + the record's `image`
#   attachment) are modeled here, the PIXELS are a per-target seam.
#   `has_one_attached :logo do |attachable| attachable.variant :large,
#   resize_to_limit: [512, 512], format: :png end` is lowered into the
#   proxy's constructor as `Variation` values; `variant(:large)`
#   answers a `VariantWithRecord` over the blob and that variation, and
#   `.processed` finds the variant record or makes one — downloading
#   the original, handing it to `Processor.transform`, uploading the
#   result as a blob of its own. `Processor` RAISES in the shared
#   runtime (it decodes and encodes images); the ruby family reopens it
#   over ruby-vips (`runtime/spinel/active_storage_processor.rb`), and
#   a tree without that reopen fails at the one named seam rather than
#   serving the original as its own thumbnail. `variable?` is Rails'
#   content-type question (can a variant be MADE from this), answered
#   from `variable_content_types`, so an image goes down the image
#   path and a PDF down the link path exactly as in Rails.
#   `preview` (a poster frame for a video, a page for a PDF) has no
#   previewer — there is no still to serve — so it raises, and
#   `previewable?` is false so no view reaches it.
#
# # The reader never returns nil
#
# Rails' `record.logo` is an `Attached::One` proxy whether or not
# anything is attached, which is why app code writes `logo.attached?`
# and `logo.variable?` without a nil guard. The reader keeps that
# contract by always constructing one of these.
module ActiveStorage
  # Rails' default `config.active_storage.variable_content_types`: the
  # image types a processor could make a variant from. A content-type
  # question, not a bytes question, which is why it can be answered
  # here. An app that trims the list in an initializer (campfire drops
  # bmp/ico/psd, whose loaders it does not trust) has the trim lifted
  # onto its `Rails::Application` reopen at ingest, and `variable?`
  # honours it: a bmp avatar falls back to initials here as it does
  # there.
  def self.default_variable_content_types
    ["image/png", "image/gif", "image/jpeg", "image/tiff", "image/bmp",
     "image/vnd.adobe.photoshop", "image/vnd.microsoft.icon", "image/webp",
     "image/avif", "image/heic", "image/heif"]
  end

  def self.variable_content_types
    excluded = Rails.application.active_storage_excluded_content_types
    out = []
    default_variable_content_types.each do |t|
      out << t unless excluded.include?(t)
    end
    out
  end

  def self.variable_content_type?(content_type)
    variable_content_types.include?(content_type)
  end

  # Rails' `ActiveStorage.paths` — executable locations for previewers /
  # analyzers (`:ffmpeg`, `:ffprobe`, `:mutool`). Default `{}` means
  # PATH lookup. Tests and config assign `paths[:ffmpeg] = "/bin/…"`.
  def self.paths
    @paths = {} if @paths.nil?
    @paths
  end

  def self.paths=(value)
    @paths = value
    value
  end

  # Rails' `config.active_storage.video_preview_arguments` — the ffmpeg
  # argv fragment after `-i <path>`. Default matches the filter the
  # ruby-family poster reopen draws with; an initializer override
  # (campfire adds `gte(t,5)`) is lifted onto the Application reopen
  # at ingest. Suite pins and `Previewer.poster` both read this.
  def self.video_preview_arguments
    Rails.application.active_storage_video_preview_arguments
  end

  # The `-vf` filter expression peeled from `video_preview_arguments`.
  # One Rails knob, one Application override; the poster reopen takes
  # this alone (it already passes `-frames:v` / `-f image2`).
  # Falls back to the framework default filter when the argv has no
  # quoted `-vf` value — never feeds the whole argv into `-vf`.
  def self.video_preview_vf_filter
    args = video_preview_arguments
    default = "select=eq(n\\,0)+eq(key\\,1)+gt(scene\\,0.015),loop=loop=-1:size=2,trim=start_frame=1"
    # Match `-vf` as a whole option (not a prefix of `-vframes`).
    i = 0
    found = nil
    while i < args.length
      j = args.index("-vf", i)
      if j.nil?
        break
      end
      before_ok = j == 0 || args[j - 1] == " "
      after = args[j + 3]
      after_ok = after.nil? || after == " " || after == "'" || after == "\""
      if before_ok && after_ok
        found = j
        break
      end
      i = j + 1
    end
    if found.nil?
      return default
    end
    rest = args[(found + 3)..-1].to_s
    while rest.start_with?(" ")
      rest = rest[1..-1].to_s
    end
    quote = rest[0]
    if quote != "'" && quote != "\""
      return default
    end
    body = rest[1..-1].to_s
    j = body.index(quote)
    if j.nil?
      return default
    end
    body[0...j]
  end

  # Rails' `config.active_storage.previewers` — class list used for
  # identity checks (`assert_includes ActiveStorage.previewers, …`).
  # Default is the video previewer only (RH does not ship PDF
  # previewers). A VideoPreviewer → replacement map on the Application
  # reopen (campfire: TimeLimitedVideoPreviewer) is lifted at ingest.
  def self.previewers
    Rails.application.active_storage_previewers
  end

  # Marcel's answers for the formats a variation can name, so the
  # variant blob's `content_type` column is what Rails would write.
  def self.content_type_for_format(format)
    f = format.downcase
    if f == "png"
      "image/png"
    elsif f == "jpg" || f == "jpeg"
      "image/jpeg"
    elsif f == "gif"
      "image/gif"
    elsif f == "webp"
      "image/webp"
    elsif f == "avif"
      "image/avif"
    else
      "application/octet-stream"
    end
  end

  # The format a variant keeps when its variation names none: a web
  # image's own (Rails' `web_image_content_types` — png, jpeg, gif,
  # webp), and PNG for anything else (tiff, bmp, heic, …) — Rails'
  # `default_variant_format`.
  def self.format_for_content_type(content_type)
    if content_type == "image/png"
      "png"
    elsif content_type == "image/jpeg"
      "jpg"
    elsif content_type == "image/gif"
      "gif"
    elsif content_type == "image/webp"
      "webp"
    else
      "png"
    end
  end

  # The filename without its extension — Rails' `Filename#base`, which
  # names a variant "<base>.<format>".
  def self.filename_base(filename)
    dot = filename.rindex(".")
    dot.nil? || dot == 0 ? filename : filename[0, dot].to_s
  end

  # Marcel's filename half when `attach(io:, filename:)` omits
  # `content_type:` — the MIME registry by extension, else octet-stream.
  # Byte sniffing stays with `ImageAnalyzer` after the bytes exist.
  def self.content_type_for_filename(filename)
    ext = Filename.new(filename).extension_without_delimiter
    looked = Mime::Type.lookup_by_extension(ext)
    looked.nil? ? "application/octet-stream" : looked.to_s
  end

  # Where the blob's file lives, keyed by the blob's `key` column.
  #
  # Every method RAISES: no storage service is modeled in the shared
  # runtime, and a plausible answer (an empty string for `download`, a
  # path nothing wrote to) would be a page that renders a broken image
  # — the failure that looks like success. The ruby family reopens this
  # class with a disk implementation; the methods stay the contract.
  #
  # A class rather than a module because `Blob.service` is a SINGLETON
  # in Rails and app code chains off it (`ActiveStorage::Blob.service
  # .path_for(key)`); keeping the shape means the call site needs no
  # rewrite when a real service is present.
  class Service
    def path_for(key)
      raise NotImplementedError,
            "ActiveStorage::Service#path_for: no storage service on this " \
            "target — the shared runtime does no file I/O"
    end

    def upload(key, data)
      raise NotImplementedError,
            "ActiveStorage::Service#upload: no storage service on this " \
            "target — the shared runtime does no file I/O"
    end

    def download(key)
      raise NotImplementedError,
            "ActiveStorage::Service#download: no storage service on this " \
            "target — the shared runtime does no file I/O"
    end

    def delete(key)
      raise NotImplementedError,
            "ActiveStorage::Service#delete: no storage service on this " \
            "target — the shared runtime does no file I/O"
    end

    def exist?(key)
      raise NotImplementedError,
            "ActiveStorage::Service#exist?: no storage service on this " \
            "target — the shared runtime does no file I/O"
    end
  end

  # The image processor behind `VariantWithRecord#processed`: the
  # original's bytes and content type in, the variant's bytes out, under
  # the variation's resize and format. RAISES here for the reason
  # `Service` does — decoding an image is not something the shared
  # runtime can do, and answering the original's bytes would serve an
  # upload at full size under a thumbnail's name, the failure that
  # looks like success. The ruby family reopens it over ruby-vips
  # (`runtime/spinel/active_storage_processor.rb`), a spin package on
  # the spinel tree and the gem on the CRuby one, with the same subset
  # surface on both.
  class Processor
    def self.transform(data, content_type, variation)
      raise NotImplementedError,
            "ActiveStorage::Processor.transform: no image processor on this " \
            "target — variants need ruby-vips (see spin.toml / Gemfile)"
    end
  end

  # Rails' generic Active Storage exception base (`activestorage/errors.rb`).
  # Concrete errors hang off this so `rescue ActiveStorage::Error` matches.
  class Error < StandardError
  end

  # The remaining exceptions in Rails 8.1's active_storage/errors.rb.
  class InvariableError < Error
  end

  class UnpreviewableError < Error
  end

  class UnrepresentableError < Error
  end

  class IntegrityError < Error
  end

  class FileNotFoundError < Error
  end

  class InvalidKeyError < Error
  end

  # Rails' `ActiveStorage::PreviewError` — raised when a previewer cannot
  # draw a poster (ffmpeg failed, timed out, …). Apps and railties rescue
  # or raise it; campfire's `TimeLimitedVideoPreviewer` raises it when
  # the wall-clock limit trips. Parent is `Error`, not bare StandardError,
  # matching Rails.
  class PreviewError < Error
  end

  # Nested exceptions keep their Rails owners as well as their parents.
  class Service
    class GCSService < Service
      class MetadataServerError < ActiveStorage::Error
      end

      class MetadataServerNotFoundError < ActiveStorage::Error
      end
    end
  end

  module Transformers
    class Transformer
    end

    class ImageProcessingTransformer < Transformer
      class UnsupportedImageProcessingMethod < StandardError
      end

      class UnsupportedImageProcessingArgument < StandardError
      end
    end
  end

  class Analyzer
    def self.accept?(_blob)
      false
    end

    class NullAnalyzer < Analyzer
      def self.accept?(_blob)
        true
      end
    end
  end

  # The video previewer's swap point. Drawing is the class-side
  # `Previewer.poster` (ffmpeg on the ruby family); Rails' instance API
  # lives under the nested `VideoPreviewer` so an app can subclass it
  # (`TimeLimitedVideoPreviewer < ActiveStorage::Previewer::VideoPreviewer`)
  # without a NameError at boot. The shared `poster` raises, as
  # `Processor` does: nothing here can run a program, and answering
  # the video's own bytes as its poster would put them in an `<img>`.
  # The ruby family reopens `poster` over ffmpeg
  # (`runtime/spinel/active_storage_previewer.rb`), the same command
  # Rails runs; a tree without ffmpeg raises there the way Rails does.
  class Previewer
    # The PNG poster frame of the video stored at `path`.
    def self.poster(path)
      raise NotImplementedError,
            "ActiveStorage::Previewer.poster: no previewer on this target — " \
            "a video poster needs ffmpeg"
    end

    # Not through Tempfile: requiring it compiles the library into every Spinel tree, whose unused IO forwards Spinel refuses.
    def open_tempfile
      dir = ENV["TMPDIR"].to_s
      dir = "/tmp" if dir.empty?
      path = dir.chomp("/") + "/ActiveStorage-" + Process.pid.to_s + "-" + Process.clock_gettime(Process::CLOCK_MONOTONIC).to_s
      # Not "w+" with the umask's mode: Tempfile's exclusive, owner-only create keeps other users of a shared TMPDIR out.
      file = File.open(path, "wx+", 0o600)
      begin
        yield file
      ensure
        # Not one ensure: a close that raises (a full disk's flush) would leave the file behind.
        begin
          file.close
        ensure
          File.delete(path) if File.exist?(path)
        end
      end
    end
    private :open_tempfile

    # Rails' `ActiveStorage::Previewer::VideoPreviewer`. This base class
    # exists so `class TimeLimitedVideoPreviewer < …::VideoPreviewer`
    # (and `config.active_storage.previewers` identity checks against
    # that constant) resolve. Poster drawing on this runtime goes
    # through `Previewer.poster`, not the Rails instance `capture` path.
    #
    # Override `preview_timeout` to cap the class-side poster (seconds),
    # or define `TIME_LIMIT` on the subclass — the spinel poster reads
    # either (campfire's TimeLimitedVideoPreviewer + suite stub_const).
    class VideoPreviewer < Previewer
      def self.preview_timeout
        nil
      end
    end
  end

  # Rails' `ActiveStorage::Preview`: a still of a previewable blob (a
  # video here), stored as the blob's OWN `preview_image` attachment —
  # `has_one_attached :preview_image` on the Blob in Rails, the same
  # attachments row shape here (`record_type` "ActiveStorage::Blob",
  # `name` "preview_image") — and served as a VARIANT of that image
  # under the transformations the caller asked for (`preview(format:
  # :webp, resize_to_limit: [w, h])`).
  #
  # `processed` is Rails' find-or-create: the poster is drawn once,
  # `Previewer.poster` → `Blob.create_and_upload!` → the attachment row,
  # and every later `preview` of the blob finds it attached. `url` is
  # the representation route on the ORIGINAL blob with the variation,
  # exactly where `url_for(preview)` points in Rails; serving it draws
  # and transforms on demand, so building the URL does not.
  class Preview
    class UnprocessedError < StandardError
    end

    def initialize(blob, variation)
      @blob = blob
      @variation = variation
    end

    def blob
      @blob
    end

    def variation
      @variation
    end

    # The poster, as the blob's `preview_image` attachment.
    def image
      b = @blob
      Attached.new("ActiveStorage::Blob", b.nil? ? 0 : b.id, "preview_image", [])
    end

    def processed?
      image.attached?
    end

    # Rails: the frame, then the variant of it this preview names
    # (`variant.processed if variant?`) — the poster campfire serves is
    # that variant, and its presentation shows one only once it exists.
    def processed
      process
      variant.processed unless @variation.nil?
      self
    end

    def process
      return nil if processed?
      b = @blob
      return nil if b.nil?
      png = Previewer.poster(Blob.service.path_for(b.key))
      poster = Blob.create_and_upload!(png, ActiveStorage.filename_base(b.filename.to_s) + ".png", "image/png")
      ActiveRecord.adapter.insert("active_storage_attachments", {
        "name" => "preview_image",
        "record_type" => "ActiveStorage::Blob",
        "record_id" => b.id,
        "blob_id" => poster.id,
        "created_at" => ActiveSupport.db_now,
      })
      nil
    end

    # The poster's variant under this preview's transformations — what
    # the representation route serves.
    def variant
      process
      VariantWithRecord.new(image.blob, @variation)
    end

    def key
      variant.key
    end

    # Rails: "<original base>.<format>" — the transformed poster's name.
    def filename
      b = @blob
      return "" if b.nil?
      v = @variation
      ActiveStorage.filename_base(b.filename.to_s) + "." + (v.nil? ? "png" : v.output_format("image/png"))
    end

    def url
      b = @blob
      return "" if b.nil?
      v = @variation
      "/rails/active_storage/representations/redirect/" + b.signed_id +
        "/" + (v.nil? ? "original" : v.encode) + "/" + ActiveStorage.url_filename(filename)
    end

    # The String reader `lower::attached_url` puts in a URL position
    # (`image_tag(x.image)`). It picks the reader by name, so it can
    # reach this class as well as `Attached`, whose `url` is nilable.
    def route_url
      url
    end
  end

  # One `attachable.variant :name, ...` declaration, as the model's
  # `has_one_attached` block names it — Rails' `ActiveStorage::Variation`,
  # supporting `resize_to_limit` / `resize_to_fit` / `resize_to_fill`,
  # allowlisted `format`, `saver: { strip:, quality: }`, and
  # `preprocessed: true/false`. `width`/`height` 0 means no resize;
  # `format` "" means keep the original's (a web image stays what it is,
  # anything else becomes PNG — `output_format`).
  #
  # `digest` is the `variation_digest` column a variant record is found
  # by (pixel-affecting fields only), while `encode` HMAC-signs `digest`
  # under purpose `"variation"` for the representation URL segment
  # (`/representations/redirect/<blob>/<variation>/<filename>`).
  # `decode` verifies the HMAC signature; `decode_legacy` parses unsigned
  # 3-part legacy keys solely for read-only DB lookup of pre-existing
  # variant records.
  class Variation
    def initialize(name, width, height, format, resize_mode = "limit", saver_strip = nil, saver_quality = nil, preprocessed = nil)
      @name = name
      @width = width
      @height = height
      @format = format
      @resize_mode = resize_mode
      @saver_strip = saver_strip
      @saver_quality = saver_quality
      @preprocessed = preprocessed
    end

    def name
      @name
    end

    def width
      @width
    end

    def height
      @height
    end

    def format
      @format
    end

    def resize_mode
      @resize_mode
    end

    def saver_strip
      @saver_strip
    end

    def saver_quality
      @saver_quality
    end

    def preprocessed
      @preprocessed
    end

    def resize?
      @width > 0 || @height > 0
    end

    def output_format(source_content_type)
      @format == "" ? ActiveStorage.format_for_content_type(source_content_type) : @format
    end

    def output_content_type(source_content_type)
      ActiveStorage.content_type_for_format(output_format(source_content_type))
    end

    # DB `active_storage_variant_records.variation_digest`: pixel-affecting
    # fields only (`preprocessed` is never part of the digest, and explicit
    # `strip: false` is pixel-identical to omitted `nil`).
    def digest
      fmt_tok = @format == "" ? "keep" : @format
      mode_tag = @resize_mode == "fill" ? "fill" : "limit"
      base = mode_tag + "-" + @width.to_s + "x" + @height.to_s + "-" + fmt_tok
      base = base + "-s1" if @saver_strip == true
      q = @saver_quality
      base = base + "-q" + q.to_s if !q.nil?
      base
    end

    # URL segment on `/rails/active_storage/representations/redirect/...`:
    # HMAC-signed over `digest` under purpose `"variation"` so forged keys
    # cannot inject libvips saver options or trigger arbitrary processing.
    def encode
      ActionController::MessageVerifier.data_envelope(
        Rails.application.secret_key_base, "ActiveStorage",
        ActionController::MessageVerifier.json_string(digest),
        "variation", "", false
      )
    end

    # Maps wire token `"keep"` to `""` BEFORE allowlist validation so
    # format-less variations round-trip while any injected characters
    # (`[`, `]`, `,`, `=`, uppercase, unknown formats) are rejected.
    def self.decode_format_token(token)
      return "" if token == "keep"
      if token == "png" || token == "jpg" || token == "jpeg" || token == "gif" || token == "webp" || token == "avif"
        return token
      end
      nil
    end

    def self.parse_nonneg_int(str)
      return nil if str == "" || str.length > 9
      i = 0
      n = 0
      while i < str.length
        c = str[i].to_s
        return nil if c < "0" || c > "9"
        n = n * 10 + c.to_i
        i += 1
      end
      n
    end

    # HMAC-verified decode ONLY. Returns nil for unsigned, tampered, or
    # malformed variation keys.
    def self.decode(key)
      json = ActionController::MessageVerifier.verified_data_json(
        Rails.application.secret_key_base, "ActiveStorage", key, "variation", false
      )
      return nil if json == ""
      raw = ActionController::MessageVerifier.json_value(json)
      parts = raw.split("-")
      return nil if parts.length < 3 || parts.length > 5
      mode = parts[0].to_s
      return nil unless mode == "limit" || mode == "fill"
      dims = parts[1].to_s.split("x")
      return nil if dims.length != 2
      w = parse_nonneg_int(dims[0].to_s)
      h = parse_nonneg_int(dims[1].to_s)
      return nil if w.nil? || h.nil?
      fmt = decode_format_token(parts[2].to_s)
      return nil if fmt.nil?
      strip = nil
      quality = nil
      i = 3
      while i < parts.length
        seg = parts[i].to_s
        if seg == "s1" && strip.nil?
          strip = true
        elsif seg.start_with?("q") && quality.nil?
          q = parse_nonneg_int(seg[1, seg.length - 1].to_s)
          return nil if q.nil? || q < 1 || q > 100
          quality = q
        else
          return nil
        end
        i += 1
      end
      Variation.new(raw, w, h, fmt, mode, strip, quality, nil)
    end

    # Unsigned 3-part legacy `"limit-<W>x<H>-<fmt_tok>"` decode ONLY,
    # for read-only DB lookup of pre-existing variant records.
    def self.decode_legacy(key)
      parts = key.split("-")
      return nil if parts.length != 3 || parts[0].to_s != "limit"
      dims = parts[1].to_s.split("x")
      return nil if dims.length != 2
      w = parse_nonneg_int(dims[0].to_s)
      h = parse_nonneg_int(dims[1].to_s)
      return nil if w.nil? || h.nil?
      fmt = decode_format_token(parts[2].to_s)
      return nil if fmt.nil?
      Variation.new(key, w, h, fmt)
    end
  end

  # Typed view over a variant's `saver: { strip:, quality: }` options.
  class SaverOptions
    def initialize(strip, quality)
      @strip = strip
      @quality = quality
    end

    def strip
      @strip
    end

    def quality
      @quality
    end

    def key?(key)
      if key == :strip
        !@strip.nil?
      elsif key == :quality
        !@quality.nil?
      else
        false
      end
    end

    def [](key)
      if key == :strip
        @strip
      elsif key == :quality
        @quality
      else
        nil
      end
    end

    def fetch(key)
      if key == :strip
        s = @strip
        raise KeyError, "key not found: :strip" if s.nil?
        return s == true
      elsif key == :quality
        q = @quality
        raise KeyError, "key not found: :quality" if q.nil?
        return q
      end
      raise KeyError, "key not found: :" + key.to_s
    end
  end

  # Typed view over a `NamedVariant`'s transformations hash (`:resize_to_*`,
  # `:format`, `:saver`). Never includes `:preprocessed`.
  class VariantTransformations
    def initialize(variation)
      @variation = variation
    end

    def to_variation
      @variation
    end

    def key?(key)
      if key == :format
        @variation.format != ""
      elsif key == :resize_to_limit
        @variation.resize? && @variation.resize_mode == "limit"
      elsif key == :resize_to_fit
        @variation.resize? && @variation.resize_mode == "fit"
      elsif key == :resize_to_fill
        @variation.resize? && @variation.resize_mode == "fill"
      elsif key == :saver
        !@variation.saver_strip.nil? || !@variation.saver_quality.nil?
      else
        false
      end
    end

    def [](key)
      if key == :format
        @variation.format != "" ? @variation.format.to_sym : nil
      elsif key == :resize_to_limit
        @variation.resize? && @variation.resize_mode == "limit" ? [@variation.width, @variation.height] : nil
      elsif key == :resize_to_fit
        @variation.resize? && @variation.resize_mode == "fit" ? [@variation.width, @variation.height] : nil
      elsif key == :resize_to_fill
        @variation.resize? && @variation.resize_mode == "fill" ? [@variation.width, @variation.height] : nil
      elsif key == :saver
        if !@variation.saver_strip.nil? || !@variation.saver_quality.nil?
          SaverOptions.new(@variation.saver_strip, @variation.saver_quality)
        else
          nil
        end
      else
        nil
      end
    end

    def fetch(key)
      val = self[key]
      raise KeyError, "key not found: :" + key.to_s if val.nil?
      val
    end
  end

  # Rails' `ActiveStorage::NamedVariant` entry inside `reflection.named_variants`.
  class NamedVariant
    def initialize(variation)
      @variation = variation
    end

    def transformations
      VariantTransformations.new(@variation)
    end

    def preprocessed
      @variation.preprocessed
    end
  end

  module Reflection
    class HasAttachedReflection
      def initialize(name, macro, variations)
        @name = name
        @macro = macro
        @variations = variations
      end

      def name
        @name
      end

      def macro
        @macro
      end

      def named_variants
        out = {}
        i = 0
        while i < @variations.length
          v = @variations[i]
          out[v.name.to_sym] = NamedVariant.new(v)
          i += 1
        end
        out
      end
    end

    class HasOneAttachedReflection < HasAttachedReflection
      def initialize(name, variations)
        @name = name
        @macro = :has_one_attached
        @variations = variations
      end
    end

    class HasManyAttachedReflection < HasAttachedReflection
      def initialize(name, variations)
        @name = name
        @macro = :has_many_attached
        @variations = variations
      end
    end
  end

  # The `metadata` column, as the two numbers the corpus reads from it
  # (`attachment.metadata[:width]`). Rails' analyzer fills the column
  # with a JSON object (`{"identified":true,"width":…,"height":…,
  # "analyzed":true}`); a blob nothing identified answers nil for both,
  # which is what an app's `width.nil? || height.nil?` guard expects.
  #
  # A class with a Symbol-keyed `[]` rather than a `Hash[Symbol,
  # Integer?]`, so the read is typed on every target rather than a
  # nullable lookup in a bag.
  class BlobMetadata
    def initialize(width, height)
      @width = width
      @height = height
    end

    def [](key)
      if key == :width
        @width == 0 ? nil : @width
      elsif key == :height
        @height == 0 ? nil : @height
      else
        nil
      end
    end

    def width
      @width
    end

    def height
      @height
    end

    # `Hash#values_at`, the other read the corpus spells
    # (`width, height = attachment.metadata.values_at(:width, :height)`).
    def values_at(*keys)
      out = []
      keys.each { |key| out << self[key] }
      out
    end

    # The JSON Rails writes, so a database this tree and a Rails process
    # share reads the same numbers either way.
    def to_json
      if @width == 0 || @height == 0
        "{\"identified\":true,\"analyzed\":true}"
      else
        "{\"identified\":true,\"width\":" + @width.to_s +
          ",\"height\":" + @height.to_s + ",\"analyzed\":true}"
      end
    end

    # The number after `"<name>":` in the column's JSON, or 0. A
    # hand-rolled scan rather than a JSON parse: the column is written
    # by `to_json` above (or by Rails, in the same shape), the two keys
    # are integers, and the shared runtime has no typed JSON reader
    # to hand a Hash back from.
    def self.int_field(json, name)
      needle = "\"" + name + "\":"
      at = json.index(needle)
      return 0 if at.nil?
      i = at + needle.length
      n = 0
      while i < json.length
        c = json[i].to_s
        break if c < "0" || c > "9"
        n = n * 10 + c.to_i
        i += 1
      end
      n
    end

    def self.parse(json)
      BlobMetadata.new(int_field(json, "width"), int_field(json, "height"))
    end
  end

  # Rails' `Blob#filename` is not a String: it is an
  # `ActiveStorage::Filename` that knows its extension and base, which
  # is what Action Text's copied `_blob` partial reads
  # (`blob.filename.extension`) and why app code that wants the text
  # writes `filename.to_s`. Same shape here, so a call the analyzer
  # accepts on Rails runs on this runtime.
  class Filename
    def initialize(filename)
      @filename = filename
    end

    def to_s
      # Fresh characters: the stored name may still be a handle another
      # name appends to; readers only answer text.
      @filename + ""
    end

    # `.jpg` — the delimiter and the extension, "" when there is none.
    def extension_with_delimiter
      i = @filename.rindex(".")
      i.nil? || i == 0 ? +"" : @filename[i..] + ""
    end

    # `jpg` — the extension without its delimiter, "" when there is none.
    def extension_without_delimiter
      e = extension_with_delimiter
      e.empty? ? +"" : e[1..] + ""
    end

    def extension
      extension_without_delimiter
    end

    # `racecar` for `racecar.jpg`; the whole name when there is no extension.
    def base
      e = extension_with_delimiter
      e.empty? ? @filename + "" : @filename[0, @filename.length - e.length].to_s + ""
    end

    # Rails strips the characters no filesystem or URL wants.
    def sanitized
      @filename.tr("\u{202E}%$|:;/\t\r\n\\", "-")
    end

    def as_json
      @filename + ""
    end
  end

  # One `active_storage_blobs` row: what the file IS, apart from what it
  # is attached to. Constructed from a row (`from_row`), never queried
  # per field.
  class Blob
    def initialize(id, key, filename, content_type, byte_size, metadata, checksum)
      @id = id
      @key = key
      @filename = filename
      @content_type = content_type
      @byte_size = byte_size
      @metadata = metadata
      @checksum = checksum
    end

    def id
      @id
    end

    def key
      @key
    end

    def filename
      Filename.new(@filename)
    end

    def content_type
      @content_type
    end

    def byte_size
      @byte_size
    end

    def metadata
      @metadata
    end

    def checksum
      @checksum
    end

    # What a record asks of its `belongs_to` target before it saves it.
    def new_record?
      @id == 0
    end

    def destroyed?
      false
    end

    # The columns every blob read selects, so the proxy's own join, the
    # batch preloader and `find` cannot disagree about the row shape.
    def self.columns(alias_prefix)
      alias_prefix + ".id AS blob_id, " + alias_prefix + ".key AS blob_key, " +
        alias_prefix + ".filename AS filename, " + alias_prefix +
        ".content_type AS content_type, " + alias_prefix +
        ".byte_size AS byte_size, " + alias_prefix + ".metadata AS metadata, " +
        alias_prefix + ".checksum AS checksum"
    end

    def self.from_row(row)
      Blob.new(
        row["blob_id"].to_i,
        row["blob_key"].to_s,
        row["filename"].to_s,
        row["content_type"].to_s,
        row["byte_size"].to_i,
        BlobMetadata.parse(row["metadata"].to_s),
        row["checksum"].to_s
      )
    end

    def self.find(id)
      rows = ActiveRecord.adapter.select_rows(
        "SELECT " + columns("b") + " FROM active_storage_blobs b WHERE b.id = " +
        ActiveRecord.adapter.escape_value(id) + " LIMIT 1"
      )
      rows.length == 0 ? nil : from_row(rows[0])
    end

    def self.find_by_key(key)
      rows = ActiveRecord.adapter.select_rows(
        "SELECT " + columns("b") + " FROM active_storage_blobs b WHERE b.key = " +
        ActiveRecord.adapter.escape_value(key) + " LIMIT 1"
      )
      rows.length == 0 ? nil : from_row(rows[0])
    end

    # Rails' `ActiveStorage.verifier` signs the blob id with purpose
    # `blob_id`, under Active Storage's own salt so a blob token and a
    # record token can never stand in for each other.
    #
    # THE ENVELOPE IS NOT `record.signed_id`'s, though it was here: the
    # app's `message_verifier("ActiveStorage")` signs HMAC-SHA1 over
    # URL-safe, PADDED base64 — `gid_envelope`'s shape — where a signed
    # id is SHA256 and unpadded. Held to Rails' bytes by
    # tests/rails_compat_vectors.rb (`app_verifiers`); before, every blob
    # URL minted here failed on Rails and every one Rails minted (a
    # cached page, an email) failed here.
    def self.find_signed(signed_id)
      json = ActionController::MessageVerifier.verified_data_json(
        Rails.application.secret_key_base, "ActiveStorage", signed_id, "blob_id", true
      )
      return nil if json == ""
      find(json.to_i)
    end

    def signed_id
      ActionController::MessageVerifier.gid_envelope(
        Rails.application.secret_key_base, "ActiveStorage", @id.to_s, "blob_id", ""
      )
    end

    def self.service
      Service.new
    end

    # A value for the `key` column, which is NOT NULL and uniquely
    # indexed, and which names the file on disk.
    #
    # Derived rather than random: randomness is a per-target seam here
    # (the spinel tree reaches /dev/urandom through FFI, the CRuby tree
    # through SecureRandom), and the shared runtime cannot name either.
    # The filename plus the clock plus the byte count is unique in every
    # way that matters, and a collision would need the same name and
    # size in the same millisecond.
    def self.generate_key(filename, byte_size)
      MessageDigest.hmac_sha256_hex(
        "active_storage/blob/" + byte_size.to_s,
        filename + "/" + ActiveSupport.db_now
      )
    end

    # Rails: the blob row AND the bytes. The row goes through the
    # adapter here; the bytes go to the service, which is the one seam
    # a target without storage fails at. `byte_size` is REAL — `data`
    # is the file's contents — so the column means what it says.
    #
    # `data` is bytes, NOT an io: `lower::attached` grounds Rails'
    # `io:` at the call site (`f.read`), because the shared runtime's
    # RBS has no `File` or `IO` type to name.
    #
    # Analyzed on the way in rather than by a later job, so the
    # `metadata` column carries the image's dimensions from the moment
    # the row exists — campfire's `attachment&.analyze` in its create
    # path then has nothing left to do. The analyzer itself is a
    # per-target seam (it reads bytes; see `ImageAnalyzer`).
    # Per-target checksum seam: the ruby family (`runtime/spinel/active_storage_disk.rb`)
    # reopens this with `Digest::MD5.base64digest(data)`, matching Rails' ActiveStorage
    # MD5 base64 checksums stored by fixture and direct uploads.
    def self.compute_checksum(data)
      ""
    end

    def self.create_and_upload!(data, filename, content_type)
      key = generate_key(filename, data.length)
      dims = ImageAnalyzer.dimensions(data, content_type)
      metadata = BlobMetadata.new(dims[0], dims[1])
      checksum = compute_checksum(data)
      service.upload(key, data)
      id = ActiveRecord.adapter.insert("active_storage_blobs", {
        "key" => key,
        "filename" => filename,
        "content_type" => content_type,
        "metadata" => metadata.to_json,
        "service_name" => "local",
        "byte_size" => data.length,
        "checksum" => checksum,
        "created_at" => ActiveSupport.db_now,
      })
      Blob.new(id, key, filename, content_type, data.length, metadata, checksum)
    end

    # Rails' `create_before_direct_upload!`: the ROW ONLY. A direct
    # upload allocates the blob first — key, size, checksum and type
    # as the browser declared them — and the bytes arrive afterwards
    # on the disk service's own PUT, which checks them against the
    # checksum signed into its token. No analysis: there are no bytes
    # yet, so the metadata is empty, as Rails' is until `analyze` runs.
    def self.create_before_direct_upload!(filename, byte_size, checksum, content_type)
      key = generate_key(filename, byte_size)
      metadata = BlobMetadata.new(0, 0)
      id = ActiveRecord.adapter.insert("active_storage_blobs", {
        "key" => key,
        "filename" => filename,
        "content_type" => content_type,
        "metadata" => metadata.to_json,
        "service_name" => "local",
        "byte_size" => byte_size,
        "checksum" => checksum,
        "created_at" => ActiveSupport.db_now,
      })
      Blob.new(id, key, filename, content_type, byte_size, metadata, checksum)
    end

    # `ActiveStorage::Blob.count` — a test's `assert_difference`
    # around a direct upload. The blob table is not a model, so the
    # relation's `count` does not reach it; the same SQL, here.
    def self.count
      rows = ActiveRecord.adapter.select_rows("SELECT COUNT(*) AS n FROM active_storage_blobs")
      rows.length == 0 ? 0 : rows[0]["n"].to_i
    end

    # Rails' attachable coercion: what `record.avatar = x` and
    # `create!(avatar: x)` accept — an uploaded file, a blob, a signed
    # blob id. Narrowing an untyped value by class is the ruby family's
    # to do (`runtime/spinel/active_storage_disk.rb` reopens this); the
    # shared runtime declines rather than guessing at a type it cannot
    # test for.
    def self.from_attachable(value)
      raise NotImplementedError,
            "ActiveStorage::Blob.from_attachable: attachable coercion is " \
            "a per-target seam — no multipart body reaches this target"
    end

    def download
      Blob.service.download(@key)
    end

    # The bytes and the row — and the blob's VARIANT RECORDS first, each
    # with its own image blob and attachment row: the variant table has
    # a foreign key onto this one, and a thumbnail whose original is
    # gone is a file nothing can reach.
    def purge
      # Not left to the foreign key alone: it speaks after the variants another record still shows are gone.
      return nil if _attached?
      VariantWithRecord.purge_records_of(@id)
      # The poster goes with its video — Rails' `has_one_attached
      # :preview_image` cascades the same way.
      preview_image.purge
      # Delete the DB row before the service bytes, matching Rails'
      # `ActiveStorage::Blob#purge` (`destroy` then `delete`): a blob
      # still referenced by another attachment raises InvalidForeignKey
      # and is left intact.
      ActiveRecord.adapter.delete("active_storage_blobs", @id)
      Blob.service.delete(@key)
      nil
    rescue ActiveRecord::InvalidForeignKey
      nil
    end

    def _attached?
      sql = "SELECT a.id FROM active_storage_attachments a WHERE a.blob_id = " + @id.to_s + " LIMIT 1"
      ActiveRecord.adapter.select_rows(sql).length > 0
    end

    # Rails' `blob.variant(transformations)`: the blob under a
    # Variation (`lower::attached` builds one from an inline hash).
    def variant(variation)
      VariantWithRecord.new(self, variation)
    end

    # Rails' `purge_later`: the purge as an `ActiveStorage::PurgeJob`.
    def purge_later
      PurgeJob.perform_later(self)
    end

    def video?
      @content_type.start_with?("video/")
    end

    # Rails: a previewer accepts this content type. The video previewer
    # is the one modeled (ffmpeg); a PDF has none here.
    def previewable?
      video?
    end

    # Rails' `has_one_attached :preview_image` on the Blob: the poster a
    # `Preview` draws, attached to the video's own blob.
    def preview_image
      Attached.new("ActiveStorage::Blob", @id, "preview_image", [])
    end

    def image?
      @content_type.start_with?("image/")
    end

    def audio?
      @content_type.start_with?("audio/")
    end

    def variable?
      ActiveStorage.variable_content_type?(@content_type)
    end

    def representable?
      variable? || previewable?
    end

    # The blob's own route: `rails_blob_path(blob)`. A `disposition` of
    # "attachment" rides as the query Rails puts it in.
    def redirect_url(disposition)
      service_route("redirect", disposition)
    end

    # `rails_storage_proxy_path(blob)`: the engine's other blob route,
    # whose controller answers with the bytes instead of a redirect.
    def proxy_url(disposition)
      service_route("proxy", disposition)
    end

    # Rails' `Blob::Servable`, with activestorage 8.1.4's default
    # lists: an uploaded type a browser would RUN (HTML, SVG, XML, ...)
    # is served as `application/octet-stream`, and any type outside the
    # inline list is an attachment whatever the URL asks. The content
    # type is the uploader's word, so serving it inline as declared lets
    # an upload script the app's origin.
    def content_type_for_serving
      ActiveStorage.content_types_to_serve_as_binary.include?(@content_type) ? "application/octet-stream" : @content_type
    end

    # "attachment" when Rails forces it, "" when the caller's
    # disposition stands.
    def forced_disposition_for_serving
      if ActiveStorage.content_types_to_serve_as_binary.include?(@content_type) || !ActiveStorage.content_types_allowed_inline.include?(@content_type)
        "attachment"
      else
        ""
      end
    end

    def service_route(kind, disposition)
      base = "/rails/active_storage/blobs/" + kind + "/" + signed_id + "/" +
             ActiveStorage.url_filename(@filename)
      disposition == "" ? base : base + "?disposition=" + disposition
    end

    # Rails' `Blob#url`: the SERVICE's url for the bytes — for the disk
    # service, its own signed route, which the redirect route above
    # answers with a 302 to. `rails_blob_path` is the redirect and this
    # is where it lands; an app that reads `blob.url` (or a test that
    # fetches it anonymously) gets the bytes in one hop, as in Rails.
    def url(disposition = "inline")
      DiskKey.disk_url(self, disposition)
    end

    # The String reader `lower::attached_url` puts in a URL position
    # (`image_tag(x.image)`). It picks the reader by name, so it can
    # reach a Blob as well as `Attached`, whose `url` is nilable. Rails'
    # `image_tag(blob)` / `url_for(blob)` resolve a Blob to
    # `rails_blob_path`, the redirect route, not the service URL `url`
    # answers.
    def route_url
      redirect_url("")
    end
  end

  # What Rails' `DiskService#url` signs into the disk route: the key
  # and the disposition to serve it with (Rails also signs the content
  # type and filename; here the blob row answers those, found by key).
  # One envelope under Active Storage's salt, purpose `disk_key`, five
  # minutes to live — Rails' own `urls_expire_in`. The payload is a
  # JSON STRING (`"key|disposition"`) because the envelope's `data`
  # reader stops at the first comma or brace of a bare value.
  #
  # Shared, not a per-target seam: signing is string work the shared
  # verifier already does, and `Blob#url` above needs it on every
  # target. Serving the route it names is the ruby family's
  # (`runtime/spinel/active_storage_disk.rb`).
  module DiskKey
    # The envelope's `exp`: five minutes out, quoted as the JSON string
    # the verifier writes.
    def self.expiry
      "\"" + ActionController::MessageVerifier.iso8601_ms(Time.now + 300) + "\""
    end

    # Only `inline` or `attachment` is ever signed — Rails'
    # `content_disposition_with` (`presence_in(%w[attachment inline]) ||
    # "inline"`). The blob redirect route takes the disposition from a
    # query param, and what is signed here comes back out as the disk
    # route's Content-Disposition header: anything else signed as asked
    # was a header line of the requester's choosing.
    def self.encode(key, disposition)
      disposition = "inline" unless disposition == "attachment"
      ActionController::MessageVerifier.data_envelope(
        Rails.application.secret_key_base, "ActiveStorage",
        ActionController::MessageVerifier.json_string(key + "|" + disposition),
        "disk_key", expiry, false
      )
    end

    # `[key, disposition]`, or an empty key when the token is bad or
    # stale.
    #
    # Built by push onto an empty Array so Spinel keeps `Array[String]`
    # (`sp_StrArray *`). A four- or two-element literal whose slots are
    # `parts[i].to_s` widens to a poly array and fails the C compile
    # against the RBS return type.
    def self.decode(token)
      json = ActionController::MessageVerifier.verified_data_json(
        Rails.application.secret_key_base, "ActiveStorage", token, "disk_key", false
      )
      out = []
      if json != ""
        parts = ActionController::MessageVerifier.json_value(json).split("|")
        if parts.length == 2
          out << parts[0].to_s
          out << parts[1].to_s
          return out
        end
      end
      out << +""
      out << +""
      out
    end

    # Rails' `Blob#url` signs `forced_disposition_for_serving ||
    # disposition`, so a forced attachment holds on the disk route too.
    def self.disk_url(blob, disposition)
      forced = blob.forced_disposition_for_serving
      ActiveStorage::Current.base_url + "/rails/active_storage/disk/" +
        encode(blob.key, forced == "" ? disposition : forced) + "/" + ActiveStorage.url_filename(blob.filename.to_s)
    end

    # The token a direct upload's PUT carries (Rails' `DiskService#
    # url_for_direct_upload`): the key plus what the browser declared —
    # content type, length, MD5 checksum — signed under purpose
    # `blob_token`, so the disk controller can hold the bytes to the
    # blob's own row. Same envelope, five minutes, `|`-joined (a
    # content type has no `|`).
    def self.encode_upload(key, content_type, content_length, checksum)
      ActionController::MessageVerifier.data_envelope(
        Rails.application.secret_key_base, "ActiveStorage",
        ActionController::MessageVerifier.json_string(
          key + "|" + content_type + "|" + content_length.to_s + "|" + checksum
        ),
        "blob_token", expiry, false
      )
    end

    # `[key, content_type, content_length, checksum]`, or an empty key
    # when the token is bad or stale. Same push shape as `decode`.
    def self.decode_upload(token)
      json = ActionController::MessageVerifier.verified_data_json(
        Rails.application.secret_key_base, "ActiveStorage", token, "blob_token", false
      )
      out = []
      if json != ""
        parts = ActionController::MessageVerifier.json_value(json).split("|")
        if parts.length == 4
          out << parts[0].to_s
          out << parts[1].to_s
          out << parts[2].to_s
          out << parts[3].to_s
          return out
        end
      end
      out << +""
      out << +""
      out << +""
      out << +""
      out
    end

    def self.upload_url(blob, checksum)
      ActiveStorage::Current.base_url + "/rails/active_storage/disk/" +
        encode_upload(blob.key, blob.content_type, blob.byte_size, checksum)
    end
  end

  # Rails' `ActiveStorage::Current` — `url_options` is what the disk
  # service's urls are built against: Active Storage's controllers set
  # it from the request (`ActiveStorage::SetCurrent`, here `set_current`
  # in each engine controller), and code outside a request sets it
  # itself (a job; campfire's download test). `protocol:` and `host:`
  # as Rails spells them, and `port:` when there is one.
  #
  # DIVERGENCE, named: Rails RAISES when the disk service is asked for
  # a url with no options set. Here the url is path-only instead —
  # the app's own `_url` helpers are host-less on every target, and a
  # browser resolves a path against the page it is on — so a caller
  # that never set them gets a url that works rather than an
  # exception.
  module Current
    def self.url_options
      Thread.current.thread_variable_get(:rh_active_storage_current_url_options)
    end

    def self.url_options=(options)
      Thread.current.thread_variable_set(:rh_active_storage_current_url_options, options)
    end

    # `CurrentAttributes#set` is a request-state scope: the temporary
    # value is visible only on this thread and is restored on every exit.
    def self.set(url_options:)
      previous = url_options()
      self.url_options = url_options
      begin
        yield
      ensure
        self.url_options = previous
      end
    end

    # `protocol://host[:port]`, or "" with no options set. `protocol`
    # is taken with or without Rails' trailing `://` (`request.protocol`
    # carries it; a hand-written `protocol: "https"` does not). A standard
    # port is left out, as Rails' `url_for` does.
    def self.base_url
      options = url_options()
      return "" if options.nil?
      host = options.fetch(:host, "").to_s
      return "" if host == ""
      protocol = options.fetch(:protocol, "http").to_s.sub("://", "")
      port = options.fetch(:port, "").to_s
      port = "" if port == (protocol == "https" ? "443" : "80")
      port == "" ? protocol + "://" + host : protocol + "://" + host + ":" + port
    end
  end

  # The filename segment of a blob URL: Rails writes the filename as
  # the last path segment (`*filename`, cosmetic — the key is in the
  # signed id). URI-component encoded so a name with a space or a
  # slash cannot break the path.
  # activestorage 8.1.4's `content_types_to_serve_as_binary` and
  # `content_types_allowed_inline` defaults (engine.rb), read by
  # `Blob#content_type_for_serving` / `#forced_disposition_for_serving`.
  def self.content_types_to_serve_as_binary
    ["text/html", "image/svg+xml", "application/postscript",
     "application/x-shockwave-flash", "text/xml", "application/xml",
     "application/xhtml+xml", "application/mathml+xml", "text/cache-manifest"]
  end

  def self.content_types_allowed_inline
    ["image/webp", "image/avif", "image/png", "image/gif", "image/jpeg",
     "image/tiff", "image/bmp", "image/vnd.adobe.photoshop",
     "image/vnd.microsoft.icon", "application/pdf"]
  end

  def self.url_filename(filename)
    ActionView::ViewHelpers.url_encode_component(filename)
  end

  # The dimensions of an image, or `[0, 0]` when nothing here can
  # read them. A bytes question: the shared runtime's String is code
  # points, so this is a per-target seam (the ruby family reopens it
  # over `getbyte`). `[0, 0]` is Rails' own state for a blob no
  # analyzer identified — `metadata[:width]` is nil and the view's
  # guard takes its no-dimensions branch.
  class ImageAnalyzer
    def self.dimensions(data, content_type)
      [0, 0]
    end
  end

  # Rails' `ActiveStorage::VariantWithRecord`, the value `variant(:x)`
  # and `representation(:x)` answer: a blob and a variation, and —
  # once `processed` — the variant RECORD that pairs them, whose
  # `image` attachment is the transformed blob. `blob` is nil when
  # nothing is attached (Rails' `allow_nil` delegation); `variation`
  # is nil for the identity variant (an inline transformation hash,
  # which nothing lowers), which is served as the original.
  #
  # `processed` is Rails' find-or-create: the record by
  # `(blob_id, variation_digest)`, else download → `Processor
  # .transform` → `Blob.create_and_upload!` → the record and its
  # `image` attachment row, in that order. `key` and `image` process
  # on demand, as a route that never called `processed` would expect;
  # `url` does not — the representation route processes when it is
  # asked, exactly as Rails' does.
  class VariantWithRecord
    def initialize(blob, variation)
      @blob = blob
      @variation = variation
      @record_id = 0
      @image_blob = nil
    end

    def blob
      @blob
    end

    def variation
      @variation
    end

    def processed
      process
      self
    end

    # The columns of a variant record joined to its image blob, so the
    # lookup here and the purge cascade cannot disagree about the shape.
    def self.record_select(where)
      "SELECT vr.id AS variant_record_id, a.id AS attachment_id, " + Blob.columns("b") +
        " FROM active_storage_variant_records vr" +
        " JOIN active_storage_attachments a ON a.record_type = 'ActiveStorage::VariantRecord'" +
        " AND a.name = 'image' AND a.record_id = vr.id" +
        " JOIN active_storage_blobs b ON b.id = a.blob_id WHERE " + where
    end

    # Every variant of a blob, gone with it — see `Blob#purge`.
    def self.purge_records_of(blob_id)
      rows = ActiveRecord.adapter.select_rows(
        record_select("vr.blob_id = " + ActiveRecord.adapter.escape_value(blob_id))
      )
      rows.each do |row|
        ActiveRecord.adapter.delete("active_storage_attachments", row["attachment_id"].to_i)
        ActiveRecord.adapter.delete("active_storage_variant_records", row["variant_record_id"].to_i)
        Blob.from_row(row).purge
      end
      nil
    end

    # Rails: the variant record exists. Looks it up and does not make
    # it — campfire's presentation shows a thumbnail only when posting
    # made one, rather than making it on view.
    def processed?
      return true if @record_id != 0
      b = @blob
      v = @variation
      return false if b.nil? || v.nil?
      rows = ActiveRecord.adapter.select_rows(
        VariantWithRecord.record_select(
          "vr.blob_id = " + ActiveRecord.adapter.escape_value(b.id) +
          " AND vr.variation_digest = " + ActiveRecord.adapter.escape_value(v.digest) + " LIMIT 1"
        )
      )
      return false if rows.length == 0
      @record_id = rows[0]["variant_record_id"].to_i
      @image_blob = Blob.from_row(rows[0])
      true
    end

    def process
      return nil if processed?
      b = @blob
      v = @variation
      return nil if b.nil? || v.nil?
      digest = v.digest
      data = Processor.transform(Blob.service.download(b.key), b.content_type, v)
      image = Blob.create_and_upload!(
        data,
        ActiveStorage.filename_base(b.filename.to_s) + "." + v.output_format(b.content_type),
        v.output_content_type(b.content_type)
      )
      record_id = ActiveRecord.adapter.insert("active_storage_variant_records", {
        "blob_id" => b.id,
        "variation_digest" => digest,
      })
      ActiveRecord.adapter.insert("active_storage_attachments", {
        "name" => "image",
        "record_type" => "ActiveStorage::VariantRecord",
        "record_id" => record_id,
        "blob_id" => image.id,
        "created_at" => ActiveSupport.db_now,
      })
      @record_id = record_id
      @image_blob = image
      nil
    end

    # Rails: the variant record's `image` attachment — an `Attached`
    # proxy over the transformed blob, or nil while there is no record
    # (the identity variant, nothing attached, or not made yet). A
    # lookup, as Rails' `record&.image` is: it makes nothing, so asking
    # it of a file that cannot be decoded answers nil instead of raising
    # the decode error again (campfire keeps such an image unpreviewed).
    def image
      processed? ? Attached.new("ActiveStorage::VariantRecord", @record_id, "image", []) : nil
    end

    # The transformed blob, once processed; the original for the
    # identity variant. What `Blob.service.path_for(variant.key)`
    # serves.
    def image_blob
      process
      ib = @image_blob
      ib.nil? ? @blob : ib
    end

    def key
      ib = image_blob
      ib.nil? ? "" : ib.key
    end

    # Rails: "<original base>.<format>".
    def filename
      b = @blob
      return "" if b.nil?
      v = @variation
      v.nil? ? b.filename.to_s : ActiveStorage.filename_base(b.filename.to_s) + "." + v.output_format(b.content_type)
    end

    # `url_for(variant)` / `polymorphic_url(variant)`: Rails'
    # representation route, with the variation's own encoding where
    # Rails puts its signed transformation key. Serving it processes
    # (`Representations::RedirectController`), so building it does not.
    def url
      b = @blob
      return "" if b.nil?
      v = @variation
      "/rails/active_storage/representations/redirect/" + b.signed_id +
        "/" + (v.nil? ? "original" : v.encode) + "/" + ActiveStorage.url_filename(filename)
    end

    # The String reader `lower::attached_url` puts in a URL position
    # (`image_tag(x.image)`). It picks the reader by name, so it can
    # reach this class as well as `Attached`, whose `url` is nilable.
    def route_url
      url
    end
  end

  class Attached
    # Constructed with the three columns Rails scopes an attachment on,
    # NOT with a pre-computed boolean: a boolean argument would have
    # meant folding a `where(...).exists?` chain into the reader — which
    # the query specializer inlines into a multi-statement SQL block that
    # cannot sit in an argument position. Raw SQL through the adapter,
    # the way `Relation` itself composes, keeps the reader a plain
    # constructor call.
    #
    # The row is read ONCE and remembered, as Rails' `Attached::One`
    # remembers its attachment until `reload`. An earlier version of
    # this class argued the other way — a record can be attached to
    # between two reads, so ask every time — and that argument was
    # overturned deliberately: it cost two round trips per message on
    # campfire's room page (`content_type` asks `attached?` twice), and
    # it is not what Rails does. `attach` and `purge` forget the row, so
    # a write through this proxy is seen by its next read.
    #
    # `variations` are the `attachable.variant …` declarations of the
    # `has_one_attached` block, lowered into the reader's constructor
    # call (`lower::attached`); a declaration without a block passes
    # none.
    def initialize(record_type, record_id, name, variations, record = nil)
      @record_type = record_type
      @record_id = record_id
      @name = name
      @variations = variations
      @record = record
      @row_loaded = false
      @attachment_id = 0
      @blob = nil
      @staged = nil
      @replaced = false
      @pending_purge = false
    end

    def variations
      @variations
    end

    def record
      @record
    end

    # The id of the record this proxy reads for. The model's reader
    # compares it with the record's id before it reuses the proxy.
    def record_id
      @record_id
    end

    # Marks this proxy as having a pending unsaved `record.<attr> = nil`
    # purge so `attached?`, `blob`, `attachment`, and `url` reflect the
    # pending deletion consistently before save.
    def mark_pending_purge
      @pending_purge = true
      @staged = nil
      nil
    end

    # The blob that `attach` keeps for a record that is not saved yet
    # (record id 0), as Rails keeps it in `attachment_changes`. The
    # model's after-save takes it and writes it under the new id.
    def take_staged
      staged = @staged
      @staged = nil
      staged
    end

    # Inspect the staged blob without consuming it, so `attachment_changes`
    # keeps reporting a pending attachment even after `record.<attr>` was read
    # (for instance in a `before_validation` or `validate` callback).
    def staged_blob
      @staged
    end

    # Stage a pending blob assigned via `record.<attr> = ...` before save so
    # `attached?`, `blob`, `metadata`, etc. reflect the staged blob immediately.
    def stage_blob(blob)
      @pending_purge = false
      @staged = blob
      nil
    end

    # Whether `attach_blob` wrote an attachment directly for a persisted
    # record since the last check; cancels a pending `record.<attr> = nil`.
    def take_replaced
      replaced = @replaced
      @replaced = false
      replaced
    end

    # The attachment row and its blob, in one join. `attachment_id` 0
    # means nothing is attached. The record id is marked, so `Db.prepare`
    # binds it as Rails does and records share one statement. PostgreSQL
    # still writes the id in, and so does every adapter for an id past 18
    # digits (`Relation.bind_kind`). The reads below mark it too.
    def load_row
      return nil if @row_loaded
      @row_loaded = true
      sql = "SELECT a.id AS attachment_id, " + Blob.columns("b") +
            " FROM active_storage_attachments a " +
            "JOIN active_storage_blobs b ON b.id = a.blob_id WHERE a.record_type = " +
            ActiveRecord.adapter.escape_value(@record_type) +
            " AND a.record_id = " + ActiveRecord::Relation.marked_literal(@record_id) +
            " AND a.name = " + ActiveRecord.adapter.escape_value(@name) + " LIMIT 1"
      rows = ActiveRecord.adapter.select_rows(sql)
      if rows.length > 0
        @attachment_id = rows[0]["attachment_id"].to_i
        @blob = Blob.from_row(rows[0])
      end
      nil
    end

    # The batch loader's entry (`Model._preload_batch_<attr>_attachment`,
    # driven by `with_attached_<attr>`): the row for this record, found
    # in one query for the whole page, or `0` and no blob when the
    # page's query found none for it.
    def _preload_row(attachment_id, blob)
      @row_loaded = true
      @attachment_id = attachment_id
      @blob = blob
      nil
    end

    def attached?
      return false if @pending_purge
      return true unless @staged.nil?
      load_row
      @attachment_id != 0
    end

    # The blob, or nil when nothing is attached — Rails' `Attached::One`
    # delegates to its attachment with `allow_nil: true`.
    def blob
      return nil if @pending_purge
      staged = @staged
      return staged unless staged.nil?
      load_row
      @blob
    end

    # Rails' `Attached::One#attachment`: the underlying attachment value,
    # or nil when unattached or pending purge. Staged unsaved attachments
    # carry `id == nil`.
    def attachment
      return nil if @pending_purge
      staged = @staged
      unless staged.nil?
        return OneAttachment.new(nil, @name, @record_type, @record_id, staged, @variations, @record)
      end
      load_row
      return nil if @attachment_id == 0
      OneAttachment.new(@attachment_id, @name, @record_type, @record_id, @blob, @variations, @record)
    end

    def filename
      b = blob
      b.nil? ? nil : b.filename
    end

    def content_type
      b = blob
      b.nil? ? nil : b.content_type
    end

    # The blob's bytes, or nil when nothing is attached — Rails'
    # `Attached::One` delegates to its attachment with `allow_nil: true`.
    def download
      b = blob
      b.nil? ? nil : b.download
    end

    def key
      b = blob
      b.nil? ? "" : b.key
    end

    def signed_id
      b = blob
      b.nil? ? "" : b.signed_id
    end

    def byte_size
      b = blob
      b.nil? ? 0 : b.byte_size
    end

    # `attachment.metadata[:width]` — an unattached proxy answers empty
    # metadata, so the read is nil rather than a NoMethodError.
    def metadata
      b = blob
      b.nil? ? BlobMetadata.new(0, 0) : b.metadata
    end

    # Rails' media predicates, which are content-type questions and so
    # metadata questions. All answer FALSE when nothing is attached,
    # which is what `allow_nil` delegation gives Rails and what lets
    # campfire's `case when attachment.video? … when attachment
    # .representable?` fall through to neither branch.
    def video?
      content_type.to_s.start_with?("video/")
    end

    def image?
      content_type.to_s.start_with?("image/")
    end

    def audio?
      content_type.to_s.start_with?("audio/")
    end

    # Rails: "can a variant be produced from this blob's content type?"
    # Answered from the content type, as Rails does — the processor
    # here is identity, so the answer decides which PATH a view takes
    # (inline image vs. download link), not whether pixels change.
    def variable?
      b = blob
      b.nil? ? false : b.variable?
    end

    # Rails: a previewer (ffmpeg for video, poppler/mutool for PDF)
    # can produce a still — the video one is modeled (`Preview`). The
    # answer decides which PATH a view takes (campfire's `<video
    # poster=…>` against a download link), as `variable?` does.
    def previewable?
      b = blob
      b.nil? ? false : b.previewable?
    end

    # Rails: `variable? || previewable?`.
    def representable?
      variable? || previewable?
    end

    # Rails' `analyze` reads the blob's bytes to fill its metadata.
    # The bytes were analyzed when they were uploaded (`Blob
    # .create_and_upload!`), so there is nothing left to do — nil is
    # the `allow_nil` delegation's own answer for an unattached one.
    def analyze
      nil
    end

    # Rails' `variant(:thumb)`: the declared variation by name, over
    # this attachment's blob — see the class header and
    # `VariantWithRecord`. A name the block never declared is Rails'
    # own ArgumentError. An inline transformation hash is not lowered
    # (nothing in the corpus writes one) and answers the identity
    # variant, the original served under the variant route.
    def variant(transformations)
      VariantWithRecord.new(blob, find_variation(transformations))
    end

    # Rails answers a `Preview` here for a previewable blob and a variant
    # otherwise; this stays the VARIANT so the reader has one type (a
    # union would box every image on the room page). campfire only asks
    # for a representation off the `video?`-guarded branch, and a video
    # reaches `preview` by name.
    def representation(transformations)
      VariantWithRecord.new(blob, find_variation(transformations))
    end

    # Reverse index walk (last-wins deduplication), not `each`: spinel keeps
    # a typed ivar array unboxed only while every use is one the unboxed
    # array supports, and `each` from a block is not on that list.
    def find_variation(transformations)
      return transformations if transformations.is_a?(Variation)
      if transformations.is_a?(VariantTransformations)
        return transformations.to_variation
      end
      return nil unless transformations.is_a?(Symbol)
      name = transformations.to_s
      i = @variations.length - 1
      while i >= 0
        v = @variations[i]
        return v if v.name == name
        i -= 1
      end
      raise ArgumentError, "Cannot find variant :" + name + " for " + @record_type + "#" + @name
    end

    # Variations marked `preprocessed: true` (last-wins deduplicated, in
    # declaration order).
    def preprocessed_variations
      out = []
      seen = []
      i = @variations.length - 1
      while i >= 0
        v = @variations[i]
        if !seen.include?(v.name)
          seen << v.name
          out << v if v.preprocessed == true
        end
        i -= 1
      end
      out.reverse
    end

    # Rails' `preview(transformations)`: the poster frame of a video,
    # as a `Preview` over this attachment's blob. `transformations` is
    # an `ActiveStorage::Variation` — `lower::attached` builds one from
    # the inline `format: :webp, resize_to_limit: [w, h]` hash at the
    # call site — or nil for the poster as drawn. On a blob that is not
    # previewable the previewer itself refuses (ffmpeg has no poster
    # for an image), which is where Rails' `UnpreviewableError` lands.
    # A declared NAME resolves here, as `variant(:thumb)` does:
    # campfire's `preview(:poster)` names a variant of its
    # `has_one_attached` block, which the poster is then served under.
    def preview(transformations)
      Preview.new(blob, find_variation(transformations))
    end

    # Rails' `Attached::One` delegates `url` to its attachment with
    # `allow_nil: true`, so with nothing attached `record.image.url`
    # (and `record.image&.url`, the proxy itself is never nil) answers
    # nil and a jbuilder `json.image record.image&.url` renders null.
    def url
      b = blob
      b.nil? ? nil : b.redirect_url("")
    end

    # `url_for(attachment)` / `image_tag(attachment)` /
    # `polymorphic_url(attachment)`: the blob's own route, inline. A URL
    # position takes a String, so `lower::attached_url` and the spinel
    # `polymorphic_url` reopen call this reader rather than `url`; with
    # nothing attached it answers "" (Rails raises there).
    def route_url
      b = blob
      b.nil? ? "" : b.redirect_url("")
    end

    # Rails' `attach`, the row half: point this record at `blob` under
    # `@name`. `has_one_attached` REPLACES, so the prior attachment goes
    # first. Rails detaches the old blob and leaves it for a purge job;
    # there is no job here and an orphaned blob row would make
    # `attached?` answer for a file no longer attached, so the row and
    # its bytes go with it — except when `blob` is ALREADY attached:
    # re-attaching the same Blob must not purge its bytes. For a record
    # that is not saved yet, the blob is staged (see `take_staged`).
    def attach_blob(blob)
      @pending_purge = false
      if @record_id.nil? || @record_id == 0
        @staged = blob
        return nil
      end
      load_row
      current = @blob
      if !(current.nil?) && current.id == blob.id
        @staged = nil
        @replaced = true
        return nil
      end
      purge
      ActiveRecord.adapter.insert("active_storage_attachments", {
        "name" => @name,
        "record_type" => @record_type,
        "record_id" => @record_id,
        "blob_id" => blob.id,
        "created_at" => ActiveSupport.db_now,
      })
      @staged = nil
      @row_loaded = false
      @replaced = true
      if blob.representable?
        pre = preprocessed_variations
        if pre.length > 0
          target_blob = blob
          ActiveRecord::Base._after_commit(-> {
            i = 0
            while i < pre.length
              ActiveStorage::TransformJob.perform_later(target_blob, pre[i])
              i += 1
            end
            nil
          })
        end
      end
      nil
    end

    # `logo.attach io:, filename:, content_type:` — the blob is created
    # and uploaded, then attached. DATA, NOT AN IO: `lower::attached
    # ::apply_attach_lowering` rewrites Rails' `attach(io: f, …)` to
    # `attach(f.read, …)` at the call site (see `Blob
    # .create_and_upload!` for why).
    def attach(data, filename, content_type)
      attach_blob(Blob.create_and_upload!(data, filename, content_type))
    end

    # Detach and delete: the attachment row, the blob row, and the
    # bytes — see `attach_blob` on why the blob goes too.
    def purge
      detach_each.each { |blob| blob.purge }
      nil
    end

    # Rails' default on the owner's destroy (`dependent: :purge_later`):
    # the join row goes now, the blob in an `ActiveStorage::PurgeJob`.
    def purge_later
      detach_each.each { |blob| blob.purge_later }
      nil
    end

    # Delete the join row(s) and answer the blobs they held.
    def detach_each
      sql = "SELECT a.id AS attachment_id, " + Blob.columns("b") +
            " FROM active_storage_attachments a " +
            "JOIN active_storage_blobs b ON b.id = a.blob_id WHERE a.record_type = " +
            ActiveRecord.adapter.escape_value(@record_type) +
            " AND a.record_id = " + ActiveRecord::Relation.marked_literal(@record_id) +
            " AND a.name = " + ActiveRecord.adapter.escape_value(@name)
      blobs = []
      ActiveRecord.adapter.select_rows(sql).each do |row|
        ActiveRecord.adapter.delete("active_storage_attachments", row["attachment_id"].to_i)
        blobs.push(Blob.from_row(row))
      end
      @row_loaded = false
      @attachment_id = 0
      @blob = nil
      @pending_purge = false
      blobs
    end

    # `account.logo.destroy` — Rails' `Attached::One` has no `destroy`
    # of its own; the call falls through to the ATTACHMENT record, and
    # destroying that removes the join row while leaving the blob to a
    # `purge_later` job. There is no job here, so this is `purge`
    # under Rails' other name.
    def destroy
      purge
    end
  end

  # Unified attachment value returned by `Attached#attachment`: covers both
  # persisted attachment rows (`id` is an Integer) and staged unsaved
  # attachments (`id` is nil), keeping zero `Ty::Untyped` sites.
  class OneAttachment
    def initialize(id, name, record_type, record_id, blob, variations, record)
      @id = id
      @name = name
      @record_type = record_type
      @record_id = record_id
      @blob = blob
      @variations = variations
      @record = record
    end

    def id
      @id
    end

    def name
      @name
    end

    def record_type
      @record_type
    end

    def record_id
      @record_id
    end

    def blob_id
      b = @blob
      b.nil? ? 0 : b.id
    end

    def blob
      @blob
    end

    def record
      @record
    end

    def filename
      b = @blob
      b.nil? ? nil : b.filename
    end

    def content_type
      b = @blob
      b.nil? ? nil : b.content_type
    end

    def byte_size
      b = @blob
      b.nil? ? 0 : b.byte_size
    end

    def metadata
      b = @blob
      b.nil? ? BlobMetadata.new(0, 0) : b.metadata
    end

    def key
      b = @blob
      b.nil? ? "" : b.key
    end

    def signed_id
      b = @blob
      b.nil? ? "" : b.signed_id
    end

    def download
      b = @blob
      b.nil? ? nil : b.download
    end

    def video?
      content_type.to_s.start_with?("video/")
    end

    def image?
      content_type.to_s.start_with?("image/")
    end

    def audio?
      content_type.to_s.start_with?("audio/")
    end

    def variable?
      b = @blob
      b.nil? ? false : b.variable?
    end

    def previewable?
      b = @blob
      b.nil? ? false : b.previewable?
    end

    def representable?
      variable? || previewable?
    end

    def find_variation(transformations)
      return transformations if transformations.is_a?(Variation)
      if transformations.is_a?(VariantTransformations)
        return transformations.to_variation
      end
      return nil unless transformations.is_a?(Symbol)
      name = transformations.to_s
      i = @variations.length - 1
      while i >= 0
        v = @variations[i]
        return v if v.name == name
        i -= 1
      end
      raise ArgumentError, "Cannot find variant :" + name + " for " + @record_type + "#" + @name
    end

    def variant(transformations)
      VariantWithRecord.new(@blob, find_variation(transformations))
    end

    def representation(transformations)
      VariantWithRecord.new(@blob, find_variation(transformations))
    end

    def preview(transformations)
      Preview.new(@blob, find_variation(transformations))
    end

    def url
      b = @blob
      b.nil? ? nil : b.redirect_url("")
    end

    def route_url
      b = @blob
      b.nil? ? "" : b.redirect_url("")
    end

    def purge
      id = @id
      ActiveRecord.adapter.delete("active_storage_attachments", id) unless id.nil?
      b = @blob
      b.purge unless b.nil?
      nil
    end

    def purge_later
      id = @id
      ActiveRecord.adapter.delete("active_storage_attachments", id) unless id.nil?
      b = @blob
      b.purge_later unless b.nil?
      nil
    end
  end

  # One join row behind `AttachedMany#attachments`. The Attachment
  # MODEL lives under `app/models/` (synthesized); the runtime cannot
  # name it without going gradual, so this value mirrors the surface
  # `uploads.attachments.last` needs — `id` / `blob` / `filename` /
  # `url` — via the same raw-SQL join One already uses.
  class ManyAttachment
    def initialize(id, blob)
      @id = id
      @blob = blob
    end

    def id
      @id
    end

    def blob
      @blob
    end

    def filename
      b = @blob
      b.nil? ? nil : b.filename
    end

    def content_type
      b = @blob
      b.nil? ? nil : b.content_type
    end

    def url
      b = @blob
      b.nil? ? "" : b.redirect_url("")
    end

    # The String reader `lower::attached_url` puts in a URL position
    # (`image_tag(x.image)`). It picks the reader by name, so it can
    # reach this class as well as `Attached`, whose `url` is nilable.
    def route_url
      url
    end

    # Rails' `Attachment#purge`: the join row, then the blob and its bytes.
    def purge
      blob = _detach
      blob.purge unless blob.nil?
      nil
    end

    def purge_later
      blob = _detach
      blob.purge_later unless blob.nil?
      nil
    end

    def _detach
      ActiveRecord.adapter.delete("active_storage_attachments", @id)
      @blob
    end
  end

  # What a `has_many_attached :uploads` reader hands back. Always
  # constructed — never nil — so `uploads.attach` / `uploads.attachments`
  # need no nil guard. Unlike `Attached` (One), `attach_blob` APPENDS:
  # prior rows under the same name stay.
  class AttachedMany
    def initialize(record_type, record_id, name)
      @record_type = record_type
      @record_id = record_id
      @name = name
      @rows = []
      @rows_loaded = false
    end

    # The id of the record this proxy reads for — see `Attached#record_id`.
    def record_id
      @record_id
    end

    def attached?
      attachments.length > 0
    end

    # Every join row for this name on this record — Rails'
    # `Attached::Many#attachments`. Raw SQL (not Relation over the
    # synthesized Attachment MODEL) so the body stays fully typed.
    #
    # A preloaded proxy (`with_attached_<attr>`, or the rich-text
    # `_and_embeds` scope) answers the rows its batch installed through
    # `_preload_rows` without a query; any write below drops them.
    def attachments
      return @rows if @rows_loaded
      return [] if @record_id.nil? || @record_id == 0
      sql = "SELECT a.id AS attachment_id, " + Blob.columns("b") +
            " FROM active_storage_attachments a " +
            "JOIN active_storage_blobs b ON b.id = a.blob_id WHERE a.record_type = " +
            ActiveRecord.adapter.escape_value(@record_type) +
            " AND a.record_id = " + ActiveRecord::Relation.marked_literal(@record_id) +
            " AND a.name = " + ActiveRecord.adapter.escape_value(@name)
      out = []
      ActiveRecord.adapter.select_rows(sql + " ORDER BY a.id").each do |row|
        out.push(ManyAttachment.new(row["attachment_id"].to_i, Blob.from_row(row)))
      end
      out
    end

    # Rails' `<attr>_attachments` association reports whether the
    # batch preloader already installed its rows (`loaded?`), and
    # accepts `.includes(:blob)` / `.preload(:blob)` as a no-op since
    # `attachments` always joins `active_storage_blobs`.
    def loaded?
      @rows_loaded
    end

    def includes(*_names)
      self
    end

    def preload(*_names)
      self
    end

    def to_a
      attachments
    end

    # Rails' `Attached::Many` delegates the collection reads to its
    # attachments: `message.body.embeds.first.blob`.
    def first
      attachments.first
    end

    def last
      attachments.last
    end

    # The batch loader's setter: the rows one `IN` query found for this
    # record, in attachment order.
    def _preload_rows(rows)
      @rows = rows
      @rows_loaded = true
      nil
    end

    # Rails' `Attached::Many` hands every Enumerable call to
    # `attachments` (`delegate_missing_to`); `each` is the one the
    # corpus makes — campfire's `message.body.embeds.each(&:filename)`.
    def each
      rows = attachments
      i = 0
      n = rows.length
      while i < n
        yield rows[i]
        i += 1
      end
      rows
    end

    # More of the same delegation: a jbuilder `json.pictures(record
    # .pictures) do |picture| … end` maps the proxy, and `size` /
    # `empty?` are the reads a view guards it with.
    def map
      out = []
      rows = attachments
      i = 0
      n = rows.length
      while i < n
        out.push(yield rows[i])
        i += 1
      end
      out
    end

    # The block forms the registry answers for an attachments collection, on every target: only the ruby family's
    # overlay includes Enumerable. Not a length read once: a block that clears the rows ends the walk, as `each` does.
    def select
      out = []
      rows = attachments
      i = 0
      while i < rows.length
        row = rows[i]
        out.push(row) if yield row
        i += 1
      end
      out
    end

    def reject
      out = []
      rows = attachments
      i = 0
      while i < rows.length
        row = rows[i]
        out.push(row) unless yield row
        i += 1
      end
      out
    end

    def find
      rows = attachments
      i = 0
      while i < rows.length
        row = rows[i]
        return row if yield row
        i += 1
      end
      nil
    end

    # `photos.find(id)`, which `lower::attached` names apart from the block form above.
    def _find_id(id)
      # Not the text itself for rows a query reads: Rails casts it there ("2-front" is 2), and compares it over loaded rows.
      wanted = @rows_loaded ? id : id.to_i.to_s
      rows = attachments
      i = 0
      n = rows.length
      while i < n
        return rows[i] if rows[i].id.to_s == wanted
        i += 1
      end
      raise ActiveRecord::RecordNotFound.new("Couldn't find ActiveStorage::Attachment with 'id'=" + id, "ActiveStorage::Attachment", "id", id)
    end

    def filter_map
      out = []
      rows = attachments
      i = 0
      while i < rows.length
        value = yield rows[i]
        out.push(value) if value
        i += 1
      end
      out
    end

    def size
      attachments.length
    end

    def length
      attachments.length
    end

    def count
      attachments.length
    end

    def empty?
      attachments.length == 0
    end

    def any?
      attachments.length > 0
    end

    def present?
      attachments.length > 0
    end

    def blank?
      attachments.length == 0
    end

    def blobs
      out = []
      attachments.each do |att|
        b = att.blob
        out.push(b) unless b.nil?
      end
      out
    end

    # `self.embeds = blobs` for blob ids, in order: Rails' replace on
    # assign to a `has_many_attached`. A row whose blob is not listed
    # is detached; a listed blob not yet attached is attached once; an
    # id naming no blob (a stale reference in stored markup) is
    # skipped. Detaching leaves the blob, where Rails would
    # `purge_later` it once nothing else references it.
    def _sync_blob_ids(blob_ids)
      @rows_loaded = false
      kept = []
      attachments.each do |att|
        b = att.blob
        bid = b.nil? ? 0 : b.id
        if blob_ids.include?(bid) && !kept.include?(bid)
          kept.push(bid)
        else
          ActiveRecord.adapter.delete("active_storage_attachments", att.id)
        end
      end
      blob_ids.each do |bid|
        next if kept.include?(bid)
        kept.push(bid)
        blob = Blob.find(bid)
        _insert_attachment(blob) unless blob.nil?
      end
      nil
    end

    # APPEND — prior attachments under `@name` stay. One's `attach_blob`
    # purges first; Many must not. A blob that is attached already stays
    # attached once, as Rails keeps it: the index of its migration is
    # unique for a record, a name and a blob.
    def attach_blob(blob)
      @rows_loaded = false
      return nil if _attached_already?(blob)
      _insert_attachment(blob)
    end

    def _attached_already?(blob)
      return false if @record_id.nil? || @record_id == 0
      sql = "SELECT id FROM active_storage_attachments WHERE record_type = " +
            ActiveRecord.adapter.escape_value(@record_type) +
            " AND record_id = " + ActiveRecord::Relation.marked_literal(@record_id) +
            " AND name = " + ActiveRecord.adapter.escape_value(@name) +
            " AND blob_id = " + ActiveRecord.adapter.escape_value(blob.id) + " LIMIT 1"
      ActiveRecord.adapter.select_rows(sql).length > 0
    end

    def _insert_attachment(blob)
      # Rails keeps the attachment of a record that is not saved yet
      # until `save`. This proxy keeps no such changes, and a row for
      # record 0 would belong to no record.
      raise "has_many_attached: attach to a record that is not saved yet is not supported (#{@record_type}##{@name})" if @record_id.nil? || @record_id == 0
      @rows_loaded = false
      ActiveRecord.adapter.insert("active_storage_attachments", {
        "name" => @name,
        "record_type" => @record_type,
        "record_id" => @record_id,
        "blob_id" => blob.id,
        "created_at" => ActiveSupport.db_now,
      })
      nil
    end

    # DATA, NOT AN IO: `lower::attached::apply_attach_lowering` grounds
    # `attach(io: …)` / `attach([…])` at the call site.
    def attach(data, filename, content_type)
      attach_blob(Blob.create_and_upload!(data, filename, content_type))
    end

    def purge
      detach_each.each { |blob| blob.purge }
      nil
    end

    def purge_later
      detach_each.each { |blob| blob.purge_later }
      nil
    end

    def detach_each
      blobs = []
      attachments.each do |att|
        blob = att.blob
        ActiveRecord.adapter.delete("active_storage_attachments", att.id)
        blobs.push(blob) unless blob.nil?
      end
      @rows_loaded = false
      blobs
    end

    def destroy
      purge
    end
  end

  class Attached
    One = Attached
    Many = AttachedMany
  end

  # Rails' `ActiveStorage::VariantRecord`, the model behind
  # `active_storage_variant_records`, as far as a test reads it:
  # campfire asserts that serving a poster made when the message was
  # posted makes no further variant (`assert_no_difference ->
  # { ActiveStorage::VariantRecord.count }`).
  class VariantRecord
    def self.count
      rows = ActiveRecord.adapter.select_rows("SELECT count(*) AS n FROM active_storage_variant_records")
      rows.length == 0 ? 0 : rows[0]["n"].to_i
    end
  end

  # Rails' `ActiveStorage::PurgeJob`, in the shape a lowered app job's
  # `perform_later` takes: recorded by name (`assert_enqueued_jobs
  # only: ActiveStorage::PurgeJob`), run inline, queued behind the
  # request, or held for the test adapter. The work is `perform`, as in
  # Rails, so an app that reopens the job to change it is the one that
  # runs (`emit::ruby::reopen`).
  class PurgeJob
    def perform(blob)
      blob.purge
      nil
    end

    def self.perform_later(blob)
      ActiveJob.record_performed("ActiveStorage::PurgeJob")
      if !ActiveJob.enqueue_only
        if ActiveJob.drain_registered
          ActiveJob.enqueue(-> {
            new.perform(blob)
            nil
          })
        else
          new.perform(blob)
        end
      else
        ActiveJob.hold("ActiveStorage::PurgeJob", -> {
          new.perform(blob)
          nil
        })
      end
      nil
    end
  end

  # Rails' `ActiveStorage::TransformJob`, mirroring `PurgeJob`: preprocesses
  # a variant (or video preview variant) on commit, inline or through the
  # background drain / test adapter hold.
  class TransformJob
    def perform(blob, variation)
      if blob.variable?
        ActiveStorage::VariantWithRecord.new(blob, variation).process
      elsif blob.previewable?
        ActiveStorage::Preview.new(blob, variation).variant.process
      end
      nil
    end

    def self.perform_later(blob, variation)
      ActiveJob.record_performed("ActiveStorage::TransformJob")
      if !ActiveJob.enqueue_only
        if ActiveJob.drain_registered
          ActiveJob.enqueue(-> {
            new.perform(blob, variation)
            nil
          })
        else
          new.perform(blob, variation)
        end
      else
        ActiveJob.hold("ActiveStorage::TransformJob", -> {
          new.perform(blob, variation)
          nil
        })
      end
      nil
    end
  end
end

# Attachment reflection hooks on `ActiveRecord::Base` (reopened here rather
# than in `active_record/base.rb` because `base.rb` is transpiled into strict
# targets that do not ship `active_storage.rb`). Models with attachments
# override `_attachment_names`, `_attachment_macros`, and
# `_attachment_variations` via `lower::attached::push_attachment_reflections`.
module ActiveRecord
  class Base
    def self._attachment_names
      []
    end

    def self._attachment_macros
      []
    end

    def self._attachment_variations
      []
    end

    def self.reflect_on_attachment(name)
      reflect_on_attachment_at(name.to_s, 0)
    end

    def self.reflect_on_attachment_at(needle, i)
      names = _attachment_names
      return nil if i >= names.length
      att = names[i]
      if att.to_s == needle
        macro = _attachment_macros[i]
        vars = _attachment_variations[i]
        if macro == :has_many_attached
          return ActiveStorage::Reflection::HasManyAttachedReflection.new(att, vars)
        else
          return ActiveStorage::Reflection::HasOneAttachedReflection.new(att, vars)
        end
      end
      reflect_on_attachment_at(needle, i + 1)
    end

    def self.reflect_on_all_attachments
      reflect_on_all_attachments_at(0, [])
    end

    def self.reflect_on_all_attachments_at(i, out)
      names = _attachment_names
      return out if i >= names.length
      att = names[i]
      macro = _attachment_macros[i]
      vars = _attachment_variations[i]
      if macro == :has_many_attached
        out << ActiveStorage::Reflection::HasManyAttachedReflection.new(att, vars)
      else
        out << ActiveStorage::Reflection::HasOneAttachedReflection.new(att, vars)
      end
      reflect_on_all_attachments_at(i + 1, out)
    end
  end
end

# Active Storage's ROUTE helpers, reopened onto the app's generated
# `RouteHelpers` module.
#
# They live here rather than in `lower::routes_to_library` because they
# are not the app's routes: Rails mounts them from the Active Storage
# engine, so `config/routes.rb` never names them and the generator that
# reads it cannot know they exist. The routes themselves are served by
# the ruby family's `ActiveStorage::Routes` (the engine's three
# controllers), which is why the URL shapes here are Rails' own:
#
#   /rails/active_storage/blobs/redirect/:signed_id/*filename
#   /rails/active_storage/blobs/proxy/:signed_id/*filename
#   /rails/active_storage/representations/redirect/:signed_blob_id/:variation_key/*filename
#   /rails/active_storage/disk/:encoded_key/*filename
#   /rails/active_storage/direct_uploads              (POST)
#   /rails/active_storage/disk/:encoded_token         (PUT)
#
# `disposition` and `only_path` are spelled out because those are the
# two options an ingested app has written. `_url` is the same string as
# `_path`: the app's own `_url` helpers are lowered host-less too.
module RouteHelpers
  # Rails' `rails_blob_path` takes a Blob, an Attachment or an Attached
  # (`resolve("ActiveStorage::Blob")` and `resolve("ActiveStorage::Attachment")`
  # route each to the blob's redirect route), as `rails_storage_redirect_path`
  # below does.
  def self.rails_blob_path(model, disposition: nil, only_path: nil)
    b = storage_blob(model)
    b.nil? ? "" : b.redirect_url(disposition.to_s)
  end

  # The direct-upload endpoint (`POST`), which Rails mounts on every
  # app; campfire's suite asserts its guard.
  def self.rails_direct_uploads_path
    "/rails/active_storage/direct_uploads"
  end

  def self.rails_direct_uploads_url
    "#{Rails.application.request_url_protocol}#{Rails.application.request_url_host}#{rails_direct_uploads_path}"
  end

  def self.rails_blob_url(model, disposition: nil, only_path: nil)
    rails_blob_path(model, disposition: disposition, only_path: only_path)
  end

  # The engine's two `direct` routes over a blob. `rails_storage_redirect`
  # is the route `rails_blob` resolves to under Rails' default
  # `resolve_model_to_route`; `rails_storage_proxy` names the proxy
  # route, which serves the bytes through the app. Rails' blocks take
  # whatever answers `signed_id`: the Blob itself or its attachment.
  def self.rails_storage_proxy_path(model, disposition: nil, only_path: nil)
    b = storage_blob(model)
    b.nil? ? "" : b.proxy_url(disposition.to_s)
  end

  def self.rails_storage_proxy_url(model, disposition: nil, only_path: nil)
    rails_storage_proxy_path(model, disposition: disposition, only_path: only_path)
  end

  def self.rails_storage_redirect_path(model, disposition: nil, only_path: nil)
    b = storage_blob(model)
    b.nil? ? "" : b.redirect_url(disposition.to_s)
  end

  def self.rails_storage_redirect_url(model, disposition: nil, only_path: nil)
    rails_storage_redirect_path(model, disposition: disposition, only_path: only_path)
  end

  # nil when there is none: a link to a missing file (`record.file.blob`
  # when nothing is attached) gets an empty href rather than raising.
  def self.storage_blob(model)
    return nil if model.nil?
    model.is_a?(ActiveStorage::Blob) ? model : model.blob
  end

  def self.rails_representation_path(variant, only_path: nil)
    variant.url
  end

  def self.rails_representation_url(variant, only_path: nil)
    variant.url
  end
end
