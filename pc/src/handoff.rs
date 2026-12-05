use thiserror::Error;
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

#[derive(Debug, Error)]
pub enum UrlError {
    #[error("unsupported URL")]
    Invalid,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NormalizedUrl {
    pub open_url: String,
    pub position_ms: Option<u64>,
}

pub fn normalize_url(input: &str, position_ms: Option<u64>) -> Result<NormalizedUrl, UrlError> {
    let value = input.trim();
    if value.is_empty() || value.len() > 8192 {
        return Err(UrlError::Invalid);
    }
    if value.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(UrlError::Invalid);
    }

    let lower = value.to_ascii_lowercase();
    if !lower.starts_with("http://") && !lower.starts_with("https://") {
        return Err(UrlError::Invalid);
    }
    let scheme_end = lower.find("://").ok_or(UrlError::Invalid)?;
    let rest = &value[scheme_end + 3..];
    if rest.is_empty() {
        return Err(UrlError::Invalid);
    }

    let host_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..host_end];
    if authority.is_empty() {
        return Err(UrlError::Invalid);
    }
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    let host = if host_port.starts_with('[') {
        host_port
            .split_once(']')
            .map(|(host, _)| host.trim_start_matches('['))
            .unwrap_or(host_port)
    } else {
        host_port.split(':').next().unwrap_or(host_port)
    }
    .to_ascii_lowercase();
    if host.is_empty() {
        return Err(UrlError::Invalid);
    }

    let Some(position_ms) = position_ms else {
        return Ok(NormalizedUrl {
            open_url: value.to_string(),
            position_ms: None,
        });
    };
    let seconds = position_ms / 1000;

    if is_youtube_host(&host) {
        return Ok(NormalizedUrl {
            open_url: youtube_with_time(value, seconds),
            position_ms: Some(position_ms),
        });
    }
    if host == "vimeo.com" || host.ends_with(".vimeo.com") {
        let without_fragment = value.split_once('#').map(|(base, _)| base).unwrap_or(value);
        return Ok(NormalizedUrl {
            open_url: format!("{without_fragment}#t={seconds}s"),
            position_ms: Some(position_ms),
        });
    }
    if is_direct_media(value) {
        let without_fragment = value.split_once('#').map(|(base, _)| base).unwrap_or(value);
        return Ok(NormalizedUrl {
            open_url: format!("{without_fragment}#t={seconds}"),
            position_ms: Some(position_ms),
        });
    }

    Ok(NormalizedUrl {
        open_url: value.to_string(),
        position_ms: Some(position_ms),
    })
}

fn is_youtube_host(host: &str) -> bool {
    matches!(
        host,
        "youtube.com" | "www.youtube.com" | "m.youtube.com" | "music.youtube.com" | "youtu.be"
    )
}

fn youtube_with_time(value: &str, seconds: u64) -> String {
    let (before_fragment, fragment) = value
        .split_once('#')
        .map(|(base, fragment)| (base, Some(fragment)))
        .unwrap_or((value, None));
    let (base, query) = before_fragment
        .split_once('?')
        .unwrap_or((before_fragment, ""));

    let mut parameters: Vec<&str> = query
        .split('&')
        .filter(|parameter| {
            let key = parameter
                .split_once('=')
                .map(|(key, _)| key)
                .unwrap_or(parameter);
            !key.eq_ignore_ascii_case("t") && !key.eq_ignore_ascii_case("start")
        })
        .filter(|parameter| !parameter.is_empty())
        .collect();
    let time_parameter = format!("t={seconds}");
    parameters.push(&time_parameter);
    let mut output = format!("{base}?{}", parameters.join("&"));
    if let Some(fragment) = fragment {
        output.push('#');
        output.push_str(fragment);
    }
    output
}

fn is_direct_media(value: &str) -> bool {
    let before_fragment = value.split_once('#').map(|(base, _)| base).unwrap_or(value);
    let path = before_fragment
        .split_once('?')
        .map(|(base, _)| base)
        .unwrap_or(before_fragment)
        .to_ascii_lowercase();
    [".mp4", ".m4v", ".webm", ".ogg", ".ogv", ".mov"]
        .iter()
        .any(|extension| path.ends_with(extension))
}

pub fn open_in_browser(url: &str) -> Result<(), String> {
    let url = HSTRING::from(url);
    let result = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            &url,
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if result.0 as isize > 32 {
        Ok(())
    } else {
        Err(format!(
            "ShellExecuteW failed with code {}",
            result.0 as isize
        ))
    }
}

pub fn open_url(input: &str) -> Result<(), String> {
    let normalized = normalize_url(input, None).map_err(|_| "invalid URL".to_string())?;
    open_in_browser(&normalized.open_url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_dangerous_schemes() {
        assert!(normalize_url("javascript:alert(1)", None).is_err());
        assert!(normalize_url("file:///C:/Windows", None).is_err());
        assert!(normalize_url("https://example.com/a b", None).is_err());
    }

    #[test]
    fn replaces_youtube_timecode() {
        let result = normalize_url(
            "https://www.youtube.com/watch?v=abc&t=90&list=x#frag",
            Some(351_420),
        )
        .unwrap();
        assert_eq!(
            result.open_url,
            "https://www.youtube.com/watch?v=abc&list=x&t=351#frag"
        );
    }

    #[test]
    fn does_not_match_spoofed_youtube_host() {
        let result = normalize_url("https://youtube.com.evil/watch", Some(1000)).unwrap();
        assert_eq!(result.open_url, "https://youtube.com.evil/watch");
    }

    #[test]
    fn adds_vimeo_fragment() {
        let result = normalize_url("https://vimeo.com/123", Some(12_500)).unwrap();
        assert_eq!(result.open_url, "https://vimeo.com/123#t=12s");
    }
}
