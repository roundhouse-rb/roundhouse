require "csv"

class Intake
  TEXT = "Id,Code,Name\n1,a,\"Ann, B\"\n2,,Bo\n\n3,c,\"C \"\"q\"\"\"\n"

  def self.hashes = CSV.parse(TEXT, headers: true).map(&:to_h)

  def self.checked
    csv = CSV.parse(TEXT, headers: true)
    return ["wrong"] if csv.headers != ["Id", "Code", "Name"]
    out = [csv.size.to_s]
    csv.each_with_index do |row, index|
      out << "#{index}: #{row["Name"]} #{row["Code"].inspect} #{row.header?("Code")} #{row.fields.length}"
    end
    out << csv.select { |row| row["Code"].present? }.map { |row| row["Id"].to_i }.sum.to_s
    out << csv.find { |row| row["Name"] == "Bo" }&.to_h.inspect
  end

  def self.plain
    rows = CSV.parse(TEXT)
    [rows.length, rows.first, rows.map { |row| row[1]&.upcase }, rows.flatten.compact.length].inspect
  end

  def self.tabbed = CSV.parse("a\tb\n1\t2\n", col_sep: "\t", headers: true).map { |row| row["b"] }.inspect

  def self.pairs
    row = CSV.parse(TEXT, headers: true).first
    [row.map { |header, field| "#{header}=#{field}" }.join(";"), row.first.inspect].join(" ")
  end

  def self.converted
    table = CSV.parse("n,m\n1,2.5\n", headers: true, converters: :numeric, header_converters: :symbol)
    table.flat_map { |row| row.map { |header, field| header.is_a?(Symbol) ? field + 1 : 0 } }.inspect
  end

  # What answers the receiver, and what answers nil or an Enumerator.
  def self.chained
    table = CSV.parse(TEXT, headers: true)
    seen = table.each_with_index { |row, index| row }.headers.length + table.reverse_each { |row| row }.size
    none = table.find { |row| row["Name"] == "nobody" }
    [seen, none.nil?, table.each.next["Id"], CSV.new(TEXT, headers: true).read.headers].inspect
  end

  def self.from_file(path)
    seen = []
    CSV.foreach(path, headers: true) { |row| seen << row["Name"].to_s }
    CSV.foreach(path) { |row| seen << row.length.to_s }
    CSV.parse(TEXT, headers: true) { |row| seen << row["Id"].to_s }
    (seen + CSV.read(path, headers: true).map { |row| row["Id"].to_s }).inspect
  end

  def self.stripped(sep) = CSV.parse(" a ; b \n", col_sep: sep, converters: [->(text) { text&.strip }]).inspect
end
