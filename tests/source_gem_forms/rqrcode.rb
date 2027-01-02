require "digest"

class RqrcodeForms
  URL = "https://example.com/join/abc?x=1"

  def show(name)
    v = yield
    v = "#{v.bytesize} #{Digest::SHA256.hexdigest(v)[0, 16]}" if v.is_a?(String) && v.bytesize > 120
    puts "#{name}: #{v.inspect}"
  rescue StandardError => e
    puts "#{name}: #{e.class} #{e.message}"
  end

  def run
    show("svg default") { RQRCode::QRCode.new(URL).as_svg }
    show("svg campfire") { RQRCode::QRCode.new(URL).as_svg(viewbox: true, fill: :white, color: :black) }
    show("svg lobsters") { RQRCode::QRCode.new(URL).as_svg(offset: 0, fill: "fff", color: "000", module_size: 5, shape_rendering: "crispEdges") }
    show("svg path") { RQRCode::QRCode.new(URL).as_svg(padding: 0, module_size: 4, use_path: true) }
    show("svg maybe") { RQRCode::QRCode.new(URL).as_svg(color: "141414", module_size: 4, standalone: true, use_path: true, svg_attributes: { class: "w-64 h-64" }) }
    show("svg offsets") { RQRCode::QRCode.new(URL).as_svg(offset_x: 5, offset_y: 7, fill: "red") }
    show("svg not standalone") { RQRCode::QRCode.new(URL).as_svg(standalone: false) }
    show("svg current") { RQRCode::QRCode.new(URL).as_svg(color: "currentColor") }
    show("svg hash color") { RQRCode::QRCode.new(URL).as_svg(color: "#abc", fill: "#fff") }
    show("html") { RQRCode::QRCode.new(URL).as_html }
    show("ansi") { RQRCode::QRCode.new(URL).as_ansi }
    show("ansi opts") { RQRCode::QRCode.new("hi").as_ansi(light: "L", dark: "D", fill_character: "x", quiet_zone_size: 1) }
    show("to_s") { RQRCode::QRCode.new("hi").to_s }
    show("to_s opts") { RQRCode::QRCode.new("hi").to_s(dark: "#", light: ".", quiet_zone_size: 2) }
    show("modules") { m = RQRCode::QRCode.new("hi").modules; [m.size, m.first.size, m.flatten.count(true)] }
    show("qrcode") { q = RQRCode::QRCode.new("hi").qrcode; [q.class.name, q.version, q.module_count, q.mode, q.error_correction_level] }
    show("checked") { q = RQRCode::QRCode.new("hi").qrcode; [q.checked?(0, 0), q.checked?(8, 8)] }
    show("checked out") { RQRCode::QRCode.new("hi").qrcode.checked?(99, 0) }
    %i[l m q h].each { |l| show("level #{l}") { RQRCode::QRCode.new(URL, level: l).to_s } }
    [1, 5, 7, 10, 27, 40].each { |n| show("size #{n}") { RQRCode::QRCode.new("AB12", size: n).to_s } }
    show("max_size") { RQRCode::QRCode.new("x" * 50, max_size: 2).to_s }
    show("bad level") { RQRCode::QRCode.new("a", level: :z) }
    show("bad size") { RQRCode::QRCode.new("a", size: 41) }
    show("too long") { RQRCode::QRCode.new("x" * 3000) }
    show("too small") { RQRCode::QRCode.new("x" * 50, size: 1) }
    show("numeric") { RQRCode::QRCode.new("1234567890").to_s }
    show("numeric mode") { RQRCode::QRCode.new("1234567890", mode: :number).to_s }
    show("alnum") { RQRCode::QRCode.new("HELLO WORLD").to_s }
    show("alnum mode") { RQRCode::QRCode.new("HELLO WORLD", mode: :alphanumeric).to_s }
    show("alnum bad") { RQRCode::QRCode.new("hello", mode: :alphanumeric) }
    show("utf8") { RQRCode::QRCode.new("日本語 é").to_s }
    show("empty") { RQRCode::QRCode.new("").to_s }
    show("nil") { RQRCode::QRCode.new(nil).to_s }
    show("int") { RQRCode::QRCode.new(123).to_s }
    show("segments") { RQRCode::QRCode.new([{ data: "foo", mode: :byte_8bit }, { data: "BAR1", mode: :alphanumeric }, { data: "99", mode: :number }]).to_s }
    show("long") { RQRCode::QRCode.new("The quick brown fox " * 20, level: :m).as_svg(use_path: true) }
    show("png") { q(URL).as_png.to_s }
    show("png discourse") { q(URL).as_png(border_modules: 2, size: 240).to_s }
    show("png module size") { q("hi").as_png(module_px_size: 6).to_blob }
    show("png color") { q("hi").as_png(fill: "white", color: "blue", size: 100, color_mode: ChunkyPNG::COLOR_TRUECOLOR).to_s }
    show("png transparent") { q("hi").as_png(fill: ChunkyPNG::Color::TRANSPARENT, resize_exactly_to: 50, resize_gte_to: false).to_s }
    show("png size") { i = q("hi").as_png(size: 90); [i.width, i.height, i[0, 0], i.class.name] }
    show("png data url") { q("hi").as_png(size: 60).to_data_url }
  end

  def q(data) = RQRCode::QRCode.new(data)
end
