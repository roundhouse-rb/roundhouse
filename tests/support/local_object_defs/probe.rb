LINES = []
LINES << Form::History.new({ "name" => "n", "start_date" => "2025-03-04", "end_date" => "" }).label
LINES << Form::History.new({ "end_date" => "2025-03-05" }).label
LINES << Form::History.new.label
LINES << Parts.of({ "a(1i)" => "2025", "a(2i)" => "3", "a(3i)" => "4", "kept" => "k" })
LINES << Parts.of({ "b(1i)" => "1" })
LINES << Parts.history("2025-06-07") << Parts.history("")
