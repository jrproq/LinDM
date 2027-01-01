use std::collections::BTreeMap;
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::header::{
    HeaderMap, HeaderName, HeaderValue, ACCEPT_ENCODING, ACCEPT_RANGES, AUTHORIZATION, CONNECTION,
    CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_RANGE, COOKIE, ETAG, HOST, IF_RANGE,
    LAST_MODIFIED, LOCATION, PROXY_AUTHORIZATION, RANGE, REFERER, RETRY_AFTER, TE, TRAILER,
    TRANSFER_ENCODING, UPGRADE, USER_AGENT,
};
use reqwest::redirect::Policy;
use reqwest::{Client, Method, Proxy, RequestBuilder, StatusCode};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use url::{Host, Url};

use crate::config::{ProxyMode, Settings};
use crate::error::CoreError;
use crate::validate_download_url;

#[derive(Clone, Default, PartialEq, Eq)]
pub struct ProbeOptions {
    pub user_agent: Option<String>,
    pub referer: Option<String>,
    pub cookies: Option<String>,
    pub headers: BTreeMap<String, String>,
}

impl fmt::Debug for ProbeOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redacted_headers: BTreeMap<&str, &str> = self
            .headers
            .keys()
            .map(|k| (k.as_str(), "[REDACTED]"))
            .collect();
        f.debug_struct("ProbeOptions")
            .field("user_agent", &self.user_agent)
            .field("referer", &self.referer)
            .field("cookies", &self.cookies.as_ref().map(|_| "[REDACTED]"))
            .field("headers", &redacted_headers)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeResult {
    pub final_url: String,
    pub content_length: Option<u64>,
    pub accept_ranges: bool,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub filename: Option<String>,
}

pub(crate) fn suggested_filename_from_url(url: &str) -> String {
    if let Ok(parsed) = Url::parse(url) {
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

impl ProbeResult {
    pub fn suggested_filename(&self) -> String {
        self.filename
            .as_deref()
            .and_then(sanitize_filename)
            .unwrap_or_else(|| suggested_filename_from_url(&self.final_url))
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
    let [a, b, _, _] = ip.octets();
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_multicast()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || a == 0
        || (a == 100 && (b & 0xc0) == 64)
        || a >= 240
}

fn is_restricted_ipv6(ip: Ipv6Addr) -> bool {
    let segs = ip.segments();
    let is_nat64 = segs[0] == 0x0064
        && segs[1] == 0xff9b
        && segs[2] == 0
        && segs[3] == 0
        && segs[4] == 0
        && segs[5] == 0;
    let is_ipv4_compat = segs[0] == 0
        && segs[1] == 0
        && segs[2] == 0
        && segs[3] == 0
        && segs[4] == 0
        && segs[5] == 0;
    ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || (segs[0] & 0xffc0) == 0xfe80
        || (segs[0] & 0xfe00) == 0xfc00
        || is_nat64
        || is_ipv4_compat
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

fn is_proxied(settings: &Settings) -> bool {
    settings.proxy.mode != ProxyMode::None && settings.proxy.proxy_url().is_some()
}

async fn is_restricted_redirect_target(url: &Url, proxied: bool) -> bool {
    if is_restricted_redirect_target_sync(url) {
        return true;
    }
    if proxied {
        // Avoid local DNS queries when a proxy is configured to prevent DNS leaks.
        return false;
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
        Ok(Ok(addrs)) => {
            let mut resolved_any = false;
            for addr in addrs {
                resolved_any = true;
                if is_restricted_ip(addr.ip()) {
                    return true;
                }
            }
            !resolved_any
        }
        // Fail closed on DNS errors/timeouts when no proxy is configured.
        Ok(Err(_)) | Err(_) => true,
    }
}

struct SystemDnsResolver;

impl Resolve for SystemDnsResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            let addrs = tokio::time::timeout(
                Duration::from_secs(5),
                tokio::net::lookup_host((host.as_str(), 0)),
            )
            .await
            .map_err(|_| {
                std::io::Error::new(std::io::ErrorKind::TimedOut, "DNS lookup timed out")
            })??;
            let list: Vec<SocketAddr> = addrs.collect();
            let iter: Addrs = Box::new(list.into_iter());
            Ok(iter)
        })
    }
}

fn validate_resolved_addrs(
    host: &str,
    addrs: impl IntoIterator<Item = SocketAddr>,
) -> std::io::Result<Vec<SocketAddr>> {
    let allow_loopback = is_localhost_domain(host);
    let list: Vec<SocketAddr> = addrs.into_iter().collect();
    if list.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AddrNotAvailable,
            "DNS resolution returned no addresses",
        ));
    }
    for addr in &list {
        let allowed = allow_loopback && addr.ip().is_loopback();
        if !allowed && is_restricted_ip(addr.ip()) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "DNS resolution returned restricted local/private address",
            ));
        }
    }
    Ok(list)
}

struct ValidatingDnsResolver {
    inner: Arc<dyn Resolve>,
}

impl ValidatingDnsResolver {
    fn new() -> Self {
        Self {
            inner: Arc::new(SystemDnsResolver),
        }
    }

    #[cfg(test)]
    fn with_inner(inner: Arc<dyn Resolve>) -> Self {
        Self { inner }
    }
}

impl Resolve for ValidatingDnsResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_string();
        let fut = self.inner.resolve(name);
        Box::pin(async move {
            let addrs = fut.await?;
            let validated = validate_resolved_addrs(&host, addrs)?;
            let iter: Addrs = Box::new(validated.into_iter());
            Ok(iter)
        })
    }
}

pub fn build_http_client(settings: &Settings) -> Result<Client, CoreError> {
    settings.validate()?;

    let mut builder = Client::builder()
        .user_agent(settings.general.default_ua.trim())
        .redirect(Policy::none())
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(30));

    if is_proxied(settings) {
        if let Some(proxy_url) = settings.proxy.proxy_url() {
            let mut proxy = Proxy::all(&proxy_url)?;
            if let Some(auth) = &settings.proxy.auth {
                proxy = proxy.basic_auth(&auth.username, &auth.password);
            }
            builder = builder.proxy(proxy);
        }
    } else {
        // Pin and validate DNS at connect time only when unproxied to preserve proxy DNS privacy.
        builder = builder.dns_resolver(Arc::new(ValidatingDnsResolver::new()));
    }

    builder.build().map_err(CoreError::from)
}

fn same_origin_urls(origin: &Url, target: &Url) -> bool {
    origin.host().is_some()
        && origin.scheme() == target.scheme()
        && origin.host() == target.host()
        && origin.port_or_known_default() == target.port_or_known_default()
}

pub fn same_origin(origin_url: &str, target_url: &str) -> bool {
    let (Ok(origin), Ok(target)) = (Url::parse(origin_url), Url::parse(target_url)) else {
        return false;
    };
    same_origin_urls(&origin, &target)
}

fn is_https_to_http_downgrade(origin_url: &str, target_url: &str) -> bool {
    matches!(
        (Url::parse(origin_url), Url::parse(target_url)),
        (Ok(origin), Ok(target)) if origin.scheme() == "https" && target.scheme() == "http"
    )
}

fn sanitize_referer(referer: &str, target_url: &str) -> Option<String> {
    let (mut ref_url, target) = (Url::parse(referer).ok()?, Url::parse(target_url).ok()?);
    if !matches!(ref_url.scheme(), "http" | "https")
        || (ref_url.scheme() == "https" && target.scheme() == "http")
    {
        return None;
    }
    if same_origin_urls(&ref_url, &target) {
        let _ = ref_url.set_username("");
        let _ = ref_url.set_password(None);
        ref_url.set_fragment(None);
        Some(ref_url.into())
    } else {
        Some(format!("{}/", ref_url.origin().ascii_serialization()))
    }
}

fn is_ignored_custom_header_name(name: &HeaderName) -> bool {
    matches!(
        *name,
        RANGE
            | IF_RANGE
            | ACCEPT_ENCODING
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

    if !is_https_to_http_downgrade(origin_url, target_url) {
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
    matches!(
        status,
        StatusCode::PRECONDITION_REQUIRED
            | StatusCode::TOO_MANY_REQUESTS
            | StatusCode::SERVICE_UNAVAILABLE
    )
}

pub(crate) fn is_strong_etag(etag: &str) -> bool {
    let trimmed = etag.trim();
    !trimmed.is_empty() && !trimmed.starts_with("W/") && !trimmed.starts_with("w/")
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

async fn wait_for_cancel_watch(cancel_rx: &mut watch::Receiver<bool>) {
    if *cancel_rx.borrow() {
        return;
    }
    while cancel_rx.changed().await.is_ok() {
        if *cancel_rx.borrow() {
            return;
        }
    }
    std::future::pending::<()>().await;
}

async fn wait_probe_rate_limit<F: std::future::Future<Output = ()> + Unpin>(
    method: &str,
    resp: &reqwest::Response,
    attempt: usize,
    seed_offset: u64,
    cancel: &mut F,
) -> Result<bool, CoreError> {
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
    tokio::select! {
        biased;
        _ = cancel => Ok(false),
        _ = tokio::time::sleep(delay) => Ok(true),
    }
}

pub(crate) enum RequestHopError {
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

pub(crate) struct RedirectRequest<'a> {
    pub(crate) method: Method,
    pub(crate) origin_url: &'a str,
    pub(crate) initial_url: &'a str,
    pub(crate) range_header: Option<&'a str>,
    pub(crate) if_range: Option<&'a str>,
}

pub(crate) async fn send_request_with_redirects(
    client: &Client,
    request: RedirectRequest<'_>,
    settings: &Settings,
    options: &ProbeOptions,
) -> Result<reqwest::Response, RequestHopError> {
    let RedirectRequest {
        method,
        origin_url,
        initial_url,
        range_header,
        if_range,
    } = request;
    let mut current_url = Url::parse(initial_url)
        .map_err(|_| RequestHopError::Hard(CoreError::InvalidUrl(initial_url.to_string())))?;
    let proxied = is_proxied(settings);
    let mut downgraded = is_https_to_http_downgrade(origin_url, current_url.as_str());

    let mut hop = 0usize;
    loop {
        let mut req = client.request(method.clone(), current_url.as_str());
        if let Some(range) = range_header {
            req = req.header(RANGE, range);
        }
        if let Some(validator) = if_range {
            req = req.header(IF_RANGE, validator);
        }
        let req = if downgraded {
            let mut stripped = options.clone();
            stripped.referer = None;
            apply_request_settings(req, origin_url, current_url.as_str(), settings, &stripped)
        } else {
            apply_request_settings(req, origin_url, current_url.as_str(), settings, options)
        };
        let resp = req.send().await.map_err(RequestHopError::Transport)?;

        if is_redirect_status(resp.status()) {
            let Some(raw_loc) = resp.headers().get(LOCATION) else {
                return Ok(resp);
            };
            if hop == MAX_REDIRECT_HOPS {
                return Err(RequestHopError::Hard(CoreError::InvalidState(
                    "too many redirects".to_string(),
                )));
            }
            let loc_str = raw_loc.to_str().map_err(|_| {
                RequestHopError::Hard(CoreError::InvalidUrl(
                    "invalid redirect Location".to_string(),
                ))
            })?;
            let next_url = current_url
                .join(loc_str)
                .map_err(|_| RequestHopError::Hard(CoreError::InvalidUrl(loc_str.to_string())))?;
            if !matches!(next_url.scheme(), "http" | "https") {
                return Err(RequestHopError::Hard(CoreError::InvalidUrl(
                    next_url.to_string(),
                )));
            }
            let allow_loopback = is_loopback_host(&current_url) && is_loopback_host(&next_url);
            if !allow_loopback && is_restricted_redirect_target(&next_url, proxied).await {
                return Err(RequestHopError::Hard(CoreError::InvalidState(
                    "redirect to restricted local/private address blocked".to_string(),
                )));
            }
            if current_url.scheme() == "https" && next_url.scheme() == "http" {
                downgraded = true;
            }
            current_url = next_url;
            hop += 1;
            continue;
        }

        return Ok(resp);
    }
}

pub async fn probe_url(
    raw_url: &str,
    settings: &Settings,
    options: &ProbeOptions,
) -> Result<ProbeResult, CoreError> {
    let (_cancel_tx, cancel_rx) = watch::channel(false);
    probe_url_with_cancel(raw_url, settings, options, cancel_rx)
        .await?
        .ok_or_else(|| CoreError::InvalidState("probe cancelled".to_string()))
}

pub async fn probe_url_with_cancel(
    raw_url: &str,
    settings: &Settings,
    options: &ProbeOptions,
    mut cancel_rx: watch::Receiver<bool>,
) -> Result<Option<ProbeResult>, CoreError> {
    validate_download_url(raw_url)?;
    if *cancel_rx.borrow() {
        return Ok(None);
    }
    let probe_client = build_http_client(settings)?;
    probe_url_with_client_until(
        &probe_client,
        raw_url,
        settings,
        options,
        wait_for_cancel_watch(&mut cancel_rx),
    )
    .await
}

pub(crate) async fn probe_url_with_client_until<F: std::future::Future<Output = ()>>(
    probe_client: &Client,
    raw_url: &str,
    settings: &Settings,
    options: &ProbeOptions,
    cancel: F,
) -> Result<Option<ProbeResult>, CoreError> {
    validate_download_url(raw_url)?;
    let origin_url = raw_url.trim();

    tokio::pin!(cancel);

    let mut head_partial: Option<ProbeResult> = None;

    for attempt in 0..=MAX_PROBE_RATE_LIMIT_RETRIES {
        let hop_res = tokio::select! {
            biased;
            _ = &mut cancel => return Ok(None),
            res = send_request_with_redirects(
                probe_client,
                RedirectRequest {
                    method: Method::HEAD,
                    origin_url,
                    initial_url: origin_url,
                    range_header: None,
                    if_range: None,
                },
                settings,
                options,
            ) => res,
        };
        let resp = match hop_res {
            Ok(resp) => resp,
            Err(RequestHopError::Hard(err)) => return Err(err),
            Err(RequestHopError::Transport(_)) => break,
        };
        let status = resp.status();
        if is_rate_limit_status(status) {
            if !wait_probe_rate_limit("HEAD", &resp, attempt, 1, &mut cancel).await? {
                return Ok(None);
            }
            continue;
        }
        if status.is_success() {
            let result = extract_from_headers(resp.url().as_str(), resp.headers());

            if result.content_length.is_some() || header_explicitly_forbids_ranges(resp.headers()) {
                return Ok(Some(result));
            }
            head_partial = Some(result);
        }
        break;
    }

    let mut get_resp = None;
    for attempt in 0..=MAX_PROBE_RATE_LIMIT_RETRIES {
        let hop_res = tokio::select! {
            biased;
            _ = &mut cancel => return Ok(None),
            res = send_request_with_redirects(
                probe_client,
                RedirectRequest {
                    method: Method::GET,
                    origin_url,
                    initial_url: origin_url,
                    range_header: Some("bytes=0-0"),
                    if_range: None,
                },
                settings,
                options,
            ) => res,
        };
        let resp = hop_res.map_err(|err| match err {
            RequestHopError::Transport(e) => CoreError::from(e),
            RequestHopError::Hard(e) => e,
        })?;
        if is_rate_limit_status(resp.status()) {
            if !wait_probe_rate_limit("GET", &resp, attempt, 17, &mut cancel).await? {
                return Ok(None);
            }
            continue;
        }
        get_resp = Some(resp);
        break;
    }
    let Some(resp) = get_resp else {
        return Err(CoreError::InvalidState(
            "GET probe retry loop exited without response".to_string(),
        ));
    };
    let status = resp.status();
    let final_url = resp.url().as_str();
    let headers = resp.headers();

    if status == StatusCode::PARTIAL_CONTENT {
        let mut result = extract_from_headers(final_url, headers);
        // Never fall back to the 1-byte range response's Content-Length when total is unknown.
        result.content_length = content_range_total(headers);
        result.accept_ranges = true;
        return Ok(Some(merge_probe_results(result, head_partial)));
    }

    if status.is_success() {
        let mut result = extract_from_headers(final_url, headers);

        result.accept_ranges = false;
        return Ok(Some(merge_probe_results(result, head_partial)));
    }

    if status == StatusCode::RANGE_NOT_SATISFIABLE && content_range_total(headers) == Some(0) {
        let mut result = extract_from_headers(final_url, headers);
        result.content_length = Some(0);
        result.accept_ranges = false;
        return Ok(Some(merge_probe_results(result, head_partial)));
    }

    if let Some(partial) = head_partial {
        return Ok(Some(partial));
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
        content_length: primary.content_length.or(fb.content_length),
        accept_ranges: primary.accept_ranges,
        etag: primary.etag.or(fb.etag),
        last_modified: primary.last_modified.or(fb.last_modified),
        filename: primary.filename.or(fb.filename),
    }
}

fn extract_from_headers(final_url: &str, headers: &HeaderMap) -> ProbeResult {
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

fn content_range_total(headers: &HeaderMap) -> Option<u64> {
    headers
        .get(CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(parse_content_range_total)
}

pub fn parse_content_range_total(header_value: &str) -> Option<u64> {
    let trimmed = header_value.trim();
    let (unit, rest) = trimmed.split_once(char::is_whitespace)?;
    if !unit.eq_ignore_ascii_case("bytes") {
        return None;
    }
    let (_, total_part) = rest.rsplit_once('/')?;
    let total_trimmed = total_part.trim();
    if total_trimmed == "*" {
        return None;
    }
    total_trimmed.parse::<u64>().ok()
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
            let encoded = unquoted
                .split_once('\'')
                .and_then(|(_, rest)| rest.split_once('\''))
                .map(|(_, value)| value)
                .unwrap_or(unquoted);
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
            if let (Some(hi), Some(lo)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            ) {
                out.push(((hi << 4) | lo) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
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

    let capped = cap_filename_bytes(trimmed);
    if capped.is_empty() {
        return None;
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
        headers.insert("Accept-Encoding".to_string(), "gzip, br".to_string());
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
        assert!(h.get(reqwest::header::ACCEPT_ENCODING).is_none());
        assert!(is_ignored_custom_header("Accept-Encoding"));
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
        // CGNAT 100.64.0.0/10
        assert!(is_restricted_ip(IpAddr::V4(Ipv4Addr::new(100, 64, 0, 1))));
        assert!(is_restricted_ip(IpAddr::V4(Ipv4Addr::new(
            100, 127, 255, 254
        ))));
        assert!(!is_restricted_ip(IpAddr::V4(Ipv4Addr::new(
            100, 63, 255, 255
        ))));
        assert!(!is_restricted_ip(IpAddr::V4(Ipv4Addr::new(100, 128, 0, 1))));
        // 0.0.0.0/8, 240.0.0.0/4, broadcast 255.255.255.255
        assert!(is_restricted_ip(IpAddr::V4(Ipv4Addr::new(0, 0, 0, 1))));
        assert!(is_restricted_ip(IpAddr::V4(Ipv4Addr::new(240, 0, 0, 1))));
        assert!(is_restricted_ip(IpAddr::V4(Ipv4Addr::BROADCAST)));
        // NAT64 64:ff9b::/96 and IPv4-compatible ::/96
        assert!(is_restricted_ip(IpAddr::V6(
            "64:ff9b::127.0.0.1".parse::<Ipv6Addr>().unwrap()
        )));
        assert!(is_restricted_ip(IpAddr::V6(
            "64:ff9b::93.184.216.34".parse::<Ipv6Addr>().unwrap()
        )));
        assert!(is_restricted_ip(IpAddr::V6(
            "::10.0.0.1".parse::<Ipv6Addr>().unwrap()
        )));
        assert!(is_restricted_ip(IpAddr::V6(
            "::ffff:100.64.0.1".parse::<Ipv6Addr>().unwrap()
        )));
        assert!(!is_restricted_ip(IpAddr::V6(
            "2606:2800:220:1:248:1893:25c8:1946"
                .parse::<Ipv6Addr>()
                .unwrap()
        )));
    }

    #[test]
    fn cap_filename_bytes_to_prevents_windows_reserved_name_after_truncation() {
        let capped = cap_filename_bytes_to("CONaaaa.abcdefghijklmno", 19);
        assert!(!is_windows_reserved_name(&capped));
        assert!(capped.len() <= 19);
        assert!(capped.ends_with(".abcdefghijklmno"));
    }

    #[test]
    fn apply_request_settings_strips_credentials_custom_headers_and_referer_on_https_downgrade(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let client = Client::new();
        let mut settings = Settings::default();
        settings
            .passwords
            .upsert("files.example.org", "alice", "pw");
        let mut headers = BTreeMap::new();
        headers.insert("X-Api-Key".to_string(), "secret".to_string());
        headers.insert("Authorization".to_string(), "Bearer tok".to_string());
        let options = ProbeOptions {
            cookies: Some("session=abc".to_string()),
            referer: Some("http://files.example.org/page?secret=1".to_string()),
            headers,
            ..Default::default()
        };

        let req = apply_request_settings(
            client.get("http://files.example.org/file.bin"),
            "https://files.example.org/file.bin",
            "http://files.example.org/file.bin",
            &settings,
            &options,
        )
        .build()?;
        let h = req.headers();
        assert!(h.get("x-api-key").is_none());
        assert!(h.get(AUTHORIZATION).is_none());
        assert!(h.get(COOKIE).is_none());
        assert!(h.get(REFERER).is_none());
        Ok(())
    }

    #[tokio::test]
    async fn restricted_redirect_target_fails_closed_on_dns_error_and_skips_dns_when_proxied(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let unresolvable = Url::parse("http://nonexistent.invalid/file.bin")?;
        assert!(
            is_restricted_redirect_target(&unresolvable, false).await,
            "unproxied DNS failure must fail closed"
        );
        assert!(
            !is_restricted_redirect_target(&unresolvable, true).await,
            "proxied redirect must skip local DNS lookup"
        );

        let literal_private = Url::parse("http://169.254.169.254/latest/meta-data")?;
        assert!(is_restricted_redirect_target(&literal_private, true).await);
        let literal_localhost = Url::parse("http://localhost/admin")?;
        assert!(is_restricted_redirect_target(&literal_localhost, true).await);
        Ok(())
    }

    #[tokio::test]
    async fn validating_dns_resolver_blocks_dns_rebinding_at_connect_time(
    ) -> Result<(), Box<dyn std::error::Error>> {
        use std::sync::atomic::{AtomicUsize, Ordering};

        // Direct unit check of validate_resolved_addrs for public vs restricted and mixed responses.
        let public = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)), 0);
        let cgnat = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(100, 64, 0, 1)), 0);
        let loopback = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
        assert_eq!(
            validate_resolved_addrs("rebind.example", [public])?,
            vec![public]
        );
        assert!(validate_resolved_addrs("rebind.example", [loopback]).is_err());
        assert!(validate_resolved_addrs("rebind.example", [public, cgnat]).is_err());
        assert!(validate_resolved_addrs("localhost", [loopback]).is_ok());

        struct RebindResolver {
            calls: Arc<AtomicUsize>,
            rebind_addr: SocketAddr,
        }

        impl Resolve for RebindResolver {
            fn resolve(&self, _name: Name) -> Resolving {
                self.calls.fetch_add(1, Ordering::SeqCst);
                let addr = self.rebind_addr;
                Box::pin(async move {
                    let iter: Addrs = Box::new(std::iter::once(addr));
                    Ok(iter)
                })
            }
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let local_addr = listener.local_addr()?;
        let accepted = Arc::new(AtomicUsize::new(0));
        let accepted_task = Arc::clone(&accepted);
        let accept_handle = tokio::spawn(async move {
            while listener.accept().await.is_ok() {
                accepted_task.fetch_add(1, Ordering::SeqCst);
            }
        });

        let dns_calls = Arc::new(AtomicUsize::new(0));
        let mock = Arc::new(RebindResolver {
            calls: Arc::clone(&dns_calls),
            rebind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        });
        let client = Client::builder()
            .dns_resolver(Arc::new(ValidatingDnsResolver::with_inner(mock)))
            .build()?;

        let res = client
            .get(format!(
                "http://rebind.example:{}/secret",
                local_addr.port()
            ))
            .send()
            .await;
        accept_handle.abort();

        assert!(
            res.is_err(),
            "rebound restricted IP must be rejected at connect time"
        );
        assert_eq!(dns_calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            accepted.load(Ordering::SeqCst),
            0,
            "client must never open a TCP connection to the rebound loopback address"
        );
        Ok(())
    }

    #[tokio::test]
    async fn probe_url_with_cancel_aborts_429_retry_after_promptly(
    ) -> Result<(), Box<dyn std::error::Error>> {
        use axum::response::IntoResponse;
        use axum::routing::get;
        use axum::Router;
        use std::time::Instant;

        let app = Router::new().route(
            "/rate-limited.bin",
            get(|| async {
                let mut resp = StatusCode::TOO_MANY_REQUESTS.into_response();
                resp.headers_mut()
                    .insert(RETRY_AFTER, HeaderValue::from_static("60"));
                resp
            })
            .head(|| async {
                let mut resp = StatusCode::TOO_MANY_REQUESTS.into_response();
                resp.headers_mut()
                    .insert(RETRY_AFTER, HeaderValue::from_static("60"));
                resp
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = stop_rx.await;
                })
                .await;
        });

        let (cancel_tx, cancel_rx) = watch::channel(false);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            let _ = cancel_tx.send(true);
        });

        let start = Instant::now();
        let res = probe_url_with_cancel(
            &format!("http://{addr}/rate-limited.bin"),
            &Settings::default(),
            &ProbeOptions::default(),
            cancel_rx,
        )
        .await?;
        let elapsed = start.elapsed();
        let _ = stop_tx.send(());

        assert!(res.is_none(), "probe should return Ok(None) when cancelled");
        assert!(
            elapsed < Duration::from_millis(500),
            "cancelled 429 Retry-After: 60 probe took too long: {elapsed:?}"
        );
        Ok(())
    }

    #[test]
    fn rfc5987_content_range_referer_and_probe_options_redaction() {
        assert_eq!(
            parse_content_disposition("attachment; filename*=UTF-8'en'Bob's%20report.pdf")
                .as_deref(),
            Some("Bob's report.pdf")
        );
        assert_eq!(parse_content_range_total("bytes 0-0/100"), Some(100));
        assert_eq!(parse_content_range_total("bytes */0"), Some(0));
        assert_eq!(parse_content_range_total("bytes 0-0/*"), None);
        assert_eq!(parse_content_range_total("items 0-0/100"), None);
        assert_eq!(parse_content_range_total("0-0/100"), None);

        assert_eq!(
            sanitize_referer(
                "https://alice:s3cret@example.com/dir/page?q=1#frag",
                "https://example.com/file.bin"
            )
            .as_deref(),
            Some("https://example.com/dir/page?q=1")
        );

        let mut opts = ProbeOptions {
            cookies: Some("session=topsecret".to_string()),
            ..Default::default()
        };
        opts.headers
            .insert("Authorization".to_string(), "Bearer secret-tok".to_string());
        let dbg = format!("{opts:?}");
        assert!(!dbg.contains("topsecret"));
        assert!(!dbg.contains("secret-tok"));
        assert!(dbg.contains("[REDACTED]"));
    }
}
