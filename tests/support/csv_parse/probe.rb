require "tmpdir"
LINES = [Intake.hashes.inspect] + Intake.checked + [Intake.plain, Intake.tabbed, Intake.pairs, Intake.converted, Intake.chained, Intake.stripped(";")]
Dir.mktmpdir do |dir|
  path = File.join(dir, "in.csv")
  File.write(path, Intake::TEXT)
  LINES << Intake.from_file(path)
end
