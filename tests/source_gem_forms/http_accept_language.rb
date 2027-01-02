class HttpAcceptLanguageForms
  def show(label)
    v = begin
      yield
    rescue StandardError => e
      "#{e.class} #{e.message}"
    end
    puts "#{label}: #{v.inspect}"
  end

  def run
    q = ->(h) { HttpAcceptLanguage::Parser.new(h) }
    show("user") { q.call("en-us,en-gb;q=0.8,en;q=0.6,es-419").user_preferred_languages }
    show("sane") { q.call("pt-br;q=0.5, fr , de;q=0.9").user_preferred_languages }
    show("star") { q.call("*;q=0.1,ja").user_preferred_languages }
    show("nil") { q.call(nil).user_preferred_languages }
    show("bad") { q.call("odkhjf89fioma098jq .,.,").user_preferred_languages }
    show("preferred") { q.call("en-us,de").preferred_language_from(%w[de en]) }
    show("compatible") { q.call("en-us,de").compatible_language_from(%w[de en]) }
    show("compatible region") { q.call("en-gb").compatible_language_from(%w[en-us fr]) }
    show("region") { q.call("fr-ca,en").language_region_compatible_from(%w[en-US fr]) }
    show("none") { q.call("xx").compatible_language_from(%w[de en]) }
    show("symbols") { q.call("en-us,de").compatible_language_from(%i[de en]) }
    show("sanitize") { q.call("x").sanitize_available_locales(%w[en_UK-x pt-BR-x3]) }
    show("set") { a = q.call("x"); a.user_preferred_languages = %w[fr]; a.compatible_language_from(%w[fr]) }
  end
end
