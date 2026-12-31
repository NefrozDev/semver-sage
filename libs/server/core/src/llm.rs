use std::time::Duration;

use futures::{StreamExt, TryStreamExt, stream::BoxStream};
use serde::{Deserialize, Serialize};
use tokio::io::AsyncBufReadExt;

use crate::{
    config::{LlmConfig, LlmKind},
    js::{trim, truncate_utf16},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChatMessage {
    pub role: Role,
    pub content: String,
}

pub type TokenStream = BoxStream<'static, anyhow::Result<String>>;

/// Streams a chat completion as text deltas. Dropping the stream cancels the request.
pub trait LlmProvider: Send + Sync {
    fn name(&self) -> String;
    fn stream(&self, messages: Vec<ChatMessage>) -> TokenStream;
}

/// Ollama (`/api/chat`, newline-delimited JSON) or any OpenAI-compatible `/chat/completions`
/// endpoint (Groq, OpenRouter, LM Studio, bring your own key...).
pub struct HttpLlm {
    config: LlmConfig,
    client: reqwest::Client,
}

impl HttpLlm {
    pub fn new(config: LlmConfig) -> anyhow::Result<Self> {
        // No overall timeout: a cold model on a small CPU takes minutes to its first token.
        let client = reqwest::Client::builder().connect_timeout(Duration::from_secs(10)).build()?;
        Ok(Self { config, client })
    }

    fn request(&self, messages: &[ChatMessage]) -> (String, reqwest::RequestBuilder) {
        let base = self.config.base_url.strip_suffix('/').unwrap_or(&self.config.base_url);
        let model = &self.config.model;
        match self.config.kind {
            LlmKind::Ollama => {
                let url = format!("{base}/api/chat");
                let body = serde_json::json!({
                    "model": model, "messages": messages, "stream": true, "options": { "temperature": 0.2 }
                });
                (url.clone(), self.client.post(url).json(&body))
            }
            LlmKind::OpenAi => {
                let url = format!("{base}/chat/completions");
                let body = serde_json::json!({
                    "model": model, "messages": messages, "stream": true, "temperature": 0.2
                });
                let mut request = self.client.post(&url).json(&body);
                if !self.config.api_key.is_empty() {
                    request = request.bearer_auth(&self.config.api_key);
                }
                (url, request)
            }
        }
    }
}

enum Line {
    Text(String),
    Nothing,
    End,
}

fn parse_ollama(line: &str) -> anyhow::Result<Line> {
    #[derive(Deserialize)]
    struct Message {
        content: Option<String>,
    }
    #[derive(Deserialize)]
    struct Event {
        message: Option<Message>,
        error: Option<String>,
    }
    let event: Event = serde_json::from_str(line)?;
    if let Some(error) = event.error.filter(|e| !e.is_empty()) {
        anyhow::bail!(error);
    }
    Ok(text(event.message.and_then(|m| m.content)))
}

fn parse_openai(line: &str) -> anyhow::Result<Line> {
    #[derive(Deserialize)]
    struct Delta {
        content: Option<String>,
    }
    #[derive(Deserialize)]
    struct Choice {
        delta: Option<Delta>,
    }
    #[derive(Deserialize)]
    struct Event {
        #[serde(default)]
        choices: Vec<Choice>,
    }
    let Some(data) = line.strip_prefix("data:").map(trim) else { return Ok(Line::Nothing) };
    if data == "[DONE]" {
        return Ok(Line::End);
    }
    let event: Event = serde_json::from_str(data)?;
    Ok(text(event.choices.into_iter().next().and_then(|c| c.delta).and_then(|d| d.content)))
}

fn text(content: Option<String>) -> Line {
    content.filter(|c| !c.is_empty()).map_or(Line::Nothing, Line::Text)
}

/// The innermost cause ("Connection refused (os error 111)"): the outer ones only repeat the URL.
fn root_cause(error: &reqwest::Error) -> String {
    let mut cause: &dyn std::error::Error = error;
    while let Some(source) = cause.source() {
        cause = source;
    }
    cause.to_string()
}

impl LlmProvider for HttpLlm {
    fn name(&self) -> String {
        let provider = match self.config.kind {
            LlmKind::Ollama => "ollama",
            LlmKind::OpenAi => "openai-compatible",
        };
        format!("{provider}/{}", self.config.model)
    }

    fn stream(&self, messages: Vec<ChatMessage>) -> TokenStream {
        let (url, request) = self.request(&messages);
        let parse = match self.config.kind {
            LlmKind::Ollama => parse_ollama,
            LlmKind::OpenAi => parse_openai,
        };
        let connect = async move {
            let response = request
                .send()
                .await
                .map_err(|err| anyhow::anyhow!("Can't reach the LLM at {url} ({})", root_cause(&err)))?;
            let status = response.status();
            if !status.is_success() {
                let body = response.text().await.unwrap_or_default();
                anyhow::bail!("LLM request failed: {} {}", status.as_u16(), truncate_utf16(&body, 300));
            }
            let body = response.bytes_stream().map_err(std::io::Error::other);
            Ok(tokio_util::io::StreamReader::new(body).lines())
        };
        futures::stream::once(connect)
            .map_ok(move |lines| {
                futures::stream::try_unfold(lines, move |mut lines| async move {
                    while let Some(line) = lines.next_line().await? {
                        match trim(&line) {
                            "" => {}
                            line => match parse(line)? {
                                Line::Text(text) => return Ok(Some((text, lines))),
                                Line::Nothing => {}
                                Line::End => break,
                            },
                        }
                    }
                    Ok(None)
                })
            })
            .try_flatten()
            .boxed()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use axum::{Router, body::Body, extract::Request, http::StatusCode};

    use super::*;

    type Seen = Arc<Mutex<Vec<(String, Option<String>, serde_json::Value)>>>;

    /// An LLM server that records requests and answers with the given chunks, cut mid-line.
    async fn server(status: u16, chunks: &'static [&'static str]) -> (String, Seen) {
        let seen = Seen::default();
        let record = seen.clone();
        let app = Router::new().fallback(move |request: Request| async move {
            let path = request.uri().path().to_owned();
            let auth = request.headers().get("authorization").map(|v| v.to_str().unwrap().to_owned());
            let body = axum::body::to_bytes(request.into_body(), usize::MAX).await.unwrap();
            record.lock().unwrap().push((path, auth, serde_json::from_slice(&body).unwrap()));
            let stream = futures::stream::iter(chunks).then(|chunk| async move {
                tokio::time::sleep(Duration::from_millis(5)).await;
                Ok::<_, std::io::Error>(*chunk)
            });
            (StatusCode::from_u16(status).unwrap(), Body::from_stream(stream))
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (url, seen)
    }

    fn llm(kind: LlmKind, base_url: &str, api_key: &str) -> HttpLlm {
        let config = LlmConfig { kind, base_url: base_url.into(), model: "m:3b".into(), api_key: api_key.into() };
        HttpLlm::new(config).unwrap()
    }

    async fn ask(llm: &HttpLlm) -> anyhow::Result<Vec<String>> {
        llm.stream(vec![ChatMessage { role: Role::User, content: "q".into() }]).try_collect().await
    }

    #[tokio::test]
    async fn ollama_json_lines_are_reassembled_across_chunks() {
        let (url, seen) = server(
            200,
            &["{\"message\":{\"content\":\"Use \"}}\n{\"mess", "age\":{\"content\":\"é\"}}\n{\"done\":true}"],
        )
        .await;
        let llm = llm(LlmKind::Ollama, &format!("{url}/"), "");
        assert_eq!(ask(&llm).await.unwrap(), ["Use ", "é"]);
        assert_eq!(llm.name(), "ollama/m:3b");
        let (path, _, body) = seen.lock().unwrap()[0].clone();
        assert_eq!(path, "/api/chat");
        assert_eq!(
            body,
            serde_json::json!({"model": "m:3b", "messages": [{"role": "user", "content": "q"}], "stream": true,
                "options": {"temperature": 0.2}})
        );
    }

    #[tokio::test]
    async fn errors_are_reported_from_the_stream_the_status_and_the_connection() {
        let (url, _) = server(200, &["{\"error\":\"model not found\"}\n"]).await;
        let error = ask(&llm(LlmKind::Ollama, &url, "")).await.unwrap_err();
        assert_eq!(error.to_string(), "model not found");

        let (url, _) = server(404, &["no such model"]).await;
        let error = ask(&llm(LlmKind::Ollama, &url, "")).await.unwrap_err();
        assert_eq!(error.to_string(), "LLM request failed: 404 no such model");

        let error = ask(&llm(LlmKind::Ollama, "http://127.0.0.1:1", "")).await.unwrap_err().to_string();
        assert!(error.starts_with("Can't reach the LLM at http://127.0.0.1:1/api/chat (Connection refused"), "{error}");
    }

    #[tokio::test]
    async fn openai_deltas_are_reassembled_and_stop_at_done() {
        let (url, seen) = server(
            200,
            &[
                "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\"}}]}\n\ndata: {\"choices\":[{\"delta\":{\"content\":\"Hel",
                "lo\"}}]}\n\n: keep-alive\n\ndata: {\"choices\":[{\"delta\":{\"content\":\" world\"}}]}\n\ndata: [DONE]\n\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"ignored\"}}]}\n\n",
            ],
        )
        .await;
        let base = format!("{url}/v1");
        assert_eq!(ask(&llm(LlmKind::OpenAi, &base, "secret")).await.unwrap(), ["Hello", " world"]);
        ask(&llm(LlmKind::OpenAi, &base, "")).await.unwrap();
        let seen = seen.lock().unwrap();
        assert_eq!((seen[0].0.as_str(), seen[0].1.as_deref()), ("/v1/chat/completions", Some("Bearer secret")));
        assert_eq!(seen[1].1, None, "no Authorization header without a key");
    }
}
