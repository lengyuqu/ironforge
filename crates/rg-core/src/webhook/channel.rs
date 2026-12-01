//! Webhook destination metadata.

use reqwest::Url;

/// The only part of a destination URL safe to return in hook metadata.
pub fn destination_origin(url: &str) -> Option<String> {
    Url::parse(url.trim())
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https") && url.host().is_some())
        .map(|url| url.origin().ascii_serialization())
}
