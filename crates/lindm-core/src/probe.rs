use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::{Duration, SystemTime};

use reqwest::header::{
    HeaderMap, HeaderName, HeaderValue, ACCEPT_RANGES, AUTHORIZATION, CONNECTION,
    CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_RANGE, COOKIE, ETAG, HOST, IF_RANGE,
    LAST_MODIFIED, LOCATION, PROXY_AUTHORIZATION, RANGE, REFERER, RETRY_AFTER, TE, TRAILER,
    TRANSFER_ENCODING, UPGRADE, USER_AGENT,
};
use reqwest::redirect::Policy;
use reqwest::{Client, Method, Proxy, RequestBuilder, StatusCode};
use serde::{Deserialize, Serialize};
use url::{Host, Url};

use crate::config::{ProxyMode, Settings};
use crate::error::CoreError;
use crate::validate_download_url;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProbeOptions {
    pub user_agent: Option<String>,
    pub referer: Option<String>,
    pub cookies: Option<String>,
    pub headers: BTreeMap<String, String>,
}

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
    pub fn if_range_validator(&self) -> Option<&str> {
        self.etag.as_deref().or(self.last_modified.as_deref())
    }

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
        Some(Host::Ipv6(v6)) => {
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v| v.is_loopback())
        }
        None => false,
    }
}

fn is_restricted_ipv4(ip: Ipv4Addr) -> bool {
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_multicast()
        || ip.is_unspecified()
}

fn is_restricted_ipv6(ip: Ipv6Addr) -> bool {
    ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || (ip.segments()[0] & 0xffc0) == 0xfe80
        || (ip.segments()[0] & 0xfe00) == 0xfc00
        || ip.to_ipv4_mapped().is_some_and(is_restricted_ipv4)
}

fn is_restricted_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_restricted_ipv4(v4),
        IpAddr::V6(v6) => is_restricted_ipv6(v6),
    }
}

fn is_restricted_redirect_target_sync(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(d)) => is_localhost_domain(d),
        Some(Host::Ipv4(v4)) => is_restricted_ipv4(v4),
        Some(Host::Ipv6(v6)) => is_restricted_ipv6(v6),
        None => true,
    }
}

async fn is_restricted_redirect_target(url: &Url) -> bool {
    if is_restricted_redirect_target_sync(url) {
        return true;
    }
    let Some(Host::Domain(domain)) = url.host() else {
        return false;
    };
    let Some(port) = url.port_or_known_default() else {
        return true;
    };
    match tokio::time::timeout(
        Duration::from_secs(5),
        tokio::net::lookup_host((domain, port)),
    )
    .await
    {
        Ok(Ok(addrs)) => addrs.into_iter().any(|addr| is_restricted_ip(addr.ip())),
        Ok(Err(_)) | Err(_) => false,
    }
}

fn build_http_client_with_redirect(
    settings: &Settings,
    policy: Policy,
) -> Result<Client, CoreError> {
    settings.validate()?;

    let mut builder = Client::builder()
        .user_agent(settings.general.default_ua.clone())
        .redirect(policy)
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

pub fn build_http_client(settings: &Settings) -> Result<Client, CoreError> {
    let redirect_policy = Policy::custom(|attempt| {
        if attempt.previous().len() > MAX_REDIRECT_HOPS {
            return attempt.error("too many redirects");
        }
        let target = attempt.url();
        if !matches!(target.scheme(), "http" | "https") {
            return attempt.error("redirect to unsupported URL scheme");
        }
        let from_loopback = attempt.previous().last().is_some_and(is_loopback_host);
        if !from_loopback && is_restricted_redirect_target_sync(target) {
            return attempt.error("redirect to restricted local/private address blocked");
        }
        attempt.follow()
    });

    build_http_client_with_redirect(settings, redirect_policy)
}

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

fn is_ignored_custom_header_name(name: &HeaderName) -> bool {
    matches!(
        *name,
        RANGE
            | IF_RANGE
            | USER_AGENT
            | COOKIE
            | REFERER
            | HOST
            | PROXY_AUTHORIZATION
            | CONTENT_LENGTH
            | TRANSFER_ENCODING
            | CONNECTION
            | TE
            | TRAILER
            | UPGRADE
    )
}

pub fn is_ignored_custom_header(raw_name: &str) -> bool {
    HeaderName::from_bytes(raw_name.trim().as_bytes())
        .map(|name| is_ignored_custom_header_name(&name))
        .unwrap_or(true)
}

pub(crate) fn apply_request_settings(
    mut req: RequestBuilder,
    origin_url: &str,
    target_url: &str,
    settings: &Settings,
    options: &ProbeOptions,
) -> RequestBuilder {
    let allow_credentials = same_origin(origin_url, target_url);
    let stored_cred = if allow_credentials {
        settings.passwords.get_for_url(target_url)
    } else {
        None
    };

    if allow_credentials {
        for (raw_name, raw_value) in &options.headers {
            let Ok(name) = HeaderName::from_bytes(raw_name.trim().as_bytes()) else {
                continue;
            };

            if is_ignored_custom_header_name(&name)
                || (name == AUTHORIZATION && stored_cred.is_some())
            {
                continue;
            }
            if let Ok(value) = HeaderValue::from_str(raw_value.trim()) {
                req = req.header(name, value);
            }
        }
        if let Some(cookies) = options
            .cookies
            .as_deref()
            .map(str::trim)
            .filter(|c| !c.is_empty())
        {
            if let Ok(value) = HeaderValue::from_str(cookies) {
                req = req.header(COOKIE, value);
            }
        }
    }

    req = req.header(
        USER_AGENT,
        settings
            .general
            .effective_user_agent(options.user_agent.as_deref()),
    );

    if let Some(referer) = options
        .referer
        .as_deref()
        .map(str::trim)
        .filter(|r| !r.is_empty())
        .and_then(|r| sanitize_referer(r, target_url))
    {
        if let Ok(value) = HeaderValue::from_str(&referer) {
            req = req.header(REFERER, value);
        }
    }

    if let Some(cred) = stored_cred {
        req = req.basic_auth(&cred.username, Some(&cred.password));
    }

    req
}

pub const MAX_RETRY_AFTER_CLAMP: Duration = Duration::from_secs(120);

pub const MAX_RETRY_AFTER_ABORT: Duration = Duration::from_secs(300);

const MAX_PROBE_RATE_LIMIT_RETRIES: usize = 3;
const BASE_BACKOFF_MS: u64 = 1_000;
const MAX_BACKOFF_MS: u64 = 30_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryAfter {
    Delay(Duration),

    TooLong(Duration),
}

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

pub(crate) fn exponential_backoff_with_jitter(attempt: u32, seed: u64) -> Duration {
    let shift = attempt.min(5);
    let base_ms = BASE_BACKOFF_MS
        .saturating_mul(1u64 << shift)
        .min(MAX_BACKOFF_MS);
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

enum ProbeHopError {
    Transport(reqwest::Error),
    Hard(CoreError),
}

fn is_redirect_status(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::MOVED_PERMANENTLY
            | StatusCode::FOUND
            | StatusCode::SEE_OTHER
            | StatusCode::TEMPORARY_REDIRECT
            | StatusCode::PERMANENT_REDIRECT
    )
}

async fn send_probe_with_redirects(
    client: &Client,
    method: Method,
    origin_url: &str,
    range_header: Option<&str>,
    settings: &Settings,
    options: &ProbeOptions,
) -> Result<reqwest::Response, ProbeHopError> {
    let mut current_url = Url::parse(origin_url)
        .map_err(|_| ProbeHopError::Hard(CoreError::InvalidUrl(origin_url.to_string())))?;

    for hop in 0..=MAX_REDIRECT_HOPS {
        let mut req = client.request(method.clone(), current_url.as_str());
        if let Some(range) = range_header {
            req = req.header(RANGE, range);
        }
        let req = apply_request_settings(req, origin_url, current_url.as_str(), settings, options);
        let resp = req.send().await.map_err(ProbeHopError::Transport)?;

        if is_redirect_status(resp.status()) {
            let Some(raw_loc) = resp.headers().get(LOCATION) else {
                return Ok(resp);
            };
            if hop == MAX_REDIRECT_HOPS {
                return Err(ProbeHopError::Hard(CoreError::InvalidState(
                    "too many redirects".to_string(),
                )));
            }
            let loc_str = raw_loc.to_str().map_err(|_| {
                ProbeHopError::Hard(CoreError::InvalidUrl(
                    "invalid redirect Location".to_string(),
                ))
            })?;
            let next_url = current_url
                .join(loc_str)
                .map_err(|_| ProbeHopError::Hard(CoreError::InvalidUrl(loc_str.to_string())))?;
            if !matches!(next_url.scheme(), "http" | "https") {
                return Err(ProbeHopError::Hard(CoreError::InvalidUrl(
                    next_url.to_string(),
                )));
            }
            let from_loopback = is_loopback_host(&current_url);
            if !from_loopback && is_restricted_redirect_target(&next_url).await {
                return Err(ProbeHopError::Hard(CoreError::InvalidState(
                    "redirect to restricted local/private address blocked".to_string(),
                )));
            }
            current_url = next_url;
            continue;
        }

        return Ok(resp);
    }

    Err(ProbeHopError::Hard(CoreError::InvalidState(
        "too many redirects".to_string(),
    )))
}

pub async fn probe_url(
    _client: &Client,
    raw_url: &str,
    settings: &Settings,
    options: &ProbeOptions,
) -> Result<ProbeResult, CoreError> {
    validate_download_url(raw_url)?;
    let origin_url = raw_url.trim();
    let probe_client = build_http_client_with_redirect(settings, Policy::none())?;

    let mut head_partial: Option<ProbeResult> = None;

    for attempt in 0..=MAX_PROBE_RATE_LIMIT_RETRIES {
        let resp = match send_probe_with_redirects(
            &probe_client,
            Method::HEAD,
            origin_url,
            None,
            settings,
            options,
        )
        .await
        {
            Ok(resp) => resp,
            Err(ProbeHopError::Hard(err)) => return Err(err),
            Err(ProbeHopError::Transport(_)) => break,
        };
        let status = resp.status();
        if is_rate_limit_status(status) {
            wait_probe_rate_limit("HEAD", &resp, attempt, 1).await?;
            continue;
        }
        if status.is_success() {
            let result = extract_from_headers(resp.url().as_str(), status.as_u16(), resp.headers());

            if result.content_length.is_some() || header_explicitly_forbids_ranges(resp.headers()) {
                return Ok(result);
            }
            head_partial = Some(result);
        }
        break;
    }

    let resp = {
        let mut attempt = 0usize;
        loop {
            let resp = send_probe_with_redirects(
                &probe_client,
                Method::GET,
                origin_url,
                Some("bytes=0-0"),
                settings,
                options,
            )
            .await
            .map_err(|err| match err {
                ProbeHopError::Transport(e) => CoreError::from(e),
                ProbeHopError::Hard(e) => e,
            })?;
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

pub fn parse_content_range_total(header_value: &str) -> Option<u64> {
    let (_, total_part) = header_value.rsplit_once('/')?;
    let trimmed = total_part.trim();
    if trimmed == "*" {
        return None;
    }
    trimmed.parse::<u64>().ok()
}

pub fn parse_content_disposition(header_value: &str) -> Option<String> {
    let mut legacy_filename: Option<String> = None;
    let mut ext_filename: Option<String> = None;

    for raw_part in split_content_disposition_params(header_value)
        .into_iter()
        .skip(1)
    {
        let part = raw_part.trim();
        let Some((key, raw_val)) = part.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let val = raw_val.trim();

        if key.eq_ignore_ascii_case("filename*") {
            let unquoted = strip_quotes(val);

            let encoded = match unquoted.split_once("''") {
                Some((_, rest)) => rest,
                None => unquoted
                    .rsplit_once('\'')
                    .map(|(_, rest)| rest)
                    .unwrap_or(unquoted),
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

const MAX_FILENAME_BYTES: usize = 160;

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

fn trim_filename_edges(s: &str) -> &str {
    s.trim_matches(|c: char| c == '.' || c.is_whitespace())
}

fn is_windows_forbidden_char(c: char) -> bool {
    matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
}

fn is_windows_reserved_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end();
    let mut chars = stem.chars();
    let (Some(c0), Some(c1), Some(c2)) = (chars.next(), chars.next(), chars.next()) else {
        return false;
    };
    let prefix = [
        c0.to_ascii_uppercase(),
        c1.to_ascii_uppercase(),
        c2.to_ascii_uppercase(),
    ];
    match chars.next() {
        None => matches!(
            prefix,
            ['C', 'O', 'N'] | ['P', 'R', 'N'] | ['A', 'U', 'X'] | ['N', 'U', 'L']
        ),
        Some(d) if chars.next().is_none() => {
            matches!(prefix, ['C', 'O', 'M'] | ['L', 'P', 'T'])
                && matches!(d, '1'..='9' | '\u{00B9}' | '\u{00B2}' | '\u{00B3}')
        }
        _ => false,
    }
}

fn cap_filename_bytes_raw(name: &str, max_bytes: usize) -> String {
    if name.len() <= max_bytes {
        return name.to_string();
    }
    if let Some((stem, ext)) = name.rsplit_once('.') {
        if !stem.is_empty() && !ext.is_empty() && ext.len() <= 16 && ext.len() + 2 <= max_bytes {
            let max_stem = max_bytes - 1 - ext.len();
            let cut_stem = truncate_utf8_bytes(stem, max_stem)
                .trim_end_matches(|c: char| c == '.' || c.is_whitespace());
            if !cut_stem.is_empty() {
                return format!("{cut_stem}.{ext}");
            }
        }
    }
    truncate_utf8_bytes(name, max_bytes)
        .trim_end_matches(|c: char| c == '.' || c.is_whitespace())
        .to_string()
}

pub(crate) fn cap_filename_bytes_to(name: &str, max_bytes: usize) -> String {
    let capped = cap_filename_bytes_raw(name, max_bytes);
    if is_windows_reserved_name(&capped) {
        return cap_filename_bytes_raw(&format!("_{capped}"), max_bytes);
    }
    capped
}

fn cap_filename_bytes(name: &str) -> String {
    cap_filename_bytes_to(name, MAX_FILENAME_BYTES)
}

pub fn sanitize_filename(raw: &str) -> Option<String> {
    let candidate = raw.rsplit(['/', '\\']).next().unwrap_or(raw).trim();

    let cleaned: String = candidate
        .chars()
        .filter(|&c| {
            !c.is_control()
                && !is_windows_forbidden_char(c)
                && !matches!(
                    c,
                    '\u{061C}'
                        | '\u{200B}'..='\u{200F}'
                        | '\u{202A}'..='\u{202E}'
                        | '\u{2066}'..='\u{2069}'
                        | '\u{FEFF}'
                )
        })
        .collect();

    let trimmed = trim_filename_edges(&cleaned);
    if trimmed.is_empty() {
        return None;
    }

    let mut capped = cap_filename_bytes(trimmed);
    if capped.is_empty() {
        return None;
    }
    if is_windows_reserved_name(&capped) {
        capped = cap_filename_bytes(&format!("_{capped}"));
    }
    let final_name = trim_filename_edges(&capped);
    if final_name.is_empty() {
        return None;
    }
    Some(final_name.to_string())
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

    #[test]
    fn apply_request_settings_strips_hop_by_hop_host_and_conflicting_authorization() {
        let client = Client::new();
        let mut settings = Settings::default();
        let mut headers = BTreeMap::new();
        headers.insert("Host".to_string(), "evil.example".to_string());
        headers.insert(
            "Proxy-Authorization".to_string(),
            "Basic secret".to_string(),
        );
        headers.insert("Content-Length".to_string(), "9999".to_string());
        headers.insert("Transfer-Encoding".to_string(), "chunked".to_string());
        headers.insert("Connection".to_string(), "close".to_string());
        headers.insert("TE".to_string(), "trailers".to_string());
        headers.insert("Trailer".to_string(), "X-Check".to_string());
        headers.insert("Upgrade".to_string(), "websocket".to_string());
        headers.insert("Authorization".to_string(), "Bearer custom-tok".to_string());
        headers.insert("X-Custom".to_string(), "keep-me".to_string());

        let options = ProbeOptions {
            headers,
            ..Default::default()
        };
        let url = "https://files.example.org/app.bin";

        let req_without_stored =
            apply_request_settings(client.head(url), url, url, &settings, &options)
                .build()
                .unwrap();
        let h = req_without_stored.headers();
        assert!(h.get(HOST).is_none());
        assert!(h.get(PROXY_AUTHORIZATION).is_none());
        assert!(h.get(CONTENT_LENGTH).is_none());
        assert!(h.get(TRANSFER_ENCODING).is_none());
        assert!(h.get(CONNECTION).is_none());
        assert!(h.get(TE).is_none());
        assert!(h.get(TRAILER).is_none());
        assert!(h.get(UPGRADE).is_none());
        assert_eq!(
            h.get("x-custom").and_then(|v| v.to_str().ok()),
            Some("keep-me")
        );
        assert_eq!(
            h.get(AUTHORIZATION).and_then(|v| v.to_str().ok()),
            Some("Bearer custom-tok")
        );

        settings
            .passwords
            .upsert("files.example.org", "alice", "pw123");
        let req_with_stored =
            apply_request_settings(client.head(url), url, url, &settings, &options)
                .build()
                .unwrap();
        let auth_vals: Vec<&str> = req_with_stored
            .headers()
            .get_all(AUTHORIZATION)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .collect();
        assert_eq!(auth_vals.len(), 1);
        assert!(auth_vals[0].starts_with("Basic "));
    }

    #[test]
    fn restricted_ip_rejects_multicast_loopback_private_link_local_and_unspecified() {
        assert!(is_restricted_ip(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1))));
        assert!(is_restricted_ip(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1))));
        assert!(is_restricted_ip(IpAddr::V4(Ipv4Addr::new(
            169, 254, 169, 254
        ))));
        assert!(is_restricted_ip(IpAddr::V4(Ipv4Addr::new(224, 0, 0, 1))));
        assert!(is_restricted_ip(IpAddr::V4(Ipv4Addr::UNSPECIFIED)));
        assert!(!is_restricted_ip(IpAddr::V4(Ipv4Addr::new(
            93, 184, 216, 34
        ))));
        assert!(is_restricted_ip(IpAddr::V6(Ipv6Addr::LOCALHOST)));
        assert!(is_restricted_ip(IpAddr::V6(Ipv6Addr::UNSPECIFIED)));
        assert!(is_restricted_ip(IpAddr::V6(
            "ff02::1".parse::<Ipv6Addr>().unwrap()
        )));
    }

    #[test]
    fn cap_filename_bytes_to_prevents_windows_reserved_name_after_truncation() {
        let capped = cap_filename_bytes_to("CONaaaa.abcdefghijklmno", 19);
        assert!(!is_windows_reserved_name(&capped));
        assert!(capped.len() <= 19);
        assert!(capped.ends_with(".abcdefghijklmno"));
    }
}
