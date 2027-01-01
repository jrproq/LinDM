use std::io::{Read, Write};
use std::path::Path;

use anyhow::{bail, Context};
use serde_json::{json, Value};

use crate::auth::{load_or_create_token, EXTENSION_TOKEN_FILENAME};

pub const MAX_REQUEST_BYTES: usize = 64 * 1024;
pub const MAX_RESPONSE_BYTES: usize = 1024 * 1024;

pub fn read_frame(input: &mut impl Read) -> anyhow::Result<Vec<u8>> {
    let mut prefix = [0u8; 4];
    input
        .read_exact(&mut prefix)
        .context("missing native message length prefix")?;
    let len = usize::try_from(u32::from_ne_bytes(prefix))?;
    if len > MAX_REQUEST_BYTES {
        bail!("native message exceeds {MAX_REQUEST_BYTES} bytes");
    }
    let mut payload = vec![0u8; len];
    input
        .read_exact(&mut payload)
        .context("truncated native message payload")?;
    Ok(payload)
}

pub fn write_frame(output: &mut impl Write, message: &Value) -> anyhow::Result<()> {
    let payload = serde_json::to_vec(message)?;
    if payload.len() >= MAX_RESPONSE_BYTES {
        bail!("native response exceeds {MAX_RESPONSE_BYTES} bytes");
    }
    output.write_all(&u32::try_from(payload.len())?.to_ne_bytes())?;
    output.write_all(&payload)?;
    output.flush()?;
    Ok(())
}

fn extension_token_for(
    config_dir: &Path,
    input: &mut impl Read,
) -> Result<String, (anyhow::Error, &'static str)> {
    let payload = read_frame(input).map_err(|err| (err, "invalid native message frame"))?;
    let request: Value = serde_json::from_slice(&payload)
        .context("native message is not valid JSON")
        .map_err(|err| (err, "native message is not valid JSON"))?;
    match request.get("type").and_then(Value::as_str) {
        Some("get_token") => load_or_create_token(&config_dir.join(EXTENSION_TOKEN_FILENAME))
            .map_err(|err| (err, "failed to load extension token")),
        _ => Err((
            anyhow::anyhow!("unsupported native message request"),
            "unsupported native message request",
        )),
    }
}

pub fn run_native_host(
    config_dir: &Path,
    input: &mut impl Read,
    output: &mut impl Write,
) -> anyhow::Result<()> {
    match extension_token_for(config_dir, input) {
        Ok(token) => write_frame(output, &json!({ "ok": true, "token": token })),
        Err((err, public_error)) => {
            write_frame(output, &json!({ "ok": false, "error": public_error }))?;
            Err(err)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::AUTH_TOKEN_FILENAME;

    fn frame(payload: &[u8]) -> Vec<u8> {
        let mut out = (payload.len() as u32).to_ne_bytes().to_vec();
        out.extend_from_slice(payload);
        out
    }

    fn decode(output: &[u8]) -> anyhow::Result<Value> {
        let payload = read_frame(&mut &output[..])?;
        assert_eq!(payload.len() + 4, output.len());
        Ok(serde_json::from_slice(&payload)?)
    }

    #[test]
    fn frames_use_native_endian_u32_prefix() -> anyhow::Result<()> {
        let mut out = Vec::new();
        write_frame(&mut out, &json!({ "a": 1 }))?;
        assert_eq!(&out[..4], &7u32.to_ne_bytes());
        assert_eq!(&out[4..], br#"{"a":1}"#);
        assert_eq!(read_frame(&mut &frame(b"{}")[..])?, b"{}");
        Ok(())
    }

    #[test]
    fn rejects_oversized_truncated_and_empty_input() {
        let oversized = ((MAX_REQUEST_BYTES + 1) as u32).to_ne_bytes();
        assert!(read_frame(&mut &oversized[..]).is_err());
        let mut truncated = 10u32.to_ne_bytes().to_vec();
        truncated.extend_from_slice(b"{}");
        assert!(read_frame(&mut &truncated[..]).is_err());
        assert!(read_frame(&mut &[1u8, 0][..]).is_err());
        assert!(read_frame(&mut &[][..]).is_err());
        let huge = json!({ "pad": "x".repeat(MAX_RESPONSE_BYTES) });
        assert!(write_frame(&mut Vec::new(), &huge).is_err());
    }

    #[test]
    fn malformed_and_unknown_requests_answer_ok_false() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        for input in [frame(b"not json"), frame(br#"{"type":"nope"}"#), Vec::new()] {
            let mut out = Vec::new();
            assert!(run_native_host(dir.path(), &mut &input[..], &mut out).is_err());
            let reply = decode(&out)?;
            assert_eq!(reply["ok"], false);
            assert!(reply["error"].as_str().is_some_and(|e| !e.is_empty()));
            assert!(reply.get("token").is_none());
        }
        assert!(!dir.path().join(EXTENSION_TOKEN_FILENAME).exists());
        Ok(())
    }

    #[test]
    fn get_token_returns_extension_token_never_master() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let config_dir = dir.path().join("rustdownload");
        let master = load_or_create_token(&config_dir.join(AUTH_TOKEN_FILENAME))?;
        let mut out = Vec::new();
        run_native_host(
            &config_dir,
            &mut &frame(br#"{"type":"get_token"}"#)[..],
            &mut out,
        )?;
        let reply = decode(&out)?;
        assert_eq!(reply["ok"], true);
        let token = reply["token"].as_str().unwrap_or_default();
        let ext_path = config_dir.join(EXTENSION_TOKEN_FILENAME);
        assert_eq!(token, std::fs::read_to_string(&ext_path)?.trim());
        assert_eq!(token.len(), 64);
        assert_ne!(token, master);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&ext_path)?.permissions().mode() & 0o777,
                0o600
            );
        }
        Ok(())
    }

    #[test]
    fn io_failure_does_not_leak_filesystem_path_in_wire_error() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let blocker = dir.path().join("not-a-dir-secret-path");
        std::fs::write(&blocker, b"file")?;
        let mut out = Vec::new();
        assert!(run_native_host(
            &blocker,
            &mut &frame(br#"{"type":"get_token"}"#)[..],
            &mut out
        )
        .is_err());
        let reply = decode(&out)?;
        assert_eq!(reply["ok"], false);
        assert_eq!(reply["error"], "failed to load extension token");
        assert!(reply.get("token").is_none());
        Ok(())
    }
}
