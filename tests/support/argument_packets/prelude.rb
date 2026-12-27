def t; r = yield; p r; rescue ArgumentError, NoMethodError, NameError => e; puts "#{e.class}: #{e.message.lines.first.strip.sub(/0x\h+/, "")}"; end
