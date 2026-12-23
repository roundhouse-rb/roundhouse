//! The app and script `emit_and_run::aws_s3` and its Spinel lane share: aws-sdk-s3's calls from an app's own code, against
//! a small S3 in the same process. The requests and answers are the gem's (1.250), compared over the same server.

use super::emit_and_run;

const LOCK: &str = "GEM\n  remote: https://rubygems.org/\n  specs:\n    aws-sdk-s3 (1.250.0)\n\nPLATFORMS\n  ruby\n\nDEPENDENCIES\n  aws-sdk-s3\n";

pub(crate) fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("Gemfile.lock", LOCK)
        .write("db/schema.rb", "ActiveRecord::Schema.define do\nend\n")
        .write(
            "app/models/file_keeper.rb",
            r#"class FileKeeper
  def initialize(port)
    @resource = Aws::S3::Resource.new(region: "ap-northeast-1", access_key_id: "AK", secret_access_key: "SK", endpoint: "http://127.0.0.1:#{port}", force_path_style: true)
  end

  def bucket
    @resource.bucket("b")
  end

  def put(key, text)
    bucket.object(key).put(body: text, content_type: "text/plain", metadata: { "who" => "me" })
  end

  def put_file(key, text)
    file = Tempfile.new("part")
    file.write(text)
    file.flush
    bucket.object(key).upload_file(file.path)
  end

  def read(key)
    bucket.object(key).get.body.read
  rescue Aws::S3::Errors::NoSuchKey => e
    e.code
  end

  def told(key)
    found = @resource.client.head_object(bucket: "b", key: key)
    [found.content_type, found.content_length, found.metadata["who"]]
  end

  def there?(key)
    bucket.object(key).exists?
  end

  def keys(prefix)
    bucket.objects(prefix: prefix).map { |one| one.key }
  end

  def copy(from, to)
    bucket.object(from).copy_to(bucket: "b", key: to)
  end

  def drop(key)
    bucket.object(key).delete
  end

  def refused(key)
    drop(key)
    "sent"
  rescue ArgumentError => e
    e.message
  end

  def links(key)
    object = bucket.object(key)
    [object.public_url, object.presigned_url(:get, expires_in: 60)]
  end
end
"#,
        )
}

pub(crate) const SCRIPT: &str = r##"def check(what, got, want)
  raise "#{what}: #{got.inspect}, want #{want.inspect}" unless got == want
end
server = TCPServer.new("127.0.0.1", 0)
port = server.addr[1]
kept = {}
kinds = {}
Thread.new do
  while true
    client = server.accept
    verb, target, _ = client.gets.to_s.split(" ")
    headers = {}
    while (line = client.gets.to_s.chomp) != ""
      name, value = line.split(": ", 2)
      headers[name.to_s.downcase] = value.to_s
    end
    body = client.read(headers["content-length"].to_i).to_s
    path, query = target.to_s.split("?", 2)
    status = "200"
    answer = ""
    extra = ""
    if query.to_s.include?("list-type=2")
      listed = kept.keys.sort.select { |key| key.start_with?("/b/c/") }.map { |key| "<Contents><Key>#{key.delete_prefix("/b/")}</Key><Size>1</Size><LastModified>2026-01-02T03:04:05.000Z</LastModified></Contents>" }
      answer = "<ListBucketResult><IsTruncated>false</IsTruncated>#{listed.join}</ListBucketResult>"
    elsif verb == "PUT"
      from = headers["x-amz-copy-source"]
      kept[path.to_s] = from.nil? ? body : kept["/" + from].to_s
      kinds[path.to_s] = headers["content-type"].to_s
      answer = "<CopyObjectResult><ETag>x</ETag></CopyObjectResult>" unless from.nil?
      status = "403" unless headers["authorization"].to_s.start_with?("AWS4-HMAC-SHA256 Credential=AK/")
    elsif verb == "DELETE"
      kept.delete(path.to_s)
      status = "204"
    elsif kept.key?(path.to_s)
      answer = kept[path.to_s].to_s
      extra = "content-type: #{kinds[path.to_s]}\r\nx-amz-meta-who: me\r\n"
    else
      status = "404"
      answer = "<Error><Code>NoSuchKey</Code><Message>gone</Message></Error>"
    end
    client.write("HTTP/1.1 #{status} X\r\n#{extra}content-length: #{answer.bytesize}\r\nconnection: close\r\n\r\n#{verb == "HEAD" ? "" : answer}")
    client.close
  end
end

store = FileKeeper.new(port)
store.put("dir/a b.txt", "abc")
check "read back", store.read("dir/a b.txt"), "abc"
big = "0123456789abcdef" * 131_073
store.put_file("big", big)
check "a file sent as it is read", kept.delete("/b/big") == big, true
check "the path as sent", kept.keys, ["/b/dir/a%20b.txt"]
check "what a HEAD tells", store.told("dir/a b.txt"), ["text/plain", 3, "me"]
check "there and not", [store.there?("dir/a b.txt"), store.there?("no")], [true, false]
check "a missing one", store.read("no"), "NoSuchKey"
store.put("c/1", "one")
store.copy("c/1", "c/2")
check "a copy", store.read("c/2"), "one"
check "a list", store.keys("c/"), ["c/1", "c/2"]
store.drop("c/1")
check "no key, nothing sent", [store.refused(nil), store.refused("")], ["missing required option :key", ":key must not be blank"]
check "a delete", store.there?("c/1"), false
plain, signed = store.links("dir/a b.txt")
check "its URL", plain, "http://127.0.0.1:#{port}/b/dir/a%20b.txt"
check "a signed one", [signed.start_with?(plain + "?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=AK%2F"), signed.include?("&X-Amz-Expires=60&X-Amz-SignedHeaders=host&X-Amz-Signature=")], [true, true]
"##;
