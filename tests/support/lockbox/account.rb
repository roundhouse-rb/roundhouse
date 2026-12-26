class Account < ApplicationRecord
  has_encrypted :secret, :token
  validates :secret, length: { maximum: 20 }

  def self.told(record) = [record.secret, record.token, record.secret?, record.secret_ciphertext.nil?].inspect

  def self.asked
    out = []
    made = create!(name: "n", secret: "s3cr\u00e9t", level: 3)
    out << told(made) << made.secret_ciphertext.to_s.length.to_s
    out << (made.secret_ciphertext.to_s.include?("s3cr") ? "in the open" : "sealed")
    kept = find(made.id)
    out << told(kept) << kept.as_json.to_s << kept.to_json << kept.inspect << kept.serializable_hash.to_s
    out << kept.as_json(only: [:name, :level]).to_s
    kept.secret = "x"
    out << [kept.secret_changed?, kept.secret_was, kept.changed?].to_s
    kept.save!
    out << told(find(made.id)) << kept.secret_changed?.to_s
    before = kept.secret_ciphertext
    kept.secret = "x"
    out << [kept.secret_changed?, kept.changed?, kept.secret_ciphertext == before].to_s
    kept.update!(secret: "")
    out << told(find(made.id))
    kept.update!(secret: nil, token: 42)
    out << told(find(made.id)) << kept.inspect
    fresh = new(secret: "q")
    out << [fresh.secret, fresh.valid?].to_s
    long = new(secret: "q" * 21)
    out << [long.valid?, long.errors.full_messages].to_s
    out
  end

  # What the gem wrote, and one of its texts with a letter changed.
  def self.read(texts)
    out = texts.map do |text|
      account = create!(name: "from the gem")
      where(id: account.id).update_all(secret_ciphertext: text)
      find(account.id).secret.to_s
    end
    broken = create!(name: "broken")
    [texts.first.to_s.sub(/\A./) { |c| c == "A" ? "B" : "A" }, "AAAA"].each do |text|
      where(id: broken.id).update_all(secret_ciphertext: text)
      begin
        out << find(broken.id).secret.to_s
      rescue Lockbox::DecryptionError => e
        out << e.message
      end
    end
    out
  end
end
