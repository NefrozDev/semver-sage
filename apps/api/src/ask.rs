//! `POST /api/ask`: checks the question, then streams the answer as Server-Sent Events.

use std::{convert::Infallible, time::Duration};

use axum::{
    body::Body as ResponseBody,
    extract::State,
    http::header,
    response::{IntoResponse, Response},
};
use futures::{Stream, StreamExt};
use semver_sage_core::{
    Framework,
    js::{trim, truncate_utf16, utf16_len},
    types::{AskEvent, AskRequest},
    version::parse_version,
};
use serde_json::Value;
use tokio::time::{Instant, interval_at};

use crate::{
    App,
    answer::answer,
    http::{ApiError, Body},
};

const MAX_QUESTION_LENGTH: usize = 1000;
/// "2", "18.20.8", "v5.x": anything longer isn't a version.
const MAX_VERSION_LENGTH: usize = 32;

/// SSE comment interval. A cold CPU LLM can take minutes to its first token, and reverse proxies
/// drop silent streams (nginx: 60 s), which cut answers off in production.
pub const HEARTBEAT: Duration = Duration::from_secs(15);

fn shown(value: &Value) -> String {
    let text = value.as_str().map_or_else(|| value.to_string(), str::to_owned);
    truncate_utf16(&text, MAX_VERSION_LENGTH).to_owned()
}

fn version_field(body: &Body, name: &str) -> Result<Option<String>, ApiError> {
    match body.field(name) {
        Value::Null => Ok(None),
        Value::String(version) if utf16_len(version) <= MAX_VERSION_LENGTH && parse_version(version).is_some() => {
            Ok(Some(version.clone()))
        }
        other => Err(ApiError::bad_request(format!("invalid {name}: {}", shown(other)))),
    }
}

pub fn validate(body: &Body) -> Result<AskRequest, ApiError> {
    let question = body
        .field("question")
        .as_str()
        .filter(|question| utf16_len(question) <= MAX_QUESTION_LENGTH)
        .map(trim)
        .filter(|question| !question.is_empty())
        .ok_or_else(|| ApiError::bad_request("question must be a non-empty string of at most 1000 characters"))?;
    let framework = match body.field("framework") {
        Value::Null => None,
        value => Some(
            value
                .as_str()
                .and_then(|id| id.parse::<Framework>().ok())
                .ok_or_else(|| ApiError::bad_request(format!("unknown framework: {}", shown(value))))?,
        ),
    };
    let version = version_field(body, "version")?;
    let compare_version = version_field(body, "compareVersion")?;
    if compare_version.is_some() && framework.is_none() {
        return Err(ApiError::bad_request("compareVersion needs a framework"));
    }
    Ok(AskRequest { question: question.to_owned(), framework, version, compare_version })
}

/// The events as SSE frames, with a comment (ignored by clients) every `HEARTBEAT` until they end.
fn frames(events: impl Stream<Item = AskEvent>) -> impl Stream<Item = Result<String, Infallible>> {
    async_stream::stream! {
        let mut events = std::pin::pin!(events);
        let mut heartbeat = interval_at(Instant::now() + HEARTBEAT, HEARTBEAT);
        loop {
            tokio::select! {
                event = events.next() => match event {
                    Some(event) => match serde_json::to_string(&event) {
                        Ok(json) => yield Ok(format!("data: {json}\n\n")),
                        Err(error) => tracing::error!("Event not serialized: {error}"),
                    },
                    None => break,
                },
                _ = heartbeat.tick() => yield Ok(": ping\n\n".to_owned()),
            }
        }
    }
}

/// When the client leaves, the server drops this stream, and with it the call to the LLM.
pub async fn ask(State(app): State<App>, body: Body) -> Result<Response, ApiError> {
    let request = validate(&body)?;
    let headers = [
        (header::CONTENT_TYPE.as_str(), "text/event-stream"),
        (header::CACHE_CONTROL.as_str(), "no-cache, no-transform"),
        ("x-accel-buffering", "no"),
    ];
    let events = answer(app.retrieval, app.llm, request);
    Ok((headers, ResponseBody::from_stream(frames(events))).into_response())
}

#[cfg(test)]
mod tests {
    use futures::stream;
    use serde_json::json;

    use super::*;

    fn check(body: Value) -> Result<AskRequest, String> {
        validate(&Body::Fields(body)).map_err(|error| error.message)
    }

    #[test]
    fn accepts_a_question_trims_it_and_drops_empty_scope_fields() {
        assert_eq!(
            check(json!({ "question": "  filters?  ", "framework": null, "version": null })),
            Ok(AskRequest::question("filters?"))
        );
    }

    #[test]
    fn keeps_a_full_scope() {
        let request =
            check(json!({ "question": "q", "framework": "vue", "version": "2.6", "compareVersion": "3" })).unwrap();
        assert_eq!(request.framework, Some(Framework::Vue));
        assert_eq!(request.version.as_deref(), Some("2.6"));
        assert_eq!(request.compare_version.as_deref(), Some("3"));
    }

    #[test]
    fn counts_characters_not_bytes() {
        assert!(check(json!({ "question": "é".repeat(1000) })).is_ok());
    }

    #[test]
    fn rejects_invalid_bodies() {
        assert!(validate(&Body::Other).unwrap_err().message.starts_with("question must be"));
        let cases = [
            (json!([]), "question must be"),
            (json!({ "question": "   " }), "question must be"),
            (json!({ "question": "x".repeat(1001) }), "question must be"),
            (json!({ "question": 42 }), "question must be"),
            (json!({ "question": "q", "framework": "cobol" }), "unknown framework: cobol"),
            (json!({ "question": "q", "framework": 7 }), "unknown framework: 7"),
            (json!({ "question": "q", "framework": "vue", "version": "latest" }), "invalid version: latest"),
            (json!({ "question": "q", "framework": "vue", "version": 3 }), "invalid version: 3"),
            (
                json!({ "question": "q", "framework": "vue", "version": format!("{}2", " ".repeat(40)) }),
                "invalid version",
            ),
            (json!({ "question": "q", "framework": "vue", "compareVersion": "x" }), "invalid compareVersion: x"),
            (json!({ "question": "q", "compareVersion": "3" }), "compareVersion needs a framework"),
        ];
        for (body, message) in cases {
            let error = check(body.clone()).unwrap_err();
            assert!(error.starts_with(message), "{body}: {error}");
        }
    }

    fn token(text: &str) -> AskEvent {
        AskEvent::Token { text: text.into() }
    }

    #[tokio::test(start_paused = true)]
    async fn pings_every_15_s_while_the_llm_is_silent_and_stops_at_the_end() {
        // nginx drops a silent upstream after 60 s: 4 pings fit in that minute.
        let events = stream::iter([token("a")]).chain(stream::once(async {
            tokio::time::sleep(Duration::from_secs(61)).await;
            token("b")
        }));
        let written: Vec<String> = frames(events).map(Result::unwrap).collect().await;

        const PING: &str = ": ping\n\n";
        let (a, b) = ("data: {\"type\":\"token\",\"text\":\"a\"}\n\n", "data: {\"type\":\"token\",\"text\":\"b\"}\n\n");
        assert_eq!(written, [a, PING, PING, PING, PING, b]);
    }
}
