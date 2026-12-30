//! What every route shares: error bodies, request bodies, redirects.

use axum::{
    Json,
    body::Bytes,
    extract::{FromRequest, Request, rejection::BytesRejection},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};

/// An error answered as `{"message", "error", "statusCode"}`, the shape clients already know.
#[derive(Debug)]
pub struct ApiError {
    pub status: StatusCode,
    pub message: String,
}

impl ApiError {
    pub fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self { status, message: message.into() }
    }

    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, message)
    }
}

/// An unexpected failure: logged, and never detailed to the client.
impl<E: Into<anyhow::Error>> From<E> for ApiError {
    fn from(error: E) -> Self {
        tracing::error!("{:#}", error.into());
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error")
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = self.status;
        let mut body = json!({ "message": self.message });
        if !matches!(status, StatusCode::INTERNAL_SERVER_ERROR | StatusCode::TOO_MANY_REQUESTS) {
            body["error"] = status.canonical_reason().into();
        }
        body["statusCode"] = status.as_u16().into();
        (status, Json(body)).into_response()
    }
}

fn is_media_type(headers: &HeaderMap, expected: &str) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.split(';').next().unwrap_or_default().trim().eq_ignore_ascii_case(expected))
}

/// Request bodies over this are refused (axum's own default is 2 MB).
pub const MAX_BODY_BYTES: usize = 100 * 1024;

/// A request's body, read according to its media type.
#[derive(Debug, PartialEq)]
pub enum Body {
    /// JSON, or a submitted form as a JSON object of strings.
    Fields(Value),
    /// A signed notice (application/secevent+jwt).
    Notice(String),
    /// Nothing, or a media type no route reads.
    Other,
}

impl Body {
    pub fn field(&self, name: &str) -> &Value {
        match self {
            Self::Fields(fields) => &fields[name],
            _ => &Value::Null,
        }
    }

    fn parse(headers: &HeaderMap, bytes: &Bytes) -> Result<Self, ApiError> {
        if bytes.is_empty() {
            return Ok(Self::Other);
        }
        if is_media_type(headers, "application/json") {
            return serde_json::from_slice(bytes)
                .map(Self::Fields)
                .map_err(|error| ApiError::bad_request(format!("The body is not valid JSON: {error}")));
        }
        if is_media_type(headers, "application/x-www-form-urlencoded") {
            let fields = form_urlencoded::parse(bytes).map(|(k, v)| (k.into_owned(), v.into_owned().into())).collect();
            return Ok(Self::Fields(Value::Object(fields)));
        }
        if is_media_type(headers, "application/secevent+jwt") {
            return Ok(Self::Notice(String::from_utf8_lossy(bytes).into_owned()));
        }
        Ok(Self::Other)
    }
}

impl<S: Send + Sync> FromRequest<S> for Body {
    type Rejection = ApiError;

    async fn from_request(request: Request, state: &S) -> Result<Self, ApiError> {
        let headers = request.headers().clone();
        let bytes = Bytes::from_request(request, state).await.map_err(|rejection| match rejection.status() {
            StatusCode::PAYLOAD_TOO_LARGE => {
                ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, "request entity too large")
            }
            _ => ApiError::bad_request(BytesRejection::body_text(&rejection)),
        })?;
        Self::parse(&headers, &bytes)
    }
}

/// `text` as a header value: anything but visible ASCII is percent-encoded. That includes tabs and
/// line breaks, which browsers drop from a URL ("/\t/evil.example" would become another site).
fn header_safe(text: &str) -> String {
    text.bytes().fold(String::with_capacity(text.len()), |mut safe, byte| {
        if byte.is_ascii_graphic() {
            safe.push(char::from(byte));
        } else {
            safe.push_str(&format!("%{byte:02X}"));
        }
        safe
    })
}

/// 303 See Other: the browser follows with a GET.
pub fn see_other(location: &str) -> Result<Response, ApiError> {
    let location = HeaderValue::try_from(header_safe(location))?;
    Ok((StatusCode::SEE_OTHER, [(header::LOCATION, location)]).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(media_type: &str, body: &'static str) -> Result<Body, ApiError> {
        let headers = HeaderMap::from_iter([(header::CONTENT_TYPE, HeaderValue::from_str(media_type).unwrap())]);
        Body::parse(&headers, &Bytes::from_static(body.as_bytes()))
    }

    #[test]
    fn reads_json_forms_and_signed_notices() {
        assert_eq!(parse("application/json; charset=utf-8", r#"{"a":1}"#).unwrap().field("a"), 1);
        let form = parse("application/x-www-form-urlencoded", "logout_token=a%2Bb&x=1").unwrap();
        assert_eq!(form.field("logout_token"), "a+b");
        assert_eq!(parse("application/secevent+jwt", "a.b.c").unwrap(), Body::Notice("a.b.c".into()));
    }

    #[test]
    fn has_no_fields_without_a_known_body() {
        for body in [parse("text/plain", "hello").unwrap(), parse("application/json", "").unwrap()] {
            assert_eq!(body, Body::Other);
            assert!(body.field("question").is_null());
        }
        assert!(parse("application/json", "[1]").unwrap().field("question").is_null());
    }

    #[test]
    fn refuses_broken_json() {
        assert_eq!(parse("application/json", "{").unwrap_err().status, StatusCode::BAD_REQUEST);
    }

    #[test]
    fn redirects_never_let_a_browser_rebuild_another_site() {
        let response = see_other("/\t/evil.example?q=é").unwrap();
        assert_eq!(response.headers()[header::LOCATION], "/%09/evil.example?q=%C3%A9");
    }
}
