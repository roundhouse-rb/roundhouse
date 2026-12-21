//! `config/cable.yml`'s production adapter, for broadcasts between
//! processes.
//!
//! Rails loads the file with `config_for(:cable)` (ERB, then YAML, the
//! environment's section) and, for `adapter: redis`, hands the rest to
//! `Redis.new`: `url:` names the server, and with neither `url:` nor
//! `REDIS_URL` redis-rb connects to localhost:6379. Every broadcast is a
//! `PUBLISH` on `"#{channel_prefix}:#{broadcasting}"`
//! (`ActionCable::SubscriptionAdapter::ChannelPrefix`), or on the bare
//! broadcasting when there is no prefix.
//!
//! The URL is read in the forms the corpus writes it: a literal,
//! `<%= ENV["NAME"] %>`, `<%= ENV.fetch("NAME") %>` and
//! `<%= ENV.fetch("NAME", "default") %>` or `{ "default" }`. Any other
//! ERB in the URL is a warning, and the URL falls back to `REDIS_URL`
//! then localhost, as redis-rb's would without one. An emitted tree runs
//! in production, so only that section is read.

use std::path::Path;

use serde_yaml_ng::Value;

use crate::app::{CableRedisConfig, CableSolidConfig, RedisSetting};
use crate::vfs::Vfs;

/// The production adapter's name (`None` without the file or the
/// section), the Redis settings when that adapter is `redis`, and a
/// warning for anything in them that isn't read.
pub fn read<V: Vfs + ?Sized>(vfs: &V, dir: &Path) -> (Option<String>, Option<CableRedisConfig>, Vec<String>) {
    let Ok(bytes) = vfs.read(&dir.join("config/cable.yml")) else { return (None, None, Vec::new()) };
    parse(&String::from_utf8_lossy(&bytes))
}

pub fn parse(text: &str) -> (Option<String>, Option<CableRedisConfig>, Vec<String>) {
    let mut warnings = Vec::new();
    let (text, tags) = mark_erb(text);
    let Ok(mut doc) = serde_yaml_ng::from_str::<Value>(&text) else {
        warnings.push("config/cable.yml is not read: it is not YAML once its ERB is set aside".to_string());
        return (None, None, warnings);
    };
    if doc.apply_merge().is_err() {
        return (None, None, warnings);
    }
    let Some(Value::Mapping(production)) = doc.get("production").cloned() else { return (None, None, warnings) };
    let adapter = match production.get("adapter") {
        Some(Value::String(a)) => a.clone(),
        _ => return (None, None, warnings),
    };
    if adapter != "redis" {
        return (Some(adapter), None, warnings);
    }
    let fallback = RedisSetting::EnvFetch { name: "REDIS_URL".into(), default: Some("redis://localhost:6379".into()) };
    let url = match production.get("url") {
        None => fallback,
        Some(Value::String(raw)) => match erb_index(raw) {
            None => RedisSetting::Literal(raw.clone()),
            Some(i) => match env_setting(&tags[i]) {
                Some(setting) if raw == &marker(i) => setting,
                _ => {
                    warnings.push(format!(
                        "config/cable.yml's production `url:` (`{}`) is not read; broadcasts go to REDIS_URL, or localhost",
                        unmark(raw, &tags)
                    ));
                    fallback
                }
            },
        },
        Some(other) => {
            warnings.push(format!("config/cable.yml's production `url:` ({other:?}) is not a String, so it is not read"));
            fallback
        }
    };
    let channel_prefix = match production.get("channel_prefix") {
        None => String::new(),
        Some(Value::String(p)) if erb_index(p).is_none() => p.clone(),
        Some(_) => {
            warnings.push("config/cable.yml's production `channel_prefix:` is not a literal String, so broadcasts go out unprefixed".to_string());
            String::new()
        }
    };
    (Some(adapter), Some(CableRedisConfig { url, channel_prefix }), warnings)
}

/// The production `adapter: solid_cable` settings (`None` without the
/// file, the section or that adapter), and a warning for anything in them
/// that isn't read. The database file is resolved later, against
/// config/database.yml (`database_file` is empty here).
pub fn read_solid<V: Vfs + ?Sized>(vfs: &V, dir: &Path) -> (Option<CableSolidConfig>, Vec<String>) {
    let Ok(bytes) = vfs.read(&dir.join("config/cable.yml")) else { return (None, Vec::new()) };
    parse_solid(&String::from_utf8_lossy(&bytes))
}

/// solid_cable 4.1's `SolidCable::Configuration`, over the production
/// section: `connects_to`, `polling_interval`, `message_retention`,
/// `autotrim`, `trim_batch_size` and Action Cable's `channel_prefix`.
/// `silence_polling`, `use_skip_locked`, `reconnect_attempts` and the
/// writer's batching change no message, so they are not read. An
/// encrypted cable (`encrypt:`) is not carried: its broadcasts stay in
/// each process, with a warning.
pub fn parse_solid(text: &str) -> (Option<CableSolidConfig>, Vec<String>) {
    let mut warnings = Vec::new();
    let (text, tags) = mark_erb(text);
    let Ok(mut doc) = serde_yaml_ng::from_str::<Value>(&text) else { return (None, warnings) };
    if doc.apply_merge().is_err() {
        return (None, warnings);
    }
    let Some(Value::Mapping(production)) = doc.get("production").cloned() else { return (None, warnings) };
    if !matches!(production.get("adapter"), Some(Value::String(a)) if a == "solid_cable") {
        return (None, warnings);
    }
    let stays = "broadcasts stay in the process that makes them";
    if production.get("encrypt").is_some_and(|v| !matches!(v, Value::Null | Value::Bool(false))) {
        warnings.push(format!("config/cable.yml's production `encrypt:` is not carried by the solid_cable transport: {stays}"));
        return (None, warnings);
    }
    let database = match production.get("connects_to") {
        None | Some(Value::Null) => None,
        Some(connects_to) => {
            let writing = connects_to.get("database").and_then(|d| d.get("writing"));
            let shards = connects_to.get("shards").is_some();
            match writing {
                Some(Value::String(name)) if !shards && erb_index(name).is_none() => Some(name.trim_start_matches(':').to_string()),
                _ => {
                    warnings.push(format!(
                        "config/cable.yml's production `connects_to:` is read only as `database: {{ writing: <name> }}`: {stays}"
                    ));
                    return (None, warnings);
                }
            }
        }
    };
    let mut duration = |key: &str, default: f64, require_positive: bool| -> f64 {
        match production.get(key) {
            None | Some(Value::Null) => default,
            Some(Value::String(raw)) if raw.is_empty() => default,
            Some(Value::String(raw)) => match parse_duration(raw) {
                Some(v) if v.is_finite() && (if require_positive { v > 0.0 } else { v >= 0.0 }) => v,
                Some(_) => {
                    warnings.push(format!(
                        "config/cable.yml's production `{key}:` (`{}`) must be a positive finite duration; the default {default} s is used",
                        unmark(raw, &tags)
                    ));
                    default
                }
                None => {
                    warnings.push(format!(
                        "config/cable.yml's production `{key}:` (`{}`) is not read as `<amount>.<unit>`; the default {default} s is used",
                        unmark(raw, &tags)
                    ));
                    default
                }
            },
            Some(other) => {
                warnings.push(format!("config/cable.yml's production `{key}:` ({other:?}) is not a String like `0.1.seconds`; the default {default} s is used"));
                default
            }
        }
    };
    let polling_interval = duration("polling_interval", 0.1, true);
    let message_retention = duration("message_retention", 86_400.0, true);
    // `options.trim_batch_size.to_i`, 100 below 2.
    let trim_batch_size = match production.get("trim_batch_size") {
        Some(Value::Number(n)) => n
            .as_i64()
            .or_else(|| n.as_f64().filter(|f| f.is_finite()).map(|f| f.trunc() as i64))
            .unwrap_or(0),
        Some(Value::String(s)) => ruby_str_to_i(s),
        _ => 0,
    };
    let trim_batch_size = if trim_batch_size < 2 { 100 } else { trim_batch_size };
    let autotrim = match production.get("autotrim") {
        None | Some(Value::Null) => true,
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) if erb_index(s).is_some() => {
            let idx = erb_index(s).unwrap();
            let tag = tags.get(idx).map(|t| t.trim()).unwrap_or("");
            if s == &marker(idx) && matches!(tag, "true" | "false") {
                tag == "true"
            } else {
                warnings.push(format!(
                    "config/cable.yml's production `autotrim:` (`{}`) is not a literal boolean: {stays}",
                    unmark(s, &tags)
                ));
                return (None, warnings);
            }
        }
        Some(_) => true,
    };
    let channel_prefix = match production.get("channel_prefix") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(p)) if erb_index(p).is_none() => p.clone(),
        Some(_) => {
            warnings.push(format!("config/cable.yml's production `channel_prefix:` is not a literal String: {stays}"));
            return (None, warnings);
        }
    };
    let config = CableSolidConfig {
        database,
        database_file: String::new(),
        polling_interval,
        message_retention,
        trim_batch_size,
        autotrim,
        channel_prefix,
    };
    (Some(config), warnings)
}

/// Ruby's `String#to_i`: leading ASCII whitespace, optional sign, and leading
/// base-10 digits (ignoring single `_` separators between digits).
fn ruby_str_to_i(s: &str) -> i64 {
    let bytes = s.trim_start().as_bytes();
    if bytes.is_empty() {
        return 0;
    }
    let (neg, rest) = match bytes[0] {
        b'+' => (false, &bytes[1..]),
        b'-' => (true, &bytes[1..]),
        _ => (false, bytes),
    };
    let mut digits = String::new();
    let mut prev_underscore = false;
    for &b in rest {
        if b.is_ascii_digit() {
            digits.push(b as char);
            prev_underscore = false;
        } else if b == b'_' && !digits.is_empty() && !prev_underscore {
            prev_underscore = true;
        } else {
            break;
        }
    }
    if digits.is_empty() {
        return 0;
    }
    let signed = if neg { format!("-{digits}") } else { digits };
    signed.parse().unwrap_or(0)
}

/// `SolidCable::Configuration#parse_duration`: `"0.1.seconds"` is the
/// amount before the last dot and the ActiveSupport unit after it, in
/// seconds.
fn parse_duration(raw: &str) -> Option<f64> {
    let (amount, unit) = raw.trim().rsplit_once('.')?;
    let amount: f64 = amount.parse().ok()?;
    let seconds = match unit {
        "second" | "seconds" => 1.0,
        "minute" | "minutes" => 60.0,
        "hour" | "hours" => 3_600.0,
        "day" | "days" => 86_400.0,
        "week" | "weeks" => 604_800.0,
        // ActiveSupport::Duration's SECONDS_PER_MONTH and SECONDS_PER_YEAR.
        "month" | "months" => 2_629_746.0,
        "year" | "years" => 31_556_952.0,
        _ => return None,
    };
    Some(amount * seconds)
}

fn marker(i: usize) -> String {
    format!("__roundhouse_erb_{i}__")
}

fn erb_index(s: &str) -> Option<usize> {
    let start = s.find("__roundhouse_erb_")? + "__roundhouse_erb_".len();
    let end = s[start..].find("__")? + start;
    s[start..end].parse().ok()
}

fn unmark(s: &str, tags: &[String]) -> String {
    let mut out = s.to_string();
    for (i, tag) in tags.iter().enumerate() {
        out = out.replace(&marker(i), &format!("<%= {tag} %>"));
    }
    out
}

/// `ENV["NAME"]`, `ENV.fetch("NAME")`, `ENV.fetch("NAME", "d")` and
/// `ENV.fetch("NAME") { "d" }`, with either quote.
fn env_setting(expr: &str) -> Option<RedisSetting> {
    let e = expr.trim();
    let string = |s: &str| -> Option<(String, usize)> {
        let s_trim = s.trim_start();
        let lead = s.len() - s_trim.len();
        let q = s_trim.chars().next()?;
        if q != '"' && q != '\'' {
            return None;
        }
        let end = s_trim[1..].find(q)? + 1;
        Some((s_trim[1..end].to_string(), lead + end + 1))
    };
    if let Some(rest) = e.strip_prefix("ENV[") {
        let (name, used) = string(rest)?;
        return (rest[used..].trim() == "]").then_some(RedisSetting::Env(name));
    }
    let rest = e.strip_prefix("ENV.fetch(")?;
    let (name, used) = string(rest)?;
    let rest = rest[used..].trim_start();
    if let Some(after) = rest.strip_prefix(')') {
        let after = after.trim();
        if after.is_empty() {
            return Some(RedisSetting::EnvFetch { name, default: None });
        }
        let inner = after.strip_prefix('{')?.strip_suffix('}')?;
        let (default, used) = string(inner)?;
        return inner[used..].trim().is_empty().then_some(RedisSetting::EnvFetch { name, default: Some(default) });
    }
    let rest = rest.strip_prefix(',')?;
    let (default, used) = string(rest)?;
    (rest[used..].trim() == ")").then_some(RedisSetting::EnvFetch { name, default: Some(default) })
}

/// Each `<%= ... %>` becomes a numbered marker and each other tag
/// nothing; the output tags' Ruby, by marker number.
fn mark_erb(text: &str) -> (String, Vec<String>) {
    let mut out = String::with_capacity(text.len());
    let mut tags = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("<%") {
        out.push_str(&rest[..start]);
        let tag = &rest[start..];
        let Some(end) = tag.find("%>") else {
            rest = "";
            break;
        };
        if let Some(body) = tag[..end].strip_prefix("<%=") {
            out.push_str(&marker(tags.len()));
            tags.push(body.trim().trim_end_matches('-').trim().to_string());
        }
        rest = &tag[end + 2..];
    }
    out.push_str(rest);
    (out, tags)
}

#[cfg(test)]
mod tests {
    use super::{parse, parse_solid};

    /// The aboard's production section, as `rails solid_cable:install` writes it.
    const ABOARD: &str = "development:\n  adapter: async\n\ntest:\n  adapter: test\n\nproduction:\n  adapter: solid_cable\n  connects_to:\n    database:\n      writing: cable\n  polling_interval: 0.1.seconds\n  message_retention: 1.day\n";

    #[test]
    fn solid_cable_reads_the_writing_database_and_durations() {
        let (config, warnings) = parse_solid(ABOARD);
        let config = config.expect("solid_cable is read");
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(config.database.as_deref(), Some("cable"));
        assert_eq!(config.polling_interval, 0.1);
        assert_eq!(config.message_retention, 86_400.0);
        assert_eq!(config.trim_batch_size, 100);
        assert!(config.autotrim);
        assert_eq!(config.channel_prefix, "");
        // solid_cable is not redis: the Redis transport stays off.
        assert_eq!(parse(ABOARD).0.as_deref(), Some("solid_cable"));
        assert!(parse(ABOARD).1.is_none());
    }

    #[test]
    fn solid_cable_defaults_and_settings() {
        let (config, warnings) = parse_solid("production:\n  adapter: solid_cable\n");
        let config = config.unwrap();
        assert!(warnings.is_empty());
        assert_eq!((config.database, config.polling_interval, config.message_retention), (None, 0.1, 86_400.0));
        let (config, warnings) = parse_solid(
            "production:\n  adapter: solid_cable\n  polling_interval: 2.minutes\n  message_retention: 3.hours\n  trim_batch_size: 500\n  autotrim: false\n  channel_prefix: app\n",
        );
        let config = config.unwrap();
        assert!(warnings.is_empty());
        assert_eq!((config.polling_interval, config.message_retention, config.trim_batch_size), (120.0, 10_800.0, 500));
        assert!(!config.autotrim);
        assert_eq!(config.channel_prefix, "app");
        // `trim_batch_size` below 2 is solid_cable's 100; float & float-string coerce via `.to_i`.
        assert_eq!(parse_solid("production:\n  adapter: solid_cable\n  trim_batch_size: 1\n").0.unwrap().trim_batch_size, 100);
        assert_eq!(parse_solid("production:\n  adapter: solid_cable\n  trim_batch_size: 500.0\n").0.unwrap().trim_batch_size, 500);
        assert_eq!(parse_solid("production:\n  adapter: solid_cable\n  trim_batch_size: \"500.0\"\n").0.unwrap().trim_batch_size, 500);
        assert_eq!(parse_solid("production:\n  adapter: solid_cable\n  trim_batch_size: 1.9\n").0.unwrap().trim_batch_size, 100);
        // ERB literal boolean for autotrim works; unsupported ERB warns & declines.
        let (cfg, w) = parse_solid("production:\n  adapter: solid_cable\n  autotrim: <%= false %>\n");
        assert!(w.is_empty(), "{w:?}");
        assert!(!cfg.unwrap().autotrim);
        let (cfg, w) = parse_solid("production:\n  adapter: solid_cable\n  autotrim: <%= true %>\n");
        assert!(w.is_empty(), "{w:?}");
        assert!(cfg.unwrap().autotrim);
        let (cfg, w) = parse_solid("production:\n  adapter: solid_cable\n  autotrim: <%= ENV['AUTOTRIM'] %>\n");
        assert!(cfg.is_none());
        assert!(w[0].contains("autotrim"), "{w:?}");
    }

    #[test]
    fn solid_cable_what_is_not_read() {
        let (config, warnings) = parse_solid("production:\n  adapter: solid_cable\n  polling_interval: <%= ENV['POLL'] %>\n");
        assert_eq!(config.unwrap().polling_interval, 0.1);
        assert!(warnings[0].contains("polling_interval"), "{warnings:?}");
        let (config, warnings) = parse_solid("production:\n  adapter: solid_cable\n  polling_interval: -1.seconds\n");
        assert_eq!(config.unwrap().polling_interval, 0.1);
        assert!(warnings[0].contains("polling_interval"), "{warnings:?}");
        let (config, warnings) = parse_solid("production:\n  adapter: solid_cable\n  polling_interval: 0.seconds\n");
        assert_eq!(config.unwrap().polling_interval, 0.1);
        assert!(warnings[0].contains("polling_interval"), "{warnings:?}");
        let (config, warnings) = parse_solid("production:\n  adapter: solid_cable\n  message_retention: 0.seconds\n");
        assert_eq!(config.unwrap().message_retention, 86_400.0);
        assert!(warnings[0].contains("message_retention"), "{warnings:?}");
        let (config, warnings) = parse_solid("production:\n  adapter: solid_cable\n  encrypt: true\n");
        assert!(config.is_none());
        assert!(warnings[0].contains("encrypt"), "{warnings:?}");
        let (config, warnings) = parse_solid("production:\n  adapter: solid_cable\n  connects_to:\n    shards:\n      one:\n        writing: cable\n");
        assert!(config.is_none());
        assert!(warnings[0].contains("connects_to"), "{warnings:?}");
        assert!(parse_solid("production:\n  adapter: redis\n").0.is_none());
        assert!(parse_solid("development:\n  adapter: solid_cable\n").0.is_none());
    }
    use crate::app::RedisSetting;

    #[test]
    fn campfire_shape() {
        let yml = "development:\n  adapter: async\n\nproduction:\n  adapter: redis\n  url: <%= ENV.fetch(\"REDIS_URL\") { \"redis://localhost:6379/1\" } %>\n  channel_prefix: campfire_production\n";
        let (adapter, redis, w) = parse(yml);
        assert!(w.is_empty(), "{w:#?}");
        assert_eq!(adapter.as_deref(), Some("redis"));
        let redis = redis.unwrap();
        assert_eq!(
            redis.url,
            RedisSetting::EnvFetch { name: "REDIS_URL".into(), default: Some("redis://localhost:6379/1".into()) }
        );
        assert_eq!(redis.channel_prefix, "campfire_production");
    }

    #[test]
    fn literal_bracket_and_absent_urls() {
        let (_, r, _) = parse("production:\n  adapter: redis\n  url: redis://cache:6379/2\n");
        assert_eq!(r.unwrap().url, RedisSetting::Literal("redis://cache:6379/2".into()));
        let (_, r, _) = parse("production:\n  adapter: redis\n  url: <%= ENV['CABLE_URL'] %>\n");
        assert_eq!(r.unwrap().url, RedisSetting::Env("CABLE_URL".into()));
        let (_, r, _) = parse("production:\n  adapter: redis\n  url: <%= ENV.fetch(\"CABLE_URL\", \"redis://x\") %>\n");
        assert_eq!(r.unwrap().url, RedisSetting::EnvFetch { name: "CABLE_URL".into(), default: Some("redis://x".into()) });
        let (_, r, w) = parse("production:\n  adapter: redis\n");
        assert!(w.is_empty());
        let r = r.unwrap();
        assert_eq!(r.url, RedisSetting::EnvFetch { name: "REDIS_URL".into(), default: Some("redis://localhost:6379".into()) });
        assert_eq!(r.channel_prefix, "");
    }

    #[test]
    fn other_adapters_and_unread_erb() {
        let (adapter, r, _) = parse("production:\n  adapter: solid_cable\n");
        assert_eq!(adapter.as_deref(), Some("solid_cable"));
        assert!(r.is_none());
        let (_, r, w) = parse("production:\n  adapter: redis\n  url: <%= Rails.application.credentials.redis_url %>\n");
        assert_eq!(w.len(), 1, "{w:#?}");
        assert!(w[0].contains("credentials.redis_url"), "{w:#?}");
        assert_eq!(r.unwrap().url, RedisSetting::EnvFetch { name: "REDIS_URL".into(), default: Some("redis://localhost:6379".into()) });
    }

    #[test]
    fn a_merged_default_section() {
        let yml = "default: &default\n  adapter: redis\n  url: redis://shared:6379\nproduction:\n  <<: *default\n  channel_prefix: app\n";
        let (adapter, r, _) = parse(yml);
        assert_eq!(adapter.as_deref(), Some("redis"));
        let r = r.unwrap();
        assert_eq!(r.url, RedisSetting::Literal("redis://shared:6379".into()));
        assert_eq!(r.channel_prefix, "app");
    }
}
