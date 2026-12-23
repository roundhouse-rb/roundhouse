# frozen_string_literal: true
require "openssl"
# AWS Signature Version 4 for Amazon S3, as aws-sigv4 1.12 makes it: the signature every request and presigned URL
# of `aws_sdk_s3.rb` carries.
module Aws
  module S3
    class Signer
      ALGORITHM = "AWS4-HMAC-SHA256"
      UNSIGNED = "UNSIGNED-PAYLOAD"

      def initialize(access_key_id, secret_access_key, session_token, region)
        @access_key_id = access_key_id
        @secret_access_key = secret_access_key
        @session_token = session_token
        @region = region
      end

      # `headers` with what signs the request added. `path` and `query` are as they go on the wire.
      def sign(http_method, host, path, query, headers, content_sha256, time)
        stamp = time.utc.strftime("%Y%m%dT%H%M%SZ")
        signed = {}
        headers.each { |name, value| signed[name.downcase] = value.to_s }
        signed["host"] = host
        signed["x-amz-date"] = stamp
        signed["x-amz-content-sha256"] = content_sha256
        signed["x-amz-security-token"] = @session_token unless @session_token == ""
        signature = _signature(http_method, path, query, signed, content_sha256, stamp)
        signed["authorization"] = "#{ALGORITHM} Credential=#{_credential(stamp)}, SignedHeaders=#{_names(signed)}, Signature=#{signature}"
        signed
      end

      # The query of a URL that carries its own signature for `expires_in` seconds.
      def presign(http_method, host, path, query, headers, expires_in, time)
        stamp = time.utc.strftime("%Y%m%dT%H%M%SZ")
        signed = {}
        headers.each { |name, value| signed[name.downcase] = value.to_s }
        signed["host"] = host
        given = { "X-Amz-Algorithm" => ALGORITHM, "X-Amz-Credential" => _credential(stamp), "X-Amz-Date" => stamp, "X-Amz-Expires" => expires_in.to_s }
        given["X-Amz-Security-Token"] = @session_token unless @session_token == ""
        given["X-Amz-SignedHeaders"] = _names(signed)
        parts = query == "" ? [] : [query]
        given.each { |name, value| parts << "#{name}=#{Signer.escape(value)}" }
        whole = parts.join("&")
        "#{whole}&X-Amz-Signature=#{_signature(http_method, path, whole, signed, UNSIGNED, stamp)}"
      end

      def self.sha256(data)
        OpenSSL::Digest::SHA256.hexdigest(data)
      end

      # The same of a String or of a file, read a piece at a time.
      def self.sha256_of(body)
        return sha256(body) if body.is_a?(String)
        digest = OpenSSL::Digest::SHA256.new
        body.rewind
        while (piece = body.read(1_048_576))
          digest.update(piece)
        end
        body.rewind
        digest.hexdigest
      end

      # All but the unreserved characters, a space as %20.
      def self.escape(text)
        out = +""
        text.to_s.b.each_byte do |byte|
          char = byte.chr
          out << (char.match?(/[A-Za-z0-9\-._~]/) ? char : format("%%%02X", byte))
        end
        out
      end

      def self.escape_path(path)
        path.split("/", -1).map { |part| escape(part) }.join("/")
      end

      def _signature(http_method, path, query, headers, content_sha256, stamp)
        lines = headers.keys.sort.map { |name| "#{name}:#{headers[name].to_s.gsub(/\s+/, " ").strip}\n" }.join
        request = [http_method, path == "" ? "/" : path, _sorted(query), lines, _names(headers), content_sha256].join("\n")
        text = [ALGORITHM, stamp, _scope(stamp), Signer.sha256(request)].join("\n")
        key = _hmac("AWS4" + @secret_access_key, stamp[0, 8].to_s)
        [@region, "s3", "aws4_request"].each { |part| key = _hmac(key, part) }
        OpenSSL::HMAC.hexdigest("SHA256", key, text)
      end

      def _sorted(query)
        query.split("&").map { |pair| pair.include?("=") ? pair : pair + "=" }.sort_by { |pair| pair.split("=", 2) }.join("&")
      end

      def _names(headers)
        headers.keys.sort.join(";")
      end

      def _scope(stamp)
        "#{stamp[0, 8]}/#{@region}/s3/aws4_request"
      end

      def _credential(stamp)
        "#{@access_key_id}/#{_scope(stamp)}"
      end

      def _hmac(key, text)
        OpenSSL::HMAC.digest("SHA256", key, text)
      end
    end
  end
end
