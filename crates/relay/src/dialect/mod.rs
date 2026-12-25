//! Dialect codecs driven by `model-client` `DialectSpec`s.
//!
//! Each dialect reads and writes the reasoning (and vendor) fields its spec defines, on top of
//! the protocol base codec in `convert`. Opaque and embeddings stay on the protocol codec.

use crate::convert::ir;
use danmo_core::dialect::{self as registry, Dialect};
use danmo_core::protocol::Protocol;
use model_client::{
    dialect::{AnthropicEffortLocation, DialectId, ReasoningDialect, SoftErrorRule, ThinkingStyle},
    DialectSpec,
};
use serde_json::{json, Map, Value};
use std::sync::OnceLock;

pub trait DialectCodec: Sync {
    fn spec(&self) -> &'static Dialect;

    /// Top-level request fields this spec defines beyond the protocol's base codec. They are
    /// read by `read_request` and never carried to another dialect as unknown fields.
    fn request_keys(&self) -> &'static [&'static str] {
        &[]
    }

    /// Top-level response fields that only make sense to clients of this spec.
    fn response_keys(&self) -> &'static [&'static str] {
        &[]
    }

    /// Runs after the base decode.
    fn read_request(&self, _body: &Value, _req: &mut ir::Request) {}

    /// Runs after the base encode and unknown-field restore; owns the fields it writes.
    fn write_request(&self, _req: &ir::Request, _out: &mut Map<String, Value>) {}

    /// Vendors that report failures inside an HTTP 200 body.
    fn soft_error(&self, _body: &Value) -> Option<String> {
        None
    }
}

struct Codec {
    dialect: &'static Dialect,
    spec: Option<DialectSpec>,
    request_keys: &'static [&'static str],
    response_keys: &'static [&'static str],
}

impl DialectCodec for Codec {
    fn spec(&self) -> &'static Dialect {
        self.dialect
    }

    fn request_keys(&self) -> &'static [&'static str] {
        self.request_keys
    }

    fn response_keys(&self) -> &'static [&'static str] {
        self.response_keys
    }

    fn read_request(&self, body: &Value, req: &mut ir::Request) {
        let Some(spec) = &self.spec else {
            return;
        };
        read_reasoning(spec, body, req);
    }

    fn write_request(&self, req: &ir::Request, out: &mut Map<String, Value>) {
        let Some(spec) = &self.spec else {
            return;
        };
        write_reasoning(spec, req, out);
        for (k, v) in &spec.request.fixed_body {
            out.insert(k.clone(), v.clone());
        }
        if self.dialect.name == "hunyuan" {
            out.remove("reasoning_effort");
        }
    }

    fn soft_error(&self, body: &Value) -> Option<String> {
        if self.dialect.opaque
            || self
                .spec
                .as_ref()
                .is_some_and(|s| s.response.soft_error == SoftErrorRule::MiniMaxBaseResp)
        {
            base_resp_error(body)
        } else {
            None
        }
    }
}

fn codecs() -> &'static [Codec] {
    static CODECS: OnceLock<Vec<Codec>> = OnceLock::new();
    CODECS.get_or_init(|| {
        registry::DIALECTS
            .iter()
            .map(|dialect| {
                let spec = if dialect.opaque || dialect.protocol == Protocol::Embeddings {
                    None
                } else {
                    Some(
                        registry::specs()
                            .get(&DialectId::new(dialect.id()))
                            .unwrap_or_else(|_| panic!("missing spec {}", dialect.id()))
                            .clone(),
                    )
                };
                Codec {
                    dialect,
                    request_keys: request_keys(dialect, spec.as_ref()),
                    response_keys: response_keys(dialect, spec.as_ref()),
                    spec,
                }
            })
            .collect()
    })
}

/// Codec of a registered dialect.
pub fn codec(d: &Dialect) -> &'static dyn DialectCodec {
    codecs()
        .iter()
        .find(|c| c.dialect.protocol == d.protocol && c.dialect.name == d.name)
        .expect("codec names a registered dialect")
}

fn request_keys(dialect: &Dialect, spec: Option<&DialectSpec>) -> &'static [&'static str] {
    if dialect.name == "hunyuan" {
        return &["enable_enhancement", "search_info", "citation"];
    }
    let Some(spec) = spec else {
        return &[];
    };
    match (dialect.protocol, &spec.request.reasoning) {
        (
            Protocol::OpenaiChat,
            ReasoningDialect::Thinking {
                budget_field,
                clear_thinking,
                ..
            },
        ) => match (dialect.name, *budget_field, *clear_thinking) {
            ("minimax", _, _) => &["thinking", "reasoning_split"],
            (_, Some(_), true) => &["thinking", "thinking_budget", "clear_thinking"],
            (_, Some(_), false) => &["thinking", "thinking_budget"],
            (_, None, true) => &["thinking", "clear_thinking"],
            (_, None, false) => &["thinking"],
        },
        (
            Protocol::OpenaiChat,
            ReasoningDialect::EnableThinking {
                thinking_strategy, ..
            },
        ) => {
            if *thinking_strategy {
                &["enable_thinking", "thinking_budget", "thinking_strategy"]
            } else {
                &["enable_thinking", "thinking_budget"]
            }
        }
        (Protocol::AnthropicMessages, ReasoningDialect::AnthropicAdaptive { effort_location }) => {
            match effort_location {
                AnthropicEffortLocation::OutputConfig => &["output_config"],
                AnthropicEffortLocation::TopLevel => &[],
            }
        }
        _ => &[],
    }
}

fn response_keys(dialect: &Dialect, spec: Option<&DialectSpec>) -> &'static [&'static str] {
    if dialect.opaque
        || spec.is_some_and(|s| s.response.soft_error == SoftErrorRule::MiniMaxBaseResp)
    {
        &["base_resp", "input_sensitive", "output_sensitive"]
    } else {
        &[]
    }
}

fn read_reasoning(spec: &DialectSpec, body: &Value, req: &mut ir::Request) {
    match &spec.request.reasoning {
        ReasoningDialect::Disabled => {}
        ReasoningDialect::Thinking { budget_field, .. } => {
            read_thinking_type(body, req);
            if let Some(field) = budget_field {
                read_budget(body, field, req);
            }
        }
        ReasoningDialect::EnableThinking { budget_field, .. } => {
            read_enable_flag(body, "enable_thinking", req);
            if let Some(field) = budget_field {
                read_budget(body, field, req);
            }
        }
        ReasoningDialect::AnthropicAdaptive { effort_location } => {
            let effort = match effort_location {
                AnthropicEffortLocation::OutputConfig => body
                    .pointer("/output_config/effort")
                    .and_then(Value::as_str),
                AnthropicEffortLocation::TopLevel => body.get("effort").and_then(Value::as_str),
            };
            if let Some(e) = effort {
                let r = req.reasoning.get_or_insert_with(Default::default);
                if !r.is_off() {
                    r.effort = Some(e.to_string());
                }
            }
        }
        ReasoningDialect::EffortOnly { off_effort, .. } => {
            if let Some(effort) = body.get("reasoning_effort").and_then(Value::as_str) {
                if effort == "none" || off_effort.is_some_and(|off| effort == off.as_str()) {
                    // `none` is already read by the base codec; grok/kimi_k3 treat their
                    // off-effort as thinking still on at that level when force is set.
                }
            }
        }
        ReasoningDialect::ProtocolDefault => {}
    }
}

fn write_reasoning(spec: &DialectSpec, req: &ir::Request, out: &mut Map<String, Value>) {
    match (spec.protocol, &spec.request.reasoning) {
        (_, ReasoningDialect::Disabled) => {
            for field in [
                "reasoning_effort",
                "thinking",
                "enable_thinking",
                "thinking_budget",
                "thinking_strategy",
            ] {
                out.remove(field);
            }
        }
        (
            model_client::Protocol::OpenAiChat,
            ReasoningDialect::Thinking {
                style,
                keep_all,
                clear_thinking,
                budget_field,
                ..
            },
        ) => {
            write_chat_thinking(req, out, *style, *keep_all, *clear_thinking, *budget_field);
        }
        (
            model_client::Protocol::OpenAiChat,
            ReasoningDialect::EnableThinking {
                budget_field,
                thinking_strategy,
            },
        ) => {
            write_enable_thinking(req, out, *budget_field, *thinking_strategy);
        }
        (
            model_client::Protocol::OpenAiChat,
            ReasoningDialect::EffortOnly {
                off_effort, force, ..
            },
        ) => {
            write_effort_only(req, out, off_effort.map(|e| e.as_str()), *force);
        }
        (
            model_client::Protocol::AnthropicMessages,
            ReasoningDialect::AnthropicAdaptive { effort_location },
        ) => {
            write_anthropic(req, out, *effort_location);
        }
        _ => {}
    }
}

fn write_chat_thinking(
    req: &ir::Request,
    out: &mut Map<String, Value>,
    style: ThinkingStyle,
    keep_all: bool,
    clear_thinking: bool,
    budget_field: Option<&str>,
) {
    if is_off(req) {
        out.remove("reasoning_effort");
        if let Some(field) = budget_field {
            out.remove(field);
        }
        if clear_thinking {
            out.remove("clear_thinking");
        }
        out.insert("thinking".into(), json!({"type": "disabled"}));
        return;
    }
    let Some(r) = wants_on(req) else {
        return;
    };
    let kind = if style == ThinkingStyle::AdaptiveDisabled {
        "adaptive"
    } else {
        "enabled"
    };
    let mut thinking = json!({"type": kind});
    if keep_all {
        thinking
            .as_object_mut()
            .expect("thinking object")
            .insert("keep".into(), json!("all"));
    }
    out.insert("thinking".into(), thinking);
    if clear_thinking {
        out.insert("clear_thinking".into(), json!(false));
    }
    if let Some(field) = budget_field {
        out.remove("reasoning_effort");
        if r.has_level() {
            out.insert(field.into(), json!(r.budget()));
        }
    }
}

fn write_enable_thinking(
    req: &ir::Request,
    out: &mut Map<String, Value>,
    budget_field: Option<&str>,
    thinking_strategy: bool,
) {
    out.remove("reasoning_effort");
    if is_off(req) {
        out.insert("enable_thinking".into(), json!(false));
        if thinking_strategy {
            out.insert("thinking_strategy".into(), json!("disabled"));
        }
        if let Some(field) = budget_field {
            out.remove(field);
        }
        return;
    }
    let Some(r) = wants_on(req) else {
        return;
    };
    out.insert("enable_thinking".into(), json!(true));
    if thinking_strategy {
        out.insert("thinking_strategy".into(), json!("enabled"));
    }
    if let Some(field) = budget_field {
        if r.has_level() {
            out.insert(field.into(), json!(r.budget()));
        }
    }
}

fn write_effort_only(
    req: &ir::Request,
    out: &mut Map<String, Value>,
    off_effort: Option<&str>,
    force: bool,
) {
    if is_off(req) {
        if let Some(effort) = off_effort {
            out.insert("reasoning_effort".into(), json!(effort));
        }
        return;
    }
    if force && wants_on(req).is_none() && req.reasoning.is_none() {
        if let Some(effort) = off_effort {
            out.insert("reasoning_effort".into(), json!(effort));
        }
    }
}

fn write_anthropic(
    req: &ir::Request,
    out: &mut Map<String, Value>,
    location: AnthropicEffortLocation,
) {
    let Some(r) = wants_on(req) else {
        return;
    };
    // MiniMax sizes thinking with effort and uses adaptive when the client sent no budget.
    // Standard Messages keeps the base codec's enabled + budget_tokens encoding.
    if location == AnthropicEffortLocation::OutputConfig && r.budget_tokens.is_none() {
        out.insert("thinking".into(), json!({"type": "adaptive"}));
    }
    if r.effort.is_some() || r.has_level() {
        let effort = r.effort();
        match location {
            AnthropicEffortLocation::TopLevel => {
                out.insert("effort".into(), json!(effort));
            }
            AnthropicEffortLocation::OutputConfig => {
                out.insert("output_config".into(), json!({"effort": effort}));
            }
        }
    }
}

/// MiniMax `base_resp`: a non-zero status code is a failure even under HTTP 200.
pub fn base_resp_error(body: &Value) -> Option<String> {
    let base = body.get("base_resp")?;
    let code = base.get("status_code").and_then(Value::as_i64)?;
    if code == 0 {
        return None;
    }
    let msg = base
        .get("status_msg")
        .and_then(Value::as_str)
        .unwrap_or("upstream error");
    Some(format!("upstream error {code}: {msg}"))
}

fn read_thinking_type(body: &Value, req: &mut ir::Request) {
    match body.pointer("/thinking/type").and_then(Value::as_str) {
        Some("enabled") | Some("adaptive") => {
            req.reasoning.get_or_insert_with(Default::default).enabled = Some(true)
        }
        Some("disabled") => req.reasoning = Some(ir::Reasoning::off()),
        Some(_) => {
            req.reasoning.get_or_insert_with(Default::default);
        }
        None => {}
    }
}

fn read_budget(body: &Value, key: &str, req: &mut ir::Request) {
    if let Some(b) = body.get(key).and_then(Value::as_i64) {
        let r = req.reasoning.get_or_insert_with(Default::default);
        if !r.is_off() {
            r.budget_tokens = Some(b);
        }
    }
}

fn read_enable_flag(body: &Value, key: &str, req: &mut ir::Request) {
    match body.get(key).and_then(Value::as_bool) {
        Some(true) => req.reasoning.get_or_insert_with(Default::default).enabled = Some(true),
        Some(false) => req.reasoning = Some(ir::Reasoning::off()),
        None => {}
    }
}

fn wants_on(req: &ir::Request) -> Option<&ir::Reasoning> {
    req.reasoning
        .as_ref()
        .filter(|r| !r.is_off() && (r.is_on() || r.has_level()))
}

fn is_off(req: &ir::Request) -> bool {
    req.reasoning.as_ref().is_some_and(ir::Reasoning::is_off)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
#[test]
fn every_registered_dialect_has_its_codec() {
    for d in registry::DIALECTS {
        assert_eq!(codec(d).spec().id(), d.id());
    }
}
