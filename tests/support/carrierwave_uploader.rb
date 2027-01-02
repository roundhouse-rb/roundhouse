# An uploader's own API, run over the package and over the real gem (tests/carrierwave_facade.rs), which print the same.
require "pathname"
root = File.join(Dir.pwd, "root")
CarrierWave.configure { |c| c.root = root }
FileUtils.rm_rf(root)
FileUtils.mkdir_p(root)
src = File.join(root, "in.png")
File.write(src, "DATA")
files = lambda { Dir.glob(File.join(root, "uploads/**/*")).select { |f| File.file?(f) }.map { |f| f.sub(root, "") }.reject { |f| f.include?("/tmp/") }.sort.join(" ") }
part = lambda { |name| { tempfile: File.open(src), filename: name } }
rescued = lambda do |label, work|
  begin
    puts "#{label}: #{work.call.inspect}"
  rescue StandardError => e
    puts "#{label}: #{e.class}: #{e.message.lines.first.to_s.strip}"
  end
end

class Record
  def id
    7
  end
end

class MarkingUploader < CarrierWave::Uploader::Base
  def store_dir
    "uploads/#{model.id}"
  end

  def extension_allowlist
    %w(png jpg)
  end

  process :mark, :mark
  process pad: [1, 2], if: :small?
  process pad: [3, 4], unless: :small?
  version :thumb do
    process pad: [10, 20]
  end
  version :big, if: :large?
  version :little, unless: :large?

  def small?(file)
    file.size < 100
  end

  def large?(file)
    file.size > 100
  end

  def mark
    add("M")
  end

  def pad(a, b)
    add("P#{a}-#{b}")
  end

  def add(text)
    File.write(current_path, File.read(current_path) + text)
  end
end

class InheritingUploader < MarkingUploader
  process :tail
  version :extra

  def extension_allowlist
    nil
  end

  def extension_denylist
    %w(exe)
  end

  def tail
    add("T")
  end
end

class PlainUploader < CarrierWave::Uploader::Base
  def default_url
    "/none.png"
  end
end

class PatternUploader < CarrierWave::Uploader::Base
  def extension_allowlist
    [/jpe?g/, "tar.gz"]
  end
end

class SingleUploader < CarrierWave::Uploader::Base
  def extension_allowlist
    "png"
  end
end

class RepeatingUploader < MarkingUploader
  process :pad => [5, 6], :mark => []
  process({ pad: [7, 8] }, :mark, { pad: [9, 9] })
end

up = MarkingUploader.new(Record.new, :image)
puts "empty: blank=#{up.blank?} url=#{up.url.inspect} to_s=#{up.to_s.inspect} identifier=#{up.identifier.inspect}"
up.cache!(part.call("My Pic.png"))
puts "cached: #{up.cached?.nil? || up.cached? == false ? "no" : "yes"} read=#{up.read} thumb=#{up.versions[:thumb].read}"
puts "name: #{up.filename} cache=#{up.cache_name.split("/").last} original=#{up.send(:original_filename)}"
again = MarkingUploader.new(Record.new, :image)
again.retrieve_from_cache!(up.cache_name)
puts "from cache: #{again.read} thumb=#{again.versions[:thumb].read}"
up.store!
puts "stored: #{files.call}"
puts "url: #{up.url} #{up.url(:thumb)} #{up.versions[:thumb].url} active=#{up.version_active?(:big)}/#{up.version_active?(:little)}"
rescued.call("unknown version", lambda { up.url(:nope) })
puts "versions: #{up.versions.keys.inspect}"
found = MarkingUploader.new(Record.new, :image)
found.retrieve_from_store!("My_Pic.png")
puts "retrieved: #{found.read} size=#{found.size} identifier=#{found.identifier} path=#{found.current_path.sub(root, "")}"
found.remove!
puts "removed: blank=#{found.blank?} files=#{files.call.inspect}"

["é b.png", "a b+c.png", "../../up.png", "C:\\dir\\win.png", "..png", "x.tar.png", "x.tar.gz", "x.tar.bz2", ".hidden", "noext", "dot.", "UP.PNG", "100%.png", "a#b?c.png"].each do |name|
  rescued.call("name #{name}", lambda { u = PlainUploader.new; u.store!(part.call(name)); [u.filename, u.url, u.file.extension] })
end
puts "default: #{PlainUploader.new.url}"
rescued.call("refused", lambda { MarkingUploader.new(Record.new, :image).cache!(part.call("x.exe")) })
rescued.call("refused by nothing", lambda { MarkingUploader.new(Record.new, :image).cache!(part.call("bare")) })
rescued.call("a String", lambda { PlainUploader.new.cache!(src) })
rescued.call("a bad cache name", lambda { PlainUploader.new.retrieve_from_cache!("../../etc/passwd") })
kid = InheritingUploader.new(Record.new, :image)
kid.store!(part.call("kid.gif"))
puts "inherited: #{kid.read} versions=#{kid.versions.keys.inspect} extra=#{kid.versions[:extra].read}"
rescued.call("denied", lambda { InheritingUploader.new(Record.new, :image).cache!(part.call("x.exe")) })
["a.JPEG", "a.jpg", "a.tar.gz", "a.gz", "a.Png", "ajpg"].each do |name|
  rescued.call("pattern #{name}", lambda { u = PatternUploader.new; u.cache!(part.call(name)); u.filename })
  rescued.call("single #{name}", lambda { u = SingleUploader.new; u.cache!(part.call(name)); u.filename })
end
rescued.call("a Pathname", lambda { PlainUploader.new.cache!(Pathname.new(src)) })
rescued.call("nothing", lambda { u = PlainUploader.new; u.cache!(nil); u.blank? })
twice = RepeatingUploader.new(Record.new, :image)
twice.cache!(part.call("twice.png"))
puts "repeated: #{twice.read}"
same = PlainUploader.new
same.store!(part.call("same.png"))
same.store!(part.call("same.png"))
puts "stored again: #{same.url} #{files.call.include?("same(2)")}"
