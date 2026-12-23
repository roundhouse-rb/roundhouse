# frozen_string_literal: true
# The kt-paperclip gem (8.x), reading side: what `record.photo` answers about a file already attached — its URL, path
# and stored attributes. Storing, processing and deleting files are not here, and a call for them is reported at
# compile time (`ingest::paperclip`). Shipped only for an app with a `has_attached_file`.
module Paperclip
  # A validator's `content_type:`: a String is the type, a Regexp matches it.
  def self.type_among?(type, given)
    given.compact.any? { |one| one.is_a?(Regexp) ? one.match?(type.to_s) : one.to_s == type.to_s }
  end

  # An empty list allows every type.
  def self.type_allowed?(type, given)
    given.compact.empty? || type_among?(type, given)
  end

  def self.type_names(given)
    given.compact.map { |one| one.to_s }.join(", ")
  end

  def self.human_size(size)
    ActiveSupport::NumberHelper.number_to_human_size(size).to_s
  end

  # One entry of `styles:`, given as a geometry, a geometry and a format, or a Hash of them and more.
  class Style
    attr_reader :name, :format

    def initialize(name, given, record)
      @name = name
      @record = record
      @given = given.is_a?(Hash) ? given : {}
      @geometry = given.is_a?(Hash) ? given[:geometry] : (given.is_a?(Array) ? given[0] : given)
      @format = given.is_a?(Hash) ? given[:format] : (given.is_a?(Array) ? given[1] : nil)
    end

    # A lambda is asked with the record.
    def geometry
      @geometry.respond_to?(:call) ? @geometry.call(@record) : @geometry
    end

    def [](key)
      return @name if key == :name
      return geometry if key == :geometry
      return @format if key == :format
      @given[key]
    end
  end

  class Attachment
    DEFAULT_OPTIONS = {
      default_style: :original,
      default_url: "/:attachment/:style/missing.png",
      escape_url: true,
      hash_data: ":class/:attachment/:id/:style/:updated_at",
      hash_digest: "SHA1",
      path: ":rails_root/public:url",
      storage: :filesystem,
      styles: {},
      url: "/system/:class/:attachment/:id_partition/:style/:filename",
      use_timestamp: true
    }.freeze

    # The gem's order, longest first among names that share a beginning: `:id_partition` before `:id`.
    TOKENS = %w[
      url updated_at timestamp style s3_path_url s3_domain_url s3_alias_url rails_root rails_env param id_partition id
      hash fingerprint filename extension dotextension class basename attachment asset_host
    ].freeze

    # `config.paperclip_defaults`, set once at boot.
    def self.defaults
      @defaults || {}
    end

    def self.defaults=(options)
      @defaults = options
    end

    attr_reader :name, :instance, :options

    def initialize(name, instance, options)
      @column = name.to_s
      @name = name.to_sym
      @instance = instance
      @options = _with_storage(_merged(DEFAULT_OPTIONS.merge(Attachment.defaults), options))
    end

    # A Hash under the same option adds to the default one, as in the gem.
    def _merged(defaults, given)
      out = defaults.dup
      given.each do |key, value|
        was = out[key]
        out[key] = was.is_a?(Hash) && value.is_a?(Hash) ? _merged(was, value) : value
      end
      out
    end

    def url(style_name = nil, options = {})
      style = _style(style_name)
      timestamp = @options[:use_timestamp]
      escape = @options[:escape_url]
      if options.is_a?(Hash)
        timestamp = options[:timestamp] if options.key?(:timestamp)
        escape = options[:escape] if options.key?(:escape)
      else
        timestamp = options
      end
      pattern = original_filename.nil? ? _default_url : _pattern(@options[:url])
      found = _interpolate(pattern, style)
      found = _escape(found) if escape
      stamp = updated_at
      return found if !timestamp || stamp.nil?
      "#{found}#{found.match?(/\?.+=/) ? "&" : "?"}#{stamp}"
    end

    # A file on S3 has a signed URL here, which needs the credentials: refused rather than answered without them.
    def expiring_url(_time = 3600, style_name = nil)
      raise NotImplementedError, "Paperclip::Attachment#expiring_url is not supported for S3" if s3? && file?
      url(style_name)
    end

    def path(style_name = nil)
      return nil if original_filename.nil?
      _interpolate(_path_option, _style(style_name))
    end

    def to_s(style_name = nil)
      url(style_name)
    end

    def as_json(options = nil)
      url(options.is_a?(Hash) ? options[:style] : nil)
    end

    def default_style
      @options[:default_style]
    end

    def styles
      given = @options[:styles]
      given = given.call(self) if given.respond_to?(:call)
      found = {}
      given.each { |style, one| found[style.to_sym] = Style.new(style.to_sym, one, @instance) }
      found
    end

    def original_filename
      _read("file_name")
    end

    # A file not saved yet answers for a column the table lacks.
    def size
      _read("file_size") || _waiting_size
    end

    def _waiting_size
      nil
    end

    def content_type
      _read("content_type")
    end

    def fingerprint
      _read("fingerprint")
    end

    def created_at
      _epoch("created_at")
    end

    def updated_at
      _epoch("updated_at")
    end

    def file?
      found = original_filename
      !found.nil? && !found.to_s.strip.empty?
    end

    def present?
      file?
    end

    def blank?
      !file?
    end

    # Asked by a view, whose `present?` is this under another name; the gem has none.
    def empty?
      !file?
    end

    def presence
      file? ? self : nil
    end

    def exists?(_style_name = nil)
      raise NotImplementedError, "Paperclip::Attachment#exists? is not supported for S3" if s3?
      file? && File.exist?(path(_style_name))
    end

    def s3?
      @options[:storage].to_s == "s3"
    end

    def hash_key(style_name = nil)
      secret = @options[:hash_secret]
      raise ArgumentError, "Unable to generate hash without :hash_secret" if secret.nil? || secret == false
      data = _interpolate(@options[:hash_data].to_s, _style(style_name))
      OpenSSL::HMAC.hexdigest(@options[:hash_digest].to_s, secret.to_s, data)
    end

    def bucket_name
      found = _called(@options[:bucket])
      found = _credential(:bucket) if found.nil?
      raise ArgumentError, "missing required :bucket option" if found.nil?
      found.to_s
    end

    def s3_host_name
      found = _called(@options[:s3_host_name])
      found = _credential(:s3_host_name) if found.nil?
      found.nil? ? "s3.amazonaws.com" : found.to_s
    end

    def s3_host_alias
      _called(@options[:s3_host_alias]).to_s
    end

    def _style(style_name)
      (style_name.nil? ? default_style : style_name).to_s
    end

    # On S3 the declared `url` names where in the bucket the file is, and the URL is the bucket's.
    def _with_storage(options)
      return options unless options[:storage].to_s == "s3"
      url = options[:url].is_a?(Symbol) ? ":#{options[:url]}" : options[:url].to_s
      return options.merge({ url: url }) if url.match?(/\A:s3.*url\z/) || url == ":asset_host"
      @declared_url = url
      options.merge({ url: ":s3_path_url" })
    end

    # A Symbol names a method of the record that answers the pattern.
    def _pattern(option)
      option.is_a?(Symbol) ? @instance.public_send(option).to_s : option.to_s
    end

    def _path_option
      path = _pattern(_called(@options[:path]))
      return path if @declared_url.nil?
      path.gsub(":url", @declared_url).sub(%r{\A:rails_root/public/system}, "")
    end

    def _called(option)
      option.respond_to?(:call) ? option.call(self) : option
    end

    def _credential(key)
      given = _called(@options[:s3_credentials])
      return nil if given.nil?
      raise NotImplementedError, "Paperclip's s3_credentials in a file are not supported" unless given.is_a?(Hash)
      own = _entry(given, Rails.env.to_s)
      _entry(own.is_a?(Hash) ? own : given, key.to_s)
    end

    # The entry under a name written as a String or as a Symbol.
    def _entry(given, name)
      given.key?(name.to_sym) ? given[name.to_sym] : given[name]
    end

    def _default_url
      given = @options[:default_url]
      return @instance.public_send(given).to_s if given.is_a?(Symbol)
      _called(given).to_s
    end

    def _read(attribute)
      column = "#{@column}_#{attribute}".to_sym
      @instance.class.schema_columns.include?(column) ? @instance[column] : nil
    end

    def _epoch(attribute)
      time = _time(attribute)
      time.nil? ? nil : time.to_i
    end

    # Not the column's value as it comes: Spinel's indexer answers a datetime's stored text, which is in UTC.
    def _time(attribute)
      value = _read(attribute)
      return nil if value.nil?
      value.is_a?(String) ? ActiveSupport.parse_db_time(value) : value
    end

    def _escape(url)
      URI::RFC2396_PARSER.escape(url).gsub(/[\?\(\)\[\]\+]/) { |found| "%#{found.ord.to_s(16).upcase}" }
    end

    def _interpolate(pattern, style)
      result = pattern
      TOKENS.each do |token|
        name = ":#{token}"
        result = result.gsub(name) { _token(token, style) } if result.include?(name)
      end
      result
    end

    def _token(token, style)
      case token
      when "url" then url(style, timestamp: false, escape: false)
      when "updated_at" then updated_at.to_s
      when "timestamp" then _time("updated_at").in_time_zone.to_s
      when "style" then style
      when "s3_path_url" then "#{_protocol(style)}//#{s3_host_name}/#{bucket_name}/#{_key(style)}"
      when "s3_domain_url" then "#{_protocol(style)}//#{bucket_name}.#{s3_host_name}/#{_key(style)}"
      when "s3_alias_url" then "#{_protocol(style)}//#{s3_host_alias}/#{_aliased_key(style)}"
      when "rails_root" then Rails.root.to_s
      when "rails_env" then Rails.env.to_s
      when "param" then @instance.to_param.to_s
      when "id_partition" then _id_partition(@instance.id)
      when "id" then @instance.id.to_s
      when "hash" then hash_key(style)
      when "fingerprint" then fingerprint.to_s
      when "filename" then [_basename, _extension(style)].reject { |part| part.empty? }.join(".")
      when "extension" then _extension(style)
      when "dotextension" then _extension(style).empty? ? "" : ".#{_extension(style)}"
      when "class" then ActiveSupport::Inflector.pluralize(ActiveSupport::Inflector.underscore(@instance.class.name))
      when "basename" then _basename
      when "attachment" then ActiveSupport::Inflector.pluralize(@column)
      else _key(style)
      end
    end

    def _protocol(style)
      given = @options[:s3_protocol]
      given = given.call(style.to_sym, self) if given.respond_to?(:call)
      given.to_s.empty? ? "" : "#{given}:"
    end

    def _aliased_key(style)
      path(style).to_s.split("/").drop(@options[:s3_prefixes_in_alias] || 0).join("/").sub(%r{\A/}, "")
    end

    def _key(style)
      path(style).to_s.sub(%r{\A/}, "")
    end

    def _basename
      File.basename(original_filename.to_s, ".*")
    end

    def _extension(style)
      declared = styles[style.to_sym]
      format = declared.nil? ? nil : declared.format
      return format.to_s unless format.nil? || format.to_s.empty?
      File.extname(original_filename.to_s).sub(/\A\.+/, "")
    end

    def _id_partition(id)
      return id.to_s.scan(/.{3}/).first(3).join("/") unless id.is_a?(Integer)
      digits = id.to_s.rjust(id < 1_000_000_000 ? 9 : 12, "0")
      digits.scan(/\d{3}/).join("/")
    end
  end
end
