# frozen_string_literal: true
# Inflector reopen — ruby-family surface only (connection.rb pattern):
# shipped to the scaffold trees via the project.rs stems list and
# required from inflector.rb, but NOT in the runtime_loader tables, so
# the strict-target transpilers never see the gsub-with-Regexp bodies.
# Promote to inflector.rb only with per-target regex-replace support.
module Inflector
  PARAMETERIZE_SQUASH = /[^a-z0-9\-_]+/.freeze
  PARAMETERIZE_RUNS = /-{2,}/.freeze
  PARAMETERIZE_EDGES = /\A-|-\z/.freeze

  # AS `String#parameterize`, default separator: transliterate, downcase,
  # squash non-alphanumerics to "-", collapse runs, trim edges.
  def self.parameterize(str)
    ascii = str.ascii_only? ? str : ActiveSupport::Inflector.transliterate(str)
    ascii.downcase
       .gsub(PARAMETERIZE_SQUASH, "-")
       .gsub(PARAMETERIZE_RUNS, "-")
       .gsub(PARAMETERIZE_EDGES, "")
  end

  def self.parameterize_with(str, separator, preserve_case)
    base = str.ascii_only? ? str : ActiveSupport::Inflector.transliterate(str)
    # A block's answer goes in as it is; `gsub(pattern, separator)` reads `\\&` in a separator as the match.
    base = base.gsub(/[^a-zA-Z0-9\-_]+/) { |_run| separator }
    unless separator.empty?
      # Rails' pattern, whose `{2,}` repeats a longer separator's last character alone.
      base = base.gsub(Regexp.new(Regexp.escape(separator) + "{2,}")) { |_run| separator }
      base = base.delete_prefix(separator).delete_suffix(separator)
    end
    preserve_case ? base : base.downcase
  end

  def self.humanize_with(str, capitalize, keep_id_suffix)
    s = str.tr("_", " ").lstrip
    s = s[0, s.length - 3].to_s if !keep_id_suffix && str.end_with?("_id") && s.end_with?(" id")
    s = s.downcase
    capitalize ? ActiveSupport::Inflector.upcase_first(s) : s
  end

  def self.titleize_with(str, keep_id_suffix)
    ActiveSupport.titleize_words(humanize_with(ActiveSupport.underscore(str), true, keep_id_suffix))
  end

  def self.remove_matches(text, pattern)
    text.gsub(pattern, "")
  end

  # `word` where a String's `name` was called on it, which only a String has.
  def self.inflection_receiver(word, name)
    raise NoMethodError, "undefined method '#{name}' for nil" if word.nil?
    raise NoMethodError, "undefined method '#{name}' for an instance of #{word.class}" unless word.is_a?(String)
    word.to_s
  end

  # Over the shared one, which only adds an `s`: the strict targets that
  # load it have no `pluralize_word`.
  def self.pluralize_formatted(count, word)
    pluralize_formatted_with(count, word, nil)
  end

  # Count-labeling `pluralize(count, singular, plural)` on Ruby-family
  # targets: nil or false falls back to the runtime's default Rails
  # inflection rules (`pluralize_word`), while explicit strings (including
  # `""`, which is truthy in Ruby) pass through unchanged.
  def self.pluralize_formatted_with(count, singular, plural)
    singular_lines = count.split("\n").map do |line|
      line == "1" || (line.start_with?("1.") && line.length > 2 && line.split("0").join("") == "1.")
    end
    if singular_lines.include?(true)
      "#{count} #{singular}"
    elsif plural.nil? || plural == false
      "#{count} #{pluralize_word(singular, 2)}"
    else
      "#{count} #{plural}"
    end
  end

  # AS `String#pluralize(count)`: count-aware inflection of the string
  # itself, singular when `count == 1`, else the plural (NOT the
  # count-labeling `pluralize(count, word)` in inflector.rb). Rails'
  # default rules (activesupport 8.1.4), regex-free so every target can
  # carry it; the emit grounds `value.pluralize` here because the built-in
  # String can't be reopened on Spinel. A nil receiver raises, as Rails'
  # String method does.
  def self.pluralize_word(word, count)
    raise NoMethodError, "undefined method 'pluralize' for nil" if word.nil?
    raise NoMethodError, "undefined method 'pluralize' for an instance of #{word.class}" unless word.is_a?(String)
    s = word.to_s
    return s if count == 1 || s.empty?
    d = s.downcase
    own = pluralize_by_app(s, d)
    return own unless own.nil?
    return s if pluralize_uncountable?(d)
    irregular = pluralize_irregular(s, d)
    return irregular unless irregular.nil?
    return s + "zes" if d.end_with?("quiz")
    return s if d == "oxen"
    return s + "en" if d == "ox"
    return s[0, 1].to_s + "ice" if d == "mouse" || d == "louse" || d == "mice" || d == "lice"
    return pluralize_tail(s, 2) + "ices" if pluralize_ix?(d)
    return s + "es" if d.end_with?("x") || d.end_with?("ch") || d.end_with?("ss") || d.end_with?("sh")
    return pluralize_tail(s, 1) + "ies" if pluralize_consonant_y?(d)
    return s + "s" if d.end_with?("hive")
    return pluralize_tail(s, 2) + "ves" if pluralize_fe?(d)
    return pluralize_tail(s, 1) + "ves" if d.end_with?("lf") || d.end_with?("rf")
    return pluralize_tail(s, 3) + "ses" if d.end_with?("sis")
    return pluralize_tail(s, 1) + "a" if d.end_with?("ta") || d.end_with?("ia")
    return pluralize_tail(s, 2) + "a" if d.end_with?("tum") || d.end_with?("ium")
    return pluralize_tail(s, 1) + "oes" if d.end_with?("buffalo") || d.end_with?("tomato")
    return pluralize_tail(s, 1) + "ses" if d.end_with?("bus")
    return s + "es" if d.end_with?("alias") || d.end_with?("status")
    return pluralize_tail(s, 1) + "i" if d.end_with?("octopi") || d.end_with?("viri")
    return pluralize_tail(s, 2) + "i" if d.end_with?("octopus") || d.end_with?("virus")
    return pluralize_tail(s, 2) + "es" if d == "axis" || d == "testis"
    return pluralize_tail(s, 1) + "s" if d.end_with?("s")
    s + "s"
  end

  # `config/initializers/inflections.rb`'s rules, which Rails tries ahead of its own (`project::apply_app_inflections`).
  # >>> generated: app-inflections
  def self.pluralize_by_app(s, d)
    nil
  end
  # <<< generated: app-inflections

  def self.pluralize_tail(s, drop)
    s[0, s.length - drop].to_s
  end

  # Rails' `\b<word>\Z`: a word boundary before it, so `big fish` counts
  # and `my_fish` doesn't (`_` is a word character).
  def self.pluralize_uncountable?(d)
    pluralize_ends_word?(d, "equipment") || pluralize_ends_word?(d, "information") ||
      pluralize_ends_word?(d, "rice") || pluralize_ends_word?(d, "money") ||
      pluralize_ends_word?(d, "species") || pluralize_ends_word?(d, "series") ||
      pluralize_ends_word?(d, "fish") || pluralize_ends_word?(d, "sheep") ||
      pluralize_ends_word?(d, "jeans") || pluralize_ends_word?(d, "police")
  end

  def self.pluralize_ends_word?(d, word)
    return false unless d.end_with?(word)
    return true if d.length == word.length
    !pluralize_word_char?(d[d.length - word.length - 1, 1].to_s)
  end

  # `d` is downcased. A non-ASCII character counts as a word character,
  # which holds for letters and not for non-ASCII punctuation.
  def self.pluralize_word_char?(c)
    (c >= "a" && c <= "z") || (c >= "0" && c <= "9") || c == "_" || c > "\x7f"
  end

  # Rails' `irregular` rules match either form of the word's tail, keep
  # the matched first letter and take the rest from the rule, so `CHILD`
  # is `Children`. The answer is nil when none applies.
  def self.pluralize_irregular(s, d)
    return pluralize_cased(s, 6, "eople") if d.end_with?("person") || d.end_with?("people")
    return pluralize_cased(s, 3, "en") if d.end_with?("man") || d.end_with?("men")
    return pluralize_cased(s, 5, "hildren") if d.end_with?("child")
    return pluralize_cased(s, 8, "hildren") if d.end_with?("children")
    return pluralize_cased(s, 3, "exes") if d.end_with?("sex")
    return pluralize_cased(s, 5, "exes") if d.end_with?("sexes")
    return pluralize_cased(s, 4, "oves") if d.end_with?("move")
    return pluralize_cased(s, 5, "oves") if d.end_with?("moves")
    return pluralize_cased(s, 6, "ombies") if d.end_with?("zombie")
    return pluralize_cased(s, 7, "ombies") if d.end_with?("zombies")
    nil
  end

  def self.pluralize_cased(s, tail, rest)
    pluralize_tail(s, tail) + s[s.length - tail, 1].to_s + rest
  end

  def self.pluralize_ix?(d)
    d.end_with?("matrix") || d.end_with?("matrex") || d.end_with?("vertix") || d.end_with?("vertex") ||
      d.end_with?("indix") || d.end_with?("index")
  end

  def self.pluralize_consonant_y?(d)
    return false unless d.end_with?("y") && d.length > 1
    return true if d.end_with?("quy")
    prev = d[d.length - 2, 1].to_s
    !(prev == "a" || prev == "e" || prev == "i" || prev == "o" || prev == "u" || prev == "y")
  end

  def self.pluralize_fe?(d)
    return false unless d.end_with?("fe") && d.length > 2
    d[d.length - 3, 1].to_s != "f"
  end
end
