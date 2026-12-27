//! What `SerializableResource.new(x, serializer: S, …)` answers to `as_json`,
//! `serializable_hash` and `to_json`, read where it is built or through a
//! local, with a `root:` and under a configured adapter. The assertions hold
//! under active_model_serializers 0.10.16 on Rails 8.1.4 as written, and are
//! run on the emitted Ruby and Spinel programs.

use super::emit_and_run;

const SERIALIZERS: &[(&str, &str)] = &[
    ("app/serializers/plain_serializer.rb", "class PlainSerializer < ActiveModel::Serializer\n  attributes :id, :title\nend\n"),
    // A block's Time and Hash, which the typed writer doesn't write.
    (
        "app/serializers/nested_serializer.rb",
        "class NestedSerializer < ActiveModel::Serializer\n  attributes :id, :created_at\n  attribute(:nested) { { at: object.created_at, list: [object.title, nil] } }\nend\n",
    ),
    (
        "app/serializers/given_serializer.rb",
        "class GivenSerializer < ActiveModel::Serializer\n  attributes :id\n  attribute(:given) { instance_options.keys.map(&:to_s).join(\",\") }\nend\n",
    ),
    // Attributes named as the generated helpers are, and a condition whose second answer differs.
    (
        "app/serializers/named_serializer.rb",
        "class NamedSerializer < ActiveModel::Serializer\n  attribute(:json) { \"j\" }\n  attribute(:root) { \"r\" }\n  attribute(:rooted_json) { \"rj\" }\n  attribute(:once, if: :first_time?) { \"o\" }\n  attribute(:never, unless: :first_look?) { \"n\" }\n\n  def first_time?\n    @asked = @asked.to_i + 1\n    @asked == 1\n  end\n\n  def first_look?\n    @looked = @looked.to_i + 1\n    @looked == 1\n  end\nend\n",
    ),
    ("app/serializers/viewed_serializer.rb", "class ViewedSerializer < ActiveModel::Serializer\n  attributes :id\n  attribute(:viewer) { scope }\nend\n"),
];

pub const CARD: &str = r#"class AnswerCard
  def self.text(article)
    ActiveModelSerializers::SerializableResource.new(article, serializer: PlainSerializer).to_json
  end

  def self.nested_text(article)
    ActiveModelSerializers::SerializableResource.new(article, serializer: NestedSerializer).to_json
  end

  def self.named_text(article)
    ActiveModelSerializers::SerializableResource.new(article, serializer: NamedSerializer).to_json
  end

  def self.named_rooted(article)
    ActiveModelSerializers::SerializableResource.new(article, serializer: NamedSerializer, adapter: :json, root: "card").to_json
  end

  def self.hash(article)
    ActiveModelSerializers::SerializableResource.new(article, serializer: PlainSerializer).serializable_hash
  end

  def self.json_text(article)
    ActiveModelSerializers::SerializableResource.new(article, serializer: PlainSerializer, adapter: :json).to_json
  end

  def self.rooted(article)
    ActiveModelSerializers::SerializableResource.new(article, serializer: PlainSerializer, adapter: :json, root: "post-card").as_json
  end

  def self.rooted_text(article)
    ActiveModelSerializers::SerializableResource.new(article, serializer: PlainSerializer, root: :card, adapter: :json).to_json
  end

  def self.unrooted(article)
    ActiveModelSerializers::SerializableResource.new(article, serializer: PlainSerializer, adapter: :json, root: nil).as_json
  end

  def self.root_off(article)
    ActiveModelSerializers::SerializableResource.new(article, serializer: PlainSerializer, adapter: :json, root: false).as_json
  end

  def self.attributes_root(article)
    ActiveModelSerializers::SerializableResource.new(article, serializer: PlainSerializer, adapter: :attributes, root: "card").as_json
  end

  def self.given(article)
    ActiveModelSerializers::SerializableResource.new(article, scope: "ann", root: "card", serializer: GivenSerializer, adapter: :attributes).as_json
  end

  def self.held(article)
    resource = ActiveModelSerializers::SerializableResource.new(article, serializer: PlainSerializer, adapter: :attributes)
    before = resource.as_json
    article.title = "Changed"
    [before, resource.serializable_hash, resource.to_json]
  end

  def self.held_in_a_branch(article, viewer)
    if viewer
      resource = ActiveModelSerializers::SerializableResource.new(article, serializer: ViewedSerializer, scope: viewer, adapter: :json)
      [1].map { |_| resource.to_json }.first
    else
      "none"
    end
  end
end
"#;

pub fn overlay() -> emit_and_run::Overlay {
    SERIALIZERS.iter().fold(emit_and_run::real_blog(), |app, (path, source)| app.write(path, source)).write("app/models/answer_card.rb", CARD)
}

pub const CHECK: &str = r##"def check(label, got, want)
  raise label + ": " + got.inspect + ", want " + want.inspect unless got == want
end
"##;

pub const ASSERTIONS: &str = r##"a = Article.create!(title: "H<i>&\"", body: "A long enough body", created_at: Time.utc(2026, 1, 2, 3, 4, 5.678r))
id = a.id.to_s
check("to_json", AnswerCard.text(a), "{\"id\":" + id + ",\"title\":\"H\\u003ci\\u003e\\u0026\\\"\"}")
at = "\"2026-01-02T03:04:05.678Z\""
check("to_json of a Time in a Hash", AnswerCard.nested_text(a), "{\"id\":" + id + ",\"created_at\":" + at + ",\"nested\":{\"at\":" + at + ",\"list\":[\"H\\u003ci\\u003e\\u0026\\\"\",null]}}")
named = "{\"json\":\"j\",\"root\":\"r\",\"rooted_json\":\"rj\",\"once\":\"o\"}"
check("attributes named as the helpers", AnswerCard.named_text(a), named)
check("attributes named as the helpers, rooted", AnswerCard.named_rooted(a), "{\"card\":" + named + "}")
b = Article.create!(title: "World", body: "Another long body")
id = b.id.to_s
check("serializable_hash", AnswerCard.hash(b), { id: b.id, title: "World" })
check("to_json under the json adapter", AnswerCard.json_text(b), "{\"article\":{\"id\":" + id + ",\"title\":\"World\"}}")
check("root:", AnswerCard.rooted(b), { "post-card": { id: b.id, title: "World" } })
check("root: to_json", AnswerCard.rooted_text(b), "{\"card\":{\"id\":" + id + ",\"title\":\"World\"}}")
check("root: nil", AnswerCard.unrooted(b), { article: { id: b.id, title: "World" } })
check("root: false", AnswerCard.root_off(b), { article: { id: b.id, title: "World" } })
check("root: under the attributes adapter", AnswerCard.attributes_root(b), { id: b.id, title: "World" })
check("instance_options", AnswerCard.given(b), { id: b.id, given: "scope,root" })
check("a branch's local", AnswerCard.held_in_a_branch(b, "ann"), "{\"article\":{\"id\":" + id + ",\"viewer\":\"ann\"}}")
check("a local", AnswerCard.held(b), [{ id: b.id, title: "World" }, { id: b.id, title: "Changed" }, "{\"id\":" + id + ",\"title\":\"Changed\"}"])
puts "resource answers OK"
"##;

pub const CONFIGURED_CARD: &str = r#"class ConfiguredCard
  def self.hash(article)
    ActiveModelSerializers::SerializableResource.new(article, serializer: PlainSerializer).as_json
  end

  def self.text(article)
    ActiveModelSerializers::SerializableResource.new(article, serializer: PlainSerializer, root: "card").to_json
  end

  def self.attributes(article)
    ActiveModelSerializers::SerializableResource.new(article, serializer: PlainSerializer, adapter: :attributes).as_json
  end
end
"#;

pub fn configured(setting: &str) -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .write(SERIALIZERS[0].0, SERIALIZERS[0].1)
        .write("app/models/configured_card.rb", CONFIGURED_CARD)
        .write("config/initializers/active_model_serializers.rb", setting)
}

pub const CONFIGURED_ASSERTIONS: &str = r##"a = Article.create!(title: "Hello", body: "A long enough body")
check("the configured adapter", ConfiguredCard.hash(a), { article: { id: a.id, title: "Hello" } })
check("the configured adapter's text", ConfiguredCard.text(a), "{\"card\":{\"id\":" + a.id.to_s + ",\"title\":\"Hello\"}}")
check("adapter: over the configured one", ConfiguredCard.attributes(a), { id: a.id, title: "Hello" })
puts "configured adapter OK"
"##;
