# A mounted uploader through a record's life, run over the lowered model by CRuby (tests/mount_uploader.rs) and by
# Spinel (tests/mount_uploader_spinel.rs), which print the same.
root = File.join(Dir.pwd, "carrierwave-root")
FileUtils.rm_rf(root)
FileUtils.mkdir_p(root)
CarrierWave.configure { |c| c.root = root }
secret = File.join(root, "secret.png")
File.write(secret, "SECRET")
stored = lambda { Dir.glob(File.join(root, "uploads/[0-9]*/*")).select { |f| File.file?(f) }.map { |f| f.sub(root, "") }.sort.join(" ") }
upload = lambda { |name| ActionDispatch::Http::UploadedFile.new("DATA", name, "image/png") }
form = lambda { |fields| ImageParams.from_raw({ "image" => fields }) }

image = Image.from_params(form.call({ "image" => upload.call("My Pic.png") }))
puts "valid=#{image.valid?} saved=#{image.save} column=#{image[:image]}"
puts "url=#{image.image_url} thumb=#{image.image.thumb.url} thumb_made=#{image.image.thumb.read}"
puts "stored=#{stored.call}"

text = Image.from_params(form.call({ "image" => secret }))
puts "text field: saved=#{text.save} errors=#{text.errors.join(",")}"
path = Image.new
path.image = secret
puts "path: present=#{path.image.present?}"
blank = Image.new(image: nil)
puts "nil: valid=#{blank.valid?}"

bad = Image.new(image: upload.call("x.exe"))
puts "refused: saved=#{bad.save} errors=#{bad.errors.join(",")}"
broken = Image.new(image: upload.call("broken.png"))
puts "broken: saved=#{broken.save} errors=#{broken.errors.join(",")}"

retried = Image.new(image: upload.call("kept.png"))
kept = retried.image_cache
again = Image.from_params(form.call({ "image_cache" => kept }))
puts "cache: saved=#{again.save} column=#{again[:image]}"
again.destroy
puts "destroyed: stored=#{stored.call}"

image.update(image: upload.call("My Pic.png"))
puts "replaced: column=#{Image.find(image.id)[:image]} stored=#{stored.call}"
image.image = upload.call("staged.png")
image.reload
puts "reloaded: url=#{image.image_url}"
image = Image.find(image.id)

copy = image.dup
puts "dup: saved=#{copy.save} column=#{copy[:image]} original=#{image[:image]}"
copy.destroy
image.update_from_image_params(form.call({ "remove_image" => "0" }))
puts "kept: column=#{image[:image].inspect}"
image.remove_image = "1"
puts "remove: saved=#{image.save} column=#{Image.find(image.id)[:image].inspect} stored=#{stored.call}"
puts "tmp=#{Dir.glob(File.join(root, "uploads/tmp/*")).length}"
