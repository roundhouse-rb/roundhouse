//! Not read as a default: active_model_serializers sends each use naming no `adapter:` through `config.adapter`.

use super::util::{constant_id_str, constant_path_of, symbol_value};
use crate::det::HashMap;
use crate::ingest::prism_api::PrismLocation;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(super) enum Adapter {
    #[default]
    Attributes,
    Json,
}

impl Adapter {
    pub(super) fn named(name: &str) -> Option<Self> {
        match name {
            "attributes" => Some(Self::Attributes),
            "json" => Some(Self::Json),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub(super) enum Configured {
    Read(Adapter),
    Unread(String),
}

#[derive(Default)]
pub(super) struct Config {
    adapter: Vec<Setting<Adapter>>,
    key_transform: Vec<Setting<()>>,
}

struct Setting<T> {
    value: Option<T>,
    always: bool,
    at: String,
}

impl Config {
    pub(super) fn read<'a>(files: impl IntoIterator<Item = (&'a str, &'a str)>) -> Self {
        let mut config = Self::default();
        for (path, text) in files {
            if !mentions_gem(text) {
                continue;
            }
            let parsed = super::prism::parse_silent(text.as_bytes());
            let mut visit = Settings { config: &mut config, path, text, branches: usize::from(path.contains("config/environments/")), locals: HashMap::default() };
            ruby_prism::Visit::visit(&mut visit, &parsed.node());
        }
        config
    }

    pub(super) fn adapter(&self) -> Configured {
        match settled(&self.adapter) {
            Ok(adapter) => Configured::Read(adapter),
            Err(at) => Configured::Unread(at),
        }
    }

    pub(super) fn transforms_keys(&self) -> Option<String> {
        settled(&self.key_transform).err()
    }
}

fn settled<T: Copy + Default + PartialEq>(settings: &[Setting<T>]) -> Result<T, String> {
    let last = settings.iter().rev().find(|s| s.always);
    if let Some(Setting { value: None, at, .. }) = last {
        return Err(at.clone());
    }
    let value = last.and_then(|s| s.value).unwrap_or_default();
    match settings.iter().find(|s| !s.always && s.value != Some(value)) {
        Some(s) => Err(s.at.clone()),
        None => Ok(value),
    }
}

pub(super) fn reads_statement(text: &str) -> bool {
    let config = Config::read([("", text)]);
    let settings = config.adapter.len() + config.key_transform.len();
    settings == 1 && matches!(config.adapter(), Configured::Read(_)) && config.transforms_keys().is_none()
        && config.adapter.iter().map(|s| s.always).chain(config.key_transform.iter().map(|s| s.always)).all(|always| always)
}

fn mentions_gem(text: &str) -> bool {
    text.contains("ActiveModelSerializers") || text.contains("ActiveModel::Serializer")
}

struct Settings<'a> {
    config: &'a mut Config,
    path: &'a str,
    text: &'a str,
    branches: usize,
    /// The locals holding the config object, and whether each surely does: any other local's `adapter=` is not the gem's.
    locals: HashMap<Vec<u8>, bool>,
}

impl Settings<'_> {
    fn set(&mut self, key: &str, value: Option<&ruby_prism::Node<'_>>, offset: usize) {
        let line = 1 + self.text.as_bytes()[..offset].iter().filter(|b| **b == b'\n').count();
        let at = format!("{}:{line}", self.path);
        let always = self.branches == 0;
        match key {
            "adapter" => {
                let value = value.and_then(adapter_value);
                self.config.adapter.push(Setting { value, always, at });
            }
            "key_transform" => {
                let unchanged = value.is_some_and(|v| v.as_nil_node().is_some() || literal_name(v).as_deref() == Some("unaltered"));
                self.config.key_transform.push(Setting { value: unchanged.then_some(()), always, at });
            }
            _ => {}
        }
    }

    fn branch(&mut self, visit: impl FnOnce(&mut Self)) {
        self.branches += 1;
        visit(self);
        self.branches -= 1;
    }
}

fn literal_name(node: &ruby_prism::Node<'_>) -> Option<String> {
    symbol_value(node).or_else(|| node.as_string_node().map(|s| String::from_utf8_lossy(s.unescaped()).into_owned()))
}

fn adapter_value(node: &ruby_prism::Node<'_>) -> Option<Adapter> {
    if let Some(path) = constant_path_of(node) {
        return match path.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
            ["ActiveModelSerializers", "Adapter", "Attributes"] => Some(Adapter::Attributes),
            ["ActiveModelSerializers", "Adapter", "Json"] => Some(Adapter::Json),
            _ => None,
        };
    }
    Adapter::named(&literal_name(node)?)
}

fn is_config(node: &ruby_prism::Node<'_>) -> bool {
    let Some(call) = node.as_call_node() else { return false };
    let on_gem = call.receiver().and_then(|r| constant_path_of(&r)).is_some_and(|path| {
        let path: Vec<&str> = path.iter().map(String::as_str).collect();
        path == ["ActiveModelSerializers"] || path == ["ActiveModel", "Serializer"]
    });
    on_gem && constant_id_str(&call.name()) == "config"
}

/// Whether a call runs its block once: Rails' own hooks and `tap`. Any other block may run never, or later.
fn runs_its_block(node: &ruby_prism::CallNode<'_>) -> bool {
    if node.is_safe_navigation() {
        return false;
    }
    match constant_id_str(&node.name()) {
        "tap" => true,
        "initializer" => node.receiver().is_none(),
        "to_prepare" | "after_initialize" | "before_initialize" | "configure" | "on_load" => node.receiver().is_some_and(|r| is_rails(&r)),
        _ => false,
    }
}

/// `Rails.application.config`, `ActiveSupport::Reloader`, and the `config` a `Rails.application.configure` block reads.
// Not the method's name alone: an app's `Store.configure` may keep its block.
fn is_rails(node: &ruby_prism::Node<'_>) -> bool {
    if let Some(path) = constant_path_of(node) {
        return path.first().is_some_and(|root| matches!(root.as_str(), "Rails" | "ActiveSupport"));
    }
    let Some(call) = node.as_call_node() else { return false };
    match call.receiver() {
        Some(receiver) => is_rails(&receiver),
        None => constant_id_str(&call.name()) == "config",
    }
}

impl Settings<'_> {
    /// Does `node` read the config object? `Some(false)`: it may.
    fn config_of(&self, node: &ruby_prism::Node<'_>) -> Option<bool> {
        match node.as_local_variable_read_node() {
            Some(local) => self.locals.get(local.name().as_slice()).copied(),
            None => is_config(node).then_some(true),
        }
    }

    fn write_local(&mut self, name: &[u8], holds: Option<bool>) {
        if self.branches == 0 {
            match holds {
                Some(sure) => self.locals.insert(name.to_vec(), sure),
                None => self.locals.remove(name),
            };
        } else if holds.is_some() || self.locals.contains_key(name) {
            let kept = holds == Some(true) && self.locals.get(name) == Some(&true);
            self.locals.insert(name.to_vec(), kept);
        }
    }

    fn set_on(&mut self, receiver: Option<ruby_prism::Node<'_>>, key: &str, value: Option<&ruby_prism::Node<'_>>, offset: usize) {
        if let Some(sure) = receiver.and_then(|r| self.config_of(&r)) {
            self.set(key, value.filter(|_| sure), offset);
        }
    }

    fn index_key(arguments: Option<ruby_prism::ArgumentsNode<'_>>) -> Option<String> {
        symbol_value(&arguments?.arguments().iter().next()?)
    }

    fn block(&mut self, node: &ruby_prism::CallNode<'_>, block: &ruby_prism::BlockNode<'_>) {
        let outer = self.locals.clone();
        let holds = (constant_id_str(&node.name()) == "tap").then(|| node.receiver().and_then(|r| self.config_of(&r))).flatten();
        // The block's own names, its parameters among them: each is another local than the one around it.
        let own: Vec<Vec<u8>> = block.locals().iter().map(|l| l.as_slice().to_vec()).collect();
        own.iter().for_each(|name| {
            self.locals.remove(name);
        });
        let params = block.parameters().and_then(|p| p.as_block_parameters_node()).and_then(|p| p.parameters());
        // The one value a `tap` hands its block goes to the first required parameter, else one after a rest or an optional, else an optional.
        if let (Some(sure), Some(params)) = (holds, params.as_ref()) {
            let first = params.requireds().iter().next().or_else(|| params.posts().iter().next()).or_else(|| params.optionals().iter().next());
            let name = first.and_then(|p| {
                p.as_required_parameter_node().map(|r| r.name()).or_else(|| p.as_optional_parameter_node().map(|o| o.name()))
            });
            if let Some(name) = name {
                self.locals.insert(name.as_slice().to_vec(), sure);
            }
        }
        if runs_its_block(node) {
            ruby_prism::visit_block_node(self, block);
        } else {
            self.branch(|v| ruby_prism::visit_block_node(v, block));
        }
        // Not all it wrote kept: a hook's block runs once this file is done.
        if !matches!(constant_id_str(&node.name()), "tap" | "configure") {
            self.locals = outer;
            return;
        }
        for name in own {
            match outer.get(&name) {
                Some(sure) => self.locals.insert(name, *sure),
                None => self.locals.remove(&name),
            };
        }
    }
}

impl<'pr> ruby_prism::Visit<'pr> for Settings<'_> {
    fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
        if let Some(sure) = node.receiver().and_then(|r| self.config_of(&r)) {
            let args: Vec<_> = node.arguments().map(|a| a.arguments().iter().collect()).unwrap_or_default();
            let offset = node.location().start_offset();
            match (constant_id_str(&node.name()), args.as_slice()) {
                ("adapter=", [value]) => self.set("adapter", Some(value).filter(|_| sure), offset),
                ("key_transform=", [value]) => self.set("key_transform", Some(value).filter(|_| sure), offset),
                ("[]=", [key, value]) => {
                    if let Some(key) = symbol_value(key) {
                        self.set(&key, Some(value).filter(|_| sure), offset);
                    }
                }
                _ => {}
            }
        }
        if let Some(receiver) = node.receiver() {
            self.visit(&receiver);
        }
        if let Some(arguments) = node.arguments() {
            self.visit_arguments_node(&arguments);
        }
        match node.block() {
            Some(given) => match given.as_block_node() {
                Some(block) => self.block(node, &block),
                None => self.visit(&given),
            },
            None => {}
        }
    }
    fn visit_call_or_write_node(&mut self, node: &ruby_prism::CallOrWriteNode<'pr>) {
        self.set_on(node.receiver(), constant_id_str(&node.read_name()), None, node.location().start_offset());
        ruby_prism::visit_call_or_write_node(self, node);
    }
    fn visit_call_and_write_node(&mut self, node: &ruby_prism::CallAndWriteNode<'pr>) {
        self.set_on(node.receiver(), constant_id_str(&node.read_name()), None, node.location().start_offset());
        ruby_prism::visit_call_and_write_node(self, node);
    }
    fn visit_call_operator_write_node(&mut self, node: &ruby_prism::CallOperatorWriteNode<'pr>) {
        self.set_on(node.receiver(), constant_id_str(&node.read_name()), None, node.location().start_offset());
        ruby_prism::visit_call_operator_write_node(self, node);
    }
    fn visit_call_target_node(&mut self, node: &ruby_prism::CallTargetNode<'pr>) {
        let name = constant_id_str(&node.name()).trim_end_matches('=').to_string();
        self.set_on(Some(node.receiver()), &name, None, node.location().start_offset());
        ruby_prism::visit_call_target_node(self, node);
    }
    fn visit_index_or_write_node(&mut self, node: &ruby_prism::IndexOrWriteNode<'pr>) {
        if let Some(key) = Self::index_key(node.arguments()) {
            self.set_on(node.receiver(), &key, None, node.location().start_offset());
        }
        ruby_prism::visit_index_or_write_node(self, node);
    }
    fn visit_index_and_write_node(&mut self, node: &ruby_prism::IndexAndWriteNode<'pr>) {
        if let Some(key) = Self::index_key(node.arguments()) {
            self.set_on(node.receiver(), &key, None, node.location().start_offset());
        }
        ruby_prism::visit_index_and_write_node(self, node);
    }
    fn visit_index_operator_write_node(&mut self, node: &ruby_prism::IndexOperatorWriteNode<'pr>) {
        if let Some(key) = Self::index_key(node.arguments()) {
            self.set_on(node.receiver(), &key, None, node.location().start_offset());
        }
        ruby_prism::visit_index_operator_write_node(self, node);
    }
    fn visit_index_target_node(&mut self, node: &ruby_prism::IndexTargetNode<'pr>) {
        if let Some(key) = Self::index_key(node.arguments()) {
            self.set_on(Some(node.receiver()), &key, None, node.location().start_offset());
        }
        ruby_prism::visit_index_target_node(self, node);
    }
    fn visit_local_variable_write_node(&mut self, node: &ruby_prism::LocalVariableWriteNode<'pr>) {
        ruby_prism::visit_local_variable_write_node(self, node);
        let holds = self.config_of(&node.value());
        self.write_local(node.name().as_slice(), holds);
    }
    fn visit_local_variable_or_write_node(&mut self, node: &ruby_prism::LocalVariableOrWriteNode<'pr>) {
        ruby_prism::visit_local_variable_or_write_node(self, node);
        let holds = self.config_of(&node.value());
        self.branch(|v| v.write_local(node.name().as_slice(), holds));
    }
    fn visit_local_variable_target_node(&mut self, node: &ruby_prism::LocalVariableTargetNode<'pr>) {
        self.write_local(node.name().as_slice(), None);
    }
    fn visit_while_node(&mut self, node: &ruby_prism::WhileNode<'pr>) {
        self.branch(|v| ruby_prism::visit_while_node(v, node));
    }
    fn visit_until_node(&mut self, node: &ruby_prism::UntilNode<'pr>) {
        self.branch(|v| ruby_prism::visit_until_node(v, node));
    }
    fn visit_for_node(&mut self, node: &ruby_prism::ForNode<'pr>) {
        self.branch(|v| ruby_prism::visit_for_node(v, node));
    }
    fn visit_lambda_node(&mut self, node: &ruby_prism::LambdaNode<'pr>) {
        self.branch(|v| ruby_prism::visit_lambda_node(v, node));
    }
    fn visit_case_match_node(&mut self, node: &ruby_prism::CaseMatchNode<'pr>) {
        self.branch(|v| ruby_prism::visit_case_match_node(v, node));
    }
    fn visit_rescue_modifier_node(&mut self, node: &ruby_prism::RescueModifierNode<'pr>) {
        self.branch(|v| ruby_prism::visit_rescue_modifier_node(v, node));
    }
    fn visit_if_node(&mut self, node: &ruby_prism::IfNode<'pr>) {
        self.branch(|v| ruby_prism::visit_if_node(v, node));
    }
    fn visit_unless_node(&mut self, node: &ruby_prism::UnlessNode<'pr>) {
        self.branch(|v| ruby_prism::visit_unless_node(v, node));
    }
    fn visit_case_node(&mut self, node: &ruby_prism::CaseNode<'pr>) {
        self.branch(|v| ruby_prism::visit_case_node(v, node));
    }
    fn visit_and_node(&mut self, node: &ruby_prism::AndNode<'pr>) {
        self.branch(|v| ruby_prism::visit_and_node(v, node));
    }
    fn visit_or_node(&mut self, node: &ruby_prism::OrNode<'pr>) {
        self.branch(|v| ruby_prism::visit_or_node(v, node));
    }
    fn visit_rescue_node(&mut self, node: &ruby_prism::RescueNode<'pr>) {
        self.branch(|v| ruby_prism::visit_rescue_node(v, node));
    }
    fn visit_def_node(&mut self, node: &ruby_prism::DefNode<'pr>) {
        self.branch(|v| ruby_prism::visit_def_node(v, node));
    }
}
