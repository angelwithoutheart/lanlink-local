#[cfg(test)]
use base64::{engine::general_purpose::STANDARD, Engine as _};
#[cfg(test)]
use sha2::{Digest, Sha256};

/// Stable Chromium ID derived from the RSA SPKI key in the Chrome manifest.
pub const CHROME_EXTENSION_ID: &str = "lkkinnknbimnkdlimlglkpclhlpbmdfi";
/// Permanent Gecko add-on ID used by Zen/Firefox.
pub const GECKO_EXTENSION_ID: &str = "lanlink@local.dev";

#[cfg(test)]
const CHROME_MANIFEST_KEY: &str = "MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAxIE/qHktRlFzsxV3jfYr+iIFrk5NUvX/8TNGEXxlKLp2dDMLw1v/LvuWziS0/vEO4cZkh+d3mIDF1uohZ05vz3y5x8FvjgSscOdgQH4Xy2ZxQdEEcNQRPJDKinPTbzTB7X47/HKBqK/kIP2WdFyI2eiNjjR6an4gDmropGZ8uCA/eNKSp4zHXMb/r711PayPqZmrnDB4YCWO7IandwTnjxMy1GZLSeSqQHCUjHI0GxfbCaWcCJK/x1q334Vk0X2nDE0mz4I9v4ROxUQQPdmkaoWu/Yt20BE1VZqLoPrvlgredEEsIx4ILQtXxehzIhR0q9+Xpy7aTG5gxkkcMlwnWQIDAQAB";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrowserFamily {
    Chromium,
    Gecko,
}

pub fn extension_family(extension_id: &str) -> Option<BrowserFamily> {
    if extension_id == CHROME_EXTENSION_ID {
        Some(BrowserFamily::Chromium)
    } else if extension_id == GECKO_EXTENSION_ID {
        Some(BrowserFamily::Gecko)
    } else {
        None
    }
}

pub fn allowed_extension_id(extension_id: &str) -> bool {
    extension_family(extension_id).is_some()
}

/// Chromium maps the first 128 bits of SHA-256(SPKI) to `a`..`p`.
#[cfg(test)]
pub fn chrome_id_from_key(key: &str) -> Option<String> {
    let der = STANDARD.decode(key.trim()).ok()?;
    let digest = Sha256::digest(&der);
    let mut id = String::with_capacity(32);
    for byte in &digest[..16] {
        id.push((b'a' + (byte >> 4)) as char);
        id.push((b'a' + (byte & 0x0f)) as char);
    }
    Some(id)
}

pub fn is_chrome_extension_origin(origin: &str) -> bool {
    origin
        .strip_prefix("chrome-extension://")
        .is_some_and(|id| id == CHROME_EXTENSION_ID)
}

pub fn is_moz_extension_origin(origin: &str) -> bool {
    origin
        .strip_prefix("moz-extension://")
        .is_some_and(is_canonical_uuid)
}

pub fn is_page_origin(origin: &str) -> bool {
    let Some(rest) = origin
        .strip_prefix("http://")
        .or_else(|| origin.strip_prefix("https://"))
    else {
        return false;
    };
    if rest.is_empty()
        || rest.len() > 2048
        || rest
            .bytes()
            .any(|byte| byte.is_ascii_whitespace() || byte.is_ascii_control())
        || rest.contains(['/', '?', '#', '@'])
    {
        return false;
    }
    if let Some(ipv6) = rest.strip_prefix('[') {
        let Some((host, after)) = ipv6.split_once(']') else {
            return false;
        };
        if host.is_empty() {
            return false;
        }
        return match after.strip_prefix(':') {
            Some(port) => !port.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit()),
            None => after.is_empty(),
        };
    }
    let (host, port) = match rest.rsplit_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (rest, None),
    };
    if host.is_empty() || host.contains(':') {
        return false;
    }
    match port {
        Some(port) => !port.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit()),
        None => true,
    }
}

/// Strict canonical UUID shape used by Gecko `moz-extension://` origins.
fn is_canonical_uuid(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    for (index, byte) in bytes.iter().enumerate() {
        match index {
            8 | 13 | 18 | 23 => {
                if *byte != b'-' {
                    return false;
                }
            }
            _ => {
                if !byte.is_ascii_hexdigit() {
                    return false;
                }
            }
        }
    }
    value != "00000000-0000-0000-0000-000000000000"
}

/// Actual (non-preflight) request CORS policy.
///
/// Chrome uses an exact extension origin. Gecko always sends a per-profile
/// `moz-extension://<uuid>` origin. A page origin is allowed only for the Gecko
/// extension and only together with a valid bearer token.
pub fn actual_origin_allowed(origin: &str, extension_id: Option<&str>, token_valid: bool) -> bool {
    if is_chrome_extension_origin(origin) {
        return true;
    }
    if is_moz_extension_origin(origin) {
        return extension_id == Some(GECKO_EXTENSION_ID);
    }
    if is_page_origin(origin) {
        return token_valid && extension_id == Some(GECKO_EXTENSION_ID);
    }
    false
}

/// Preflight cannot carry values of custom headers or `Authorization`.
/// Gecko preflight is therefore matched by a strict `moz-extension://<uuid>`
/// origin; the actual request still must carry the Gecko extension ID header.
pub fn preflight_origin_allowed(origin: &str, requested_headers: Option<&str>) -> bool {
    if is_chrome_extension_origin(origin) {
        return true;
    }
    if is_moz_extension_origin(origin) {
        return true;
    }
    if is_page_origin(origin) {
        // Preflight не передаёт значения кастомных заголовков, поэтому
        // X-LanLink-Extension-Id здесь проверять нельзя. Фактический запрос
        // всё равно обязан принести Gecko ID и валидный Bearer-токен.
        let headers = requested_headers.unwrap_or_default();
        let asks_for_extension_id = headers
            .split(',')
            .any(|header| header.trim().eq_ignore_ascii_case("x-lanlink-extension-id"));
        let asks_for_auth = headers
            .split(',')
            .any(|header| header.trim().eq_ignore_ascii_case("authorization"));
        return asks_for_extension_id && asks_for_auth;
    }
    false
}

/// Registration must come from the extension itself, never from a web page.
pub fn register_origin_matches(origin: &str, extension_id: &str) -> bool {
    match extension_family(extension_id) {
        Some(BrowserFamily::Chromium) => is_chrome_extension_origin(origin),
        Some(BrowserFamily::Gecko) => is_moz_extension_origin(origin),
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn rsa_key_matches_chrome_id_and_manifest() {
        assert_eq!(
            chrome_id_from_key(CHROME_MANIFEST_KEY).as_deref(),
            Some(CHROME_EXTENSION_ID)
        );
        let manifest = fs::read_to_string("../extension/manifests/manifest.chrome.json")
            .expect("read Chrome manifest");
        let value: serde_json::Value =
            serde_json::from_str(&manifest).expect("parse Chrome manifest");
        assert_eq!(value["key"].as_str(), Some(CHROME_MANIFEST_KEY));
    }

    #[test]
    fn chrome_origin_must_match_exact_extension_id() {
        assert!(is_chrome_extension_origin(
            "chrome-extension://lkkinnknbimnkdlimlglkpclhlpbmdfi"
        ));
        assert!(!is_chrome_extension_origin(
            "chrome-extension://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        ));
        assert!(actual_origin_allowed(
            "chrome-extension://lkkinnknbimnkdlimlglkpclhlpbmdfi",
            Some(CHROME_EXTENSION_ID),
            false
        ));
        assert!(preflight_origin_allowed(
            "chrome-extension://lkkinnknbimnkdlimlglkpclhlpbmdfi",
            None
        ));
    }

    #[test]
    fn zen_origin_requires_gecko_id_and_valid_uuid() {
        let origin = "moz-extension://0f8f0d0e-4a6f-4d89-9b7c-4c3c2f4f5a6b";
        assert!(is_moz_extension_origin(origin));
        assert!(actual_origin_allowed(
            origin,
            Some(GECKO_EXTENSION_ID),
            false
        ));
        // Preflight has no custom header values; a valid Gecko origin is enough.
        assert!(preflight_origin_allowed(origin, None));
        assert!(!actual_origin_allowed(
            origin,
            Some(CHROME_EXTENSION_ID),
            true
        ));
        assert!(!is_moz_extension_origin(
            "moz-extension://0f8f0d0e4a6f4d899b7c4c3c2f4f5a6b"
        ));
        assert!(!is_moz_extension_origin(
            "moz-extension://0f8f0d0e-4a6f-4d89-9b7c-4c3c2f4f5a6b/extra"
        ));
    }

    #[test]
    fn page_origin_requires_valid_token_for_actual_request() {
        let origin = "https://example.com";
        assert!(is_page_origin(origin));
        assert!(!actual_origin_allowed(
            origin,
            Some(GECKO_EXTENSION_ID),
            false
        ));
        assert!(actual_origin_allowed(
            origin,
            Some(GECKO_EXTENSION_ID),
            true
        ));
        assert!(!actual_origin_allowed(
            origin,
            Some(CHROME_EXTENSION_ID),
            true
        ));
        // Значение X-LanLink-Extension-Id в preflight недоступно; достаточно,
        // чтобы браузер запросил и Authorization, и сам заголовок.
        assert!(preflight_origin_allowed(
            origin,
            Some("content-type, authorization, x-lanlink-extension-id")
        ));
        assert!(!preflight_origin_allowed(
            origin,
            Some("content-type, authorization")
        ));
    }

    #[test]
    fn register_rejects_web_page_origin() {
        assert!(register_origin_matches(
            "chrome-extension://lkkinnknbimnkdlimlglkpclhlpbmdfi",
            CHROME_EXTENSION_ID
        ));
        assert!(register_origin_matches(
            "moz-extension://0f8f0d0e-4a6f-4d89-9b7c-4c3c2f4f5a6b",
            GECKO_EXTENSION_ID
        ));
        assert!(!register_origin_matches(
            "https://example.com",
            GECKO_EXTENSION_ID
        ));
    }
}
