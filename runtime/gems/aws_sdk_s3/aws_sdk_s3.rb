# frozen_string_literal: true
require "net/http"
require "stringio"
require "time"
require "uri"
require_relative "signer"
# The aws-sdk-s3 gem (1.x) for what an app asks of a bucket: put, get, head, delete, copy and list an object, and its
# plain and presigned URLs, through `Aws::S3::Client`, `Resource`, `Bucket` and `Object`. Shipped only for an app that
# names them. Any other operation of the gem is reported at compile time.
module Aws
  module Errors
    class ServiceError < StandardError
      attr_reader :code

      def initialize(code, message)
        super(message)
        @code = code
      end
    end

    class MissingCredentialsError < StandardError
    end

    class MissingRegionError < ArgumentError
    end
  end

  class Credentials
    attr_reader :access_key_id, :secret_access_key, :session_token

    def initialize(access_key_id, secret_access_key, session_token = nil)
      @access_key_id = access_key_id
      @secret_access_key = secret_access_key
      @session_token = session_token
    end
  end

  module S3
    module Errors
      class ServiceError < Aws::Errors::ServiceError
      end

      class AccessDenied < ServiceError
      end

      class Forbidden < ServiceError
      end

      class NoSuchBucket < ServiceError
      end

      class NoSuchKey < ServiceError
      end

      class NotFound < ServiceError
      end

      class SlowDown < ServiceError
      end

      def self.raise_for(code, message)
        case code
        when "AccessDenied" then raise AccessDenied.new(code, message)
        when "Forbidden" then raise Forbidden.new(code, message)
        when "NoSuchBucket" then raise NoSuchBucket.new(code, message)
        when "NoSuchKey" then raise NoSuchKey.new(code, message)
        when "NotFound" then raise NotFound.new(code, message)
        when "SlowDown" then raise SlowDown.new(code, message)
        else raise ServiceError.new(code, message)
        end
      end
    end

    # What a request answers: the headers under the names the gem gives them, and the body where there is one.
    class Output
      attr_reader :body

      def initialize(headers, body)
        @headers = headers
        @body = StringIO.new(body)
      end

      def etag
        @headers["etag"]
      end

      def content_type
        @headers["content-type"]
      end

      def content_length
        @headers["content-length"].to_i
      end

      def cache_control
        @headers["cache-control"]
      end

      def content_disposition
        @headers["content-disposition"]
      end

      def version_id
        @headers["x-amz-version-id"]
      end

      def last_modified
        given = @headers["last-modified"]
        given.nil? ? nil : Time.httpdate(given)
      end

      def metadata
        found = {}
        @headers.each { |name, value| found[name.delete_prefix("x-amz-meta-")] = value if name.start_with?("x-amz-meta-") }
        found
      end
    end

    class CopyResult
      attr_reader :etag

      def initialize(etag)
        @etag = etag
      end
    end

    class CopyOutput
      attr_reader :copy_object_result

      def initialize(etag)
        @copy_object_result = CopyResult.new(etag)
      end
    end

    class Listed
      attr_reader :key, :size, :etag, :last_modified

      def initialize(key, size, etag, last_modified)
        @key = key
        @size = size
        @etag = etag
        @last_modified = last_modified
      end
    end

    class ListOutput
      attr_reader :contents, :key_count, :is_truncated, :next_continuation_token

      def initialize(contents, key_count, is_truncated, next_continuation_token)
        @contents = contents
        @key_count = key_count
        @is_truncated = is_truncated
        @next_continuation_token = next_continuation_token
      end
    end

    class Client
      # Each option that is a header of its own.
      HEADERS = {
        acl: "x-amz-acl", cache_control: "cache-control", content_disposition: "content-disposition",
        content_encoding: "content-encoding", content_language: "content-language", content_type: "content-type",
        metadata_directive: "x-amz-metadata-directive", server_side_encryption: "x-amz-server-side-encryption",
        ssekms_key_id: "x-amz-server-side-encryption-aws-kms-key-id", storage_class: "x-amz-storage-class", tagging: "x-amz-tagging"
      }

      ATTEMPTS = 3

      # What each operation takes here. The compiler reports any other option it can see (`lower::aws_s3`), and one it
      # cannot raises rather than being dropped.
      SETTINGS = [:region, :credentials, :access_key_id, :secret_access_key, :session_token, :endpoint, :force_path_style]
      PLACE = [:bucket, :key]
      WRITE = PLACE + [:metadata] + HEADERS.keys
      LIST = [:bucket, :prefix, :delimiter, :max_keys, :start_after, :continuation_token]
      SIGN = [:expires_in, :response_cache_control, :response_content_disposition, :response_content_encoding, :response_content_language, :response_content_type, :response_expires] + HEADERS.keys

      # Before anything is sent: without its key, a request for an object is one for the whole bucket.
      def self.required(options, names)
        names.each do |name|
          raise ArgumentError, "missing required parameter params[:#{name}]" if options[name].nil?
        end
        raise ArgumentError, ":bucket must not be blank" if names.include?(:bucket) && options[:bucket].to_s.strip == ""
        # A key of spaces is one.
        raise ArgumentError, ":key must not be blank" if names.include?(:key) && options[:key].to_s == ""
        nil
      end

      def self.named(option, value)
        raise ArgumentError, "missing required option :#{option}" if value.nil?
        raise ArgumentError, "expected :#{option} to be a String, got #{value.class}" unless value.is_a?(String)
        value
      end

      # A wrapper's options are its client's, or that client.
      def self.of(options)
        check("new", options, SETTINGS + [:client])
        options[:client] || Client.new(options)
      end

      def self.check(operation, options, known)
        options.each_key do |option|
          raise NotImplementedError, "aws-sdk-s3's `#{operation}` with `#{option}:` is not modeled" unless known.include?(option)
        end
        nil
      end

      def initialize(options = {})
        Client.check("new", options, SETTINGS)
        given = options[:credentials]
        id = given.nil? ? options[:access_key_id] : given.access_key_id
        secret = given.nil? ? options[:secret_access_key] : given.secret_access_key
        token = given.nil? ? options[:session_token] : given.session_token
        if id.nil?
          id = ENV["AWS_ACCESS_KEY_ID"]
          secret = ENV["AWS_SECRET_ACCESS_KEY"]
          token = ENV["AWS_SESSION_TOKEN"]
        end
        @region = (options[:region] || ENV["AWS_REGION"] || ENV["AWS_DEFAULT_REGION"]).to_s
        raise Aws::Errors::MissingRegionError, "No region was provided. Configure the `:region` option or export the region name to ENV['AWS_REGION']" if @region == ""
        @endpoint = options[:endpoint].to_s
        @path_style = options[:force_path_style] ? true : false
        @known = id.to_s != "" && secret.to_s != ""
        @signer = Signer.new(id.to_s, secret.to_s, token.to_s, @region)
      end

      def put_object(options)
        Client.check("put_object", options, WRITE + [:body])
        Client.required(options, PLACE)
        headers = { "content-type" => "application/octet-stream" }.merge(_headers(options))
        _call("PUT", options, "", headers, _body(options[:body]))
      end

      def get_object(options)
        Client.check("get_object", options, PLACE + [:range])
        Client.required(options, PLACE)
        headers = options[:range].nil? ? {} : { "range" => options[:range].to_s }
        _call("GET", options, "", headers, "")
      end

      def head_object(options)
        Client.check("head_object", options, PLACE)
        Client.required(options, PLACE)
        _call("HEAD", options, "", {}, "")
      end

      def delete_object(options)
        Client.check("delete_object", options, PLACE)
        Client.required(options, PLACE)
        _call("DELETE", options, "", {}, "")
      end

      def copy_object(options)
        Client.check("copy_object", options, WRITE + [:copy_source])
        Client.required(options, PLACE + [:copy_source])
        headers = _headers(options)
        headers["x-amz-copy-source"] = options[:copy_source].to_s
        CopyOutput.new(Client.tag(_call("PUT", options, "", headers, "").body.read.to_s, "ETag"))
      end

      def list_objects_v2(options)
        Client.check("list_objects_v2", options, LIST)
        Client.required(options, [:bucket])
        asked = ["list-type=2"]
        { prefix: "prefix", delimiter: "delimiter", max_keys: "max-keys", start_after: "start-after", continuation_token: "continuation-token" }.each do |option, name|
          asked << "#{name}=#{Signer.escape(options[option])}" unless options[option].nil?
        end
        said = _call("GET", { bucket: options[:bucket], key: "" }, asked.join("&"), {}, "").body.read.to_s
        found = said.scan(%r{<Contents>.*?</Contents>}m).map do |one|
          one = one.to_s
          Listed.new(Client.tag(one, "Key"), Client.tag(one, "Size").to_i, Client.tag(one, "ETag"), Time.iso8601(Client.tag(one, "LastModified")))
        end
        token = Client.tag(said, "NextContinuationToken")
        count = Client.tag(said, "KeyCount")
        ListOutput.new(found, count == "" ? nil : count.to_i, Client.tag(said, "IsTruncated") == "true", token == "" ? nil : token)
      end

      # The text of the first `<name>`, which S3 answers with no attributes.
      def self.tag(xml, name)
        from = xml.index("<#{name}>")
        return "" if from.nil?
        from += name.length + 2
        to = xml.index("</#{name}>", from)
        return "" if to.nil?
        unescape(xml[from, to - from].to_s)
      end

      NAMED = { "lt" => "<", "gt" => ">", "quot" => "\"", "apos" => "'", "amp" => "&" }

      # In one pass: what a reference stands for is not read again.
      def self.unescape(text)
        text.gsub(/&(#x?\h+|[a-z]+);/) do |reference|
          name = reference[1, reference.length - 2].to_s
          if name.start_with?("#x")
            [name.delete_prefix("#x").to_i(16)].pack("U")
          elsif name.start_with?("#")
            [name.delete_prefix("#").to_i].pack("U")
          else
            NAMED.fetch(name, reference)
          end
        end
      end

      def url_of(bucket, key)
        scheme, host, path = _place(bucket, key)
        "#{scheme}://#{host}#{path}"
      end

      def presigned(http_method, bucket, key, options)
        Client.check("presigned_url", options, SIGN)
        Client.required({ bucket: bucket, key: key }, PLACE)
        expires = options[:expires_in] || 900
        raise ArgumentError, "expires_in value of #{expires} exceeds one-week maximum." if expires > 604_800
        raise ArgumentError, "expires_in value of #{expires} cannot be 0 or less." if expires <= 0
        _check
        signed = {}
        asked = []
        options.each do |option, value|
          name = HEADERS[option]
          if option == :content_type
            signed["content-type"] = value.to_s
          elsif option.to_s.start_with?("response_")
            asked << "#{option.to_s.tr("_", "-")}=#{Signer.escape(value)}"
          elsif !name.nil?
            asked << "#{name}=#{Signer.escape(value)}"
          end
        end
        scheme, host, path = _place(bucket, key)
        "#{scheme}://#{host}#{path}?#{@signer.presign(http_method, host, path, asked.join("&"), signed, expires, Time.now)}"
      end

      def _check
        raise Aws::Errors::MissingCredentialsError, "unable to sign request without credentials set" unless @known
      end

      # A bucket's own host, but in the path where a dot in its name would break the certificate's.
      def _place(bucket, key)
        name = bucket.to_s
        rest = key.to_s == "" ? "" : "/" + Signer.escape_path(key.to_s)
        if @endpoint == ""
          host = @region == "us-east-1" ? "s3.amazonaws.com" : "s3.#{@region}.amazonaws.com"
          scheme = "https"
          base = ""
        else
          uri = URI.parse(@endpoint)
          scheme = uri.scheme.to_s
          host = uri.port == uri.default_port ? uri.host.to_s : "#{uri.host}:#{uri.port}"
          base = uri.path.to_s.chomp("/")
        end
        # Nor before an address, or an endpoint with a path of its own.
        in_path = @path_style || name.include?(".") || base != "" || host.match?(/\A(\d+\.\d+\.\d+\.\d+|\[.*\])(:\d+)?\z/)
        return [scheme, host, "#{base}/#{name}#{rest}"] if in_path
        [scheme, "#{name}.#{host}", rest]
      end

      def _headers(options)
        out = {}
        HEADERS.each { |option, name| out[name] = options[option].to_s unless options[option].nil? }
        metadata = options[:metadata]
        metadata.each { |name, value| out["x-amz-meta-#{name}"] = value.to_s } unless metadata.nil?
        out
      end

      # A file is read as it is sent, never held whole.
      def _body(body)
        return "" if body.nil?
        return body if body.is_a?(String) || body.respond_to?(:size)
        body.read.to_s
      end

      def _call(http_method, options, query, headers, body)
        _check
        attempt = 1
        while true
          response = _send(http_method, options, query, headers, body)
          status = response.code.to_i
          # A copy that fails once under way has answered 200 by then, and an answer cut short tells nothing.
          in_xml = headers.key?("x-amz-copy-source") || query.include?("list-type=2")
          status = 500 if status == 200 && in_xml && (response.body.to_s.include?("<Error>") || !response.body.to_s.match?(/<\w/))
          break if status < 500 || attempt >= ATTEMPTS
          sleep(rand * (2**(attempt - 1)))
          attempt += 1
        end
        said = response.body.to_s
        if status >= 300
          code = Client.tag(said, "Code")
          # A HEAD has no body to tell more.
          code = { 403 => "Forbidden", 404 => "NotFound", 500 => "InternalError" }[status] || "Http#{status}Error" if code == ""
          message = Client.tag(said, "Message")
          Errors.raise_for(code, message == "" ? "Aws::S3::Errors::#{code}" : message)
        end
        found = {}
        response.each_header { |name, value| found[name.downcase] = value }
        Output.new(found, said)
      end

      def _send(http_method, options, query, headers, body)
        scheme, host, path = _place(options[:bucket], options[:key])
        path = "/" if path == ""
        signed = @signer.sign(http_method, host, path, query, headers, Signer.sha256_of(body), Time.now)
        uri = URI.parse("#{scheme}://#{host}#{path}")
        http = Net::HTTP.new(uri.host, uri.port)
        http.use_ssl = scheme == "https"
        target = query == "" ? path : "#{path}?#{query}"
        request = case http_method
                  when "PUT" then Net::HTTP::Put.new(target)
                  when "HEAD" then Net::HTTP::Head.new(target)
                  when "DELETE" then Net::HTTP::Delete.new(target)
                  else Net::HTTP::Get.new(target)
                  end
        signed.each { |name, value| request[name] = value }
        # Net::HTTP would ask for a compressed answer, and hide its length.
        request["accept-encoding"] = "identity"
        if http_method == "PUT" && body.is_a?(String)
          request.body = body
        elsif http_method == "PUT"
          body.rewind
          request["content-length"] = body.size.to_s
          request.body_stream = body
        end
        http.request(request)
      end
    end

    class Resource
      attr_reader :client

      def initialize(options = {})
        @client = Client.of(options)
      end

      def bucket(name)
        Bucket.new(name, client: @client)
      end
    end

    class Bucket
      attr_reader :name, :client

      def initialize(name, options = {})
        @name = Client.named(:name, name)
        @client = Client.of(options)
      end

      def object(key)
        Object.new(@name, key, client: @client)
      end

      # Every page, read when asked.
      def objects(options = {})
        found = []
        token = nil
        while true
          asked = options.merge({ bucket: @name })
          asked[:continuation_token] = token unless token.nil?
          page = @client.list_objects_v2(asked)
          page.contents.each { |one| found << object(one.key)._listed(one.size) }
          token = page.next_continuation_token
          break if token.nil?
        end
        found
      end

      def url
        @client.url_of(@name, "")
      end
    end

    class Object
      attr_reader :bucket_name, :key, :client

      def initialize(bucket_name, key, options = {})
        @bucket_name = Client.named(:bucket_name, bucket_name)
        @key = Client.named(:key, key)
        @client = Client.of(options)
      end

      def put(options = {})
        @client.put_object(_here(options))
      end

      def upload_file(source, options = {})
        # Not `File.open` with a block, nor `options.merge` below, until matz/spinel#18227: either had Spinel refuse the program.
        body = source.respond_to?(:read) ? source : File.open(source.to_s, "rb")
        begin
          @client.put_object(_here(options).merge({ body: body }))
        ensure
          body.close unless source.respond_to?(:read)
        end
        true
      end

      def get(options = {})
        @client.get_object(_here(options))
      end

      def delete(options = {})
        @client.delete_object(_here(options))
      end

      def exists?
        @client.head_object(_here({}))
        true
      rescue Errors::NotFound
        false
      end

      def copy_to(target, options = {})
        to = target.is_a?(Object) ? { bucket: target.bucket_name, key: target.key } : _named(target)
        @client.copy_object(options.merge(to).merge({ copy_source: _source(@bucket_name, @key) }))
      end

      def copy_from(source, options = {})
        # A String is the header as it goes out, escaped already.
        return @client.copy_object(_here(options).merge({ copy_source: source })) if source.is_a?(String)
        from = source.is_a?(Object) ? { bucket: source.bucket_name, key: source.key } : source
        # What the source says of itself is over the options.
        given = options.reject { |name, _value| from.key?(name) }
        rest = from.reject { |name, _value| name == :bucket || name == :key }
        @client.copy_object(_here(rest.merge(given)).merge({ copy_source: _source(from[:bucket], from[:key]) }))
      end

      def move_to(target, options = {})
        to = target.is_a?(Object) ? { bucket: target.bucket_name, key: target.key } : _named(target)
        if to[:bucket] == @bucket_name && to[:key] == @key
          raise ArgumentError, "cannot move #{@bucket_name}/#{@key} onto itself; the target must be a different bucket or key"
        end
        copy_to(target, options)
        delete
      end

      def public_url
        @client.url_of(@bucket_name, @key)
      end

      def presigned_url(http_method, options = {})
        @client.presigned(http_method.to_s.upcase, @bucket_name, @key, options)
      end

      def size
        @size || content_length
      end

      def content_length
        _head.content_length
      end

      def content_type
        _head.content_type
      end

      def etag
        _head.etag
      end

      def last_modified
        _head.last_modified
      end

      def metadata
        _head.metadata
      end

      def _listed(size)
        @size = size
        self
      end

      # Asked once, as the gem loads an object.
      def _head
        @head ||= @client.head_object(_here({}))
      end

      def _here(options)
        options.merge({ bucket: @bucket_name, key: @key })
      end

      def _source(bucket, key)
        "#{bucket}/#{Signer.escape_path(key.to_s)}"
      end

      # "bucket/key" too.
      def _named(place)
        return place unless place.is_a?(String)
        bucket, key = place.split("/", 2)
        { bucket: bucket, key: key }
      end
    end

    class Presigner
      METHODS = { get_object: "GET", put_object: "PUT", head_object: "HEAD", delete_object: "DELETE" }

      def initialize(options = {})
        @client = Client.of(options)
      end

      def presigned_url(operation, options = {})
        rest = options.reject { |name, _value| name == :bucket || name == :key }
        @client.presigned(METHODS.fetch(operation.to_sym), options[:bucket], options[:key], rest)
      end
    end
  end
end
