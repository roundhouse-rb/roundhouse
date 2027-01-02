class PublicSuffixForms
  def show(label)
    v = begin
      yield
    rescue StandardError => e
      "#{e.class} #{e.message}"
    end
    puts "#{label}: #{v.inspect}"
  end

  def run
    %w[example.com www.example.com a.b.example.co.uk co.uk com example example.github.io foo.bar.ck www.ck example.tldnotlisted].each do |h|
      show("domain #{h}") { PublicSuffix.domain(h) }
      show("valid #{h}") { PublicSuffix.valid?(h) }
      show("parse #{h}") { d = PublicSuffix.parse(h); [d.tld, d.sld, d.trd, d.domain, d.subdomain, d.to_s] }
    end
    show("private") { PublicSuffix.domain("a.example.github.io", ignore_private: true) }
    show("strict") { PublicSuffix.valid?("example.tldnotlisted", default_rule: nil) }
    show("upper") { PublicSuffix.domain("WWW.Example.COM") }
    show("dot") { PublicSuffix.domain(".example.com") }
    show("empty") { PublicSuffix.parse("") }
    show("url") { PublicSuffix.parse("http://example.com") }
    show("to_a") { PublicSuffix.parse("www.example.com").to_a }
    show("preds") { d = PublicSuffix.parse("example.com"); [d.domain?, d.subdomain?] }
    show("size") { PublicSuffix::List.default.size > 9000 }
    show("list") { l = PublicSuffix::List.parse("com\n*.uk\n!city.uk\n"); [PublicSuffix.domain("a.b.uk", list: l), PublicSuffix.domain("x.city.uk", list: l), l.size] }
  end
end
