//! The two cookies Semver Sage writes and reads.

use axum::http::{HeaderMap, HeaderValue, header};
use semver_sage_core::js::encode_uri_component;
use time::{OffsetDateTime, macros::format_description};

/// `text` with its %XX escapes decoded, or `None` when they are malformed.
fn decode(text: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let Some((&byte, tail)) = rest.split_first() {
        if byte == b'%' {
            let digit = |i: usize| char::from(*tail.get(i)?).to_digit(16);
            bytes.push(u8::try_from(digit(0)? * 16 + digit(1)?).ok()?);
            rest = &tail[2..];
        } else {
            bytes.push(byte);
            rest = tail;
        }
    }
    String::from_utf8(bytes).ok()
}

/// The value of a request's cookie. A malformed one was not written by us: it counts as missing.
pub fn read_cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| pair.split_once('='))
        .find(|(key, _)| key.trim() == name)
        .and_then(|(_, value)| decode(value.trim()))
}

/// A cookie's fixed attributes. Always HttpOnly and SameSite=Lax.
#[derive(Clone, Copy)]
pub struct Cookie {
    pub name: &'static str,
    pub path: &'static str,
    pub secure: bool,
}

impl Cookie {
    pub fn set(&self, value: &str, expires: OffsetDateTime) -> anyhow::Result<HeaderValue> {
        let date = expires.to_offset(time::UtcOffset::UTC).format(format_description!(
            "[weekday repr:short], [day] [month repr:short] [year] [hour]:[minute]:[second] GMT"
        ))?;
        let secure = if self.secure { "; Secure" } else { "" };
        Ok(HeaderValue::try_from(format!(
            "{}={}; Path={}; Expires={date}; HttpOnly{secure}; SameSite=Lax",
            self.name,
            encode_uri_component(value),
            self.path
        ))?)
    }

    pub fn clear(&self) -> anyhow::Result<HeaderValue> {
        self.set("", OffsetDateTime::UNIX_EPOCH)
    }
}

#[cfg(test)]
mod tests {
    use time::macros::datetime;

    use super::*;

    fn read(header: &str, name: &str) -> Option<String> {
        read_cookie(&HeaderMap::from_iter([(header::COOKIE, HeaderValue::from_str(header).unwrap())]), name)
    }

    #[test]
    fn finds_a_cookie_among_others_and_decodes_it() {
        let header = "theme=dark; semver_sage_sign_in=%7B%22state%22%3A%22s%22%7D;other=1";
        assert_eq!(read(header, "semver_sage_sign_in").as_deref(), Some(r#"{"state":"s"}"#));
        assert_eq!(read(header, "other").as_deref(), Some("1"));
    }

    #[test]
    fn matches_the_whole_name_only() {
        assert_eq!(read("xsemver_sage_session=a; semver_sage_session_old=b", "semver_sage_session"), None);
    }

    #[test]
    fn keeps_equal_signs_inside_a_value() {
        assert_eq!(read("t=abc==", "t").as_deref(), Some("abc=="));
    }

    #[test]
    fn treats_malformed_headers_as_missing() {
        assert_eq!(read_cookie(&HeaderMap::new(), "t"), None);
        for header in ["", "no-equals-sign", "t=%E0%A4%A", "t=%", "t=%zz", "t=%+1"] {
            assert_eq!(read(header, "t"), None, "{header}");
        }
    }

    #[test]
    fn writes_cookies_scripts_cannot_read_and_clears_them() {
        let cookie = Cookie { name: "c", path: "/api", secure: true };
        assert_eq!(
            cookie.set("{\"a\"}", datetime!(2026-12-08 12:00 UTC)).unwrap(),
            "c=%7B%22a%22%7D; Path=/api; Expires=Tue, 08 Dec 2026 12:00:00 GMT; HttpOnly; Secure; SameSite=Lax"
        );
        assert_eq!(
            Cookie { secure: false, ..cookie }.clear().unwrap(),
            "c=; Path=/api; Expires=Thu, 01 Jan 1970 00:00:00 GMT; HttpOnly; SameSite=Lax"
        );
    }
}
