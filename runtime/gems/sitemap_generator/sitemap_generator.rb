# frozen_string_literal: true
# sitemap_generator 6.3.0, ported for the Spinel tree: the LinkSet a
# `config/sitemap.rb` drives through `SitemapGenerator::Sitemap.create`,
# writing the sitemaps (and the index, once there is more than one) the
# gem writes, byte for byte before gzip. The ruby family runs the gem
# itself; both run the config as roundhouse compiles it
# (`ingest::sitemap_config`), which calls `create(yield_sitemap: true)`.
#
# The gem's shapes this cannot keep, and what stands in for them:
#
# - `SitemapUrl < Hash` and `SitemapLocation < Hash` are plain classes
#   with readers (a subclass of a builtin is not a shape Spinel carries);
# - the `Sitemap` proxy (`method_missing` onto a lazily made LinkSet) is
#   the LinkSet itself;
# - `set_options`'s `send("#{key}=")` is a `case` over the settings;
# - the text escape is Builder 3.3's (`XChar.encode` and `_escape`), not
#   the Builder gem.
#
# NOT HERE (each raises SitemapError, and `ingest::sitemap_config`
# reports a literal use): `group`, `ping_search_engines`, an adapter
# other than the file one, `create` without `yield_sitemap`, and the
# image, video, news, alternate, mobile and pagemap extensions of a link.
require "fileutils"
require "time"
require "uri"
require "zlib"

module SitemapGenerator
  class SitemapError < StandardError
  end

  class SitemapFullError < SitemapError
  end

  class SitemapFinalizedError < SitemapError
  end

  MAX_SITEMAP_FILES = 50_000
  MAX_SITEMAP_LINKS = 50_000
  MAX_SITEMAP_NEWS = 1_000
  MAX_SITEMAP_FILESIZE = 50_000_000

  URLSET_START = "<?xml version=\"1.0\" encoding=\"UTF-8\"?><urlset xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\" xsi:schemaLocation=\"http://www.sitemaps.org/schemas/sitemap/0.9 http://www.sitemaps.org/schemas/sitemap/0.9/sitemap.xsd\" xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\" xmlns:image=\"http://www.google.com/schemas/sitemap-image/1.1\" xmlns:video=\"http://www.google.com/schemas/sitemap-video/1.1\" xmlns:news=\"http://www.google.com/schemas/sitemap-news/0.9\" xmlns:mobile=\"http://www.google.com/schemas/sitemap-mobile/1.0\" xmlns:pagemap=\"http://www.google.com/schemas/sitemap-pagemap/1.0\" xmlns:xhtml=\"http://www.w3.org/1999/xhtml\">"
  URLSET_END = "</urlset>"
  INDEX_START = "<?xml version=\"1.0\" encoding=\"UTF-8\"?><sitemapindex xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\" xsi:schemaLocation=\"http://www.sitemaps.org/schemas/sitemap/0.9 http://www.sitemaps.org/schemas/sitemap/0.9/siteindex.xsd\" xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\">"
  INDEX_END = "</sitemapindex>"

  # Builder 3.3's text escape: a character XML cannot carry becomes U+FFFD, then & < >.
  def self.xml_text(value)
    out = +""
    value.to_s.each_char do |ch|
      n = ch.ord
      if n == 0x9 || n == 0xA || n == 0xD || (n >= 0x20 && n <= 0xD7FF) || (n >= 0xE000 && n <= 0xFFFD) || (n >= 0x10000 && n <= 0x10FFFF)
        if ch == "&"
          out << "&amp;"
        elsif ch == "<"
          out << "&lt;"
        elsif ch == ">"
          out << "&gt;"
        else
          out << ch
        end
      else
        out << "�"
      end
    end
    out
  end

  # SitemapUrl#w3c_date: a String as it is, else iso8601 with Z as +00:00.
  def self.w3c_date(date)
    return date if date.is_a?(String)
    # (an Integer answers no iso8601: the gem reads it as Unix time, in UTC)
    return Time.at(date).utc.strftime("%Y-%m-%dT%H:%M:%S+00:00") if date.is_a?(Integer)
    date.iso8601.sub(/Z$/i, "+00:00")
  end

  def self.format_float(value)
    return value if value.is_a?(String)
    "%0.1f" % value
  end

  # NumberHelper#number_with_delimiter over an Integer.
  def self.number_with_delimiter(number)
    number.to_s.gsub(/(\d)(?=(\d\d\d)+(?!\d))/, "\\1,")
  end

  # NumberHelper#number_to_human_size: three significant digits, trailing zeros stripped.
  def self.number_to_human_size(number)
    return number.to_s if number.nil?
    n = number.to_i
    if n < 1024
      return "#{n} #{n > 1 || n == 0 ? "Bytes" : "Byte"}"
    end
    units = ["Bytes", "KB", "MB", "GB", "TB"]
    exponent = (Math.log(n.to_f) / Math.log(1024)).to_i
    exponent = units.size - 1 if exponent > units.size - 1
    value = n.to_f / (1024**exponent)
    digits = (Math.log10(value.abs) + 1).floor
    scale = 10.0**(digits - 3)
    rounded = (value / scale).round * scale
    digits = (Math.log10(rounded.abs) + 1).floor
    precision = 3 - digits
    precision = 0 if precision < 0
    text = format("%01.#{precision}f", rounded)
    text = text.sub(/(\.)(\d*[1-9])?0+\z/, "\\1\\2").sub(/\.\z/, "") if text.include?(".")
    "#{text} #{units[exponent]}"
  end

  def self.ellipsis(string, max)
    string.size > max ? (string[0, max - 3] || "") + "..." : string
  end

  def self.append_slash(path)
    s = path.to_s
    s.end_with?("/") || s.empty? ? s : s + "/"
  end

  class SimpleNamer
    attr_reader :count

    def initialize(base, zero = nil, start = 1, extension = ".xml.gz")
      @base = base.to_s
      @zero = zero
      @start = start
      @extension = extension
      @count = zero
    end

    def to_s
      "#{@base}#{@count}#{@extension}"
    end

    def reset
      @count = @zero
    end

    def start?
      @count == @zero
    end

    def next
      if start?
        @count = @start
      else
        @count = @count.to_i + 1
      end
      self
    end
  end

  class FileAdapter
    def write(location, raw_data)
      dir = location.directory
      if !File.exist?(dir)
        FileUtils.mkdir_p(dir)
      elsif !File.directory?(dir)
        raise SitemapError, "#{dir} should be a directory!"
      end
      if location.path.end_with?(".gz")
        Zlib::GzipWriter.open(location.path) { |gz| gz.write(raw_data) }
      else
        File.binwrite(location.path, raw_data)
      end
    end
  end

  class SitemapLocation
    PATH_OUTPUT_WIDTH = 47

    attr_accessor :host, :public_path, :sitemaps_path, :verbose, :create_index, :compress, :max_sitemap_links, :adapter
    attr_reader :namer

    def initialize(host, namer, public_path, sitemaps_path, verbose, create_index, compress, max_sitemap_links, index)
      @host = host
      @namer = namer
      @filename = nil
      @public_path = public_path
      @sitemaps_path = sitemaps_path
      @verbose = verbose ? true : false
      @create_index = create_index
      @compress = compress
      @max_sitemap_links = max_sitemap_links
      @adapter = FileAdapter.new
      @index = index
    end

    def dup_for_next
      SitemapLocation.new(@host, @namer, @public_path, @sitemaps_path, @verbose, @create_index, @compress, @max_sitemap_links, @index)
    end

    def as_index
      SitemapLocation.new(@host, @namer, @public_path, @sitemaps_path, @verbose, @create_index, @compress, @max_sitemap_links, true)
    end

    def namer=(value)
      @namer = value
      @filename = nil
    end

    def filename=(value)
      @filename = value
      @namer = nil
    end

    def host!
      raise SitemapError, "No value set for host" unless @host
      @host
    end

    def sitemaps_dir
      SitemapGenerator.append_slash(@sitemaps_path)
    end

    def directory
      File.expand_path(SitemapGenerator.append_slash(@public_path) + sitemaps_dir)
    end

    def path
      File.expand_path(SitemapGenerator.append_slash(@public_path) + sitemaps_dir + filename)
    end

    def path_in_public
      sitemaps_dir + filename
    end

    def url
      URI.join(host!, sitemaps_dir, filename).to_s
    end

    def filesize
      File.size?(path)
    end

    def filename
      raise SitemapError, "No filename or namer set" unless @filename || @namer
      unless @filename
        name = @namer.to_s
        name = name.sub(/\.gz$/, "") if @compress == false || (@compress == :all_but_first && @namer.start?)
        @filename = name
      end
      @filename
    end

    def reserve_name
      if @namer
        filename
        @namer.next
      end
      @filename
    end

    def reserved_name?
      @filename ? true : false
    end

    def write(data, link_count)
      @adapter.write(self, data)
      puts summary(link_count) if @verbose
    end

    def summary(link_count)
      size = SitemapGenerator.number_to_human_size(filesize)
      if @index
        width = PATH_OUTPUT_WIDTH - 3
        "+ #{"%-#{width}s" % SitemapGenerator.ellipsis(path_in_public, width)} #{"%10s" % link_count} sitemaps / #{"%10s" % size}"
      else
        width = PATH_OUTPUT_WIDTH
        "+ #{"%-#{width}s" % SitemapGenerator.ellipsis(path_in_public, width)} #{"%10s" % link_count} links / #{"%10s" % size}"
      end
    end
  end

  # One `<url>` (or, for the index, `<sitemap>`) entry: the gem's SitemapUrl over the options it writes.
  class SitemapUrl
    attr_reader :loc, :lastmod, :expires, :changefreq, :priority

    def initialize(loc, lastmod, expires, changefreq, priority)
      @loc = loc
      @lastmod = lastmod
      @expires = expires
      @changefreq = changefreq
      @priority = priority
    end

    def self.build(path, options, now)
      options.each_key do |key|
        unless [:priority, :changefreq, :lastmod, :expires, :host].include?(key)
          if [:images, :video, :videos, :news, :mobile, :alternate, :alternates, :pagemap].include?(key)
            raise SitemapError, "the #{key.inspect} extension of a sitemap link is not carried by this build"
          end
          raise ArgumentError, "Unknown key: #{key.inspect}. Valid keys are: :priority, :changefreq, :lastmod, :expires, :host, :images, :video, :news, :videos, :mobile, :alternate, :alternates, :pagemap"
        end
      end
      host = options[:host]
      raise "Cannot generate a url without a host" if host.nil? || host.to_s.strip.empty?
      priority = options.key?(:priority) ? options[:priority] : 0.5
      changefreq = options.key?(:changefreq) ? options[:changefreq] : "weekly"
      lastmod = options.key?(:lastmod) ? options[:lastmod] : now
      rel = path.to_s.sub(/^\//, "")
      loc = rel.empty? ? host.to_s : host.to_s.sub(/\/$/, "") + "/" + rel
      SitemapUrl.new(loc, lastmod, options[:expires], changefreq, priority)
    end

    def to_xml
      out = +"<url>"
      out << "<loc>" << SitemapGenerator.xml_text(@loc) << "</loc>"
      out << "<lastmod>" << SitemapGenerator.xml_text(SitemapGenerator.w3c_date(@lastmod)) << "</lastmod>" if @lastmod
      out << "<expires>" << SitemapGenerator.xml_text(SitemapGenerator.w3c_date(@expires)) << "</expires>" if @expires
      out << "<changefreq>" << SitemapGenerator.xml_text(@changefreq.to_s) << "</changefreq>" if @changefreq
      out << "<priority>" << SitemapGenerator.xml_text(SitemapGenerator.format_float(@priority)) << "</priority>" if @priority
      out << "</url>"
      out
    end

    def to_index_xml
      out = +"<sitemap>"
      out << "<loc>" << SitemapGenerator.xml_text(@loc) << "</loc>"
      out << "<lastmod>" << SitemapGenerator.xml_text(SitemapGenerator.w3c_date(@lastmod)) << "</lastmod>" if @lastmod
      out << "</sitemap>"
      out
    end
  end

  class SitemapFile
    attr_reader :link_count, :filesize, :location

    def initialize(location)
      @location = location
      @link_count = 0
      @xml_content = +""
      @filesize = URLSET_START.bytesize + URLSET_END.bytesize
      @written = false
      @reserved_name = nil
      @frozen = false
    end

    def lastmod
      return nil unless @location.reserved_name?
      File.mtime(@location.path)
    rescue StandardError
      nil
    end

    def empty?
      @link_count == 0
    end

    def file_can_fit?(xml)
      (@filesize + xml.bytesize) < MAX_SITEMAP_FILESIZE && @link_count < max_links
    end

    def max_links
      @location.max_sitemap_links || MAX_SITEMAP_LINKS
    end

    def add(path, options)
      raise SitemapFinalizedError if finalized?
      options[:host] ||= @location.host
      xml = SitemapUrl.build(path, options, Time.now).to_xml
      raise SitemapFullError unless file_can_fit?(xml)
      @xml_content << xml
      @filesize += xml.bytesize
      @link_count += 1
      @link_count
    end

    def finalize!
      raise SitemapFinalizedError if finalized?
      @frozen = true
    end

    def finalized?
      @frozen
    end

    def write
      raise SitemapError, "Sitemap already written!" if written?
      finalize! unless finalized?
      reserve_name
      @location.write(URLSET_START + @xml_content + URLSET_END, @link_count)
      @xml_content = +""
      @written = true
    end

    def written?
      @written
    end

    def reserve_name
      @reserved_name ||= @location.reserve_name
    end

    def reserved_name?
      @reserved_name ? true : false
    end

    # (the name comes again from the namer, which reserving this file's name moved on)
    def new_file
      SitemapFile.new(@location.dup_for_next)
    end
  end

  class SitemapIndexFile
    attr_reader :link_count, :location

    def initialize(location)
      @location = location
      @link_count = 0
      @sitemaps_link_count = 0
      @xml_content = +""
      @filesize = INDEX_START.bytesize + INDEX_END.bytesize
      @written = false
      @reserved_name = nil
      @frozen = false
      @first_sitemap = nil
      @first_sitemap_url = nil
      @create_index = nil
    end

    def add_sitemap(file)
      @sitemaps_link_count += file.link_count
      file.finalize! unless file.finalized?
      if @link_count == 0
        @first_sitemap = file
        @link_count += 1
      else
        reserve_name unless @location.create_index == false
        write_first_sitemap
        file.write
        add_entry(file)
      end
    end

    def total_link_count
      @sitemaps_link_count
    end

    def stats_summary(time_taken)
      str = "Sitemap stats: #{SitemapGenerator.number_with_delimiter(@sitemaps_link_count)} links / #{@link_count} sitemaps"
      minutes = (time_taken / 60).to_i
      seconds = (time_taken % 60).to_i
      str + " / %dm%02ds" % [minutes, seconds]
    end

    def finalize!
      raise SitemapFinalizedError if finalized?
      reserve_name if create_index?
      write_first_sitemap
      @frozen = true
    end

    def finalized?
      @frozen
    end

    def write
      return unless create_index?
      raise SitemapError, "Sitemap already written!" if @written
      reserve_name
      @location.write(INDEX_START + @xml_content + INDEX_END, @link_count)
      @xml_content = +""
      @written = true
    end

    def create_index?
      @create_index || @location.create_index == true || (@location.create_index == :auto && @link_count > 1)
    end

    def index_url
      create_index? || !@first_sitemap_url ? @location.url : @first_sitemap_url
    end

    def reserve_name
      @reserved_name ||= @location.reserve_name
    end

    private

    def add_entry(file)
      lastmod = file.lastmod
      loc = file.location.host!.to_s.sub(/\/$/, "") + "/" + file.location.path_in_public.sub(/^\//, "")
      xml = SitemapUrl.new(loc, lastmod, nil, nil, nil).to_index_xml
      raise SitemapFullError unless (@filesize + xml.bytesize) < MAX_SITEMAP_FILESIZE && @link_count < MAX_SITEMAP_FILES
      @xml_content << xml
      @filesize += xml.bytesize
      @link_count += 1
    end

    def write_first_sitemap
      return unless @first_sitemap
      first = @first_sitemap
      first.write unless first.written?
      add_entry(first)
      @link_count -= 1
      @first_sitemap_url = first.location.url
      @first_sitemap = nil
    end
  end

  class LinkSet
    attr_reader :default_host, :sitemaps_path, :filename, :create_index
    attr_accessor :include_root, :include_index, :max_sitemap_links

    def initialize
      @default_host = nil
      @sitemaps_host = nil
      @sitemaps_path = nil
      @public_path = nil
      @verbose = nil
      @yield_sitemap = nil
      @sitemap = nil
      @sitemap_index = nil
      @added_default_links = false
      @include_root = true
      @include_index = false
      @filename = :sitemap
      @namer = nil
      @search_engines = { google: "http://www.google.com/webmasters/tools/ping?sitemap=%s" }
      @create_index = :auto
      @compress = true
      @max_sitemap_links = MAX_SITEMAP_LINKS
    end

    def create(opts = {}, &block)
      reset!
      set_options(opts)
      raise SitemapError, "create without yield_sitemap: true is not carried by this build" unless yield_sitemap?
      start_time = Time.now
      puts "In '#{public_path}':" if verbose
      block&.call(self)
      finalize!
      puts sitemap_index.stats_summary(Time.now - start_time) if verbose
      self
    end

    def add(link, options = {})
      add_default_links unless @added_default_links
      opts = {}
      options.each { |k, v| opts[k.to_sym] = v }
      opts[:host] = @default_host unless opts.key?(:host)
      begin
        sitemap.add(link, opts)
      rescue SitemapFullError
        finalize_sitemap!
        retry
      rescue SitemapFinalizedError
        @sitemap = sitemap.new_file
        retry
      end
    end

    def group(_opts = {})
      raise SitemapError, "group is not carried by this build"
    end

    def ping_search_engines(*_args)
      raise SitemapError, "ping_search_engines is not carried by this build"
    end

    def link_count
      sitemap_index.total_link_count
    end

    def sitemaps_host
      @sitemaps_host || @default_host
    end

    def sitemap
      @sitemap ||= SitemapFile.new(sitemap_location)
    end

    def sitemap_index
      @sitemap_index ||= SitemapIndexFile.new(sitemap_location.as_index)
    end

    def sitemap_index_url
      sitemap_index.index_url
    end

    def finalize!
      finalize_sitemap!
      finalize_sitemap_index!
    end

    def include_index?
      return false if default_host && sitemaps_host && sitemaps_host != default_host
      @include_index
    end

    def include_root?
      @include_root ? true : false
    end

    # SitemapGenerator.verbose: ENV["VERBOSE"] when it reads as a boolean, else true.
    def verbose
      if @verbose.nil?
        env = ENV["VERBOSE"].to_s.downcase
        @verbose = !%w[false f no n 0].include?(env) || env.empty?
        @verbose = true if %w[true t yes y 1].include?(env)
      end
      @verbose
    end

    def verbose=(value)
      @verbose = value
    end

    def yield_sitemap?
      @yield_sitemap ? true : false
    end

    def yield_sitemap=(value)
      @yield_sitemap = value
    end

    def default_host=(value)
      @default_host = value
      pending_locations.each { |l| l.host = value }
    end

    # The locations a setting reaches before their files are finalized (LinkSet#update_location_info).
    def pending_locations
      out = []
      out << @sitemap_index.location if @sitemap_index && !@sitemap_index.finalized?
      out << @sitemap.location if @sitemap && !@sitemap.finalized?
      out
    end

    def sitemaps_host=(value)
      @sitemaps_host = value
      pending_locations.each { |l| l.host = value }
    end

    # (Pathname#+ over the app root: a relative path under it, "." adding nothing)
    def public_path=(value)
      path = SitemapGenerator.append_slash(value)
      root = Rails.root.to_s
      @public_path = path.start_with?("/") || root == "." ? path : SitemapGenerator.append_slash(root) + path
      pending_locations.each { |l| l.public_path = @public_path }
      @public_path
    end

    def public_path
      @public_path ||= (self.public_path = "public/")
    end

    def sitemaps_path=(value)
      @sitemaps_path = value
      pending_locations.each { |l| l.sitemaps_path = value }
    end

    def filename=(value)
      @filename = value
      @namer = SimpleNamer.new(value)
      pending_locations.each { |l| l.namer = @namer }
    end

    def search_engines=(value)
      @search_engines = value || {}
    end

    def search_engines
      @search_engines || {}
    end

    def create_index=(value)
      @create_index = value
      @sitemap_index.location.create_index = value if @sitemap_index && !@sitemap_index.finalized?
    end

    def compress=(value)
      @compress = value
      @sitemap_index.location.compress = value if @sitemap_index
      @sitemap.location.compress = value if @sitemap
    end

    def compress
      @compress
    end

    def namer
      @namer ||= SimpleNamer.new(@filename)
    end

    def set_options(opts)
      opts.each do |key, value|
        case key.to_sym
        when :default_host then self.default_host = value
        when :sitemaps_host then self.sitemaps_host = value
        when :public_path then self.public_path = value
        when :sitemaps_path then self.sitemaps_path = value
        when :filename then self.filename = value
        when :verbose then self.verbose = value
        when :yield_sitemap then self.yield_sitemap = value
        when :include_root then self.include_root = value
        when :include_index then self.include_index = value
        when :create_index then self.create_index = value
        when :compress then self.compress = value
        when :max_sitemap_links then self.max_sitemap_links = value
        when :search_engines then self.search_engines = value
        else raise SitemapError, "the #{key.inspect} option is not carried by this build"
        end
      end
    end

    private

    def add_default_links
      @added_default_links = true
      add("/", { lastmod: Time.now, priority: 1.0 }) if include_root?
      raise SitemapError, "include_index is not carried by this build" if include_index?
    end

    def finalize_sitemap!
      return if sitemap.finalized?
      add_default_links unless @added_default_links
      sitemap_index.add_sitemap(sitemap) unless sitemap.empty?
    end

    def finalize_sitemap_index!
      return if sitemap_index.finalized?
      sitemap_index.finalize!
      sitemap_index.write
    end

    def reset!
      @sitemap_index = nil if @sitemap_index&.finalized?
      @sitemap = nil if @sitemap&.finalized?
      namer.reset
      @added_default_links = false
    end

    def sitemap_location
      SitemapLocation.new(sitemaps_host, namer, public_path, @sitemaps_path, verbose, @create_index, @compress, @max_sitemap_links, false)
    end
  end

  Sitemap = LinkSet.new

  # The receiver of a config file: `Interpreter.new(opts)` sets the options on the LinkSet, and `run` is the app's
  # compiled `config/sitemap.rb` (`ingest::sitemap_config`).
  class Interpreter
    def initialize(opts = {})
      @linkset = opts.key?(:link_set) ? opts[:link_set] : Sitemap
      rest = {}
      opts.each { |k, v| rest[k] = v unless k == :link_set }
      @linkset.set_options(rest)
    end

    def add(link, options = {})
      @linkset.add(link, options)
    end

    def sitemap
      @linkset
    end
  end
end
