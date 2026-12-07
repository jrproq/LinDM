use lindm_core::{
    build_http_client, decode_command, decode_response, encode_command, encode_response,
    parse_content_disposition, validate_download_url, CoreError, DaemonCommand, DaemonResponse,
    DownloadConfig, DownloadRequest, DownloadStatus, ProxyAuth, ProxyMode, Settings, SpawnMode,
    TlsBackend, PROTOCOL_VERSION,
};

#[test]
fn default_config_uses_rustls_and_is_valid() -> Result<(), CoreError> {
    let cfg = DownloadConfig::default();
    assert_eq!(cfg.tls_backend, TlsBackend::Rustls);
    cfg.validate()?;
    Ok(())
}

#[test]
fn invalid_config_values_are_rejected() {
    let zero_concurrency = DownloadConfig {
        max_concurrent_downloads: 0,
        ..DownloadConfig::default()
    };
    assert!(matches!(
        zero_concurrency.validate(),
        Err(CoreError::InvalidConfig {
            field: "max_concurrent_downloads",
            ..
        })
    ));

    let too_many_segments = DownloadConfig {
        segments_per_download: 64,
        ..DownloadConfig::default()
    };
    assert!(matches!(
        too_many_segments.validate(),
        Err(CoreError::InvalidConfig {
            field: "segments_per_download",
            ..
        })
    ));
}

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
fn protocol_command_and_response_roundtrip() -> Result<(), CoreError> {
    let command = DaemonCommand::Enqueue(DownloadRequest {
        url: "https://example.org/archive.tar.zst".to_string(),
        filename: Some("archive.tar.zst".to_string()),
        referer: Some("https://example.org/downloads".to_string()),
    });

    let encoded_cmd = encode_command(&command)?;
    let decoded_cmd = decode_command(&encoded_cmd)?;
    assert_eq!(decoded_cmd, command);

    let response = DaemonResponse::Status {
        id: "dl-1".to_string(),
        status: DownloadStatus::Queued,
    };
    let encoded_resp = encode_response(&response)?;
    let decoded_resp = decode_response(&encoded_resp)?;
    assert_eq!(decoded_resp, response);

    let pong = DaemonResponse::Pong {
        version: PROTOCOL_VERSION,
    };
    assert_eq!(decode_response(&encode_response(&pong)?)?, pong);
    Ok(())
}

#[test]
fn settings_validation_proxy_and_password_store() -> Result<(), CoreError> {
    let mut settings = Settings::default();
    assert_eq!(settings.general.max_connections, 8);
    assert_eq!(settings.general.spawn_mode, SpawnMode::AllAtOnce);
    assert_eq!(settings.general.bandwidth_limit_kbps, 0);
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

    Ok(())
}
