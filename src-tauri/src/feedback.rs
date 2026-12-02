//! Settings → Feedback: a message to the developer, through a2tools.app's
//! feedback endpoint (the same one as the site's feedback button).
//!
//! ```text
//! POST /api/feedback  {message, contact?, page}
//!   -> 201 {ok: true}
//!   -> 429 {error: "rate_limited"}            5 an hour from one address
//!   -> 400 {error: "bad_request", message?}
//!   -> 503 {error: "unavailable"}
//! ```
//!
//! What goes is only what the player typed, and `page` saying which meter
//! sent it ("meter 2.1.9 (Windows)"). No logs, no character names, no account:
//! the endpoint knows a sender only by a browser's session cookie, which the
//! meter doesn't have, so it is sent without one.
//!
//! The endpoint keeps `contact` only when it looks like an email address
//! (it becomes the email's Reply-To). Anything else the player gave (a Discord
//! name) would be dropped there, so it goes at the end of the message instead.

use serde::Serialize;
use serde_json::{json, Value};

/// The endpoint's `feedback.MAX_MESSAGE`: longer is cut there, refused here.
pub const MAX_MESSAGE: usize = 4000;
/// The endpoint's cut for `contact`.
pub const MAX_CONTACT: usize = 200;

/// What the Settings form shows after Send.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", content = "message", rename_all = "camelCase")]
pub enum Outcome {
    Sent,
    /// Nothing to send (refused before sending).
    Empty,
    /// Over MAX_MESSAGE characters (refused before sending).
    TooLong,
    /// The contact is over MAX_CONTACT characters (refused before sending).
    ContactTooLong,
    /// 429: the hourly limit.
    RateLimited,
    /// 400, with the site's reason when it gave one.
    Invalid(String),
    /// 503: the site can't take feedback now.
    Unavailable,
    /// The site couldn't be reached.
    Offline,
    /// Any other answer.
    Failed(String),
}

/// How the meter names itself in `page`: "meter 2.1.9 (Windows)".
pub fn page_label(version: &str, system: &str) -> String {
    format!("meter {version} ({system})")
}

/// An email address, as far as a reply needs: one `@`, something before it,
/// a dotted domain after it, no spaces. Stricter than the site's check, so a
/// Discord name such as "@name" isn't taken for one.
fn is_email(contact: &str) -> bool {
    let Some((local, domain)) = contact.split_once('@') else { return false };
    !local.is_empty()
        && !domain.contains('@')
        && !contact.chars().any(char::is_whitespace)
        && domain.split('.').count() >= 2
        && domain.split('.').all(|part| !part.is_empty())
}

/// The JSON body for /api/feedback, or why it isn't sent.
pub fn build_request(message: &str, contact: &str, page: &str) -> Result<Value, Outcome> {
    let message = message.trim();
    let contact = contact.trim();
    if message.is_empty() {
        return Err(Outcome::Empty);
    }
    if contact.chars().count() > MAX_CONTACT {
        return Err(Outcome::ContactTooLong);
    }
    let (message, contact) = if contact.is_empty() || is_email(contact) {
        (message.to_string(), contact)
    } else {
        (format!("{message}\n\nContact: {contact}"), "")
    };
    if message.chars().count() > MAX_MESSAGE {
        return Err(Outcome::TooLong);
    }
    let mut body = json!({ "message": message, "page": page });
    if !contact.is_empty() {
        body["contact"] = json!(contact);
    }
    Ok(body)
}

/// The site's answer, as the form shows it.
pub fn classify(status: u16, body: &str) -> Outcome {
    match status {
        200..=299 => Outcome::Sent,
        429 => Outcome::RateLimited,
        400 => {
            let reason = serde_json::from_str::<Value>(body)
                .ok()
                .and_then(|v| v["message"].as_str().map(str::to_string))
                .unwrap_or_default();
            Outcome::Invalid(reason)
        }
        503 => Outcome::Unavailable,
        other => Outcome::Failed(format!("HTTP {other}")),
    }
}

/// Send the player's feedback to a2tools.app.
pub async fn send(http: &reqwest::Client, message: &str, contact: &str) -> Outcome {
    let page = page_label(env!("CARGO_PKG_VERSION"), crate::account::system_name());
    let body = match build_request(message, contact, &page) {
        Ok(body) => body,
        Err(refused) => return refused,
    };
    let url = format!("{}/api/feedback", crate::account::base_url());
    let response = http
        .post(&url)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body.to_string())
        .timeout(std::time::Duration::from_secs(20))
        .send()
        .await;
    match response {
        Ok(res) => {
            let status = res.status().as_u16();
            let text = res.text().await.unwrap_or_default();
            let outcome = classify(status, &text);
            tracing::info!("Feedback: sent ({status})");
            outcome
        }
        Err(e) => {
            tracing::info!("Feedback: could not reach a2tools.app: {e}");
            Outcome::Offline
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = "meter 2.1.9 (Windows)";

    #[test]
    fn the_page_names_the_meter_version_and_system() {
        assert_eq!(page_label("2.1.9", "Windows"), PAGE);
        assert_eq!(page_label("2.2.0-hypr1", "Linux"), "meter 2.2.0-hypr1 (Linux)");
    }

    #[test]
    fn a_message_goes_with_the_page_only() {
        let body = build_request("  The DPS froze  ", "", PAGE).unwrap();
        assert_eq!(body, json!({ "message": "The DPS froze", "page": PAGE }));
    }

    #[test]
    fn an_email_goes_as_the_contact() {
        let body = build_request("Hi", " me@example.com ", PAGE).unwrap();
        assert_eq!(body["contact"], "me@example.com");
        assert_eq!(body["message"], "Hi");
    }

    #[test]
    fn a_discord_name_goes_in_the_message() {
        for name in ["player#1234", "@player", "some player"] {
            let body = build_request("Hi", name, PAGE).unwrap();
            assert!(body.get("contact").is_none(), "{name}");
            assert_eq!(body["message"], format!("Hi\n\nContact: {name}"));
        }
    }

    #[test]
    fn empty_and_overlong_are_refused_before_sending() {
        assert_eq!(build_request("   ", "", PAGE), Err(Outcome::Empty));
        let full = "가".repeat(MAX_MESSAGE);
        assert!(build_request(&full, "", PAGE).is_ok(), "counted in characters, not bytes");
        assert_eq!(build_request(&format!("{full}x"), "", PAGE), Err(Outcome::TooLong));
        // A Discord name added to a full message makes it too long.
        assert_eq!(build_request(&full, "name", PAGE), Err(Outcome::TooLong));
        assert_eq!(build_request(&full, "a@b.co", PAGE).map(|_| ()), Ok(()));
        let contact = "x".repeat(MAX_CONTACT + 1);
        assert_eq!(build_request("Hi", &contact, PAGE), Err(Outcome::ContactTooLong));
    }

    #[test]
    fn answers_map_to_states() {
        assert_eq!(classify(201, r#"{"ok":true}"#), Outcome::Sent);
        assert_eq!(classify(429, r#"{"error":"rate_limited"}"#), Outcome::RateLimited);
        assert_eq!(
            classify(400, r#"{"error":"bad_request","message":"Write a message first."}"#),
            Outcome::Invalid("Write a message first.".into())
        );
        assert_eq!(classify(400, r#"{"error":"bad_request"}"#), Outcome::Invalid(String::new()));
        assert_eq!(classify(400, "<html>"), Outcome::Invalid(String::new()));
        assert_eq!(classify(503, r#"{"error":"unavailable"}"#), Outcome::Unavailable);
        assert_eq!(classify(500, ""), Outcome::Failed("HTTP 500".into()));
    }

    #[test]
    fn states_reach_the_page_as_tagged_json() {
        assert_eq!(serde_json::to_value(Outcome::Sent).unwrap(), json!({ "state": "sent" }));
        assert_eq!(serde_json::to_value(Outcome::RateLimited).unwrap(), json!({ "state": "rateLimited" }));
        assert_eq!(
            serde_json::to_value(Outcome::Invalid("x".into())).unwrap(),
            json!({ "state": "invalid", "message": "x" })
        );
    }
}
