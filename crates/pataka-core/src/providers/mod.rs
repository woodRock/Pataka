//! Model providers. Every network request Pātaka makes is in this module,
//! and only after redaction and the sovereignty check have passed.

pub mod anthropic;
pub mod cli;
pub mod openai;
mod sse;

use std::time::Duration;

use crate::error::{Error, Result};
use crate::model::{Provider, ProviderKind, Trust};

/// Upper bound on one streamed reply, to stop a misbehaving server filling memory.
pub const MAX_REPLY_BYTES: usize = 4 * 1024 * 1024;

pub struct ChatMessage {
    pub role: &'static str,
    pub content: String,
}

pub enum StreamEvent {
    Text(String),
    /// The model that actually served the reply (may differ after a fallback).
    Model(String),
    Notice(String),
}

#[derive(Default)]
pub struct StopInfo {
    pub stop_reason: Option<String>,
}

/// One HTTP client for the app: rustls, TLS 1.2+, no redirects (a redirect
/// could carry the API key to another host), bounded connect and read times.
pub fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent(concat!("Pataka/", env!("CARGO_PKG_VERSION")))
        .redirect(reqwest::redirect::Policy::none())
        .min_tls_version(reqwest::tls::Version::TLS_1_2)
        .https_only(false) // plain http is allowed only for loopback, checked in sovereignty::validate_base_url
        .connect_timeout(Duration::from_secs(20))
        .read_timeout(Duration::from_secs(300))
        .build()
        .expect("HTTP client builds")
}

/// What the "Connect a model" dialog offers. Each becomes a provider when connected.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Template {
    pub id: &'static str,
    /// "device", "subscription", "api" or "custom": how the dialog groups and asks for it.
    pub group: &'static str,
    pub title: &'static str,
    pub blurb: &'static str,
    pub provider: Provider,
    /// Where to get an API key, if one is needed.
    pub key_url: Option<&'static str>,
}

pub fn templates() -> Vec<Template> {
    use ProviderKind::*;
    use Trust::*;
    let p =
        |name: &str, kind, url: &str, models: &[&str], jurisdiction: &str, trust, effort: Option<&str>, max_tokens| {
            Provider {
                id: String::new(),
                name: name.into(),
                kind,
                base_url: url.into(),
                models: models.iter().map(|m| m.to_string()).collect(),
                jurisdiction: jurisdiction.into(),
                trust,
                effort: effort.map(Into::into),
                max_tokens,
                command: None,
            }
        };
    let t = |id, group, title, blurb, provider, key_url| Template {
        id,
        group,
        title,
        blurb,
        provider,
        key_url,
    };
    vec![
        t(
            "ollama",
            "device",
            "Ollama",
            "Models running on this computer. Nothing leaves it.",
            p(
                "Ollama (on this device)",
                OpenaiCompatible,
                "http://localhost:11434/v1",
                &[],
                "This device",
                Device,
                None,
                8192,
            ),
            None,
        ),
        t(
            "lmstudio",
            "device",
            "LM Studio",
            "Models running on this computer. Nothing leaves it.",
            p(
                "LM Studio (on this device)",
                OpenaiCompatible,
                "http://localhost:1234/v1",
                &[],
                "This device",
                Device,
                None,
                8192,
            ),
            None,
        ),
        t(
            "claude-code",
            "subscription",
            "Claude subscription",
            "Your Claude Pro or Max plan, through the Claude Code app you are signed in to.",
            p(
                "Claude (subscription)",
                ClaudeCode,
                "https://api.anthropic.com",
                &["default", "opus", "sonnet", "haiku"],
                "United States",
                Offshore,
                None,
                64000,
            ),
            None,
        ),
        t(
            "codex",
            "subscription",
            "ChatGPT subscription",
            "Your ChatGPT plan, through the Codex app you are signed in to.",
            p(
                "ChatGPT (subscription)",
                Codex,
                "https://chatgpt.com",
                &["default"],
                "United States",
                Offshore,
                None,
                16000,
            ),
            None,
        ),
        t(
            "anthropic",
            "api",
            "Anthropic API",
            "Claude models, billed to an Anthropic API key.",
            p(
                "Anthropic",
                Anthropic,
                "https://api.anthropic.com",
                &["claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-5-5"],
                "United States",
                Offshore,
                Some("medium"),
                64000,
            ),
            Some("https://platform.claude.com/settings/keys"),
        ),
        t(
            "openai",
            "api",
            "OpenAI API",
            "GPT models, billed to an OpenAI API key.",
            p(
                "OpenAI",
                OpenaiCompatible,
                "https://api.openai.com/v1",
                &[],
                "United States",
                Offshore,
                None,
                16000,
            ),
            Some("https://platform.openai.com/api-keys"),
        ),
        t(
            "deepseek",
            "api",
            "DeepSeek",
            "DeepSeek models. Data is processed in China.",
            p(
                "DeepSeek",
                OpenaiCompatible,
                "https://api.deepseek.com/v1",
                &["deepseek-chat", "deepseek-reasoner"],
                "China",
                Offshore,
                None,
                8000,
            ),
            Some("https://platform.deepseek.com/api_keys"),
        ),
        t(
            "qwen",
            "api",
            "Qwen (Alibaba Cloud)",
            "Qwen models from Alibaba Cloud.",
            p(
                "Qwen (Alibaba Cloud)",
                OpenaiCompatible,
                "https://dashscope-intl.aliyuncs.com/compatible-mode/v1",
                &["qwen-plus", "qwen-max"],
                "Singapore / China",
                Offshore,
                None,
                8000,
            ),
            Some("https://modelstudio.console.alibabacloud.com/"),
        ),
        t(
            "mistral",
            "api",
            "Mistral",
            "Mistral models. Data is processed in the EU.",
            p(
                "Mistral",
                OpenaiCompatible,
                "https://api.mistral.ai/v1",
                &["mistral-large-latest"],
                "France (EU)",
                Offshore,
                None,
                16000,
            ),
            Some("https://console.mistral.ai/api-keys"),
        ),
        t(
            "openrouter",
            "api",
            "OpenRouter",
            "Many providers behind one key. Where data goes depends on the model.",
            p(
                "OpenRouter",
                OpenaiCompatible,
                "https://openrouter.ai/api/v1",
                &[],
                "Varies by model",
                Offshore,
                None,
                16000,
            ),
            Some("https://openrouter.ai/keys"),
        ),
        t(
            "custom",
            "custom",
            "Other server",
            "Any OpenAI-compatible server: a local one, or one you or your community run.",
            p("", OpenaiCompatible, "", &[], "", Offshore, None, 8192),
            None,
        ),
    ]
}

pub async fn stream_chat(
    client: &reqwest::Client,
    provider: &Provider,
    api_key: Option<&str>,
    model: &str,
    system: Option<&str>,
    messages: Vec<ChatMessage>,
    on_event: &mut (dyn FnMut(StreamEvent) + Send),
) -> Result<StopInfo> {
    match provider.kind {
        ProviderKind::Anthropic => {
            anthropic::stream(client, provider, api_key, model, system, messages, on_event).await
        }
        ProviderKind::OpenaiCompatible => {
            openai::stream(client, provider, api_key, model, system, messages, on_event).await
        }
        ProviderKind::ClaudeCode | ProviderKind::Codex => {
            cli::stream(
                provider.kind,
                provider.command.as_deref(),
                model,
                system,
                messages,
                on_event,
            )
            .await
        }
    }
}

pub async fn list_models(client: &reqwest::Client, provider: &Provider, api_key: Option<&str>) -> Result<Vec<String>> {
    if provider.kind.is_cli() {
        // The apps take model aliases; offer the template's list.
        return Ok(templates()
            .into_iter()
            .find(|t| t.provider.kind == provider.kind)
            .map(|t| t.provider.models)
            .unwrap_or_default());
    }
    let base = provider.base_url.trim_end_matches('/');
    let req = match provider.kind {
        ProviderKind::Anthropic => {
            anthropic::headers(client.get(format!("{base}/v1/models?limit=100")), api_key, false)
        }
        _ => openai::headers(client.get(format!("{base}/models")), api_key),
    };
    let resp = req.send().await?;
    let resp = check_status(resp).await?;
    let v: serde_json::Value = resp.json().await?;
    let mut ids: Vec<String> = v["data"]
        .as_array()
        .map(|a| a.iter().filter_map(|m| m["id"].as_str().map(String::from)).collect())
        .unwrap_or_default();
    ids.sort();
    ids.dedup();
    ids.truncate(500);
    Ok(ids)
}

/// Turn a non-2xx response into a short, safe error message.
pub async fn check_status(resp: reqwest::Response) -> Result<reqwest::Response> {
    let status = resp.status();
    if status.is_success() {
        return Ok(resp);
    }
    let body = resp.text().await.unwrap_or_default();
    let msg = serde_json::from_str::<serde_json::Value>(&body)
        .ok()
        .and_then(|v| {
            v["error"]["message"]
                .as_str()
                .or_else(|| v["error"].as_str())
                .or_else(|| v["message"].as_str())
                .map(String::from)
        })
        .unwrap_or_else(|| status.canonical_reason().unwrap_or("error").to_string());
    let msg: String = msg.chars().take(300).collect();
    Err(Error::Provider(format!("{} {}", status.as_u16(), msg)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sovereignty;
    use axum::http::{HeaderMap, StatusCode, Uri};
    use serde_json::{json, Value};
    use std::net::Ipv4Addr;
    use std::sync::{Arc, Mutex};

    type Seen = Arc<Mutex<Vec<(String, HeaderMap, Value)>>>;

    /// A server on the loopback address that records each request and answers
    /// every one with `status` and `body` (SSE when the body starts "event:"
    /// or "data:", JSON otherwise).
    async fn serve(status: u16, body: String) -> (String, Seen) {
        let seen: Seen = Arc::default();
        let log = seen.clone();
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let app = axum::Router::new().fallback(move |uri: Uri, headers: HeaderMap, req: axum::body::Bytes| {
            let log = log.clone();
            let body = body.clone();
            async move {
                let v = serde_json::from_slice(&req).unwrap_or(Value::Null);
                log.lock().unwrap().push((uri.to_string(), headers, v));
                let sse = body.starts_with("event:") || body.starts_with("data:");
                axum::response::Response::builder()
                    .status(status)
                    .header(
                        "content-type",
                        if sse { "text/event-stream" } else { "application/json" },
                    )
                    .body(axum::body::Body::from(body))
                    .unwrap()
            }
        });
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{}:{port}", Ipv4Addr::LOCALHOST), seen)
    }

    fn provider(id: &str, base_url: &str) -> Provider {
        let mut p = templates().into_iter().find(|t| t.id == id).unwrap().provider;
        p.base_url = base_url.into();
        p
    }

    fn user(text: &str) -> Vec<ChatMessage> {
        vec![ChatMessage {
            role: "user",
            content: text.into(),
        }]
    }

    /// Text, model and notices, in the order they arrived.
    #[derive(Default, Debug)]
    struct Got {
        text: String,
        model: Option<String>,
        notices: Vec<String>,
    }

    async fn chat(p: &Provider, key: Option<&str>, system: Option<&str>) -> (Result<StopInfo>, Got) {
        let mut got = Got::default();
        let mut on = |e: StreamEvent| match e {
            StreamEvent::Text(t) => got.text.push_str(&t),
            StreamEvent::Model(m) => got.model = Some(m),
            StreamEvent::Notice(n) => got.notices.push(n),
        };
        let r = stream_chat(&http_client(), p, key, "test-model", system, user("Kia ora"), &mut on).await;
        (r, got)
    }

    #[test]
    fn templates_are_consistent() {
        let all = templates();
        let mut ids: Vec<_> = all.iter().map(|t| t.id).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), all.len(), "template ids are unique");
        for t in all.iter().filter(|t| t.id != "custom") {
            let url = sovereignty::validate_base_url(&t.provider.base_url).unwrap_or_else(|e| panic!("{}: {e}", t.id));
            if t.group == "device" {
                assert_eq!(t.provider.trust, Trust::Device, "{}", t.id);
                assert!(sovereignty::is_loopback_host(&url), "{} must stay on this device", t.id);
            } else {
                assert_ne!(t.provider.trust, Trust::Device, "{} is not on this device", t.id);
                assert_eq!(url.scheme(), "https", "{} must use https", t.id);
            }
            assert_eq!(t.key_url.is_some(), t.group == "api", "{}", t.id);
            if let Some(k) = t.key_url {
                assert!(k.starts_with("https:"), "{}", t.id);
            }
            assert!(t.provider.max_tokens > 0, "{}", t.id);
        }
    }

    #[tokio::test]
    async fn check_status_gives_short_safe_errors() {
        let resp = |status: u16, body: String| {
            reqwest::Response::from(axum::http::Response::builder().status(status).body(body).unwrap())
        };
        let long = "x".repeat(1000);
        for body in [
            json!({"error": {"message": long}}).to_string(),
            json!({"error": long}).to_string(),
            json!({"message": long}).to_string(),
        ] {
            let Err(Error::Provider(m)) = check_status(resp(429, body.clone())).await else {
                panic!("{body}")
            };
            assert!(m.starts_with("429 xxx"), "{m}");
            assert_eq!(m.chars().count(), 4 + 300, "messages are cut to 300 characters");
        }
        let Err(Error::Provider(m)) = check_status(resp(502, "<html>oops</html>".into())).await else {
            panic!()
        };
        assert_eq!(m, "502 Bad Gateway", "a body that is not JSON is never shown");
        assert!(check_status(resp(200, String::new())).await.is_ok());
    }

    #[test]
    fn the_http_client_never_follows_redirects() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let (base, seen) = serve(302, String::new()).await;
            let r = http_client().get(format!("{base}/start")).send().await.unwrap();
            assert_eq!(r.status(), StatusCode::FOUND);
            assert_eq!(seen.lock().unwrap().len(), 1);
        });
    }

    #[tokio::test]
    async fn openai_stream() {
        // CRLF line endings, a multi-line data field split over two lines,
        // an event without data, and events after [DONE] that must be ignored.
        let sse = [
            r#"data: {"model":"served-model","choices":[{"delta":{"content":"Kia "}}]}"#,
            r#"data: {"choices":[{"delta":{"content":"ora"}}]}"#,
            "event: ping",
            r#"data: {"choices":[{"delta":{},"finish_reason":"stop"}]}"#,
            "data: [DONE]",
            r#"data: {"choices":[{"delta":{"content":" after done"}}]}"#,
        ]
        .map(|e| format!("{e}\r\n\r\n"))
        .concat();
        let (base, seen) = serve(200, sse).await;
        let p = provider("openai", &base);
        let (r, got) = chat(&p, Some("test-key"), Some("Be brief.")).await;
        assert_eq!(r.unwrap().stop_reason.as_deref(), Some("stop"));
        assert_eq!(got.text, "Kia ora");
        assert_eq!(got.model.as_deref(), Some("served-model"));

        let (uri, headers, body) = seen.lock().unwrap()[0].clone();
        assert_eq!(uri, "/chat/completions");
        assert_eq!(headers["authorization"], "Bearer test-key");
        assert_eq!(body["messages"][0], json!({"role": "system", "content": "Be brief."}));
        assert_eq!(body["messages"][1]["content"], "Kia ora");
        assert_eq!(body["stream"], true);
        assert_eq!(body["max_tokens"], p.max_tokens);

        // A local server needs no key, and a blank system prompt is not sent.
        let (base, seen) = serve(200, "data: [DONE]\n\n".into()).await;
        let device = templates().into_iter().find(|t| t.group == "device").unwrap().id;
        let (r, _) = chat(&provider(device, &base), None, Some("  ")).await;
        assert!(r.is_ok());
        let (_, headers, body) = seen.lock().unwrap()[0].clone();
        assert!(headers.get("authorization").is_none());
        assert_eq!(body["messages"].as_array().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn openai_stream_errors() {
        let (base, _) = serve(200, "data: {\"error\":{\"message\":\"quota used\"}}\n\n".into()).await;
        let (r, _) = chat(&provider("openai", &base), Some("k"), None).await;
        assert!(matches!(r, Err(Error::Provider(m)) if m == "quota used"));

        let (base, _) = serve(401, json!({"error": {"message": "bad key"}}).to_string()).await;
        let (r, _) = chat(&provider("openai", &base), Some("k"), None).await;
        assert!(matches!(r, Err(Error::Provider(m)) if m == "401 bad key"));
    }

    #[tokio::test]
    async fn anthropic_stream() {
        let events = [
            (
                "message_start",
                json!({"type": "message_start", "message": {"model": "served-model"}}),
            ),
            (
                "content_block_start",
                json!({"type": "content_block_start", "content_block": {"type": "fallback"}}),
            ),
            (
                "content_block_delta",
                json!({"type": "content_block_delta", "delta": {"type": "text_delta", "text": "Kia "}}),
            ),
            (
                "content_block_delta",
                json!({"type": "content_block_delta", "delta": {"type": "thinking_delta", "thinking": "hmm"}}),
            ),
            (
                "content_block_delta",
                json!({"type": "content_block_delta", "delta": {"type": "text_delta", "text": "ora"}}),
            ),
            (
                "message_delta",
                json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}}),
            ),
            ("message_stop", json!({"type": "message_stop"})),
            (
                "content_block_delta",
                json!({"type": "content_block_delta", "delta": {"type": "text_delta", "text": " after stop"}}),
            ),
        ];
        let sse: String = events
            .iter()
            .map(|(e, d)| format!("event: {e}\ndata: {d}\n\n"))
            .collect();
        let (base, seen) = serve(200, sse).await;
        let p = provider("anthropic", &base);
        let (r, got) = chat(&p, Some("test-key"), Some("Be brief.")).await;
        assert_eq!(r.unwrap().stop_reason.as_deref(), Some("end_turn"));
        assert_eq!(
            got.text, "Kia ora",
            "thinking is not shown, and nothing after message_stop"
        );
        assert_eq!(got.model.as_deref(), Some("served-model"));
        assert_eq!(got.notices.len(), 1, "{got:?}");

        let (uri, headers, body) = seen.lock().unwrap()[0].clone();
        assert_eq!(uri, "/v1/messages");
        assert_eq!(headers["x-api-key"], "test-key");
        assert!(headers.get("anthropic-version").is_some());
        assert!(headers.get("authorization").is_none());
        assert_eq!(body["system"], "Be brief.");
        assert_eq!(body["messages"][0], json!({"role": "user", "content": "Kia ora"}));
        assert_eq!(body["output_config"]["effort"], "medium");
        assert!(body.get("fallbacks").is_none(), "test-model does not take fallbacks");
    }

    #[tokio::test]
    async fn anthropic_needs_a_key_and_reports_errors() {
        let (base, seen) = serve(200, String::new()).await;
        let (r, _) = chat(&provider("anthropic", &base), None, None).await;
        assert!(matches!(r, Err(Error::Invalid(_))));
        assert!(seen.lock().unwrap().is_empty(), "nothing is sent without a key");

        let error = json!({"type": "error", "error": {"type": "overloaded_error", "message": "Overloaded"}});
        let (base, _) = serve(200, format!("event: error\ndata: {error}\n\n")).await;
        let (r, _) = chat(&provider("anthropic", &base), Some("k"), None).await;
        assert!(matches!(r, Err(Error::Provider(m)) if m == "Overloaded"));
    }

    #[tokio::test]
    async fn list_models_is_sorted_and_deduplicated() {
        let reply = json!({"data": [{"id": "b"}, {"id": "a"}, {"id": "b"}, {"name": "no id"}]}).to_string();
        let (base, seen) = serve(200, reply.clone()).await;
        let ids = list_models(&http_client(), &provider("openai", &base), Some("k"))
            .await
            .unwrap();
        assert_eq!(ids, ["a", "b"]);
        assert_eq!(seen.lock().unwrap()[0].0, "/models");

        let (base, seen) = serve(200, reply).await;
        list_models(&http_client(), &provider("anthropic", &base), Some("k"))
            .await
            .unwrap();
        assert_eq!(seen.lock().unwrap()[0].0, "/v1/models?limit=100");

        // The subscription apps take aliases; nothing is fetched.
        let ids = list_models(&http_client(), &provider("claude-code", "unused"), None)
            .await
            .unwrap();
        assert!(ids.contains(&"sonnet".to_string()), "{ids:?}");
    }
}
