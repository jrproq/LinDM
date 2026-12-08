use std::collections::BTreeMap;
use std::net::Ipv4Addr;
use std::time::{Duration, SystemTime};

use reqwest::header::{
    HeaderMap, HeaderName, HeaderValue, ACCEPT_RANGES, CONTENT_DISPOSITION, CONTENT_LENGTH,
    CONTENT_RANGE, COOKIE, ETAG, IF_RANGE, LAST_MODIFIED, RANGE, REFERER, RETRY_AFTER, USER_AGENT,
};
use reqwest::redirect::Policy;
use reqwest::{Client, Proxy, RequestBuilder, StatusCode};
use serde::{Deserialize, Serialize};
use url::{Host, Url};

use crate::config::{ProxyMode, Settings};
use crate::error::CoreError;
use crate::validate_download_url;

/// Optional per-request HTTP headers applied during probing and downloading.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProbeOptions {
    pub user_agent: Option<String>,
    pub referer: Option<String>,
    pub cookies: Option<String>,
    pub headers: BTreeMap<String, String>,
}

/// Metadata extracted by probing a remote HTTP(S) resource.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeResult {
    pub final_url: String,
    pub status_code: u16,
    pub content_length: Option<u64>,
    pub accept_ranges: bool,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub filename: Option<String>,
}

impl ProbeResult {
    /// Returns the preferred validator for HTTP `If-Range` requests (`ETag` preferred over
    /// `Last-Modified`).
    pub fn if_range_validator(&self) -> Option<&str> {
        self.etag.as_deref().or(self.last_modified.as_deref())
    }

    /// Determines a safe local filename using `Content-Disposition`, then the final URL path,
    /// falling back to `"download.bin"`.
    pub fn suggested_filename(&self) -> String {
        if let Some(name) = self.filename.as_deref().and_then(sanitize_filename) {
            return name;
        }

        if let Ok(parsed) = Url::parse(&self.final_url) {
            if let Some(segments) = parsed.path_segments() {
                if let Some(last) = segments.rev().find(|seg| !seg.is_empty()) {
                    let decoded = percent_decode(last);
                    if let Some(name) = sanitize_filename(&decoded) {
                        return name;
                    }
                }
            }
        }

        "download.bin".to_string()
    }
}

const MAX_REDIRECT_HOPS: usize = 10;

fn is_localhost_domain(d: &str) -> bool {
    let lower = d.trim_end_matches('.').to_ascii_lowercase();
    lower == "localhost" || lower.ends_with(".localhost")
}

fn is_loopback_host(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(d)) => is_localhost_domain(d),
        Some(Host::Ipv4(v4)) => v4.is_loopback(),
        Some(Host::Ipv6(v6)) => v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v| v.is_loopback()),
        None => false,
    }
}

fn is_restricted_redirect_target(url: &Url) -> bool {
    let bad_v4 = |ip: Ipv4Addr| ip.is_loopback() || ip.is_private() || ip.is_link_local() || ip.is_unspecified();
    match url.host() {
        Some(Host::Domain(d)) => is_localhost_domain(d),
        Some(Host::Ipv4(v4)) => bad_v4(v4),
        Some(Host::Ipv6(v6)) => {
            v6.is_loopback() || v6.is_unspecified()
                || (v6.segments()[0] & 0xffc0) == 0xfe80 || (v6.segments()[0] & 0xfe00) == 0xfc00
                || v6.to_ipv4_mapped().is_some_and(bad_v4)
        }
        None => true,
    }
}

/// Builds a `reqwest::Client` configured with `rustls`, default User-Agent, and optional
/// HTTP or SOCKS5 proxy settings.
pub fn build_http_client(settings: &Settings) -> Result<Client, CoreError> {
    settings.validate()?;

    let redirect_policy = Policy::custom(|attempt| {
        if attempt.previous().len() > MAX_REDIRECT_HOPS {
            return attempt.error("too many redirects");
        }
        let target = attempt.url();
        if !matches!(target.scheme(), "http" | "https") {
            return attempt.error("redirect to unsupported URL scheme");
        }
        let from_loopback = attempt.previous().last().is_some_and(is_loopback_host);
        if !from_loopback && is_restricted_redirect_target(target) {
            return attempt.error("redirect to restricted local/private address blocked");
        }
        attempt.follow()
    });

    let mut builder = Client::builder()
        .user_agent(settings.general.default_ua.clone())
        .redirect(redirect_policy)
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(30));

    if settings.proxy.mode != ProxyMode::None {
        if let Some(proxy_url) = settings.proxy.proxy_url() {
            let mut proxy = Proxy::all(&proxy_url)?;
            if let Some(auth) = &settings.proxy.auth {
                proxy = proxy.basic_auth(&auth.username, &auth.password);
            }
            builder = builder.proxy(proxy);
        }
    }

    builder.build().map_err(CoreError::from)
}

/// Returns `true` only when `target_url` has the exact same `(scheme, host, port)` origin as
/// `origin_url` (which also prevents HTTPS -> HTTP credential downgrades).
pub(crate) fn same_origin(origin_url: &str, target_url: &str) -> bool {
    let (Ok(origin), Ok(target)) = (Url::parse(origin_url), Url::parse(target_url)) else {
        return false;
    };
    origin.host().is_some()
        && origin.scheme() == target.scheme()
        && origin.host() == target.host()
        && origin.port_or_known_default() == target.port_or_known_default()
}

fn sanitize_referer(referer: &str, target_url: &str) -> Option<String> {
    let (ref_url, target) = (Url::parse(referer).ok()?, Url::parse(target_url).ok()?);
    if !matches!(ref_url.scheme(), "http" | "https")
        || (ref_url.scheme() == "https" && target.scheme() == "http")
    {
        return None;
    }
    if same_origin(referer, target_url) {
        Some(referer.to_string())
    } else {
        Some(format!("{}/", ref_url.origin().ascii_serialization()))
    }
}

/// Applies User-Agent, Referer, Cookies, custom headers, and domain credentials from `Settings`.
pub(crate) fn apply_request_settings(
    mut req: RequestBuilder,
    origin_url: &str,
    target_url: &str,
    settings: &Settings,
    options: &ProbeOptions,
) -> RequestBuilder {
    let allow_credentials = same_origin(origin_url, target_url);

    if allow_credentials {
        for (raw_name, raw_value) in &options.headers {
            let Ok(name) = HeaderName::from_bytes(raw_name.trim().as_bytes()) else { continue };
            // Never allow caller headers to clobber range framing, forced UA, or dedicated fields.
            if matches!(name, RANGE | IF_RANGE | USER_AGENT | COOKIE | REFERER) { continue; }
            if let Ok(value) = HeaderValue::from_str(raw_value.trim()) { req = req.header(name, value); }
        }
        if let Some(cookies) = options.cookies.as_deref().map(str::trim).filter(|c| !c.is_empty()) {
            if let Ok(value) = HeaderValue::from_str(cookies) { req = req.header(COOKIE, value); }
        }
    }

    req = req.header(USER_AGENT, settings.general.effective_user_agent(options.user_agent.as_deref()));

    if let Some(referer) = options.referer.as_deref().map(str::trim).filter(|r| !r.is_empty())
        .and_then(|r| sanitize_referer(r, target_url))
    {
        if let Ok(value) = HeaderValue::from_str(&referer) { req = req.header(REFERER, value); }
    }

    if allow_credentials {
        if let Some(cred) = settings.passwords.get_for_url(target_url) {
            req = req.basic_auth(&cred.username, Some(&cred.password));
        }
    }

    req
}

/// Maximum accepted `Retry-After` delay; values between 120s and 300s are clamped here.
pub const MAX_RETRY_AFTER_CLAMP: Duration = Duration::from_secs(120);
/// Server-requested `Retry-After` values above this threshold fail fast instead of stalling.
pub const MAX_RETRY_AFTER_ABORT: Duration = Duration::from_secs(300);

const MAX_PROBE_RATE_LIMIT_RETRIES: usize = 3;
const BASE_BACKOFF_MS: u64 = 1_000;
const MAX_BACKOFF_MS: u64 = 30_000;

/// Parsed RFC 9110 `Retry-After` outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryAfter {
    /// Accepted retry delay, clamped to `<= MAX_RETRY_AFTER_CLAMP` (120s).
    Delay(Duration),
    /// Server requested a delay exceeding `MAX_RETRY_AFTER_ABORT` (300s); callers fail fast.
    TooLong(Duration),
}

/// Parses an RFC 9110 `Retry-After` header (delta-seconds or HTTP-date) relative to `now`.
///
/// Returns `None` if empty or invalid (caller should use exponential backoff),
/// `Some(RetryAfter::Delay(d))` with `d <= 120s` when retryable, or
/// `Some(RetryAfter::TooLong(requested))` when the server requested `> 300s`.
pub fn parse_retry_after_at(header_value: &str, now: SystemTime) -> Option<RetryAfter> {
    let trimmed = header_value.trim();
    if trimmed.is_empty() {
        return None;
    }

    let delta = if trimmed.bytes().all(|b| b.is_ascii_digit()) {
        match trimmed.parse::<u64>() {
            Ok(secs) => Duration::from_secs(secs),
            Err(_) => return Some(RetryAfter::TooLong(Duration::from_secs(u64::MAX))),
        }
    } else {
        let target = httpdate::parse_http_date(trimmed).ok()?;
        target.duration_since(now).unwrap_or(Duration::ZERO)
    };

    if delta > MAX_RETRY_AFTER_ABORT {
        Some(RetryAfter::TooLong(delta))
    } else {
        Some(RetryAfter::Delay(delta.min(MAX_RETRY_AFTER_CLAMP)))
    }
}

/// Parses an RFC 9110 `Retry-After` header relative to `SystemTime::now()`.
pub fn parse_retry_after(header_value: &str) -> Option<RetryAfter> {
    parse_retry_after_at(header_value, SystemTime::now())
}

pub(crate) fn is_rate_limit_status(status: StatusCode) -> bool {
    status == StatusCode::TOO_MANY_REQUESTS || status == StatusCode::SERVICE_UNAVAILABLE
}

pub(crate) fn retry_after_from_headers(
    headers: &HeaderMap,
    url: &str,
) -> Result<Option<Duration>, CoreError> {
    let Some(raw) = headers.get(RETRY_AFTER).and_then(|v| v.to_str().ok()) else {
        return Ok(None);
    };
    match parse_retry_after(raw) {
        Some(RetryAfter::Delay(delay)) => Ok(Some(delay)),
        Some(RetryAfter::TooLong(requested)) => Err(CoreError::RateLimited {
            url: url.to_string(),
            retry_after: Some(requested),
            reason: format!(
                "server requested Retry-After of {}s (exceeds {}s limit)",
                requested.as_secs(),
                MAX_RETRY_AFTER_ABORT.as_secs()
            ),
        }),
        None => Ok(None),
    }
}

/// Computes exponential backoff `1s * 2^attempt` capped at `30s` with ±20% lightweight jitter.
pub(crate) fn exponential_backoff_with_jitter(attempt: u32, seed: u64) -> Duration {
    let shift = attempt.min(5);
    let base_ms = BASE_BACKOFF_MS.saturating_mul(1u64 << shift).min(MAX_BACKOFF_MS);
    let mut z = seed
        .wrapping_add(u64::from(attempt).wrapping_mul(0x9E37_79B9_7F4A_7C15))
        .wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^= z >> 31;
    let permille = 800 + (z % 401);
    Duration::from_millis((base_ms * permille) / 1_000)
}

async fn wait_probe_rate_limit(
    method: &str,
    resp: &reqwest::Response,
    attempt: usize,
    seed_offset: u64,
) -> Result<(), CoreError> {
    let url = resp.url().as_str();
    let retry_after = retry_after_from_headers(resp.headers(), url)?;
    if attempt == MAX_PROBE_RATE_LIMIT_RETRIES {
        return Err(CoreError::RateLimited {
            url: url.to_string(),
            retry_after,
            reason: format!(
                "HTTP {} on {method} probe after {MAX_PROBE_RATE_LIMIT_RETRIES} retries",
                resp.status().as_u16(),
            ),
        });
    }
    let delay = retry_after.unwrap_or_else(|| {
        exponential_backoff_with_jitter(attempt as u32, attempt as u64 + seed_offset)
    });
    tokio::time::sleep(delay).await;
    Ok(())
}

/// Probes `raw_url` using `HEAD` with automatic fallback to `GET` + `Range: bytes=0-0`.
///
/// Extracts `Content-Length`, `Accept-Ranges`, `ETag`, `Last-Modified`, and
/// `Content-Disposition` filename. Retries HTTP `429` and `503` up to 3 times honoring
/// `Retry-After` without falling back from `HEAD 429`/`503` to `GET Range: bytes=0-0`.
pub async fn probe_url(
    client: &Client,
    raw_url: &str,
    settings: &Settings,
    options: &ProbeOptions,
) -> Result<ProbeResult, CoreError> {
    validate_download_url(raw_url)?;

    let mut head_partial: Option<ProbeResult> = None;

    for attempt in 0..=MAX_PROBE_RATE_LIMIT_RETRIES {
        let head_req =
            apply_request_settings(client.head(raw_url), raw_url, raw_url, settings, options);
        let resp = match head_req.send().await {
            Ok(resp) => resp,
            Err(err) if err.is_redirect() => return Err(CoreError::from(err)),
            Err(_) => break,
        };
        let status = resp.status();
        if is_rate_limit_status(status) {
            wait_probe_rate_limit("HEAD", &resp, attempt, 1).await?;
            continue;
        }
        if status.is_success() {
            let result = extract_from_headers(resp.url().as_str(), status.as_u16(), resp.headers());
            // Return immediately when HEAD already yielded Content-Length or explicitly rejected ranges.
            if result.content_length.is_some()
                || header_explicitly_forbids_ranges(resp.headers())
            {
                return Ok(result);
            }
            head_partial = Some(result);
        }
        break;
    }

    // Fallback to GET with Range: bytes=0-0 (for servers rejecting HEAD or omitting Content-Length on HEAD).
    let resp = {
        let mut attempt = 0usize;
        loop {
            let get_req = apply_request_settings(
                client.get(raw_url).header(RANGE, "bytes=0-0"),
                raw_url,
                raw_url,
                settings,
                options,
            );
            let resp = get_req.send().await?;
            if is_rate_limit_status(resp.status()) {
                wait_probe_rate_limit("GET", &resp, attempt, 17).await?;
                attempt += 1;
                continue;
            }
            break resp;
        }
    };
    let status = resp.status();
    let final_url = resp.url().as_str();
    let headers = resp.headers();

    if status == StatusCode::PARTIAL_CONTENT {
        let total_from_range = headers
            .get(CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .and_then(parse_content_range_total);
        let mut result = extract_from_headers(final_url, status.as_u16(), headers);
        result.content_length = total_from_range.or(result.content_length);
        result.accept_ranges = true;
        return Ok(merge_probe_results(result, head_partial));
    }

    if status.is_success() {
        let mut result = extract_from_headers(final_url, status.as_u16(), headers);
        // Server ignored `Range: bytes=0-0` and responded with 200 OK.
        result.accept_ranges = false;
        return Ok(merge_probe_results(result, head_partial));
    }

    if status == StatusCode::RANGE_NOT_SATISFIABLE {
        let total = headers
            .get(CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .and_then(parse_content_range_total);
        if total == Some(0) {
            let mut result = extract_from_headers(final_url, status.as_u16(), headers);
            result.content_length = Some(0);
            result.accept_ranges = false;
            return Ok(merge_probe_results(result, head_partial));
        }
    }

    if let Some(partial) = head_partial {
        return Ok(partial);
    }

    Err(CoreError::HttpStatus {
        url: final_url.to_string(),
        status: status.as_u16(),
    })
}

fn merge_probe_results(primary: ProbeResult, fallback: Option<ProbeResult>) -> ProbeResult {
    let Some(fb) = fallback else {
        return primary;
    };
    ProbeResult {
        final_url: primary.final_url,
        status_code: primary.status_code,
        content_length: primary.content_length.or(fb.content_length),
        accept_ranges: primary.accept_ranges || fb.accept_ranges,
        etag: primary.etag.or(fb.etag),
        last_modified: primary.last_modified.or(fb.last_modified),
        filename: primary.filename.or(fb.filename),
    }
}

fn extract_from_headers(final_url: &str, status_code: u16, headers: &HeaderMap) -> ProbeResult {
    let accept_ranges = headers
        .get(ACCEPT_RANGES)
        .and_then(|v| v.to_str().ok())
        .map(|v| {
            v.split(',')
                .any(|token| token.trim().eq_ignore_ascii_case("bytes"))
        })
        .unwrap_or(false);

    ProbeResult {
        final_url: final_url.to_string(),
        status_code,
        content_length: parse_content_length(headers),
        accept_ranges,
        etag: header_string(headers, ETAG),
        last_modified: header_string(headers, LAST_MODIFIED),
        filename: header_string(headers, CONTENT_DISPOSITION)
            .as_deref()
            .and_then(parse_content_disposition),
    }
}

fn header_explicitly_forbids_ranges(headers: &HeaderMap) -> bool {
    headers
        .get(ACCEPT_RANGES)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.trim().eq_ignore_ascii_case("none"))
        .unwrap_or(false)
}

fn header_string(headers: &HeaderMap, name: reqwest::header::HeaderName) -> Option<String> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn parse_content_length(headers: &HeaderMap) -> Option<u64> {
    headers
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
}

/// Parses total entity size from an HTTP `Content-Range` header (e.g., `bytes 0-0/10485760`
/// or `bytes */0`).
pub fn parse_content_range_total(header_value: &str) -> Option<u64> {
    let (_, total_part) = header_value.rsplit_once('/')?;
    let trimmed = total_part.trim();
    if trimmed == "*" {
        return None;
    }
    trimmed.parse::<u64>().ok()
}

/// Extracts and sanitizes a filename from an HTTP `Content-Disposition` header.
///
/// Prefers RFC 5987 `filename*=` over legacy `filename=` when both are present.
pub fn parse_content_disposition(header_value: &str) -> Option<String> {
    let mut legacy_filename: Option<String> = None;
    let mut ext_filename: Option<String> = None;

    for raw_part in split_content_disposition_params(header_value).into_iter().skip(1) {
        let part = raw_part.trim();
        let Some((key, raw_val)) = part.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let val = raw_val.trim();

        if key.eq_ignore_ascii_case("filename*") {
            let unquoted = strip_quotes(val);
            // Format: charset'language'encoded_value (e.g., UTF-8''hello%20world.bin)
            let encoded = match unquoted.split_once("''") {
                Some((_, rest)) => rest,
                None => unquoted.rsplit_once('\'').map(|(_, rest)| rest).unwrap_or(unquoted),
            };
            let decoded = percent_decode(encoded);
            if let Some(sanitized) = sanitize_filename(&decoded) {
                ext_filename = Some(sanitized);
            }
        } else if key.eq_ignore_ascii_case("filename") {
            let unquoted = unescape_quoted_string(strip_quotes(val));
            if let Some(sanitized) = sanitize_filename(&unquoted) {
                legacy_filename = Some(sanitized);
            }
        }
    }

    ext_filename.or(legacy_filename)
}

/// Splits `Content-Disposition` parameters on `;`, ignoring semicolons inside quoted strings.
fn split_content_disposition_params(input: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut in_quotes = false;
    let mut escaped = false;

    for (idx, ch) in input.char_indices() {
        if in_quotes {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_quotes = false;
            }
        } else if ch == '"' {
            in_quotes = true;
        } else if ch == ';' {
            parts.push(&input[start..idx]);
            start = idx + 1;
        }
    }
    parts.push(&input[start..]);
    parts
}

fn strip_quotes(input: &str) -> &str {
    input
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(input)
}

fn unescape_quoted_string(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            if let Some(escaped) = chars.next() {
                out.push(escaped);
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

const MAX_FILENAME_BYTES: usize = 255;

fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn cap_filename_bytes(name: &str) -> String {
    if name.len() <= MAX_FILENAME_BYTES {
        return name.to_string();
    }
    if let Some((stem, ext)) = name.rsplit_once('.') {
        if !stem.is_empty() && !ext.is_empty() && ext.len() <= 16 {
            let max_stem = MAX_FILENAME_BYTES - 1 - ext.len();
            let cut_stem = truncate_utf8_bytes(stem, max_stem).trim_end();
            if !cut_stem.is_empty() {
                return format!("{cut_stem}.{ext}");
            }
        }
    }
    truncate_utf8_bytes(name, MAX_FILENAME_BYTES)
        .trim_end()
        .to_string()
}

/// Removes directory components, unsafe control characters, leading dots, and enforces
/// the 255-byte Linux `NAME_MAX` limit on a proposed filename.
pub(crate) fn sanitize_filename(raw: &str) -> Option<String> {
    let candidate = raw
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(raw)
        .trim();

    let cleaned: String = candidate
        .chars()
        .filter(|&c| {
            !c.is_control()
                && !matches!(
                    c,
                    '\u{061C}' | '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}'
                )
        })
        .collect();

    let trimmed = cleaned
        .trim()
        .trim_start_matches(|c: char| c == '.' || c.is_whitespace())
        .trim_end();
    if trimmed.is_empty() {
        return None;
    }

    let capped = cap_filename_bytes(trimmed);
    if capped.is_empty() {
        return None;
    }
    Some(capped)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exponential_backoff_stays_within_20_percent_jitter_and_30s_cap() {
        let expected_bases_ms = [1_000u64, 2_000, 4_000, 8_000, 16_000, 30_000, 30_000];
        for (attempt, &base) in expected_bases_ms.iter().enumerate() {
            let min = Duration::from_millis((base * 800) / 1_000);
            let max = Duration::from_millis((base * 1_200) / 1_000);
            for seed in 0..32u64 {
                let d = exponential_backoff_with_jitter(attempt as u32, seed);
                assert!(
                    d >= min && d <= max,
                    "attempt {attempt} seed {seed}: {d:?} outside [{min:?}, {max:?}]"
                );
            }
        }
    }
}
