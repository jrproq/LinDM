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

    // Password store: HTTPS-only, exact-host default, explicit *. wildcard specificity.
    settings.passwords.upsert("example.org", "apex", "pw0");
    settings.passwords.upsert("*.example.org", "root", "pw1");
    settings
        .passwords
        .upsert("dl.example.org", "mirror", "pw2");
    assert_eq!(
        settings
            .passwords
            .get_for_url("https://example.org/file.iso")
            .map(|c| c.username.as_str()),
        Some("apex")
    );
    assert_eq!(
        settings
            .passwords
            .get_for_url("https://dl.example.org/file.iso")
            .map(|c| c.username.as_str()),
        Some("mirror")
    );
    assert_eq!(
        settings
            .passwords
            .get_for_url("https://cdn.example.org/file.iso")
            .map(|c| c.username.as_str()),
        Some("root")
    );
    // Plain HTTP must never receive Basic Auth credentials.
    assert!(settings
        .passwords
        .get_for_url("http://dl.example.org/file.iso")
        .is_none());
    assert!(settings
        .passwords
        .get_for_url("http://cdn.example.org/file.iso")
        .is_none());
    // Exact entry without *. must NOT implicitly match subdomains.
    settings.passwords.upsert("strict.net", "exactonly", "pw3");
    assert!(settings
        .passwords
        .get_for_url("https://sub.strict.net/file.iso")
        .is_none());
    assert!(settings
        .passwords
        .get_for_url("https://other.net/file.iso")
        .is_none());
    // Bare wildcard pattern is invalid.
    let mut bad_pw = settings.clone();
    bad_pw.passwords.upsert("*.", "bad", "pw");
    assert!(matches!(
        bad_pw.validate(),
        Err(CoreError::InvalidConfig {
            field: "passwords.entries",
            ..
        })
    ));

    // Content-Disposition parsing (RFC 5987, quoted, path traversal & BiDi sanitization)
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
    assert_eq!(
        parse_content_disposition(
            "attachment; filename=\"\u{FEFF}invoice\u{202E}fdp.exe\u{2066}\u{061C}\u{200B}\""
        )
        .as_deref(),
        Some("invoicefdp.exe")
    );
    assert_eq!(
        parse_content_disposition("attachment; filename=\"\u{202E}\u{200B}\u{FEFF}\""),
        None
    );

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

    // Deterministic HTTP-date parsing relative to 2026-01-01 00:00:00 GMT.
    let base = UNIX_EPOCH + Duration::from_secs(1_767_225_600);
    assert_eq!(
        parse_retry_after_at("Thu, 01 Jan 2026 00:00:15 GMT", base),
        Some(RetryAfter::Delay(Duration::from_secs(15)))
    );
    assert_eq!(
        parse_retry_after_at("Thu, 01 Jan 2026 00:03:20 GMT", base),
        Some(RetryAfter::Delay(Duration::from_secs(120)))
    );
    assert_eq!(
        parse_retry_after_at("Thu, 01 Jan 2026 00:06:00 GMT", base),
        Some(RetryAfter::TooLong(Duration::from_secs(360)))
    );
    assert_eq!(
        parse_retry_after_at("Wed, 31 Dec 2025 23:59:00 GMT", base),
        Some(RetryAfter::Delay(Duration::ZERO))
    );
    assert_eq!(
        parse_retry_after("Wed, 21 Oct 2015 07:28:00 GMT"),
        Some(RetryAfter::Delay(Duration::ZERO))
    );
}
