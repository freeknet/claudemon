// ============================================================================
// Module:       sources::claude_ai::api
// Description:  The claude.ai sessions API as Claude Code uses it: the
//               sign-in it reuses, the requests (through the system curl),
//               and the response shapes claudemon reads.
//
// Dependencies: serde, serde_json, std::process (the system curl client)
// ============================================================================

//! Talking to claude.ai.
//!
//! Claude Code lists a user's sessions (Remote Control and cloud alike) at
//! `GET /v1/sessions` and reads one's conversation at
//! `GET /v1/sessions/<id>/events`, signed in with the claude.ai OAuth token
//! it keeps in `<config>/.credentials.json` (the login keychain on macOS).
//! claudemon reuses that token as it finds it: it never refreshes, writes
//! or logs it, so an expired sign-in is reported and Claude Code renews it
//! the next time it runs.
//!
//! Requests go through the system `curl` (or `$CLAUDEMON_CURL`), as SSH
//! sources go through the system `ssh`: no TLS stack is linked in. The
//! headers, token included, are written to curl's standard input as a
//! config file, so the token never appears on a command line another
//! process could read.
//!
//! This interface is not documented for third parties. Every field read
//! here is optional, so a renamed field costs that figure, not the source.

use std::collections::BTreeMap;
use std::fmt;
use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Stdio};

use serde::Deserialize;

/// Where the API lives.
const BASE_URL: &str = "https://api.anthropic.com";
/// The API version header Claude Code sends.
const API_VERSION: &str = "2023-06-01";
/// The beta the sessions endpoints sit behind.
const SESSIONS_BETA: &str = "ccr-byoc-2025-07-29";
/// Longest a single request may take.
const REQUEST_TIMEOUT_SECS: u32 = 120;
/// Largest response accepted on the wire (compressed), so a misbehaving
/// server cannot exhaust memory. Event pages that exceed it are asked for
/// again in smaller pieces.
const MAX_RESPONSE_BYTES: u64 = 8 * 1024 * 1024;

/// A claude.ai sign-in, as Claude Code left it.
#[derive(Clone)]
pub(super) struct Credentials {
    token: String,
    organization: Option<String>,
    expires_ms: Option<i64>,
}

impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The token stays out of every log line and panic message.
        f.debug_struct("Credentials")
            .field("organization", &self.organization)
            .field("expires_ms", &self.expires_ms)
            .finish_non_exhaustive()
    }
}

impl Credentials {
    /// The sign-in for `config_dir`.
    ///
    /// # Errors
    ///
    /// Returns a message for the Sources view when there is no claude.ai
    /// sign-in, or it has expired.
    pub(super) fn load(config_dir: &Path) -> Result<Self, String> {
        let text = std::fs::read(config_dir.join(".credentials.json"))
            .ok()
            .or_else(keychain)
            .ok_or_else(|| {
                "no claude.ai sign-in found: sign in to Claude Code with your claude.ai account"
                    .to_owned()
            })?;
        let credentials = parse_credentials(&text)?;
        if let Some(expires) = credentials.expires_ms
            && expires <= jiff::Timestamp::now().as_millisecond()
        {
            return Err(
                "the claude.ai sign-in has expired: open Claude Code to renew it".to_owned(),
            );
        }
        Ok(credentials)
    }
}

/// The sign-in in a credentials file's text.
fn parse_credentials(text: &[u8]) -> Result<Credentials, String> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct File {
        claude_ai_oauth: Option<OAuth>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct OAuth {
        access_token: Option<String>,
        expires_at: Option<i64>,
        organization_uuid: Option<String>,
    }
    let file: File = serde_json::from_slice(text)
        .map_err(|_| "the Claude Code credentials file is unreadable".to_owned())?;
    let oauth = file
        .claude_ai_oauth
        .ok_or_else(|| "Claude Code is not signed in with a claude.ai account".to_owned())?;
    let token = oauth
        .access_token
        .filter(|token| !token.is_empty() && !token.contains(['"', '\\', '\n', '\r']))
        .ok_or_else(|| "the claude.ai sign-in has no usable token".to_owned())?;
    Ok(Credentials {
        token,
        organization: oauth.organization_uuid.filter(|org| {
            !org.is_empty()
                && org
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        }),
        expires_ms: oauth.expires_at,
    })
}

/// The credentials Claude Code keeps in the macOS login keychain.
#[cfg(target_os = "macos")]
fn keychain() -> Option<Vec<u8>> {
    let output = Command::new("security")
        .args([
            "find-generic-password",
            "-s",
            "Claude Code-credentials",
            "-w",
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    output.status.success().then_some(output.stdout)
}

/// Elsewhere the credentials file is the only place.
#[cfg(not(target_os = "macos"))]
fn keychain() -> Option<Vec<u8>> {
    None
}

/// Why a request failed.
#[derive(Debug)]
pub(super) enum ApiError {
    /// The server refused the sign-in.
    Auth,
    /// The thing asked for is not there (an event cursor that expired, say).
    NotFound,
    /// The response was larger than [`MAX_RESPONSE_BYTES`]: ask for less.
    TooLarge,
    /// Anything else, in words for the Sources view.
    Other(String),
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Auth => {
                f.write_str("claude.ai refused the sign-in: open Claude Code to sign in again")
            }
            Self::NotFound => f.write_str("claude.ai has no such session"),
            Self::TooLarge => f.write_str("claude.ai sent more than claudemon accepts at once"),
            Self::Other(message) => f.write_str(message),
        }
    }
}

/// The curl client to run: `$CLAUDEMON_CURL` if set, else `curl` from the PATH.
fn program() -> std::ffi::OsString {
    std::env::var_os("CLAUDEMON_CURL")
        .filter(|program| !program.is_empty())
        .unwrap_or_else(|| "curl".into())
}

/// `GET <BASE_URL><path>`, returning the body of a 2xx response.
fn get(credentials: &Credentials, path: &str) -> Result<Vec<u8>, ApiError> {
    let url = format!("{BASE_URL}{path}");
    let mut config = format!(
        "header = \"Authorization: Bearer {}\"\nheader = \"anthropic-version: {API_VERSION}\"\n\
         header = \"anthropic-beta: {SESSIONS_BETA}\"\nheader = \"Accept: application/json\"\n",
        credentials.token
    );
    if let Some(org) = &credentials.organization {
        config.push_str(&format!("header = \"x-organization-uuid: {org}\"\n"));
    }
    let mut child = Command::new(program())
        .args([
            "--silent",
            "--show-error",
            "--compressed",
            "--config",
            "-",
            "--max-time",
            &REQUEST_TIMEOUT_SECS.to_string(),
            "--max-filesize",
            &MAX_RESPONSE_BYTES.to_string(),
            "--write-out",
            "\n%{http_code}",
            "--",
            &url,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| ApiError::Other(format!("could not run curl: {error}")))?;
    if let Some(mut stdin) = child.stdin.take() {
        // A curl that exits early (bad option) is reported from its stderr.
        let _ = stdin.write_all(config.as_bytes());
    }
    let output = child
        .wait_with_output()
        .map_err(|error| ApiError::Other(format!("curl failed: {error}")))?;
    // curl's exit code for a response over --max-filesize.
    const CURL_TOO_LARGE: i32 = 63;
    if output.status.code() == Some(CURL_TOO_LARGE) {
        return Err(ApiError::TooLarge);
    }
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let reason = stderr.trim().lines().last().unwrap_or("no output");
        return Err(ApiError::Other(format!(
            "could not reach claude.ai: {reason}"
        )));
    }
    let mut body = output.stdout;
    let split = body
        .iter()
        .rposition(|&byte| byte == b'\n')
        .ok_or_else(|| ApiError::Other("curl reported no status".to_owned()))?;
    let status: u16 = std::str::from_utf8(body.get(split + 1..).unwrap_or_default())
        .ok()
        .and_then(|code| code.trim().parse().ok())
        .ok_or_else(|| ApiError::Other("curl reported no status".to_owned()))?;
    body.truncate(split);
    match status {
        200..=299 => Ok(body),
        401 | 403 => Err(ApiError::Auth),
        404 => Err(ApiError::NotFound),
        _ => Err(ApiError::Other(format!(
            "claude.ai answered {status}: {}",
            error_message(&body)
        ))),
    }
}

/// The message in an API error body, or a short excerpt of it.
fn error_message(body: &[u8]) -> String {
    #[derive(Deserialize)]
    struct Body {
        error: Option<Inner>,
    }
    #[derive(Deserialize)]
    struct Inner {
        message: Option<String>,
    }
    serde_json::from_slice::<Body>(body)
        .ok()
        .and_then(|body| body.error)
        .and_then(|error| error.message)
        .unwrap_or_else(|| String::from_utf8_lossy(body).chars().take(120).collect())
}

/// One page of a listing.
#[derive(Debug)]
pub(super) struct Page<T> {
    /// The readable entries, in the API's order.
    pub(super) data: Vec<T>,
    /// Whether more follow.
    pub(super) has_more: bool,
    /// The cursor for the next page.
    pub(super) last_id: Option<String>,
}

/// The sessions, newest first, `limit` per page, after `cursor`.
pub(super) fn sessions(
    credentials: &Credentials,
    limit: u32,
    cursor: Option<&str>,
) -> Result<Page<RemoteSession>, ApiError> {
    let mut path = format!("/v1/sessions?limit={limit}");
    if let Some(cursor) = cursor {
        path.push_str(&format!("&after_id={}", query_value(cursor)));
    }
    parse(&get(credentials, &path)?)
}

/// One session's events, oldest first, `limit` per page, after `cursor`.
pub(super) fn events(
    credentials: &Credentials,
    session: &str,
    limit: u32,
    cursor: Option<&str>,
) -> Result<Page<Event>, ApiError> {
    let mut path = format!("/v1/sessions/{}/events?limit={limit}", query_value(session));
    if let Some(cursor) = cursor {
        path.push_str(&format!("&after_id={}", query_value(cursor)));
    }
    parse(&get(credentials, &path)?)
}

/// A server-supplied id, made safe to put in a URL: ids are alphanumeric
/// with `_` and `-`, and anything else is dropped rather than trusted.
fn query_value(id: &str) -> String {
    id.chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect()
}

/// A page from a JSON body. Each entry is read on its own, and one that
/// does not fit the expected shape is skipped rather than failing the page.
fn parse<T: for<'de> Deserialize<'de>>(body: &[u8]) -> Result<Page<T>, ApiError> {
    #[derive(Deserialize)]
    struct RawPage {
        #[serde(default)]
        data: Vec<serde_json::Value>,
        #[serde(default)]
        has_more: bool,
        last_id: Option<String>,
    }
    let raw: RawPage = serde_json::from_slice(body)
        .map_err(|error| ApiError::Other(format!("unexpected answer from claude.ai: {error}")))?;
    let total = raw.data.len();
    let data: Vec<T> = raw
        .data
        .into_iter()
        .filter_map(|entry| serde_json::from_value(entry).ok())
        .collect();
    if data.len() < total {
        log::debug!(
            "claude.ai: skipped {} unreadable entries",
            total - data.len()
        );
    }
    Ok(Page {
        data,
        has_more: raw.has_more,
        last_id: raw.last_id,
    })
}

/// One session, as listed.
#[derive(Clone, Debug, Default, Deserialize)]
pub(super) struct RemoteSession {
    /// `session_…`.
    pub(super) id: String,
    /// The name shown on claude.ai.
    pub(super) title: Option<String>,
    /// `running`, `idle`, `requires_action`, `archived`…
    pub(super) session_status: Option<String>,
    /// `connected` while a machine (or a cloud container) holds it.
    pub(super) connection_status: Option<String>,
    /// `bridge` for Remote Control, `anthropic_cloud` for cloud sessions.
    pub(super) environment_kind: Option<String>,
    /// When it was created, RFC 3339.
    pub(super) created_at: Option<String>,
    /// When it last changed, RFC 3339.
    pub(super) updated_at: Option<String>,
    /// Labels, among them `machine-id:<id>` for a bridged session.
    #[serde(default)]
    pub(super) tags: Vec<String>,
    /// What the machine running it reports.
    #[serde(default)]
    pub(super) external_metadata: ExternalMetadata,
    /// How it was set up.
    #[serde(default)]
    pub(super) session_context: SessionContext,
}

/// What the machine running a session reports about it.
#[derive(Clone, Debug, Default, Deserialize)]
pub(super) struct ExternalMetadata {
    /// The Claude Code version running it.
    pub(super) container_cc_version: Option<String>,
    /// Repository (`owner/name`) to checked-out branch.
    #[serde(default)]
    pub(super) current_branches: BTreeMap<String, Option<String>>,
}

/// How a session was set up.
#[derive(Clone, Debug, Default, Deserialize)]
pub(super) struct SessionContext {
    /// Its working directory, when one was given.
    pub(super) cwd: Option<String>,
    /// Repositories it was started from.
    #[serde(default)]
    pub(super) sources: Vec<ContextSource>,
}

/// A repository a session was started from.
#[derive(Clone, Debug, Default, Deserialize)]
pub(super) struct ContextSource {
    /// Its clone URL.
    pub(super) url: Option<String>,
}

impl RemoteSession {
    /// The `machine-id:` tag of a bridged session.
    pub(super) fn machine_id(&self) -> Option<&str> {
        self.tags
            .iter()
            .find_map(|tag| tag.strip_prefix("machine-id:"))
            .filter(|id| !id.is_empty())
    }

    /// Whether it runs on a machine through Remote Control (as opposed to
    /// in Anthropic's cloud).
    pub(super) fn is_bridge(&self) -> bool {
        self.environment_kind.as_deref() == Some("bridge")
    }

    /// When it last changed, Unix milliseconds.
    pub(super) fn updated_ms(&self) -> Option<i64> {
        timestamp_ms(self.updated_at.as_deref())
    }

    /// When it was created, Unix milliseconds.
    pub(super) fn created_ms(&self) -> Option<i64> {
        timestamp_ms(self.created_at.as_deref())
    }
}

/// An RFC 3339 instant, in Unix milliseconds.
pub(super) fn timestamp_ms(text: Option<&str>) -> Option<i64> {
    text?
        .parse::<jiff::Timestamp>()
        .ok()
        .map(jiff::Timestamp::as_millisecond)
}

/// One event in a session's conversation: the same entries Claude Code
/// writes to a local transcript, with a few fields renamed.
#[derive(Debug, Default, Deserialize)]
pub(super) struct Event {
    /// `user`, `assistant`, `system`…
    #[serde(rename = "type")]
    pub(super) kind: Option<String>,
    /// The event's id, which is also the paging cursor.
    pub(super) uuid: Option<String>,
    /// When the entry was logged, RFC 3339.
    pub(super) timestamp: Option<String>,
    /// When the server stored it, RFC 3339.
    pub(super) created_at: Option<String>,
    /// Set when a subagent produced it.
    pub(super) parent_tool_use_id: Option<String>,
    /// Who wrote a user entry: `human` for a typed prompt.
    pub(super) origin: Option<Origin>,
    /// The message itself.
    pub(super) message: Option<EventMessage>,
}

/// Who wrote a user entry.
#[derive(Debug, Default, Deserialize)]
pub(super) struct Origin {
    /// `human`, …
    pub(super) kind: Option<String>,
}

/// An event's message.
#[derive(Debug, Default, Deserialize)]
pub(super) struct EventMessage {
    /// The API response id, shared with the local transcript's entry.
    pub(super) id: Option<String>,
    /// The model that answered.
    pub(super) model: Option<String>,
    /// The response's usage, kept as is.
    pub(super) usage: Option<serde_json::Value>,
    /// A string, or content blocks.
    pub(super) content: Option<Content>,
}

/// A message's content.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub(super) enum Content {
    /// Plain text.
    Text(String),
    /// Content blocks.
    Blocks(Vec<Block>),
}

/// One content block; only what claudemon reads.
#[derive(Debug, Default, Deserialize)]
pub(super) struct Block {
    /// `text`, `tool_use`, `tool_result`…
    #[serde(rename = "type")]
    pub(super) kind: Option<String>,
    /// A tool call's id.
    pub(super) id: Option<String>,
    /// A tool call's tool.
    pub(super) name: Option<String>,
    /// A text block's text.
    pub(super) text: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::{Event, Page, RemoteSession, parse, parse_credentials, query_value};

    #[test]
    fn credentials_parse_and_never_print_the_token() -> anyhow::Result<()> {
        let text = br#"{"claudeAiOauth":{"accessToken":"sk-secret","expiresAt":1,
            "organizationUuid":"9f0e-11"},"mcpOAuth":{"x":{"accessToken":"other"}}}"#;
        let credentials = parse_credentials(text).map_err(anyhow::Error::msg)?;
        assert_eq!(credentials.token, "sk-secret", "the token");
        assert_eq!(
            credentials.organization.as_deref(),
            Some("9f0e-11"),
            "the org"
        );
        assert!(
            !format!("{credentials:?}").contains("sk-secret"),
            "Debug leaves the token out"
        );
        assert!(
            parse_credentials(br#"{"mcpOAuth":{}}"#).is_err(),
            "no claude.ai sign-in is an error"
        );
        assert!(
            parse_credentials(br#"{"claudeAiOauth":{"accessToken":"a\"b"}}"#).is_err(),
            "a token that would break the curl config is refused"
        );
        Ok(())
    }

    #[test]
    fn a_session_listing_parses() -> anyhow::Result<()> {
        let text = r#"{"data":[{"id":"session_01A","title":"VR","session_status":"running",
            "connection_status":"connected","environment_kind":"bridge",
            "created_at":"2026-11-29T09:00:00Z","updated_at":"2026-11-29T10:00:00.5Z",
            "tags":["remote-control-sdk","machine-id:5406"],"unknown":{"a":1},
            "external_metadata":{"container_cc_version":"2.1.330",
            "current_branches":{"me/strobe":"main","me/other":null}}},
            {"id":null,"title":"an entry that does not fit"}],
            "has_more":true,"first_id":"session_01A","last_id":"session_01A"}"#;
        let page: Page<RemoteSession> =
            parse(text.as_bytes()).map_err(|e| anyhow::anyhow!("{e}"))?;
        assert_eq!(page.data.len(), 1, "the unfit entry is skipped, not fatal");
        let session = page.data.first().ok_or_else(|| anyhow::anyhow!("empty"))?;
        assert_eq!(session.machine_id(), Some("5406"), "the machine tag");
        assert!(session.is_bridge(), "a Remote Control session");
        assert_eq!(
            session.updated_ms(),
            Some(1_795_946_400_500),
            "the update time"
        );
        assert!(page.has_more, "more pages");
        assert_eq!(page.last_id.as_deref(), Some("session_01A"), "the cursor");
        Ok(())
    }

    #[test]
    fn an_assistant_event_parses() -> anyhow::Result<()> {
        let text = r#"{"type":"assistant","uuid":"u1","timestamp":"2026-11-28T04:32:15.641Z",
            "message":{"id":"msg_1","model":"claude-opus-5-5","role":"assistant",
            "content":[{"type":"tool_use","id":"toolu_1","name":"Bash","input":{}}],
            "usage":{"input_tokens":2,"output_tokens":8}},"parent_tool_use_id":null}"#;
        let event: Event = serde_json::from_str(text)?;
        let message = event.message.ok_or_else(|| anyhow::anyhow!("no message"))?;
        assert_eq!(message.id.as_deref(), Some("msg_1"), "the response id");
        assert!(message.usage.is_some(), "the usage");
        Ok(())
    }

    #[test]
    fn ids_are_cleaned_before_they_reach_a_url() -> anyhow::Result<()> {
        assert_eq!(query_value("session_01A-b"), "session_01A-b", "kept");
        assert_eq!(query_value("a&b=c/../d"), "abcd", "stripped");
        Ok(())
    }
}
