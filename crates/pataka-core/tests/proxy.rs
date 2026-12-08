//! The agent proxy's HTTP layer, against a pretend model on the loopback
//! address. `agent_proxy::redact` tests what redaction does to a request;
//! these test what the proxy lets through at all:
//!
//! - Only `/s/<token>/…` of an open session is answered; anything else is
//!   refused before it reaches the model.
//! - Only the Messages API (POST) and plain GETs are forwarded.
//! - Requests leave redacted; replies, whole or streamed in small pieces,
//!   come back restored. `count_tokens` is redacted but never restored.
//! - While locked, or when the request holds a tapu term, nothing is sent.
//! - The `pataka/*` controls are never forwarded, and each session's vault
//!   restores only its own placeholders.

use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use futures_util::StreamExt;
use pataka_core::agent_proxy::{self, Host, Proxy, Session};
use pataka_core::error::{Error, Result};
use pataka_core::model::{Kaupapa, Term};
use pataka_core::redaction::Vault;
use pataka_core::student::Student;
use serde_json::{json, Value};

/// A made-up person the test's kaupapa lists, so it is always redacted.
const NAME: &str = "Hinewai Te Rangi-Pōtae";
const TAPU: &str = "karakia whakamutunga";
const PASSPHRASE: &str = "correct horse battery";

/// The start of a person placeholder, built at runtime so no tool restores it.
fn person() -> String {
    format!("[{}_", "PERSON")
}

fn local(port: u16) -> String {
    format!("http://{}:{port}", Ipv4Addr::LOCALHOST)
}

// ---------------------------------------------------------------- host

#[derive(Default)]
struct TestHost {
    locked: AtomicBool,
    saves: AtomicUsize,
    events: Mutex<Vec<Value>>,
    audit: PathBuf,
}

impl Host for TestHost {
    fn context(&self, _korero: &str) -> Result<(Kaupapa, Vec<Term>, Vec<String>)> {
        if self.locked.load(Ordering::SeqCst) {
            return Err(Error::Invalid("Pātaka is locked.".into()));
        }
        let mut k = Kaupapa::default();
        k.gazetteer.push(Term {
            term: NAME.into(),
            category: tumataiti_rules::Category::Person,
        });
        k.tapu_terms.push(TAPU.into());
        Ok((k, Vec::new(), Vec::new()))
    }
    fn model(&self) -> Result<Option<Arc<Student>>> {
        Ok(None)
    }
    fn save_vault(&self, _korero: &str, _vault: &Vault) -> Result<()> {
        self.saves.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    fn audit_path(&self) -> PathBuf {
        self.audit.clone()
    }
    fn notify(&self, _korero: &str, event: Value) {
        self.events.lock().unwrap().push(event);
    }
    fn status(&self) -> Value {
        json!({"locked": self.locked.load(Ordering::SeqCst)})
    }
    fn unlock(&self, passphrase: &str) -> Result<()> {
        if passphrase != PASSPHRASE {
            return Err(Error::Invalid("Wrong passphrase.".into()));
        }
        self.locked.store(false, Ordering::SeqCst);
        Ok(())
    }
    fn lock(&self) -> Result<()> {
        self.locked.store(true, Ordering::SeqCst);
        Ok(())
    }
}

// ---------------------------------------------------------------- pretend model

/// One request as the model received it.
#[derive(Clone, Debug)]
struct Seen {
    uri: String,
    headers: HeaderMap,
    body: String,
}

/// The first person placeholder in `text`, or "".
fn placeholder_in(text: &str) -> String {
    text.find(&person())
        .map(|i| text[i..].split(']').next().unwrap().to_string() + "]")
        .unwrap_or_default()
}

/// Server-sent events for a reply that says `Kia ora <placeholder>, ka kite.`,
/// with the placeholder split across two text deltas.
fn sse_reply(placeholder: &str) -> String {
    let (a, b) = placeholder.split_at(4);
    let mut events = vec![
        (
            "message_start",
            json!({"type": "message_start", "message": {"id": "m1", "type": "message", "role": "assistant", "content": []}}),
        ),
        (
            "content_block_start",
            json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}),
        ),
    ];
    for text in [format!("Kia ora {a}"), b.to_string(), ", ka kite.".to_string()] {
        events.push((
            "content_block_delta",
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": text}}),
        ));
    }
    events.push(("content_block_stop", json!({"type": "content_block_stop", "index": 0})));
    events.push(("message_stop", json!({"type": "message_stop"})));
    events
        .into_iter()
        .map(|(e, d)| format!("event: {e}\ndata: {d}\n\n"))
        .collect()
}

fn json_body(v: Value) -> axum::response::Response {
    axum::response::Response::builder()
        .header("content-type", "application/json")
        .body(Body::from(v.to_string()))
        .unwrap()
}

/// Records every request. `/v1/messages` echoes the placeholder it was sent,
/// as JSON or (for `"stream": true`) as SSE sent seven bytes at a time, so
/// events and placeholders are cut at arbitrary points.
async fn serve_model(seen: Arc<Mutex<Vec<Seen>>>) -> u16 {
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let app = axum::Router::new().fallback(move |method: Method, uri: Uri, headers: HeaderMap, body: Bytes| {
        let seen = seen.clone();
        async move {
            let body = String::from_utf8_lossy(&body).to_string();
            seen.lock().unwrap().push(Seen {
                uri: uri.to_string(),
                headers,
                body: body.clone(),
            });
            let placeholder = placeholder_in(&body);
            if method == Method::GET {
                return json_body(json!({"data": [{"id": "claude-test"}], "query": uri.query()}));
            }
            if uri.path() == "/v1/messages/count_tokens" {
                return json_body(json!({"input_tokens": 12, "echo": placeholder}));
            }
            let request: Value = serde_json::from_str(&body).unwrap_or_default();
            if request["stream"] == true {
                let bytes = sse_reply(&placeholder).into_bytes();
                let chunks: Vec<Bytes> = bytes.chunks(7).map(Bytes::copy_from_slice).collect();
                let stream = futures_util::stream::iter(chunks).then(|c| async move {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                    Ok::<_, std::io::Error>(c)
                });
                return axum::response::Response::builder()
                    .header("content-type", "text/event-stream")
                    .body(Body::from_stream(stream))
                    .unwrap();
            }
            json_body(json!({"type": "message", "role": "assistant",
                "content": [{"type": "text", "text": format!("Kia ora {placeholder}, ka kite.")}]}))
        }
    });
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    port
}

struct Rig {
    _dir: tempfile::TempDir,
    host: Arc<TestHost>,
    proxy: Proxy,
    seen: Arc<Mutex<Vec<Seen>>>,
    model_port: u16,
    client: reqwest::Client,
}

impl Rig {
    async fn new() -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let host = Arc::new(TestHost {
            audit: dir.path().join("audit.jsonl"),
            ..Default::default()
        });
        let proxy = agent_proxy::start(host.clone()).await.unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let model_port = serve_model(seen.clone()).await;
        Rig {
            _dir: dir,
            host,
            proxy,
            seen,
            model_port,
            client: reqwest::Client::new(),
        }
    }

    fn session(&self, korero: &str, mail: bool) -> String {
        self.proxy.open(Session {
            korero: korero.into(),
            upstream: local(self.model_port),
            vault: Arc::new(Mutex::new(Vault::default())),
            mail,
            calendar: false,
        })
    }

    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }

    fn audit(&self) -> String {
        std::fs::read_to_string(self.host.audit_path()).unwrap_or_default()
    }

    async fn post(&self, url: &str, body: Value) -> (StatusCode, Value) {
        let r = self.client.post(url).json(&body).send().await.unwrap();
        let status = r.status();
        (status, r.json().await.unwrap_or(Value::Null))
    }
}

fn message(text: &str, stream: bool) -> Value {
    json!({"model": "claude-test", "max_tokens": 64, "stream": stream,
           "messages": [{"role": "user", "content": text}]})
}

// ---------------------------------------------------------------- tests

#[tokio::test]
async fn only_open_sessions_are_answered() {
    let rig = Rig::new().await;
    let base = rig.session("k1", false);
    let root = local(rig.proxy.port);

    // Not a session path at all, and an unknown token.
    for url in [
        format!("{root}/v1/models"),
        format!("{root}/v1/messages"),
        format!("{root}/s/{}/v1/models", agent_proxy::new_token()),
        format!("{root}/s"),
    ] {
        let r = rig.client.get(&url).send().await.unwrap();
        assert_eq!(r.status(), 403, "{url}");
        let v: Value = r.json().await.unwrap();
        assert_eq!(v["type"], "error", "refusals look like API errors to the agent");
    }

    // An open session works; once closed, its address is refused.
    let r = rig.client.get(format!("{base}/v1/models")).send().await.unwrap();
    assert_eq!(r.status(), 200);
    rig.proxy.close(&base);
    let r = rig.client.get(format!("{base}/v1/models")).send().await.unwrap();
    assert_eq!(r.status(), 403);
    let (status, _) = rig.post(&format!("{base}/v1/messages"), message("hi", false)).await;
    assert_eq!(status, 403);

    assert_eq!(rig.seen().len(), 1, "only the open session's request reached the model");
}

#[test]
fn tokens_are_unguessable_and_distinct() {
    let a = agent_proxy::new_token();
    let b = agent_proxy::new_token();
    assert_eq!(a.len(), 48);
    assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
    assert_ne!(a, b);
}

#[tokio::test]
async fn only_model_requests_are_forwarded() {
    let rig = Rig::new().await;
    let base = rig.session("k1", false);

    for (method, path) in [
        (Method::POST, "v1/complete"),
        (Method::POST, "v1/files"),
        (Method::PUT, "v1/messages"),
        (Method::DELETE, "v1/messages"),
        (Method::PATCH, "v1/models"),
    ] {
        let r = rig
            .client
            .request(method.clone(), format!("{base}/{path}"))
            .body("{}")
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 404, "{method} {path}");
    }
    assert!(rig.seen().is_empty(), "{:?}", rig.seen());

    // A request that is not JSON is refused, not forwarded unchecked.
    let r = rig
        .client
        .post(format!("{base}/v1/messages"))
        .body("not json")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 400);
    assert!(rig.seen().is_empty());

    // GETs go through, with their query string.
    let r = rig
        .client
        .get(format!("{base}/v1/models?limit=5"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["query"], "limit=5");
    assert_eq!(rig.seen()[0].uri, "/v1/models?limit=5");
}

#[tokio::test]
async fn messages_leave_redacted_and_come_back_restored() {
    let rig = Rig::new().await;
    let base = rig.session("k1", false);

    let r = rig
        .client
        .post(format!("{base}/v1/messages"))
        .header("x-api-key", "test-key")
        .header("anthropic-version", "2023-06-01")
        .json(&message(&format!("Write to {NAME} about the hui."), false))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let reply: Value = r.json().await.unwrap();
    assert_eq!(reply["content"][0]["text"], format!("Kia ora {NAME}, ka kite."));

    let seen = rig.seen();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].uri, "/v1/messages");
    assert!(!seen[0].body.contains(NAME), "the model saw the name: {}", seen[0].body);
    assert!(seen[0].body.contains(&person()), "{}", seen[0].body);
    assert_eq!(seen[0].headers["x-api-key"], "test-key", "auth headers are passed on");
    assert_eq!(seen[0].headers["anthropic-version"], "2023-06-01");

    // The vault was kept, the app was told, and the request was audited
    // without the name.
    assert!(rig.host.saves.load(Ordering::SeqCst) >= 1);
    let events = rig.host.events.lock().unwrap().clone();
    assert!(events.iter().any(|e| e["redacted"].as_u64() >= Some(1)), "{events:?}");
    let audit = rig.audit();
    assert!(audit.contains("agent-request"), "{audit}");
    assert!(!audit.contains(NAME), "{audit}");

    // The same name gets the same placeholder in the next request.
    let first = placeholder_in(&seen[0].body);
    rig.post(
        &format!("{base}/v1/messages"),
        message(&format!("And {NAME} again"), false),
    )
    .await;
    assert_eq!(placeholder_in(&rig.seen()[1].body), first);
}

#[tokio::test]
async fn count_tokens_is_redacted_but_not_restored() {
    let rig = Rig::new().await;
    let base = rig.session("k1", false);
    let (status, v) = rig
        .post(
            &format!("{base}/v1/messages/count_tokens"),
            message(&format!("Count {NAME}"), false),
        )
        .await;
    assert_eq!(status, 200);
    assert!(!rig.seen()[0].body.contains(NAME));
    assert!(v["echo"].as_str().unwrap().starts_with(&person()), "{v}");
    assert!(!rig.audit().contains("agent-request"), "only real requests are audited");
}

#[tokio::test]
async fn streamed_replies_are_restored_across_chunks() {
    let rig = Rig::new().await;
    let base = rig.session("k1", false);
    let r = rig
        .client
        .post(format!("{base}/v1/messages"))
        .json(&message(&format!("Greet {NAME}"), true))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert!(r.headers()["content-type"].to_str().unwrap().contains("event-stream"));
    let body = r.text().await.unwrap();
    assert!(!body.contains(&person()), "a placeholder reached the agent: {body}");

    let mut text = String::new();
    let mut kinds = Vec::new();
    for event in body.split("\n\n").filter(|e| !e.trim().is_empty()) {
        let data = event
            .lines()
            .find_map(|l| l.strip_prefix("data: "))
            .unwrap_or_else(|| panic!("event without data: {event:?}"));
        let v: Value = serde_json::from_str(data).unwrap_or_else(|e| panic!("{e}: {data}"));
        kinds.push(v["type"].as_str().unwrap().to_string());
        if let Some(t) = v["delta"]["text"].as_str() {
            text.push_str(t);
        }
    }
    assert_eq!(text, format!("Kia ora {NAME}, ka kite."));
    assert_eq!(kinds.first().map(String::as_str), Some("message_start"));
    assert_eq!(kinds.last().map(String::as_str), Some("message_stop"));
}

#[tokio::test]
async fn nothing_is_sent_while_locked() {
    let rig = Rig::new().await;
    let base = rig.session("k1", true);
    rig.host.lock().unwrap();

    let (status, v) = rig.post(&format!("{base}/v1/messages"), message("hello", false)).await;
    assert_eq!(status, 400);
    assert_eq!(v["type"], "error");
    assert!(rig.seen().is_empty(), "a request went out while locked");
    let events = rig.host.events.lock().unwrap().clone();
    assert!(events.iter().any(|e| e["error"].is_string()), "{events:?}");

    // The MCP server and the controls that use the vault refuse too.
    // Claude Code may still connect: an HTTP refusal reads to it as "needs
    // OAuth sign-in", cached across sessions. Tool calls fail as tool errors.
    let (status, v) = rig
        .post(
            &format!("{base}/pataka/mcp"),
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
        )
        .await;
    assert_eq!(status, 200, "{v}");
    assert_eq!(v["result"]["serverInfo"]["name"], pataka_core::mail::SERVER_NAME);
    let (status, v) = rig
        .post(
            &format!("{base}/pataka/mcp"),
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
        )
        .await;
    assert_eq!(status, 200, "{v}");
    assert!(v["result"]["tools"].as_array().is_some_and(|t| !t.is_empty()), "{v}");
    let (status, v) = rig
        .post(
            &format!("{base}/pataka/mcp"),
            json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call",
                   "params": {"name": "search", "arguments": {"query": "in:inbox"}}}),
        )
        .await;
    assert_eq!(status, 200, "{v}");
    assert_eq!(v["result"]["isError"], true, "{v}");
    assert!(v["result"]["content"][0]["text"].as_str().unwrap().contains("pataka unlock"), "{v}");
    for (path, body) in [
        ("restore", json!({"value": "x"})),
        ("cited-authors", json!({"show": true})),
        ("pdf-text", json!({"data": ""})),
        ("redact", json!({"texts": ["x"]})),
    ] {
        let (status, _) = rig.post(&format!("{base}/pataka/{path}"), body).await;
        assert_eq!(status, 403, "{path}");
    }
    let (status, v) = rig
        .post(&format!("{base}/pataka/check-prompt"), json!({"prompt": "hi"}))
        .await;
    assert_eq!(status, 200);
    assert_eq!(v["block"], true, "a locked Pātaka blocks prompts: {v}");
}

#[tokio::test]
async fn lock_and_unlock_controls() {
    let rig = Rig::new().await;
    let base = rig.session("k1", false);

    let r = rig.client.get(format!("{base}/pataka/status")).send().await.unwrap();
    let status: Value = r.json().await.unwrap();
    assert_eq!(status["locked"], false);
    let (s, v) = rig.post(&format!("{base}/pataka/lock"), json!({})).await;
    assert_eq!(s, 200);
    assert_eq!(v["locked"], true);

    let (s, v) = rig
        .post(&format!("{base}/pataka/unlock"), json!({"passphrase": "wrong"}))
        .await;
    assert_eq!(s, 403);
    assert!(v["error"].is_string());
    assert!(rig.host.locked.load(Ordering::SeqCst));

    let (s, v) = rig
        .post(&format!("{base}/pataka/unlock"), json!({"passphrase": PASSPHRASE}))
        .await;
    assert_eq!(s, 200);
    assert_eq!(v["locked"], false);

    let (s, _) = rig.post(&format!("{base}/pataka/unknown"), json!({})).await;
    assert_eq!(s, 404);
    let r = rig.client.get(format!("{base}/pataka/lock")).send().await.unwrap();
    assert_eq!(r.status(), 404, "lock is POST only");
    assert!(rig.seen().is_empty(), "controls are never forwarded");
}

#[tokio::test]
async fn tapu_requests_are_stopped() {
    let rig = Rig::new().await;
    let base = rig.session("k1", false);
    let (status, v) = rig
        .post(
            &format!("{base}/v1/messages"),
            message(&format!("This is the {TAPU} text"), false),
        )
        .await;
    assert_eq!(status, 400);
    assert!(v["error"]["message"].as_str().unwrap().contains("tapu"), "{v}");
    assert!(rig.seen().is_empty(), "a tapu request reached the model");
    let audit = rig.audit();
    assert!(audit.contains("agent-blocked"), "{audit}");
    assert!(!audit.contains(TAPU), "{audit}");

    // The prompt hook says so before it is ever sent.
    let (_, v) = rig
        .post(
            &format!("{base}/pataka/check-prompt"),
            json!({"prompt": format!("Translate the {TAPU}")}),
        )
        .await;
    assert_eq!(v["block"], true);
    assert!(v["reasons"][0].as_str().unwrap().contains("tapu"), "{v}");
    let (_, v) = rig
        .post(
            &format!("{base}/pataka/check-prompt"),
            json!({"prompt": format!("Email {NAME} about Friday")}),
        )
        .await;
    assert_eq!(v["block"], false, "names are redacted, not blocked: {v}");
}

#[tokio::test]
async fn redact_and_restore_controls_use_their_own_session() {
    let rig = Rig::new().await;
    let a = rig.session("a", false);
    let b = rig.session("b", false);

    let (s, v) = rig
        .post(
            &format!("{a}/pataka/redact"),
            json!({"texts": [format!("Call {NAME}"), "nothing here"]}),
        )
        .await;
    assert_eq!(s, 200);
    let redacted = v["texts"][0].as_str().unwrap();
    assert!(!redacted.contains(NAME) && redacted.contains(&person()), "{v}");
    assert_eq!(v["texts"][1], "nothing here");
    assert_eq!(v["tapu"], false);
    let placeholder = placeholder_in(redacted);

    // Session a restores its placeholder, nested anywhere in the value.
    let value = json!({"command": format!("echo '{placeholder}'"), "list": [placeholder]});
    let (_, v) = rig.post(&format!("{a}/pataka/restore"), json!({"value": value})).await;
    assert_eq!(v["value"]["command"], format!("echo '{NAME}'"));
    assert_eq!(v["value"]["list"][0], NAME);

    // Session b never issued it, so it stays a placeholder.
    let (_, v) = rig.post(&format!("{b}/pataka/restore"), json!({"value": value})).await;
    assert_eq!(v["value"]["command"], format!("echo '{placeholder}'"));

    // Tapu text is flagged and does not come back.
    let (_, v) = rig
        .post(&format!("{a}/pataka/redact"), json!({"texts": [format!("the {TAPU}")]}))
        .await;
    assert_eq!(v["tapu"], true);
    assert!(!v["texts"][0].as_str().unwrap_or_default().contains(TAPU), "{v}");
    assert!(rig.seen().is_empty());
}

#[tokio::test]
async fn mcp_endpoint_refuses_what_it_should() {
    let rig = Rig::new().await;
    let with_mail = rig.session("k1", true);
    let without = rig.session("k2", false);
    let list = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"});

    // Not registered for this session; the calendar was not registered at all.
    let (s, _) = rig.post(&format!("{without}/pataka/mcp"), list.clone()).await;
    assert_eq!(s, 404);
    let (s, _) = rig.post(&format!("{with_mail}/pataka/calendar"), list.clone()).await;
    assert_eq!(s, 404);

    // Never from a browser, POST only, and JSON only.
    let r = rig
        .client
        .post(format!("{with_mail}/pataka/mcp"))
        .header("origin", format!("{}://example.org", "https"))
        .json(&list)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 403);
    let r = rig.client.get(format!("{with_mail}/pataka/mcp")).send().await.unwrap();
    assert_eq!(r.status(), 405);
    assert_eq!(r.headers()["allow"], "POST");
    let r = rig
        .client
        .post(format!("{with_mail}/pataka/mcp"))
        .body("{not json")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 400);
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["error"]["code"], -32700);

    // A host without a mail store (the default) refuses rather than failing open.
    let (s, v) = rig.post(&format!("{with_mail}/pataka/mcp"), list).await;
    assert_eq!(s, 200, "{v}");
    let call = json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
                      "params": {"name": "search", "arguments": {"query": "x"}}});
    let (s, v) = rig.post(&format!("{with_mail}/pataka/mcp"), call).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["result"]["isError"], true, "{v}");
    assert!(v["result"]["content"][0]["text"].as_str().unwrap().contains("not available"), "{v}");
    assert!(rig.seen().is_empty());
}
