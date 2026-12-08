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
