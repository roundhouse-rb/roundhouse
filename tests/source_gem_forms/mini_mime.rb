class MiniMimeForms
  def show(label)
    v = begin
      yield
    rescue StandardError => e
      "#{e.class} #{e.message}"
    end
    puts "#{label}: #{v.inspect}"
  end

  def run
    %w[a.txt a.png a.JPG a.tar.gz a.unknownext noext a.html a.mp3 a.svg a.xlsx a.webp a.csv].each do |f|
      show("file #{f}") { i = MiniMime.lookup_by_filename(f); i && [i.extension, i.content_type, i.encoding, i.binary?] }
    end
    %w[txt PNG json nope jpeg].each { |e| show("ext #{e}") { MiniMime.lookup_by_extension(e)&.content_type } }
    %w[text/plain image/png image/jpeg application/json text/html nope/nope application/pdf].each { |c| show("type #{c}") { MiniMime.lookup_by_content_type(c)&.extension } }
  end
end
