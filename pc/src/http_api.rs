use crate::browser_ext;
use crate::handoff;
use crate::hub::{ExtensionError, Hub, QueueError};
use crate::model::{Delivery, PendingTask};
use crate::protocol;
use serde_json::{json, Value};
use std::io::{self, Read};
use std::sync::Arc;
use std::thread;
use tiny_http::{Header, Method, Request, Response, Server, StatusCode};

pub const HTTP_ADDR: &str = "127.0.0.1:47821";
const MAX_BODY: usize = 16 * 1024;
const EXTENSION_HEADER: &str = "x-lanlink-extension-id";

pub fn spawn(hub: Arc<Hub>) -> io::Result<()> {
    let server = Server::http(HTTP_ADDR)
        .map_err(|error| io::Error::new(io::ErrorKind::AddrInUse, error.to_string()))?;
    thread::Builder::new()
        .name("lanlink-http".to_string())
        .spawn(move || {
            crate::logging::info("HTTP API listening on 127.0.0.1:47821");
            for request in server.incoming_requests() {
                handle(request, &hub);
            }
        })
        .map(|_| ())
        .map_err(io::Error::other)
}

fn handle(request: Request, hub: &Hub) {
    if !request
        .remote_addr()
        .is_some_and(|address| address.ip().is_loopback())
    {
        respond_error(request, 403, "forbidden", "Loopback connections only", None);
        return;
    }
    if !host_allowed(&request) {
        respond_error(request, 400, "bad_request", "Unexpected Host header", None);
        return;
    }

    let origin = header_value(&request, "origin");
    let extension_id = header_value(&request, EXTENSION_HEADER);
    let path = request.url().split('?').next().unwrap_or("/").to_string();
    let method = request.method().clone();

    if method == Method::Options {
        let requested_headers = header_value(&request, "access-control-request-headers");
        let cors_origin = preflight_cors_origin(
            origin.as_deref(),
            extension_id.as_deref(),
            requested_headers.as_deref(),
        );
        respond_preflight(request, cors_origin.as_deref());
        return;
    }

    let token_valid = bearer_token(&request)
        .as_deref()
        .is_some_and(|token| hub.extension_token_matches(token));
    let cors_origin = actual_cors_origin(origin.as_deref(), extension_id.as_deref(), token_valid);

    match (&method, path.as_str()) {
        (Method::Get, "/v1/health") => {
            let response = json!({
                "ok": true,
                "pc_id": hub.pc_id(),
                "pc_name": hub.pc_name(),
                "paired": hub.is_paired(),
                "proto": protocol::PROTO_VERSION
            });
            respond_json(request, 200, response, cors_origin.as_deref());
        }
        (Method::Post, "/v1/extension/register") => {
            handle_register(
                request,
                hub,
                cors_origin.as_deref(),
                origin.as_deref(),
                extension_id.as_deref(),
            );
        }
        (Method::Post, "/v1/handoff/to-phone") => {
            handle_handoff(request, hub, cors_origin.as_deref());
        }
        (_, "/v1/extension/register") | (_, "/v1/handoff/to-phone") => {
            respond_error(
                request,
                405,
                "bad_request",
                "Method not allowed",
                cors_origin.as_deref(),
            );
        }
        _ => {
            respond_error(
                request,
                404,
                "bad_request",
                "Unknown endpoint",
                cors_origin.as_deref(),
            );
        }
    }
}

fn actual_cors_origin(
    origin: Option<&str>,
    extension_id: Option<&str>,
    token_valid: bool,
) -> Option<String> {
    origin
        .filter(|value| browser_ext::actual_origin_allowed(value, extension_id, token_valid))
        .map(ToString::to_string)
}

fn preflight_cors_origin(
    origin: Option<&str>,
    extension_id: Option<&str>,
    requested_headers: Option<&str>,
) -> Option<String> {
    origin
        .filter(|value| {
            browser_ext::preflight_origin_allowed(value, extension_id, requested_headers)
        })
        .map(ToString::to_string)
}

fn handle_register(
    mut request: Request,
    hub: &Hub,
    cors_origin: Option<&str>,
    origin: Option<&str>,
    extension_id: Option<&str>,
) {
    let Some(extension_id) = extension_id else {
        respond_error(
            request,
            403,
            "unauthorized",
            "Missing extension id",
            cors_origin,
        );
        return;
    };
    if !browser_ext::allowed_extension_id(extension_id) {
        respond_error(
            request,
            403,
            "unauthorized",
            "Unknown extension ID",
            cors_origin,
        );
        return;
    }
    if let Some(origin) = origin {
        if !browser_ext::register_origin_matches(origin, extension_id) {
            respond_error(
                request,
                403,
                "unauthorized",
                "Extension ID does not match Origin",
                cors_origin,
            );
            return;
        }
    }
    let body = match read_body(&mut request) {
        Ok(body) => body,
        Err(()) => {
            respond_error(
                request,
                413,
                "payload_too_large",
                "Request body exceeds 16 KiB",
                cors_origin,
            );
            return;
        }
    };
    if !body.is_empty() {
        if let Err(error) = serde_json::from_slice::<Value>(&body) {
            respond_error(
                request,
                400,
                "bad_request",
                &format!("Invalid JSON: {error}"),
                cors_origin,
            );
            return;
        }
    }

    match hub.register_extension(extension_id) {
        Ok(token) => {
            let response = json!({
                "ok": true,
                "token": token,
                "pc_id": hub.pc_id(),
                "pc_name": hub.pc_name()
            });
            respond_json(request, 200, response, cors_origin);
        }
        Err(error) => {
            let (status, code, message) = match error {
                ExtensionError::InvalidId => (403, "unauthorized", "Invalid extension ID"),
                ExtensionError::Storage => {
                    (500, "internal_error", "Could not save extension state")
                }
            };
            respond_error(request, status, code, message, cors_origin);
        }
    }
}

fn handle_handoff(mut request: Request, hub: &Hub, cors_origin: Option<&str>) {
    let Some(token) = bearer_token(&request) else {
        respond_error(
            request,
            401,
            "unauthorized",
            "Missing bearer token",
            cors_origin,
        );
        return;
    };
    if !hub.extension_token_matches(&token) {
        respond_error(
            request,
            401,
            "unauthorized",
            "Invalid bearer token",
            cors_origin,
        );
        return;
    }

    let body = match read_body(&mut request) {
        Ok(body) => body,
        Err(()) => {
            respond_error(
                request,
                413,
                "payload_too_large",
                "Request body exceeds 16 KiB",
                cors_origin,
            );
            return;
        }
    };
    let value: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(error) => {
            respond_error(
                request,
                400,
                "bad_request",
                &format!("Invalid JSON: {error}"),
                cors_origin,
            );
            return;
        }
    };
    let Some(url) = value.get("url").and_then(Value::as_str) else {
        respond_error(request, 400, "url_invalid", "URL is required", cors_origin);
        return;
    };
    let position_ms = value.get("position_ms").and_then(Value::as_u64);
    let normalized = match handoff::normalize_url(url, position_ms) {
        Ok(normalized) => normalized,
        Err(_) => {
            respond_error(
                request,
                400,
                "url_invalid",
                "Only http and https URLs are allowed",
                cors_origin,
            );
            return;
        }
    };
    let title = value
        .get("title")
        .and_then(Value::as_str)
        .map(|title| protocol::sanitize_text(title, 300))
        .unwrap_or_default();
    let payload = json!({
        "url": url.trim(),
        "open_url": normalized.open_url,
        "title": title,
        "position_ms": normalized.position_ms
    });
    let task = PendingTask::new("handoff", payload);
    let task_id = task.task_id.clone();
    let expires_at_ms = task.expires_at_ms;
    match hub.queue_task(task) {
        Ok(delivery) => {
            let status = match delivery {
                Delivery::Delivered => "delivered",
                Delivery::Queued => "queued",
            };
            let response = json!({
                "ok": true,
                "status": status,
                "task_id": task_id,
                "expires_at_ms": expires_at_ms
            });
            respond_json(request, 200, response, cors_origin);
        }
        Err(QueueError::NotPaired) => {
            respond_error(
                request,
                409,
                "not_paired",
                "No phone is paired with this PC",
                cors_origin,
            );
        }
    }
}

fn read_body(request: &mut Request) -> Result<Vec<u8>, ()> {
    if let Some(length) =
        header_value(request, "content-length").and_then(|value| value.parse::<usize>().ok())
    {
        if length > MAX_BODY {
            return Err(());
        }
    }
    let mut body = Vec::new();
    request
        .as_reader()
        .take(MAX_BODY as u64 + 1)
        .read_to_end(&mut body)
        .map_err(|_| ())?;
    if body.len() > MAX_BODY {
        return Err(());
    }
    Ok(body)
}

fn host_allowed(request: &Request) -> bool {
    header_value(request, "host").is_some_and(|host| {
        host.eq_ignore_ascii_case("127.0.0.1:47821") || host.eq_ignore_ascii_case("localhost:47821")
    })
}

fn header_value(request: &Request, field: &'static str) -> Option<String> {
    request
        .headers()
        .iter()
        .find(|header| header.field.equiv(field))
        .map(|header| header.value.as_str().to_string())
}

fn bearer_token(request: &Request) -> Option<String> {
    let value = header_value(request, "authorization")?;
    let (scheme, token) = value.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") || token.trim().is_empty() {
        return None;
    }
    Some(token.trim().to_string())
}

fn respond_json(request: Request, status: u16, value: Value, cors_origin: Option<&str>) {
    let body = serde_json::to_vec(&value).unwrap_or_else(|_| b"{\"ok\":false}".to_vec());
    let mut response = Response::from_data(body).with_status_code(StatusCode(status));
    add_json_headers(&mut response);
    add_cors(&mut response, cors_origin, false);
    let _ = request.respond(response);
}

fn respond_error(
    request: Request,
    status: u16,
    code: &str,
    message: &str,
    cors_origin: Option<&str>,
) {
    let value = json!({
        "ok": false,
        "error": {
            "code": code,
            "message": message
        }
    });
    respond_json(request, status, value, cors_origin);
}

fn respond_preflight(request: Request, cors_origin: Option<&str>) {
    let mut response = Response::empty(StatusCode(204));
    add_cors(&mut response, cors_origin, true);
    let _ = request.respond(response);
}

fn add_json_headers<R: Read>(response: &mut Response<R>) {
    if let Ok(header) = Header::from_bytes(
        &b"Content-Type"[..],
        &b"application/json; charset=utf-8"[..],
    ) {
        response.add_header(header);
    }
    if let Ok(header) = Header::from_bytes(&b"Cache-Control"[..], &b"no-store"[..]) {
        response.add_header(header);
    }
}

fn add_cors<R: Read>(response: &mut Response<R>, origin: Option<&str>, preflight: bool) {
    let Some(origin) = origin else {
        return;
    };
    let mut values: Vec<(&[u8], &[u8])> = vec![
        (b"Access-Control-Allow-Origin", origin.as_bytes()),
        (b"Access-Control-Allow-Private-Network", b"true"),
        (b"Vary", b"Origin"),
    ];
    if preflight {
        values.push((b"Access-Control-Allow-Methods", b"GET, POST, OPTIONS"));
        values.push((
            b"Access-Control-Allow-Headers",
            b"authorization, content-type, x-lanlink-extension-id",
        ));
        values.push((b"Access-Control-Max-Age", b"600"));
    }
    for (field, value) in values {
        if let Ok(header) = Header::from_bytes(field, value) {
            response.add_header(header);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHROME_ORIGIN: &str = "chrome-extension://lkkinnknbimnkdlimlglkpclhlpbmdfi";
    const ZEN_ORIGIN: &str = "moz-extension://0f8f0d0e-4a6f-4d89-9b7c-4c3c2f4f5a6b";

    #[test]
    fn chrome_origin_is_echoed_exactly() {
        assert_eq!(
            actual_cors_origin(
                Some(CHROME_ORIGIN),
                Some(browser_ext::CHROME_EXTENSION_ID),
                false
            ),
            Some(CHROME_ORIGIN.to_string())
        );
        assert_eq!(
            preflight_cors_origin(Some(CHROME_ORIGIN), None, None),
            Some(CHROME_ORIGIN.to_string())
        );
        assert_eq!(
            actual_cors_origin(
                Some("chrome-extension://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
                Some(browser_ext::CHROME_EXTENSION_ID),
                false
            ),
            None
        );
    }

    #[test]
    fn zen_origin_is_echoed_exactly() {
        assert_eq!(
            actual_cors_origin(
                Some(ZEN_ORIGIN),
                Some(browser_ext::GECKO_EXTENSION_ID),
                false
            ),
            Some(ZEN_ORIGIN.to_string())
        );
        assert_eq!(
            preflight_cors_origin(
                Some(ZEN_ORIGIN),
                Some(browser_ext::GECKO_EXTENSION_ID),
                None
            ),
            Some(ZEN_ORIGIN.to_string())
        );
        assert_eq!(
            preflight_cors_origin(Some(ZEN_ORIGIN), None, None),
            Some(ZEN_ORIGIN.to_string())
        );
        assert_eq!(
            actual_cors_origin(
                Some(ZEN_ORIGIN),
                Some(browser_ext::CHROME_EXTENSION_ID),
                true
            ),
            None
        );
        assert_eq!(
            actual_cors_origin(
                Some("moz-extension://not-a-valid-uuid"),
                Some(browser_ext::GECKO_EXTENSION_ID),
                true
            ),
            None
        );
    }

    #[test]
    fn gecko_page_origin_needs_token_and_authorization_preflight() {
        let page = "https://example.com";
        assert_eq!(
            actual_cors_origin(Some(page), Some(browser_ext::GECKO_EXTENSION_ID), false),
            None
        );
        assert_eq!(
            actual_cors_origin(Some(page), Some(browser_ext::GECKO_EXTENSION_ID), true),
            Some(page.to_string())
        );
        assert_eq!(
            preflight_cors_origin(
                Some(page),
                Some(browser_ext::GECKO_EXTENSION_ID),
                Some("content-type, authorization, x-lanlink-extension-id")
            ),
            Some(page.to_string())
        );
        assert_eq!(
            preflight_cors_origin(
                Some(page),
                Some(browser_ext::GECKO_EXTENSION_ID),
                Some("content-type, authorization")
            ),
            None
        );
    }
}
