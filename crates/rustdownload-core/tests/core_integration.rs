use std::time::{Duration, UNIX_EPOCH};

use rustdownload_core::engine::format_zone_identifier_payload;
use rustdownload_core::probe::{parse_retry_after, parse_retry_after_at, RetryAfter};
use rustdownload_core::{
    build_http_client, parse_content_disposition, sanitize_filename, validate_download_url,
    CoreError, ProxyAuth, ProxyMode, Settings, SpawnMode,
};

#[test]
fn url_validation_accepts_http_and_https_only() {
    assert!(validate_download_url("https://downloads.example.org/kali.iso").is_ok());
    assert!(validate_download_url("http://mirror.local/file.tar.gz").is_ok());

    assert!(validate_download_url("ftp://example.org/file.bin").is_err());
    assert!(validate_download_url("https://").is_err());
    assert!(validate_download_url("https://example.org/bad path").is_err());
    assert!(validate_download_url("").is_err());
    assert!(validate_download_url("https://#frag").is_err());
    assert!(validate_download_url("https://user:pass@").is_err());
    assert!(validate_download_url("https://example.com:999999").is_err());
    assert!(validate_download_url("https://[invalid").is_err());
    assert!(validate_download_url("https://example.com/\x00").is_err());
    assert!(validate_download_url("https://example.com/a\nb").is_err());
}

#[test]
fn settings_validation_proxy_and_password_store() -> Result<(), CoreError> {
    let mut settings = Settings::default();
    assert_eq!(settings.general.max_connections, 8);
    assert_eq!(settings.general.spawn_mode, SpawnMode::AllAtOnce);
    assert_eq!(settings.general.bandwidth_limit_kbps, 0);
    let expected_temp_suffix = std::path::Path::new("rustdownload").join("parts");
    assert!(
        settings.general.temp_dir.ends_with(&expected_temp_suffix),
        "expected default temp_dir to end with {}, got {}",
        expected_temp_suffix.display(),
        settings.general.temp_dir.display()
    );
    settings.validate()?;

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

    settings.proxy.port = 0;
    assert!(matches!(
        settings.validate(),
        Err(CoreError::InvalidConfig {
            field: "proxy.port",
            ..
        })
    ));
    settings.proxy.mode = ProxyMode::None;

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

    settings.passwords.upsert("example.org", "apex", "pw0");
    settings.passwords.upsert("*.example.org", "root", "pw1");
    settings.passwords.upsert("dl.example.org", "mirror", "pw2");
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

    assert!(settings
        .passwords
        .get_for_url("http://dl.example.org/file.iso")
        .is_none());
    assert!(settings
        .passwords
        .get_for_url("http://cdn.example.org/file.iso")
        .is_none());

    settings.passwords.upsert("strict.net", "exactonly", "pw3");
    assert!(settings
        .passwords
        .get_for_url("https://sub.strict.net/file.iso")
        .is_none());
    assert!(settings
        .passwords
        .get_for_url("https://other.net/file.iso")
        .is_none());

    let mut bad_pw = settings.clone();
    bad_pw.passwords.upsert("*.", "bad", "pw");
    assert!(matches!(
        bad_pw.validate(),
        Err(CoreError::InvalidConfig {
            field: "passwords.entries",
            ..
        })
    ));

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
    assert_eq!(
        parse_content_disposition("attachment; filename=\"...\""),
        None
    );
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
        assert!(
            name.len() <= 255,
            "filename exceeded 255 bytes: {}",
            name.len()
        );
        assert!(name.ends_with(".iso"));
    }

    Ok(())
}

#[test]
fn parse_retry_after_delta_seconds_http_date_clamp_and_fail_fast() {
    assert_eq!(
        parse_retry_after("0"),
        Some(RetryAfter::Delay(Duration::ZERO))
    );
    assert_eq!(
        parse_retry_after("5"),
        Some(RetryAfter::Delay(Duration::from_secs(5)))
    );
    assert_eq!(
        parse_retry_after("  42  "),
        Some(RetryAfter::Delay(Duration::from_secs(42)))
    );
    assert_eq!(
        parse_retry_after("120"),
        Some(RetryAfter::Delay(Duration::from_secs(120)))
    );

    assert_eq!(
        parse_retry_after("121"),
        Some(RetryAfter::Delay(Duration::from_secs(120)))
    );
    assert_eq!(
        parse_retry_after("300"),
        Some(RetryAfter::Delay(Duration::from_secs(120)))
    );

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

    for invalid in ["", "   ", "not-a-date", "-5", "+5", "12.5", "5s"] {
        assert_eq!(
            parse_retry_after(invalid),
            None,
            "expected None for invalid Retry-After `{invalid}`"
        );
    }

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

#[test]
fn windows_filename_sanitization_and_motw_payload() {
    assert_eq!(
        sanitize_filename("a<b>c:d\"e|f?g*h.txt").as_deref(),
        Some("abcdefgh.txt")
    );
    assert_eq!(
        sanitize_filename("safe\x00\x01\x1Fname.bin").as_deref(),
        Some("safename.bin")
    );
    assert_eq!(
        sanitize_filename("report.txt...   ").as_deref(),
        Some("report.txt")
    );
    assert_eq!(sanitize_filename("name. . ").as_deref(), Some("name"));
    assert_eq!(sanitize_filename("<>:\"|?*"), None);
    assert_eq!(sanitize_filename("\x00\x07\x1F"), None);

    for (raw, expected) in [
        ("CON", "_CON"),
        ("con", "_con"),
        ("PRN", "_PRN"),
        ("AUX", "_AUX"),
        ("NUL", "_NUL"),
        ("NUL.txt", "_NUL.txt"),
        ("con.tar.gz", "_con.tar.gz"),
        ("COM1.tar.gz", "_COM1.tar.gz"),
        ("COM9.bin", "_COM9.bin"),
        ("COM\u{00B9}", "_COM\u{00B9}"),
        ("com\u{00B2}", "_com\u{00B2}"),
        ("COM\u{00B3}.txt", "_COM\u{00B3}.txt"),
        ("LPT1", "_LPT1"),
        ("lpt9.zip", "_lpt9.zip"),
        ("LPT\u{00B9}", "_LPT\u{00B9}"),
        ("LPT\u{00B3}.exe", "_LPT\u{00B3}.exe"),
        ("CON .txt", "_CON .txt"),
        (".NUL", "_NUL"),
    ] {
        assert_eq!(
            sanitize_filename(raw).as_deref(),
            Some(expected),
            "reserved name mismatch for `{raw}`"
        );
    }

    for safe in ["CONSOLE.txt", "NULL.bin", "COM10.txt", "MYNUL.txt"] {
        assert_eq!(sanitize_filename(safe).as_deref(), Some(safe));
    }

    let long_ascii = format!("{}.tar.gz", "a".repeat(300));
    let truncated = sanitize_filename(&long_ascii);
    assert!(truncated.is_some());
    if let Some(name) = truncated {
        assert!(name.len() <= 160, "too long: {}", name.len());
        assert!(name.ends_with(".gz"));
        assert!(!name.ends_with('.') && !name.ends_with(' '));
    }

    let motw = format_zone_identifier_payload(
        "https://user:pass@cdn.example.org/app.exe\r\nZoneId=0",
        Some("https://example.org/download\nHostUrl=evil"),
    );
    assert!(motw.starts_with("[ZoneTransfer]\r\nZoneId=3\r\n"));
    assert!(motw.contains("HostUrl=https://cdn.example.org/app.exeZoneId=0\r\n"));
    assert!(motw.contains("ReferrerUrl=https://example.org/downloadHostUrl=evil\r\n"));
    assert!(!motw.contains("user:pass"));
    assert_eq!(
        motw.lines()
            .filter(|line| line.starts_with("ZoneId="))
            .count(),
        1
    );
    assert_eq!(motw.lines().count(), 4);

    let malformed_motw = format_zone_identifier_payload(
        "https://user:secret@bad host/app.exe",
        Some("file:///etc/passwd"),
    );
    assert_eq!(malformed_motw, "[ZoneTransfer]\r\nZoneId=3\r\n");
    assert!(!malformed_motw.contains("secret"));

    let huge_url = format!("https://example.org/{}", "a".repeat(3000));
    let huge_motw = format_zone_identifier_payload(&huge_url, None);
    assert_eq!(huge_motw, "[ZoneTransfer]\r\nZoneId=3\r\n");

    assert!(rustdownload_core::is_ignored_custom_header("User-Agent"));
    assert!(rustdownload_core::is_ignored_custom_header("Cookie"));
    assert!(rustdownload_core::is_ignored_custom_header("Host"));
    assert!(rustdownload_core::is_ignored_custom_header(
        "bad header\r\n"
    ));
    assert!(!rustdownload_core::is_ignored_custom_header("X-Api-Key"));
    assert!(!rustdownload_core::is_ignored_custom_header(
        "Authorization"
    ));
}
