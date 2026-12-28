//! `config/storage.yml`, read when Roundhouse builds the app: the folder
//! of the Disk service each environment selects with
//! `config.active_storage.service`.
//!
//! ERB is not run. A root is read when it is literal YAML, or when its
//! tag is `Rails.root` or `Rails.root.join(...)` of literals. An
//! environment with any other root or service keeps the runtime's own.

use std::path::Path;

use ruby_prism::{Node, Visit};
use serde_yaml_ng::Value;

use super::util::{constant_id_str, constant_path_of, string_value, symbol_or_string_value};
use crate::vfs::Vfs;

/// Each environment's Disk root, relative to the app unless absolute.
pub(crate) fn storage_roots(vfs: &dyn Vfs, dir: &Path) -> Vec<(String, String)> {
    let Ok(yaml) = vfs.read_to_string(&dir.join("config/storage.yml")) else { return Vec::new() };
    let Ok(entries) = vfs.read_dir(&dir.join("config/environments")) else { return Vec::new() };
    let mut roots: Vec<(String, String)> = entries
        .iter()
        .filter(|p| p.extension().is_some_and(|e| e == "rb"))
        .filter_map(|p| {
            let service = selected_service(&vfs.read_to_string(p).ok()?)?;
            Some((p.file_stem()?.to_string_lossy().to_string(), disk_root(&yaml, &service)?))
        })
        .collect();
    roots.sort();
    roots
}

/// The literal name in the last `config.active_storage.service =`. None
/// when one of them does not always run, such as one under an `if`.
fn selected_service(text: &str) -> Option<String> {
    struct Assignments(usize);
    impl<'pr> Visit<'pr> for Assignments {
        fn visit_call_node(&mut self, call: &ruby_prism::CallNode<'pr>) {
            self.0 += usize::from(assigned_service(&call.as_node()).is_some());
            ruby_prism::visit_call_node(self, call);
        }
    }
    let parsed = ruby_prism::parse(text.as_bytes());
    let mut every = Assignments(0);
    every.visit(&parsed.node());
    let program = parsed.node().as_program_node()?.statements();
    let mut always = Vec::new();
    for statement in &program.body() {
        let block = statement.as_call_node().filter(|call| constant_id_str(&call.name()) == "configure").and_then(|call| call.block());
        let Some(body) = block.and_then(|b| b.as_block_node()?.body()?.as_statements_node()) else { continue };
        always.extend(body.body().iter().filter_map(|node| assigned_service(&node)));
    }
    if always.len() != every.0 {
        return None;
    }
    symbol_or_string_value(always.last()?)
}

/// The value node of `<config>.active_storage.service = value`.
fn assigned_service<'pr>(node: &Node<'pr>) -> Option<Node<'pr>> {
    let call = node.as_call_node()?;
    let section = call.receiver()?.as_call_node()?;
    let names = (constant_id_str(&section.name()), constant_id_str(&call.name()));
    if names != ("active_storage", "service=") {
        return None;
    }
    call.arguments()?.arguments().iter().next()
}

fn disk_root(yaml: &str, service: &str) -> Option<String> {
    let (text, tags) = erb_as_placeholders(yaml)?;
    let mut doc: Value = serde_yaml_ng::from_str(&text).ok()?;
    doc.apply_merge().ok()?;
    let config = doc.get(service)?;
    if config.get("service")?.as_str()? != "Disk" {
        return None;
    }
    let root = config.get("root")?.as_str()?;
    let root = match tags.iter().enumerate().find_map(|(i, tag)| Some((tag, root.strip_prefix(&placeholder(i))?))) {
        Some((tag, rest)) if rest.is_empty() || rest.starts_with('/') => {
            let program = ruby_prism::parse(tag.as_bytes());
            let statements = program.node().as_program_node()?.statements().body();
            let base = rails_root_path(&statements.iter().next()?)?;
            if base.is_empty() { rest.trim_start_matches('/').to_string() } else { base + rest }
        }
        _ if root.is_empty() => return None,
        _ => root.to_string(),
    };
    if root.contains(PLACEHOLDER) {
        return None;
    }
    Some(match root.trim_end_matches('/') {
        "" if root.starts_with('/') => "/".to_string(),
        "" => ".".to_string(),
        path => path.to_string(),
    })
}

/// `Rails.root` or `Rails.root.join(...)` of literals, optionally `.to_s`,
/// relative to the app. As in `Pathname#join`, an absolute part restarts it.
fn rails_root_path(node: &Node<'_>) -> Option<String> {
    let call = node.as_call_node()?;
    let receiver = call.receiver()?;
    let args: Vec<Node<'_>> = call.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
    match constant_id_str(&call.name()) {
        "root" if args.is_empty() && constant_path_of(&receiver)? == ["Rails"] => Some(String::new()),
        "to_s" if args.is_empty() => rails_root_path(&receiver),
        "join" => args.iter().try_fold(rails_root_path(&receiver)?, |path, arg| {
            let part = string_value(arg)?;
            Some(if path.is_empty() || part.starts_with('/') { part } else { format!("{path}/{part}") })
        }),
        _ => None,
    }
}

const PLACEHOLDER: &str = "__roundhouse_erb_";

fn placeholder(index: usize) -> String {
    format!("{PLACEHOLDER}{index}__")
}

/// The text with a placeholder for each output tag, and the tags' Ruby.
/// None when a control tag can change which services exist.
fn erb_as_placeholders(text: &str) -> Option<(String, Vec<&str>)> {
    let mut out = String::with_capacity(text.len());
    let mut tags = Vec::new();
    let mut rest = text;
    while let Some((before, tag)) = rest.split_once("<%") {
        let (code, after) = tag.split_once("%>")?;
        out.push_str(before);
        if let Some(code) = code.strip_prefix('=') {
            out.push_str(&placeholder(tags.len()));
            tags.push(code.trim());
        } else if !code.starts_with('#') {
            return None;
        }
        rest = after;
    }
    out.push_str(rest);
    Some((out, tags))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_disk_root_is_read_from_the_forms_rails_apps_write() {
        for (root, want) in [
            (r#"<%= Rails.root.join("storage") %>"#, Some("storage")),
            (r#"<%= Rails.root.join("storage", "files") %>"#, Some("storage/files")),
            (r#""<%= Rails.root.join('storage') %>""#, Some("storage")),
            ("<%= Rails.root %>/storage/", Some("storage")),
            (r#"<%= Rails.root.join("/data", "uploads") %>"#, Some("/data/uploads")),
            (r#"<%= Rails.root.join("..", "uploads").to_s %>"#, Some("../uploads")),
            ("<%= Rails.root %>", Some(".")),
            (r#"<%= Rails.root.join(".") %>"#, Some(".")),
            ("/", Some("/")),
            ("/data/uploads", Some("/data/uploads")),
            ("storage", Some("storage")),
            (r#"<%= ENV["UPLOADS"] %>"#, None),
            (r#"<%= ENV["VOLUME"] %>/uploads"#, None),
            (r#"/data/<%= Rails.env %>"#, None),
        ] {
            let yaml = format!("local:\n  service: Disk\n  root: {root}\n");
            assert_eq!(disk_root(&yaml, "local").as_deref(), want, "{root}");
        }
    }

    #[test]
    fn only_a_disk_service_has_a_root() {
        let yaml = "disk: &disk\n  service: Disk\n  root: files\ncopy:\n  <<: *disk\ns3:\n  service: S3\n  root: files\n  access_key_id: <%= ENV[\"KEY\"] %>\n";
        assert_eq!(disk_root(yaml, "copy").as_deref(), Some("files"));
        assert_eq!(disk_root(yaml, "s3"), None);
        assert_eq!(disk_root(yaml, "missing"), None);
        assert_eq!(disk_root(&format!("<% if ENV[\"X\"] %>\n{yaml}<% end %>\n"), "disk"), None);
    }

    #[test]
    fn a_selected_service_is_a_literal_name() {
        let service = |line: &str| selected_service(&format!("Rails.application.configure do\n  {line}\nend\n"));
        assert_eq!(service("config.active_storage.service = :local # disk").as_deref(), Some("local"));
        assert_eq!(service("config.active_storage.service = \"local\"").as_deref(), Some("local"));
        assert_eq!(service("# config.active_storage.service = :local"), None);
        assert_eq!(service("config.active_storage.service = ENV.fetch(\"SERVICE\", \"local\").to_sym"), None);
        assert_eq!(service("config.active_storage.service = :local\n  config.active_storage.service = :volume").as_deref(), Some("volume"));
    }

    #[test]
    fn a_conditional_service_is_not_read() {
        let service = |lines: &str| selected_service(&format!("Rails.application.configure do\n{lines}\nend\n"));
        assert_eq!(service("config.active_storage.service = :local\nif ENV[\"V\"]\n  config.active_storage.service = :volume\nend"), None);
        assert_eq!(service("config.active_storage.service = :volume if ENV[\"V\"]"), None);
        assert_eq!(service("config.active_storage.service = ENV[\"V\"] ? :volume : :local"), None);
    }
}
