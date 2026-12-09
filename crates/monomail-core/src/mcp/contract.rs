//! What every tool's reply is made of: profiles, hints, errors and their
//! codes, times, and the schemas `tools/list` publishes.

use crate::{Error, ErrorCode};
use schemars::JsonSchema;
use schemars::generate::SchemaSettings;
use serde::Serialize;
use serde_json::{Value, json};
use std::path::PathBuf;

/// Which tools `tools/list` offers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Profile {
    /// Reading, searching, acting on, writing and sending mail.
    Core,
    /// Core, plus managing mailboxes and rules and retrying failed sends.
    All,
}

impl Profile {
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "core" => Some(Profile::Core),
            "all" => Some(Profile::All),
            _ => None,
        }
    }

    /// Whether a tool in `profile` is offered under this one.
    pub fn offers(self, profile: Profile) -> bool {
        self == Profile::All || profile == Profile::Core
    }
}

/// MCP's tool annotations: advice for clients.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hints {
    pub read_only: bool,
    pub destructive: bool,
    pub idempotent: bool,
    /// It can reach a mail server or another site.
    pub open_world: bool,
}

impl Hints {
    pub const READ: Hints = Hints {
        read_only: true,
        destructive: false,
        idempotent: true,
        open_world: false,
    };
    /// Makes something new, or changes something undo or the user can put back.
    pub const ADD: Hints = Hints {
        read_only: false,
        destructive: false,
        idempotent: false,
        open_world: false,
    };
    /// Removes or replaces something for good.
    pub const CHANGE: Hints = Hints {
        read_only: false,
        destructive: true,
        idempotent: false,
        open_world: false,
    };

    pub const fn net(self) -> Hints {
        Hints {
            open_world: true,
            ..self
        }
    }

    pub const fn idempotent(self) -> Hints {
        Hints {
            idempotent: true,
            ..self
        }
    }

    pub fn to_json(self) -> Value {
        json!({
            "readOnlyHint": self.read_only,
            "destructiveHint": self.destructive,
            "idempotentHint": self.idempotent,
            "openWorldHint": self.open_world,
        })
    }
}

/// Why a call failed, for an agent to decide whether to retry, fix its
/// arguments or give up.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Code {
    InvalidArgument,
    NotFound,
    /// The server refused the password or token; the user signs in again.
    AuthRequired,
    /// The server can't be reached now.
    Unreachable,
    /// The server or the store said no, for the reason in the message.
    Failed,
    Unsupported,
    Internal,
}

impl Code {
    pub fn name(self) -> String {
        serde_json::to_value(self)
            .ok()
            .and_then(|name| name.as_str().map(str::to_owned))
            .unwrap_or_default()
    }

    /// The same call may work later, unchanged.
    fn retryable(self) -> bool {
        self == Code::Unreachable
    }
}

/// A failed call, as `structuredContent.error`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct ToolError {
    pub code: Code,
    /// What went wrong, as the service said it.
    pub message: String,
    pub retryable: bool,
}

impl ToolError {
    pub fn new(code: Code, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            retryable: code.retryable(),
        }
    }

    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(Code::InvalidArgument, message)
    }

    /// The reply's text: the message, then the code an agent acts on.
    pub fn text(&self) -> String {
        let retry = if self.retryable { ", retryable" } else { "" };
        let message = self.message.trim_end();
        format!("{message}\n(error: {}{retry})", self.code.name())
    }
}

impl From<Error> for ToolError {
    fn from(e: Error) -> Self {
        let code = match e.code {
            ErrorCode::NotFound => Code::NotFound,
            ErrorCode::Auth => Code::AuthRequired,
            ErrorCode::Network => Code::Unreachable,
            ErrorCode::Server | ErrorCode::Store => Code::Failed,
            ErrorCode::Invalid => Code::InvalidArgument,
            ErrorCode::Unsupported => Code::Unsupported,
        };
        Self::new(code, e.message)
    }
}

/// A tool's answer: the terse text a model reads, and the same as typed
/// data for `structuredContent`.
pub struct Reply<T> {
    pub text: String,
    pub data: T,
}

impl<T> Reply<T> {
    pub fn new(text: impl Into<String>, data: T) -> Self {
        Self {
            text: text.into(),
            data,
        }
    }
}

/// Seconds since 1970 as RFC 3339 in UTC: `2026-12-01T10:00:00Z`.
pub fn utc(seconds: i64) -> String {
    chrono::DateTime::from_timestamp(seconds, 0)
        .map(|time| time.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
        .unwrap_or_default()
}

/// An RFC 3339 time, such as `2026-12-10T09:00:00-08:00`, as seconds since
/// 1970.
pub fn parse_time(text: &str) -> Result<i64, ToolError> {
    chrono::DateTime::parse_from_rfc3339(text.trim())
        .map(|time| time.timestamp())
        .map_err(|_| {
            ToolError::invalid(format!(
                "“{text}” isn't an RFC 3339 time, such as 2026-12-10T09:00:00Z."
            ))
        })
}

/// A path argument: absolute, or from the home folder with `~`.
pub fn path(text: &str) -> Result<PathBuf, ToolError> {
    let home = || std::env::var_os("HOME").map(PathBuf::from);
    let path = match text.strip_prefix('~') {
        Some("") => home(),
        Some(rest) if rest.starts_with('/') => home().map(|home| home.join(&rest[1..])),
        _ => Some(PathBuf::from(text)),
    }
    .ok_or_else(|| ToolError::invalid("There's no home folder for ~."))?;
    if path.is_absolute() {
        Ok(path)
    } else {
        Err(ToolError::invalid(format!(
            "{text} isn't absolute: start it with / or ~."
        )))
    }
}

/// A tool's arguments as JSON Schema: inlined, without the titles and
/// number formats schemars adds, which only cost a model tokens.
pub fn input_schema<T: JsonSchema>() -> Value {
    let mut settings = SchemaSettings::draft2020_12();
    settings.inline_subschemas = true;
    settings.meta_schema = None;
    let mut schema = settings
        .into_generator()
        .into_root_schema_for::<T>()
        .to_value();
    tidy(&mut schema);
    if let Some(root) = schema.as_object_mut() {
        root.remove("description");
        root.entry("properties").or_insert_with(|| json!({}));
    }
    schema
}

/// A tool's result as JSON Schema. Open, so new fields can come, and with
/// no required field at the top, since a failed call's result holds only
/// `error`.
pub fn output_schema<T: JsonSchema>() -> Value {
    let mut settings = SchemaSettings::draft2020_12().for_serialize();
    settings.inline_subschemas = true;
    settings.meta_schema = None;
    let mut generator = settings.into_generator();
    let mut schema = generator.root_schema_for::<T>().to_value();
    let mut error = generator.root_schema_for::<ToolError>().to_value();
    tidy(&mut schema);
    tidy(&mut error);
    if let Some(root) = schema.as_object_mut() {
        root.remove("description");
        root.remove("required");
        if let Some(properties) = root
            .entry("properties")
            .or_insert_with(|| json!({}))
            .as_object_mut()
        {
            properties.insert("error".into(), error);
        }
    }
    schema
}

/// Drops `title`, `format` and `$schema` from every schema in `value`,
/// leaving property names alone.
fn tidy(value: &mut Value) {
    // An optional field is left out, never null: `[T, "null"]` is T, and
    // `anyOf: [T, null]` is T.
    if let Some(one) = value
        .get("anyOf")
        .and_then(Value::as_array)
        .filter(|options| options.len() == 2)
        .and_then(|options| options.iter().find(|option| option["type"] != "null"))
        .filter(|_| value["anyOf"].to_string().contains(r#"{"type":"null"}"#))
        .cloned()
    {
        let mut one = one;
        if let (Some(one), Some(outer)) = (one.as_object_mut(), value.as_object()) {
            for (key, field) in outer.iter().filter(|(key, _)| *key != "anyOf") {
                one.entry(key.clone()).or_insert_with(|| field.clone());
            }
        }
        *value = one;
    }
    let Some(schema) = value.as_object_mut() else {
        return;
    };
    if let Some(Value::String(description)) = schema.get_mut("description") {
        *description = description.replace('\n', " ");
    }
    // An enum whose values have their own docs is a oneOf of strings: one
    // enum is the same to a model, and cheaper.
    let values: Option<Vec<Value>> =
        schema
            .get("oneOf")
            .and_then(Value::as_array)
            .and_then(|options| {
                options
                    .iter()
                    .map(|option| match (option.get("const"), option.get("enum")) {
                        (Some(one), None) => Some(vec![one.clone()]),
                        (None, Some(Value::Array(many))) => Some(many.clone()),
                        _ => None,
                    })
                    .collect::<Option<Vec<_>>>()
                    .map(|lists| lists.concat())
            });
    if let Some(values) = values.filter(|values| values.iter().all(Value::is_string)) {
        schema.remove("oneOf");
        schema.insert("type".into(), json!("string"));
        schema.insert("enum".into(), Value::Array(values));
    }
    if let Some(types) = schema.get_mut("type").and_then(Value::as_array_mut) {
        types.retain(|kind| kind != "null");
        if let [one] = types.as_slice() {
            let one = one.clone();
            schema.insert("type".into(), one);
        }
    }
    for key in ["title", "format", "$schema"] {
        schema.remove(key);
    }
    for (key, child) in schema.iter_mut() {
        match key.as_str() {
            "properties" => {
                if let Some(properties) = child.as_object_mut() {
                    properties.values_mut().for_each(tidy);
                }
            }
            "items" | "additionalProperties" | "not" => tidy(child),
            "oneOf" | "anyOf" | "allOf" | "prefixItems" => {
                if let Some(list) = child.as_array_mut() {
                    list.iter_mut().for_each(tidy);
                }
            }
            _ => {}
        }
    }
}
