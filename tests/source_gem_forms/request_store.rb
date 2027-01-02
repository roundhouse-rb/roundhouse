class RequestStoreForms
  def show(label)
    v = begin
      yield
    rescue StandardError => e
      "#{e.class} #{e.message}"
    end
    puts "#{label}: #{v.inspect}"
  end

  def run
    show("empty") { RequestStore.store }
    show("set") { RequestStore.store[:a] = 1; RequestStore[:a] }
    show("index") { RequestStore[:b] = "x"; RequestStore.store }
    show("exist") { [RequestStore.exist?(:a), RequestStore.exist?(:z)] }
    show("fetch") { [RequestStore.fetch(:a) { 9 }, RequestStore.fetch(:c) { 3 }, RequestStore[:c]] }
    show("read") { RequestStore.read(:c) }
    show("write") { RequestStore.write(:d, [1]); RequestStore[:d] }
    show("delete") { [RequestStore.delete(:a), RequestStore.delete(:zz), RequestStore.delete(:zz) { |k| k.to_s }] }
    show("thread") { RequestStore[:t] = 1; Thread.new { RequestStore[:t] }.value }
    show("active") { a = RequestStore.active?; RequestStore.begin!; b = RequestStore.active?; RequestStore.end!; [a, b, RequestStore.active?] }
    show("clear") { RequestStore.clear!; RequestStore.store }
    show("or") { RequestStore.store[:m] ||= {}; RequestStore.store[:m][:k] = 2; RequestStore.store }
    show("middleware") { RequestStore::Middleware.new(->(env) { RequestStore[:in] = 1; [200, {}, ["ok"]] }).call({}).first }
  end
end
