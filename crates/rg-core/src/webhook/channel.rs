//! Outgoing payload formats. The stored format is a short discriminator;
//! channel-specific destinations use the hook's existing URL and secret fields.

use base64::{engine::general_purpose::STANDARD, Engine};
use hmac::{Hmac, Mac};
use reqwest::{Method, Url};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::Sha256;

use crate::error::{CoreError, CoreResult};

/// The only part of a destination URL safe to return in hook metadata.
pub fn destination_origin(url: &str) -> Option<String> {
    Url::parse(url.trim())
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https") && url.host().is_some())
        .map(|url| url.origin().ascii_serialization())
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Channel {
    Ironforge,
    Gitea,
    Gogs,
    Slack,
    Discord,
    Dingtalk,
    Telegram,
    Msteams,
    Feishu,
    Matrix,
    Wechatwork,
    Packagist,
}

impl Channel {
    pub fn identifier(self) -> &'static str {
        match self {
            Self::Ironforge => "ironforge",
            Self::Gitea => "gitea",
            Self::Gogs => "gogs",
            Self::Slack => "slack",
            Self::Discord => "discord",
            Self::Dingtalk => "dingtalk",
            Self::Telegram => "telegram",
            Self::Msteams => "msteams",
            Self::Feishu => "feishu",
            Self::Matrix => "matrix",
            Self::Wechatwork => "wechatwork",
            Self::Packagist => "packagist",
        }
    }

    fn supports_form(self) -> bool {
        matches!(self, Self::Ironforge | Self::Gitea | Self::Gogs)
    }

    /// Encode the channel into the existing payload-format column.
    pub fn format(self, content_type: &str) -> CoreResult<String> {
        match (self, content_type) {
            (Self::Ironforge, "json" | "form") => Ok(content_type.to_string()),
            (channel, "json") => Ok(format!("channel:{}", channel.identifier())),
            (channel, "form") if channel.supports_form() => {
                Ok(format!("channel:{}:form", channel.identifier()))
            }
            _ => Err(CoreError::invalid_input(
                "unsupported webhook content type for this channel",
            )),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Format {
    pub channel: Channel,
    form: bool,
}

impl Format {
    pub fn parse(stored: &str) -> Option<Self> {
        let (channel, form) = match stored {
            "json" => (Channel::Ironforge, false),
            "form" => (Channel::Ironforge, true),
            value => {
                let value = value.strip_prefix("channel:")?;
                let (identifier, form) = value
                    .strip_suffix(":form")
                    .map_or((value, false), |name| (name, true));
                let channel: Channel =
                    serde_json::from_value(Value::String(identifier.to_string())).ok()?;
                if channel == Channel::Ironforge || (form && !channel.supports_form()) {
                    return None;
                }
                (channel, form)
            }
        };
        Some(Self { channel, form })
    }

    /// Before providers were introduced, unknown formats were sent as native JSON.
    pub fn stored(value: &str) -> Self {
        Self::parse(value).unwrap_or(Self {
            channel: Channel::Ironforge,
            form: false,
        })
    }

    pub fn content_type(self) -> &'static str {
        if self.form {
            "form"
        } else {
            "json"
        }
    }

    pub fn mime(self) -> &'static str {
        if self.form {
            "application/x-www-form-urlencoded"
        } else {
            "application/json"
        }
    }
}

fn option(url: &Url, name: &str) -> Option<String> {
    url.query_pairs()
        .find_map(|(key, value)| (key == name && !value.is_empty()).then(|| value.into_owned()))
}

// Some receivers need an extra setting to construct the body. Keep it as a
// URL query option in the configuration and remove it from the outbound URL.
fn remove_options(url: &mut Url, names: &[&str]) {
    let retained: Vec<_> = url
        .query_pairs()
        .filter(|(key, _)| !names.contains(&key.as_ref()))
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect();
    url.set_query(None);
    if !retained.is_empty() {
        url.query_pairs_mut().extend_pairs(retained);
    }
}

pub(super) fn validate_options(
    channel: Channel,
    url: &Url,
    secret: Option<&str>,
    events: &str,
) -> CoreResult<Option<String>> {
    match channel {
        Channel::Telegram if option(url, "chat_id").is_none() => {
            return Err(CoreError::invalid_input("Telegram requires a chat ID"));
        }
        Channel::Telegram
            if option(url, "message_thread_id")
                .is_some_and(|id| id.parse::<u32>().ok().filter(|id| *id > 0).is_none()) =>
        {
            return Err(CoreError::invalid_input(
                "Telegram topic ID must be a positive integer",
            ));
        }
        Channel::Matrix => {
            if !url
                .path()
                .trim_end_matches('/')
                .ends_with("/send/m.room.message")
            {
                return Err(CoreError::invalid_input(
                    "Matrix URL must end in /send/m.room.message",
                ));
            }
            let token = secret
                .filter(|token| !token.is_empty())
                .ok_or_else(|| CoreError::invalid_input("Matrix requires an access token"))?;
            if token.chars().any(|character| !character.is_ascii_graphic()) {
                return Err(CoreError::invalid_input("invalid Matrix access token"));
            }
        }
        Channel::Packagist => {
            if events != "push" {
                return Err(CoreError::invalid_input(
                    "Packagist requires the push event",
                ));
            }
            let source = option(url, "repository_url")
                .ok_or_else(|| CoreError::invalid_input("Packagist requires a repository URL"))?;
            let parsed = Url::parse(&source)
                .map_err(|_| CoreError::invalid_input("invalid Packagist repository URL"))?;
            if !matches!(parsed.scheme(), "http" | "https")
                || parsed.host().is_none()
                || !parsed.username().is_empty()
                || parsed.password().is_some()
                || parsed.query().is_some()
                || parsed.fragment().is_some()
            {
                return Err(CoreError::invalid_input("Packagist repository URL must be an HTTP or HTTPS clone URL without credentials"));
            }
            return Ok(Some(source));
        }
        _ => {}
    }
    Ok(None)
}

pub(super) struct PreparedDelivery {
    pub url: Url,
    pub method: Method,
    pub body: String,
    pub bearer: Option<String>,
    pub compatibility_event: Option<String>,
}

fn text(value: &Value) -> Option<&str> {
    value.as_str().filter(|value| !value.is_empty())
}

fn summary(data: &Value, event: &str, repository: Option<&str>) -> String {
    let topic = ["issue", "pull_request", "release", "milestone"]
        .into_iter()
        .find_map(|key| text(&data[key]["title"]).or_else(|| text(&data[key]["tag_name"])))
        .or_else(|| text(&data["title"]))
        .or_else(|| text(&data["ref"]))
        .or_else(|| text(&data["branch"]))
        .or_else(|| text(&data["tag"]));
    let mut message = String::new();
    if let Some(repository) = repository {
        message.push_str(repository);
        message.push_str(" · ");
    }
    message.push_str(event);
    if let Some(topic) = topic {
        message.push('\n');
        // Titles and ref names are data. Suppress control characters and markup
        // delimiters that some messaging platforms treat as mention syntax.
        message.extend(topic.chars().map(|c| match c {
            '<' => '‹',
            '>' => '›',
            c if c.is_control() => ' ',
            c => c,
        }));
    }
    if message.len() > 1600 {
        let mut end = 1597;
        while !message.is_char_boundary(end) {
            end -= 1;
        }
        message.truncate(end);
        message.push('…');
    }
    message
}

fn compatible_event(event: &str) -> (&str, Option<&str>) {
    match event.split_once('.') {
        Some(("issue", "comment")) => ("issue_comment", Some("created")),
        Some(("issue", action)) => ("issues", Some(action)),
        Some(("branch" | "tag", "created")) => ("create", None),
        Some(("branch" | "tag", "deleted")) => ("delete", None),
        Some((family, action)) => (family, Some(action)),
        None => (event, None),
    }
}

fn compatible_payload(data: &Value, action: Option<&str>, repository: Option<&str>) -> Value {
    let mut fields = data.as_object().cloned().unwrap_or_default();
    if let Some(action) = action {
        fields.entry("action").or_insert(json!(action));
    }
    if let Some((owner, name)) = repository.and_then(|path| path.split_once('/')) {
        let mut repo = fields
            .get("repository")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        repo.entry("name").or_insert(json!(name));
        repo.entry("full_name").or_insert(json!(repository));
        if !repo.get("owner").is_some_and(Value::is_object) {
            repo.insert("owner".into(), json!({ "login": owner, "username": owner }));
        }
        fields.insert("repository".into(), Value::Object(repo));
    }
    Value::Object(fields)
}

fn sign(key: &[u8], message: &[u8]) -> String {
    let mut mac =
        <Hmac<Sha256> as hmac::KeyInit>::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(message);
    STANDARD.encode(mac.finalize().into_bytes())
}

pub(super) fn prepare_delivery(
    format: Format,
    mut url: Url,
    secret: Option<&str>,
    payload: &str,
    event: &str,
    delivery_id: &str,
    repository: Option<&str>,
) -> CoreResult<PreparedDelivery> {
    let mut prepared = PreparedDelivery {
        url: url.clone(),
        method: Method::POST,
        body: payload.to_string(),
        bearer: None,
        compatibility_event: None,
    };
    if format.channel == Channel::Ironforge {
        return Ok(prepared);
    }

    let payload: Value = serde_json::from_str(payload)
        .map_err(|_| CoreError::invalid_input("invalid stored webhook payload"))?;
    let data = payload
        .get("data")
        .filter(|_| super::service::looks_like_envelope(&payload))
        .unwrap_or(&payload);
    let message = summary(data, event, repository);
    let body = match format.channel {
        Channel::Ironforge => unreachable!("native payload is handled above"),
        Channel::Gitea | Channel::Gogs => {
            let (kind, action) = compatible_event(event);
            prepared.compatibility_event = Some(kind.to_string());
            compatible_payload(data, action, repository)
        }
        Channel::Slack => {
            json!({ "text": message, "mrkdwn": false, "unfurl_links": false, "unfurl_media": false })
        }
        Channel::Discord => json!({ "content": message, "allowed_mentions": { "parse": [] } }),
        Channel::Dingtalk => {
            if let Some(secret) = secret {
                let timestamp = chrono::Utc::now().timestamp_millis().to_string();
                let signed = sign(
                    secret.as_bytes(),
                    format!("{timestamp}\n{secret}").as_bytes(),
                );
                remove_options(&mut url, &["timestamp", "sign"]);
                url.query_pairs_mut()
                    .append_pair("timestamp", &timestamp)
                    .append_pair("sign", &signed);
            }
            json!({ "msgtype": "text", "text": { "content": message }, "at": { "isAtAll": false } })
        }
        Channel::Telegram => {
            let chat = option(&url, "chat_id")
                .ok_or_else(|| CoreError::invalid_input("Telegram requires a chat ID"))?;
            let thread = option(&url, "message_thread_id");
            remove_options(&mut url, &["chat_id", "message_thread_id"]);
            let chat = chat
                .parse::<i64>()
                .map(|id| json!(id))
                .unwrap_or_else(|_| json!(chat));
            let mut body = json!({ "chat_id": chat, "text": message, "link_preview_options": { "is_disabled": true } });
            if let Some(id) = thread.and_then(|value| value.parse::<u32>().ok()) {
                body["message_thread_id"] = json!(id);
            }
            body
        }
        Channel::Msteams => {
            if url.host_str().is_some_and(|host| {
                host.ends_with(".webhook.office.com") || host == "webhook.office.com"
            }) {
                json!({ "@type": "MessageCard", "@context": "https://schema.org/extensions", "summary": message, "text": message })
            } else {
                json!({ "type": "message", "attachments": [{ "contentType": "application/vnd.microsoft.card.adaptive", "content": {
                    "$schema": "http://adaptivecards.io/schemas/adaptive-card.json", "type": "AdaptiveCard", "version": "1.2",
                    "body": [{ "type": "TextBlock", "text": message, "wrap": true }]
                }}] })
            }
        }
        Channel::Feishu => {
            let mut body = json!({ "msg_type": "text", "content": { "text": message } });
            if let Some(secret) = secret {
                let timestamp = chrono::Utc::now().timestamp();
                body["timestamp"] = json!(timestamp);
                body["sign"] = json!(sign(format!("{timestamp}\n{secret}").as_bytes(), b""));
            }
            body
        }
        Channel::Matrix => {
            let token = secret
                .ok_or_else(|| CoreError::invalid_input("Matrix requires an access token"))?;
            let id = payload
                .get("id")
                .and_then(Value::as_str)
                .filter(|id| uuid::Uuid::parse_str(id).is_ok())
                .unwrap_or(delivery_id);
            url.path_segments_mut()
                .map_err(|_| CoreError::invalid_input("invalid Matrix URL"))?
                .pop_if_empty()
                .push(id);
            prepared.method = Method::PUT;
            prepared.bearer = Some(token.to_string());
            json!({ "msgtype": "m.text", "body": message })
        }
        Channel::Wechatwork => {
            json!({ "msgtype": "text", "text": { "content": message, "mentioned_list": [], "mentioned_mobile_list": [] } })
        }
        Channel::Packagist => {
            let repository = option(&url, "repository_url")
                .ok_or_else(|| CoreError::invalid_input("Packagist requires a repository URL"))?;
            remove_options(&mut url, &["repository_url"]);
            json!({ "repository": { "url": repository } })
        }
    };
    prepared.url = url;
    prepared.body = body.to_string();
    if format.form {
        let mut form = Url::parse("https://localhost/").expect("form base URL is constant");
        form.query_pairs_mut()
            .append_pair("payload", &prepared.body);
        prepared.body = form.query().unwrap_or_default().to_string();
    }
    Ok(prepared)
}

/// Some providers use HTTP 200 for application-level errors. Check a bounded
/// JSON receipt and expose only the provider's numeric code, not its text.
pub(super) async fn receipt_error(
    channel: Channel,
    mut response: reqwest::Response,
) -> Option<String> {
    let code_key = match channel {
        Channel::Dingtalk | Channel::Wechatwork => "errcode",
        Channel::Feishu => "code",
        Channel::Telegram => "error_code",
        _ => return None,
    };
    const LIMIT: usize = 4096;
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if chunk.len() > LIMIT - body.len() {
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    let receipt: Value = serde_json::from_slice(&body).ok()?;
    let code = receipt[code_key].as_i64().or_else(|| {
        (channel == Channel::Feishu)
            .then(|| receipt["StatusCode"].as_i64())
            .flatten()
    });
    if let Some(code) = code.filter(|code| *code != 0) {
        return Some(format!("receiver rejected the event (code {code})"));
    }
    if channel == Channel::Telegram && receipt["ok"] == false {
        return Some("receiver rejected the event".to_string());
    }
    None
}
