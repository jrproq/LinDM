use std::time::{Duration, UNIX_EPOCH};

use lindm_core::probe::{parse_retry_after, parse_retry_after_at, RetryAfter};
use lindm_core::{
    build_http_client, parse_content_disposition, validate_download_url, CoreError, ProxyAuth,
    ProxyMode, Settings, SpawnMode, TlsBackend,
};

#[test]
fn url_validation_accepts_http_and_https_only() {
    assert!(validate_download_url("https://downloads.example.org/kali.iso").is_ok());
    assert!(validate_download_url("http://mirror.local/file.tar.gz").is_ok());

    assert!(validate_download_url("ftp://example.org/file.bin").is_err());
    assert!(validate_download_url("https://").is_err());
    assert!(validate_download_url("https://example.org/bad path").is_err());
    assert!(validate_download_url("").is_err());
}

#[test]
fn settings_validation_proxy_and_password_store() -> Result<(), CoreError> {
    let mut settings = Settings::default();
    assert_eq!(settings.tls_backend, TlsBackend::Rustls);
    assert_eq!(settings.general.max_connections, 8);
    assert_eq!(settings.general.spawn_mode, SpawnMode::AllAtOnce);
    assert_eq!(settings.general.bandwidth_limit_kbps, 0);
    assert!(
        settings.general.temp_dir.ends_with("lindm/parts"),
        "expected default temp_dir to end with lindm/parts, got {}",
        settings.general.temp_dir.display()
    );
    settings.validate()?;

    // Proxy validation and SOCKS5 client construction
    settings.proxy.mode = ProxyMode::Socks5;
    settings.proxy.host = "127.0.0.1".to_string();
    settings.proxy.port = 1080;
    settings.proxy.auth = Some(ProxyAuth {
        username: "alice".to_string(),
        password: "secret".to_string(),
    });
    settings.validate()?;
    assert_eq!(
        settings.proxy.proxy_url().as_deref(),
        Some("socks5h://127.0.0.1:1080")
    );
    let _client = build_http_client(&settings)?;

    // Invalid proxy port rejected
    settings.proxy.port = 0;
    assert!(matches!(
        settings.validate(),
        Err(CoreError::InvalidConfig {
            field: "proxy.port",
            ..
        })
    ));
    settings.proxy.mode = ProxyMode::None;

    // Force default UA behavior
    settings.general.force_default_ua = false;
    assert_eq!(
        settings.general.effective_user_agent(Some("CustomUA/2.0")),
        "CustomUA/2.0"
    );
    settings.general.force_default_ua = true;
    assert_eq!(
        settings.general.effective_user_agent(Some("CustomUA/2.0")),
        settings.general.default_ua.as_str()
    );

    // Password store specificity (exact > subdomain > none)
    settings.passwords.upsert("example.org", "root", "pw1");
    settings
        .passwords
        .upsert("dl.example.org", "mirror", "pw2");
    let exact = settings
        .passwords
        .get_for_url("https://dl.example.org/file.iso");
    assert_eq!(exact.map(|c| c.username.as_str()), Some("mirror"));
    let sub = settings
        .passwords
        .get_for_url("https://cdn.example.org/file.iso");
    assert_eq!(sub.map(|c| c.username.as_str()), Some("root"));
    assert!(settings
        .passwords
        .get_for_url("https://other.net/file.iso")
        .is_none());

    // Content-Disposition parsing (RFC 5987, quoted, path traversal sanitization)
    assert_eq!(
        parse_content_disposition(
            "attachment; filename=\"fallback.bin\"; filename*=UTF-8''kali%20linux%202026.iso"
        )
        .as_deref(),
        Some("kali linux 2026.iso")
    );
    assert_eq!(
        parse_content_disposition("attachment; filename=\"../../etc/passwd\"").as_deref(),
        Some("passwd")
    );
    assert_eq!(
        parse_content_disposition("attachment; filename=\"report;2026;final.pdf\"; size=42")
            .as_deref(),
        Some("report;2026;final.pdf")
    );
    assert_eq!(
        parse_content_disposition("attachment; filename=\".bashrc\"").as_deref(),
        Some("bashrc")
    );
    assert_eq!(parse_content_disposition("attachment; filename=\"...\""), None);

    let long_utf8 = format!("attachment; filename=\"{}.iso\"", "é".repeat(200));
    let capped = parse_content_disposition(&long_utf8);
    assert!(capped.is_some());
    if let Some(name) = capped {
        assert!(name.len() <= 255, "filename exceeded 255 bytes: {}", name.len());
        assert!(name.ends_with(".iso"));
    }

    Ok(())
}

#[test]
fn parse_retry_after_delta_seconds_http_date_clamp_and_fail_fast() {
    // Delta-seconds: basic, zero, whitespace, boundary at 120s.
    assert_eq!(parse_retry_after("0"), Some(RetryAfter::Delay(Duration::ZERO)));
    assert_eq!(parse_retry_after("5"), Some(RetryAfter::Delay(Duration::from_secs(5))));
    assert_eq!(
        parse_retry_after("  42  "),
        Some(RetryAfter::Delay(Duration::from_secs(42)))
    );
    assert_eq!(
        parse_retry_after("120"),
        Some(RetryAfter::Delay(Duration::from_secs(120)))
    );

    // Clamping: > 120s and <= 300s is accepted and clamped to 120s.
    assert_eq!(
        parse_retry_after("121"),
        Some(RetryAfter::Delay(Duration::from_secs(120)))
    );
    assert_eq!(
        parse_retry_after("300"),
        Some(RetryAfter::Delay(Duration::from_secs(120)))
    );

    // Fail-fast: > 300s (including huge/overflowing integer) returns TooLong.
    assert_eq!(
        parse_retry_after("301"),
        Some(RetryAfter::TooLong(Duration::from_secs(301)))
    );
    assert_eq!(
        parse_retry_after("3600"),
        Some(RetryAfter::TooLong(Duration::from_secs(3600)))
    );
    assert!(matches!(
        parse_retry_after("99999999999999999999999999999"),
        Some(RetryAfter::TooLong(_))
    ));

    // Invalid headers return None so callers use exponential fallback.
    for invalid in ["", "   ", "not-a-date", "-5", "+5", "12.5", "5s"] {
        assert_eq!(
            parse_retry_after(invalid),
            None,
            "expected None for invalid Retry-After `{invalid}`"
        );
    }

    // Deterministic HTTP-date parsing relative to a fixed `now` (2026-01-01 00:00:00 GMT).
    let base = UNIX_EPOCH + Duration::from_secs(1_767_225_600);
    // +15s -> Delay(15s)
    assert_eq!(
        parse_retry_after_at("Thu, 01 Jan 2026 00:00:15 GMT", base),
        Some(RetryAfter::Delay(Duration::from_secs(15)))
    );
    // +200s -> clamped to Delay(120s)
    assert_eq!(
        parse_retry_after_at("Thu, 01 Jan 2026 00:03:20 GMT", base),
        Some(RetryAfter::Delay(Duration::from_secs(120)))
    );
    // +360s -> TooLong(360s)
    assert_eq!(
        parse_retry_after_at("Thu, 01 Jan 2026 00:06:00 GMT", base),
        Some(RetryAfter::TooLong(Duration::from_secs(360)))
    );
    // Past HTTP-date -> Delay(0s)
    assert_eq!(
        parse_retry_after_at("Wed, 31 Dec 2025 23:59:00 GMT", base),
        Some(RetryAfter::Delay(Duration::ZERO))
    );

    // Live wall-clock check against SystemTime::now() for a past date -> Delay(0s).
    assert_eq!(
        parse_retry_after("Wed, 21 Oct 2015 07:28:00 GMT"),
        Some(RetryAfter::Delay(Duration::ZERO))
    );
}
