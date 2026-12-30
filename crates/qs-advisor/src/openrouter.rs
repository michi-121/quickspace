//! A small blocking client for the parts of the OpenRouter API the advisor
//! uses: check a key, list models, ask one structured question.
//!
//! The key is only ever sent over HTTPS (plain HTTP only to a loopback
//! address, for tests), redirects are never followed, and no error text
//! contains it.

use std::fmt;
use std::time::Duration;

use serde::Serialize;
use serde_json::Value;

pub const BASE_URL: &str = "https://openrouter.ai/api/v1";

/// A slow reasoning model can think for minutes.
const TIMEOUT: Duration = Duration::from_secs(300);

#[derive(Debug)]
pub enum Error {
    /// 401: the key is wrong, revoked or disabled.
    Unauthorized,
    /// 402: no credits.
    OutOfCredits,
    /// 403: a guardrail or moderation block.
    Forbidden(String),
    /// 404 or 503: nothing can serve this model under the request's
    /// routing rules (data policy, required parameters).
    NoProvider(String),
    /// 408 or 429.
    Busy(String),
    /// Another 4xx: the request itself was refused.
    Rejected(String),
    /// 5xx, or an upstream failure reported inside a 200.
    Upstream { status: u16, message: String },
    /// The connection failed or timed out.
    Network(String),
    /// The reply wasn't what the API documents, or the model's answer wasn't
    /// usable.
    Malformed(String),
    /// The model refused, or stopped before finishing.
    Incomplete(String),
    /// The digest had nothing worth advising on; nothing was sent.
    NothingToAdvise,
}

impl Error {
    pub fn is_unauthorized(&self) -> bool {
        matches!(self, Error::Unauthorized)
    }

    /// A failure to talk to OpenRouter at all, as opposed to an answer from it.
    pub fn is_network(&self) -> bool {
        matches!(self, Error::Network(_))
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Unauthorized => f.write_str("OpenRouter rejected the API key: it may be mistyped, revoked or disabled."),
            Error::OutOfCredits => f.write_str(
                "This OpenRouter account is out of credits. Add credits at openrouter.ai/credits and try again.",
            ),
            Error::Forbidden(m) => write!(f, "OpenRouter refused the request: {m}"),
            Error::NoProvider(m) => write!(
                f,
                "No provider that keeps prompts private can serve this model ({m}). Pick another model in \
                 Settings."
            ),
            Error::Busy(m) => write!(f, "OpenRouter is busy or rate limiting. Wait a moment and try again. ({m})"),
            Error::Rejected(m) => write!(f, "OpenRouter rejected the request: {m}"),
            Error::Upstream { status, message } => {
                write!(f, "OpenRouter or the model's provider failed (HTTP {status}): {message}")
            }
            Error::Network(m) => write!(f, "Couldn't reach OpenRouter: {m}"),
            Error::Malformed(m) => write!(f, "Unexpected answer: {m}"),
            Error::Incomplete(m) => f.write_str(m),
            Error::NothingToAdvise => f.write_str(
                "Nothing in this scan is large enough to advise on. Scan a bigger folder or a whole drive.",
            ),
        }
    }
}

impl std::error::Error for Error {}

/// What OpenRouter knows about a key. Every field is optional: the API has
/// added and renamed some over time.
#[derive(Debug, Default, Serialize, PartialEq)]
pub struct KeyInfo {
    /// A shortened form of the key, as OpenRouter shows it.
    pub label: Option<String>,
    /// Credits spent, in US dollars.
    pub usage: Option<f64>,
    /// The key's spending limit, if it has one.
    pub limit: Option<f64>,
    pub limit_remaining: Option<f64>,
    pub is_free_tier: Option<bool>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ModelInfo {
    pub id: String,
    pub name: String,
    pub context: u64,
    /// The most it can write in one answer, thinking included; 0 if unknown.
    pub max_output: u64,
    /// How hard it can be told to think ("low", "high" …); empty if it can't be told.
    pub efforts: Vec<String>,
    /// US dollars per million tokens.
    pub prompt_per_m: f64,
    pub completion_per_m: f64,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Usage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    /// What the run cost, in US dollars, as OpenRouter charged it.
    pub cost: Option<f64>,
}

impl Usage {
    /// What two attempts took together.
    pub fn sum(a: Option<Usage>, b: Option<Usage>) -> Option<Usage> {
        let (Some(a), Some(b)) = (a.clone(), b.clone()) else {
            return a.or(b);
        };
        Some(Usage {
            prompt_tokens: a.prompt_tokens + b.prompt_tokens,
            completion_tokens: a.completion_tokens + b.completion_tokens,
            cost: match (a.cost, b.cost) {
                (Some(a), Some(b)) => Some(a + b),
                // Half a sum would read as the whole price.
                _ => None,
            },
        })
    }
}

#[derive(Debug)]
pub struct Reply {
    pub content: String,
    /// The model hit its output limit, so `content` stops in the middle, or
    /// is empty when it was still thinking.
    pub cut: bool,
    /// The model that answered, which can differ from the one asked for.
    pub model: Option<String>,
    pub usage: Option<Usage>,
}

pub struct Client {
    agent: ureq::Agent,
    base: String,
    key: String,
}

impl Client {
    pub fn new(key: &str) -> Client {
        Client::with_base(BASE_URL, key).expect("the default base URL is HTTPS")
    }

    /// A client for another endpoint. Refuses anything but HTTPS, except a
    /// loopback address, so a key can't be sent in the clear by mistake.
    pub fn with_base(base: &str, key: &str) -> Result<Client, Error> {
        let loopback = ["http://127.0.0.1", "http://localhost", "http://[::1]"]
            .iter()
            .any(|p| base.starts_with(p));
        if !base.starts_with("https://") && !loopback {
            return Err(Error::Malformed("the API address must be https".into()));
        }
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(TIMEOUT))
            // Errors are read from the body, which carries the reason.
            .http_status_as_error(false)
            // A redirect would carry the key to wherever it points.
            .max_redirects(0)
            .user_agent("QuickSpace")
            .build()
            .into();
        Ok(Client {
            agent,
            base: base.trim_end_matches('/').to_string(),
            key: key.to_string(),
        })
    }

    /// Checks the key. A key that fails here fails everywhere.
    pub fn key_info(&self) -> Result<KeyInfo, Error> {
        let body = self.get("/key", true)?;
        parse_key_info(&body)
    }

    /// Models that can return a JSON-schema answer. Needs no key.
    pub fn models(&self) -> Result<Vec<ModelInfo>, Error> {
        let body = self.get("/models", false)?;
        parse_models(&body)
    }

    /// Sends a chat completion request (see [`crate::prompt::request`]).
    pub fn chat(&self, request: &Value) -> Result<Reply, Error> {
        let text = serde_json::to_string(request).expect("a JSON value serializes");
        let body = self.post("/chat/completions", text)?;
        parse_reply(&body)
    }

    fn get(&self, path: &str, auth: bool) -> Result<String, Error> {
        let mut req = self.agent.get(format!("{}{path}", self.base));
        if auth {
            req = req.header("Authorization", format!("Bearer {}", self.key));
        }
        read(req.call())
    }

    fn post(&self, path: &str, body: String) -> Result<String, Error> {
        read(
            self.agent
                .post(format!("{}{path}", self.base))
                .header("Authorization", format!("Bearer {}", self.key))
                .header("Content-Type", "application/json")
                .header("X-Title", "QuickSpace")
                .send(body),
        )
    }
}

fn read(result: Result<ureq::http::Response<ureq::Body>, ureq::Error>) -> Result<String, Error> {
    let mut response = result.map_err(|e| Error::Network(sanitize(&e.to_string())))?;
    let status = response.status().as_u16();
    let body = response
        .body_mut()
        .read_to_string()
        .map_err(|e| Error::Network(sanitize(&e.to_string())))?;
    if (200..300).contains(&status) {
        Ok(body)
    } else {
        Err(api_error(status, &body))
    }
}

/// An error message with no control characters, however long the source.
fn sanitize(text: &str) -> String {
    let clean: String = text.chars().filter(|c| !c.is_control()).collect();
    let mut clean = clean.trim().to_string();
    if clean.chars().count() > 300 {
        clean = clean.chars().take(300).collect::<String>() + "…";
    }
    clean
}

/// Maps an HTTP status and the API's error body to an [`Error`].
fn api_error(status: u16, body: &str) -> Error {
    let message = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| v["error"]["message"].as_str().map(sanitize))
        .filter(|m| !m.is_empty())
        .unwrap_or_else(|| sanitize(body));
    match status {
        401 => Error::Unauthorized,
        402 => Error::OutOfCredits,
        403 => Error::Forbidden(message),
        404 | 503 => Error::NoProvider(message),
        408 | 429 => Error::Busy(message),
        400..=499 => Error::Rejected(message),
        _ => Error::Upstream { status, message },
    }
}

fn number(v: &Value) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
}

fn parse_key_info(body: &str) -> Result<KeyInfo, Error> {
    let v: Value = serde_json::from_str(body).map_err(|e| Error::Malformed(e.to_string()))?;
    let d = &v["data"];
    if !d.is_object() {
        return Err(Error::Malformed("no key data in the reply".into()));
    }
    Ok(KeyInfo {
        label: d["label"].as_str().map(sanitize),
        usage: number(&d["usage"]),
        limit: number(&d["limit"]),
        limit_remaining: number(&d["limit_remaining"]),
        is_free_tier: d["is_free_tier"].as_bool(),
    })
}

/// What a model lists it can be told: a list, or null for "any of them".
fn efforts(reasoning: &Value) -> Vec<String> {
    match reasoning.get("supported_efforts") {
        Some(Value::Array(list)) => list
            .iter()
            .filter_map(|e| e.as_str().map(str::to_string))
            .collect(),
        Some(Value::Null) => ["high", "medium", "low"].map(str::to_string).into(),
        _ => Vec::new(),
    }
}

fn parse_models(body: &str) -> Result<Vec<ModelInfo>, Error> {
    let v: Value = serde_json::from_str(body).map_err(|e| Error::Malformed(e.to_string()))?;
    let list = v["data"]
        .as_array()
        .ok_or_else(|| Error::Malformed("no model list in the reply".into()))?;
    let mut out: Vec<ModelInfo> = list
        .iter()
        .filter_map(|m| {
            let id = m["id"].as_str()?;
            // `:batch` variants are queued rather than answered, and only a
            // model with structured outputs can honour the schema.
            let text_out = m["architecture"]["output_modalities"]
                .as_array()
                .is_none_or(|a| a.iter().any(|x| x == "text"));
            let structured = m["supported_parameters"]
                .as_array()?
                .iter()
                .any(|p| p == "structured_outputs");
            if id.ends_with(":batch") || !text_out || !structured {
                return None;
            }
            Some(ModelInfo {
                id: id.to_string(),
                name: m["name"].as_str().unwrap_or(id).to_string(),
                context: m["context_length"].as_u64().unwrap_or(0),
                max_output: m["top_provider"]["max_completion_tokens"]
                    .as_u64()
                    .unwrap_or(0),
                efforts: efforts(&m["reasoning"]),
                prompt_per_m: number(&m["pricing"]["prompt"]).unwrap_or(0.0) * 1e6,
                completion_per_m: number(&m["pricing"]["completion"]).unwrap_or(0.0) * 1e6,
            })
        })
        .collect();
    out.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.id.cmp(&b.id))
    });
    Ok(out)
}

fn parse_reply(body: &str) -> Result<Reply, Error> {
    let v: Value = serde_json::from_str(body).map_err(|e| Error::Malformed(e.to_string()))?;

    // A provider failure can arrive inside a 200.
    let choice = &v["choices"][0];
    if !v["error"].is_null()
        && choice["message"]["content"]
            .as_str()
            .is_none_or(str::is_empty)
    {
        let status = v["error"]["code"].as_u64().unwrap_or(502) as u16;
        return Err(api_error(status, &v.to_string()));
    }

    if let Some(refusal) = choice["message"]["refusal"]
        .as_str()
        .filter(|r| !r.is_empty())
    {
        return Err(Error::Incomplete(format!(
            "The model declined to answer: {}",
            sanitize(refusal)
        )));
    }
    let content = choice["message"]["content"].as_str().unwrap_or("");
    let cut = choice["finish_reason"] == "length";
    if content.trim().is_empty() && !cut {
        return Err(Error::Incomplete(
            "The model returned an empty answer.".into(),
        ));
    }

    let u = &v["usage"];
    let usage = u.is_object().then(|| Usage {
        prompt_tokens: u["prompt_tokens"].as_u64().unwrap_or(0),
        completion_tokens: u["completion_tokens"].as_u64().unwrap_or(0),
        cost: number(&u["cost"]),
    });
    Ok(Reply {
        content: content.to_string(),
        cut,
        model: v["model"].as_str().map(str::to_string),
        usage,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_statuses_to_errors() {
        let body =
            r#"{"error":{"code":404,"message":"No endpoints found matching your data policy"}}"#;
        assert!(matches!(api_error(404, body), Error::NoProvider(m) if m.contains("data policy")));
        assert!(matches!(
            api_error(401, r#"{"error":{"message":"User not found."}}"#),
            Error::Unauthorized
        ));
        assert!(matches!(api_error(402, "{}"), Error::OutOfCredits));
        assert!(matches!(api_error(429, "{}"), Error::Busy(_)));
        assert!(matches!(api_error(400, "not json"), Error::Rejected(m) if m == "not json"));
        assert!(matches!(
            api_error(502, "{}"),
            Error::Upstream { status: 502, .. }
        ));
    }

    #[test]
    fn refuses_plain_http_to_a_remote_host() {
        assert!(Client::with_base("http://example.com/api", "k").is_err());
        assert!(Client::with_base("https://example.com/api", "k").is_ok());
        assert!(Client::with_base("http://127.0.0.1:9/api", "k").is_ok());
    }

    #[test]
    fn keeps_only_text_models_with_structured_outputs() {
        let body = r#"{"data":[
          {"id":"a/one","name":"One","context_length":1000,"pricing":{"prompt":"0.000001","completion":"0.000002"},
           "architecture":{"output_modalities":["text"]},"supported_parameters":["structured_outputs","tools"]},
          {"id":"a/json-only","name":"Json","supported_parameters":["response_format"]},
          {"id":"a/img","name":"Img","architecture":{"output_modalities":["image"]},"supported_parameters":["structured_outputs"]},
          {"id":"a/one:batch","name":"One (batch)","supported_parameters":["structured_outputs"]}
        ]}"#;
        let models = parse_models(body).unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "a/one");
        assert_eq!((models[0].max_output, models[0].efforts.len()), (0, 0));
        assert!((models[0].prompt_per_m - 1.0).abs() < 1e-9);
        assert!((models[0].completion_per_m - 2.0).abs() < 1e-9);
    }

    #[test]
    fn reads_how_much_a_model_can_write_and_think() {
        let body = r#"{"data":[{"id":"a/one","supported_parameters":["structured_outputs","reasoning"],
          "top_provider":{"max_completion_tokens":65536},
          "reasoning":{"mandatory":true,"supported_efforts":["high","low"],"default_effort":"high"}}]}"#;
        let models = parse_models(body).unwrap();
        assert_eq!(models[0].max_output, 65_536);
        assert_eq!(models[0].efforts, ["high", "low"]);
    }

    #[test]
    fn reads_a_reply_with_usage() {
        let body = r#"{"model":"a/one","choices":[{"message":{"content":"{}"},"finish_reason":"stop"}],
                       "usage":{"prompt_tokens":10,"completion_tokens":3,"cost":0.0004}}"#;
        let reply = parse_reply(body).unwrap();
        assert_eq!(reply.content, "{}");
        assert_eq!(reply.model.as_deref(), Some("a/one"));
        let usage = reply.usage.unwrap();
        assert_eq!((usage.prompt_tokens, usage.completion_tokens), (10, 3));
        assert_eq!(usage.cost, Some(0.0004));
    }

    #[test]
    fn surfaces_an_error_inside_a_200() {
        let body = r#"{"error":{"code":502,"message":"upstream failed"},"choices":[]}"#;
        assert!(matches!(
            parse_reply(body),
            Err(Error::Upstream { status: 502, .. })
        ));
    }

    #[test]
    fn reports_truncation_refusal_and_empty_answers() {
        let cut = r#"{"choices":[{"message":{"content":"{\"summ"},"finish_reason":"length"}]}"#;
        let cut = parse_reply(cut).unwrap();
        assert!(cut.cut && cut.content == "{\"summ");
        // Still thinking when it was cut off: no answer at all, but its cost counts.
        let thinking = r#"{"choices":[{"message":{"content":null},"finish_reason":"length"}],
                           "usage":{"prompt_tokens":5,"completion_tokens":9}}"#;
        let thinking = parse_reply(thinking).unwrap();
        assert!(thinking.cut && thinking.usage.unwrap().completion_tokens == 9);
        let refused =
            r#"{"choices":[{"message":{"content":null,"refusal":"no"},"finish_reason":"stop"}]}"#;
        assert!(
            matches!(parse_reply(refused), Err(Error::Incomplete(m)) if m.contains("declined"))
        );
        let empty = r#"{"choices":[{"message":{"content":""},"finish_reason":"stop"}]}"#;
        assert!(matches!(parse_reply(empty), Err(Error::Incomplete(_))));
    }

    #[test]
    fn key_info_accepts_numbers_as_strings_and_missing_fields() {
        let info =
            parse_key_info(r#"{"data":{"label":"sk-or-v1-abc...xyz","usage":"1.5","limit":null}}"#)
                .unwrap();
        assert_eq!(info.label.as_deref(), Some("sk-or-v1-abc...xyz"));
        assert_eq!(info.usage, Some(1.5));
        assert_eq!(info.limit, None);
        assert!(parse_key_info("{}").is_err());
    }
}
