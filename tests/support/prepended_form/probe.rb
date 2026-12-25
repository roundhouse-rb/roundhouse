LINES = []
asked = ->(name, value) { LINES << "#{name}: #{value}" }
asked.call("scheme", Form::Scheme.new({ zone: "a" }).label)
asked.call("scheme with a limit", Form::Scheme.new({ zone: "a", limit: "7", on: "2025-03-31" }).label)
asked.call("scheme with nothing", Form::Scheme.new.label)
asked.call("scheme not valid", Form::Scheme.new({ zone: "" }).valid?)
begin
  Form::Scheme.new({ nope: 1 })
rescue ActiveModel::UnknownAttributeError => e
  asked.call("scheme with another key", e.message)
end
asked.call("bare", Form::Bare.new(zone: "b", limit: "8", note: "n").label)
asked.call("bare with nothing", Form::Bare.new.label)
asked.call("bare from its class", Form::Bare.made.label)
["2025-03-31", " 2025-03-31 ", "2025-3-1", "2025/03/31", "31 March 2025", "2025-02-30", "2025-13-01", "", "x", nil, "2025-03-31T23:30:00", "2025-03-31 junk", "0000-00-00", "31/12/2025"].each do |given|
  asked.call("the date of #{given.inspect}", Form::Scheme.new({ on: given }).on.to_s)
end
asked.call("the date of a Date", Form::Scheme.new({ on: Date.new(2025, 1, 2) }).on.to_s)
asked.call("the date of a Time", Form::Scheme.new({ on: Time.utc(2025, 1, 2, 23) }).on.to_s)
