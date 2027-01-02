class HtmlentitiesForms
  def show(label)
    v = begin
      yield
    rescue StandardError => e
      "#{e.class} #{e.message}"
    end
    puts "#{label}: #{v.inspect}"
  end

  TEXT = "<p class='a'>\u00e9l\u00e8ve & \"co\" \u20ac \u{1F600}\n\u00a0\u03a3</p>"
  CODER = HTMLEntities.new

  def run
    c = HTMLEntities.new
    show("encode") { c.encode(TEXT) }
    show("basic") { c.encode(TEXT, :basic) }
    show("named") { c.encode(TEXT, :named) }
    show("decimal") { c.encode(TEXT, :decimal) }
    show("hexadecimal") { c.encode(TEXT, :hexadecimal) }
    show("named decimal") { c.encode(TEXT, :named, :decimal) }
    show("basic named hex") { c.encode(TEXT, :basic, :named, :hexadecimal) }
    show("constant") { CODER.encode("<\u00e9>", :named) }
    show("ascii") { c.encode("abc").encoding.to_s }
    show("utf8") { c.encode("\u00e9").encoding.to_s }
    show("nil") { c.encode(nil) }
    show("number") { c.encode(12) }
    show("bad instruction") { c.encode("a", :bogus) }
    show("both") { c.encode("a", :decimal, :hexadecimal) }
    show("decode") { c.decode("&lt;p&gt;caf&eacute; &#8364; &#x20AC; &#X20ac; &amp;amp; &quot;x&quot; &apos;") }
    show("decode unknown") { c.decode("&bogus; &foo &amp &; &#; &#x;") }
    show("decode case") { c.decode("&Eacute;&EACUTE;&LT;") }
    show("decode open") { c.decode("&lt<b>&eacute\nx") }
    show("decode nil") { c.decode(nil) }
    show("decode nbsp") { c.decode("a&nbsp;b").codepoints }
    show("decode big") { c.decode("&#128512;") }
    show("decode too big") { c.decode("&#9999999;") }
    %w[html4 xhtml1 expanded].each do |f|
      h = HTMLEntities.new(f)
      show("#{f} encode") { h.encode("'\u0160\u0113\"<", :named) }
      show("#{f} basic") { h.encode("'\u0160\"<") }
      show("#{f} decimal") { h.encode("'\u0160\"<", :decimal) }
      show("#{f} decode") { h.decode("&apos;&Scaron;&emacr;&b.Gamma;&thetasym;") }
    end
    show("symbol flavor") { HTMLEntities.new(:expanded).decode("&emacr;") }
    show("upper flavor") { HTMLEntities.new("HTML4").decode("&apos;") }
    show("bad flavor") { HTMLEntities.new("foo") }
  end
end
