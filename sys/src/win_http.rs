//! HTTPS GET, POST, and file downloads over WinHTTP (Windows' own client: its proxy
//! settings, its certificate checks), for GitHub's API and release assets.

use std::ffi::c_void;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use windows_sys::Win32::Networking::WinHttp::*;

struct H(*mut c_void);
impl Drop for H {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` is a valid non-null WinHTTP handle owned exclusively by `H`
            // and is closed exactly once on drop.
            unsafe { WinHttpCloseHandle(self.0) };
        }
    }
}

fn w(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

#[derive(Debug, thiserror::Error)]
enum HttpError {
    #[error("{what}: {source}")]
    Os {
        what: &'static str,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid header")]
    InvalidHeader,
    #[error("invalid url")]
    InvalidUrl,
    #[error("only https")]
    OnlyHttps,
    #[error("invalid host")]
    InvalidHost,
    #[error("invalid port")]
    InvalidPort,
    #[error("request body too large")]
    BodyTooLarge,
    #[error("HTTP {0}")]
    Status(u32),
    #[error("the answer is too long")]
    AnswerTooLong,
}

fn err(what: &'static str) -> HttpError {
    HttpError::Os {
        what,
        source: std::io::Error::last_os_error(),
    }
}

fn format_headers(headers: &[(&str, &str)]) -> Result<String, HttpError> {
    let mut hdr_text = String::new();
    for (k, v) in headers {
        if k.contains(['\0', '\r', '\n']) || v.contains(['\0', '\r', '\n']) {
            return Err(HttpError::InvalidHeader);
        }
        hdr_text.push_str(k);
        hdr_text.push_str(": ");
        hdr_text.push_str(v);
        hdr_text.push_str("\r\n");
    }
    hdr_text.push_str("Cache-Control: no-cache\r\n");
    Ok(hdr_text)
}

struct HttpsRequest {
    req: H,
    _conn: H,
    _session: H,
}

fn parse_https_url(url: &str) -> Result<(String, u16, String), HttpError> {
    if url.contains(['\0', '\r', '\n']) {
        return Err(HttpError::InvalidUrl);
    }
    let rest = url.strip_prefix("https://").ok_or(HttpError::OnlyHttps)?;
    let (authority, path) = match rest.find(['/', '?']) {
        Some(idx) => {
            let (a, tail) = rest.split_at(idx);
            if tail.starts_with('?') {
                (a, format!("/{tail}"))
            } else {
                (a, tail.to_string())
            }
        }
        None => (rest, "/".to_string()),
    };
    let (host, port) = if let Some(after_open) = authority.strip_prefix('[') {
        let end = after_open.find(']').ok_or(HttpError::InvalidHost)?;
        let host = &after_open[..end];
        let tail = &after_open[end + 1..];
        let port = if tail.is_empty() {
            INTERNET_DEFAULT_HTTPS_PORT
        } else if let Some(p) = tail.strip_prefix(':') {
            let parsed = p.parse::<u16>().map_err(|_| HttpError::InvalidPort)?;
            if parsed == 0 {
                return Err(HttpError::InvalidPort);
            }
            parsed
        } else {
            return Err(HttpError::InvalidHost);
        };
        (host, port)
    } else if let Some((h, p)) = authority.rsplit_once(':') {
        let parsed = p.parse::<u16>().map_err(|_| HttpError::InvalidPort)?;
        if parsed == 0 {
            return Err(HttpError::InvalidPort);
        }
        (h, parsed)
    } else {
        (authority, INTERNET_DEFAULT_HTTPS_PORT)
    };
    if host.is_empty() {
        return Err(HttpError::InvalidHost);
    }
    Ok((host.to_string(), port, path))
}

fn open_https_request(
    url: &str,
    method: &str,
    hdr_text: &str,
    body: Option<&[u8]>,
    timeouts: (i32, i32, i32, i32),
    redirect_policy: u32,
    ok_status: impl FnOnce(u32) -> bool,
) -> Result<HttpsRequest, HttpError> {
    let (host, port, path) = parse_https_url(url)?;
    let body_len = match body {
        Some(b) => u32::try_from(b.len()).map_err(|_| HttpError::BodyTooLarge)?,
        None => 0,
    };
    // SAFETY: All WinHTTP handles are checked non-null before use and wrapped in `H` for
    // RAII closing; all UTF-16 string slices, `redirect_policy`, `code`, `len`, and `body`
    // remain alive and valid for the synchronous WinHTTP calls.
    unsafe {
        let agent = w(&format!("PeerParty/{}", env!("CARGO_PKG_VERSION")));
        let session = H(WinHttpOpen(
            agent.as_ptr(),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            std::ptr::null(),
            std::ptr::null(),
            0,
        ));
        if session.0.is_null() {
            return Err(err("WinHttpOpen"));
        }
        WinHttpSetTimeouts(session.0, timeouts.0, timeouts.1, timeouts.2, timeouts.3);
        let conn = H(WinHttpConnect(session.0, w(&host).as_ptr(), port, 0));
        if conn.0.is_null() {
            return Err(err("WinHttpConnect"));
        }
        let req = H(WinHttpOpenRequest(
            conn.0,
            w(method).as_ptr(),
            w(&path).as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        ));
        if req.0.is_null() {
            return Err(err("WinHttpOpenRequest"));
        }
        if WinHttpSetOption(
            req.0,
            WINHTTP_OPTION_REDIRECT_POLICY,
            (&redirect_policy as *const u32).cast(),
            std::mem::size_of::<u32>() as u32,
        ) == 0
        {
            return Err(err("WinHttpSetOption"));
        }
        let headers = w(hdr_text);
        let body_ptr = match body {
            Some(b) if !b.is_empty() => b.as_ptr().cast(),
            _ => std::ptr::null(),
        };
        if WinHttpSendRequest(
            req.0,
            headers.as_ptr(),
            u32::MAX,
            body_ptr,
            body_len,
            body_len,
            0,
        ) == 0
            || WinHttpReceiveResponse(req.0, std::ptr::null_mut()) == 0
        {
            return Err(err("the request failed"));
        }
        let mut code = 0u32;
        let mut len = 4u32;
        if WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            std::ptr::null(),
            (&mut code as *mut u32).cast(),
            &mut len,
            std::ptr::null_mut(),
        ) == 0
        {
            return Err(err("WinHttpQueryHeaders"));
        }
        if !ok_status(code) {
            return Err(HttpError::Status(code));
        }
        Ok(HttpsRequest {
            req,
            _conn: conn,
            _session: session,
        })
    }
}

fn read_response_bytes(req: &H, max: usize) -> Result<Vec<u8>, HttpError> {
    let mut out = Vec::new();
    let mut buf = vec![0u8; 16 * 1024];
    loop {
        let mut n = 0u32;
        // SAFETY: `req.0` is a live WinHTTP request handle and `buf` is valid for
        // `buf.len()` writable bytes during the synchronous read.
        let ok =
            unsafe { WinHttpReadData(req.0, buf.as_mut_ptr().cast(), buf.len() as u32, &mut n) };
        if ok == 0 {
            return Err(err("reading the answer"));
        }
        if n == 0 {
            break;
        }
        out.extend_from_slice(&buf[..n as usize]);
        if out.len() > max {
            return Err(HttpError::AnswerTooLong);
        }
    }
    Ok(out)
}

pub fn get(url: &str, accept: &str, max: usize) -> Result<Vec<u8>, String> {
    let hdr_text = format_headers(&[("Accept", accept)]).map_err(|e| e.to_string())?;
    let http = open_https_request(
        url,
        "GET",
        &hdr_text,
        None,
        (10_000, 10_000, 15_000, 15_000),
        WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP,
        |code| code == 200,
    )
    .map_err(|e| e.to_string())?;
    read_response_bytes(&http.req, max).map_err(|e| e.to_string())
}

/// Streams an HTTPS GET response directly to `dest`, reporting `(downloaded, total)` bytes
/// and stopping promptly when `cancelled` is set. Follows HTTPS→HTTPS redirects only.
pub fn download_to_file(
    url: &str,
    dest: &Path,
    max: u64,
    on_progress: &mut dyn FnMut(u64, Option<u64>),
    cancelled: &AtomicBool,
) -> Result<u64, String> {
    let http = open_https_request(
        url,
        "GET",
        "Accept: application/octet-stream\r\nCache-Control: no-cache\r\n",
        None,
        (15_000, 15_000, 30_000, 60_000),
        WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP,
        |code| code == 200,
    )
    .map_err(|e| e.to_string())?;
    // SAFETY: `http.req.0` is a live WinHTTP request handle; `content_len`, `cl_len`, `buf`,
    // and `n` are valid stack/heap allocations for the synchronous query and read calls.
    unsafe {
        let mut content_len = 0u32;
        let mut cl_len = 4u32;
        let total = (WinHttpQueryHeaders(
            http.req.0,
            WINHTTP_QUERY_CONTENT_LENGTH | WINHTTP_QUERY_FLAG_NUMBER,
            std::ptr::null(),
            (&mut content_len as *mut u32).cast(),
            &mut cl_len,
            std::ptr::null_mut(),
        ) != 0
            && content_len > 0)
            .then_some(u64::from(content_len));
        if total.is_some_and(|t| t > max) {
            return Err("the download is too large".into());
        }
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(dest)
            .map_err(|e| format!("create: {e}"))?;
        let write_res: Result<u64, String> = (|| {
            let mut writer = std::io::BufWriter::with_capacity(64 * 1024, file);
            let mut buf = vec![0u8; 64 * 1024];
            let mut downloaded = 0u64;
            loop {
                if cancelled.load(Ordering::Relaxed) {
                    return Err("cancelled".into());
                }
                let mut n = 0u32;
                if WinHttpReadData(
                    http.req.0,
                    buf.as_mut_ptr().cast(),
                    buf.len() as u32,
                    &mut n,
                ) == 0
                {
                    return Err(err("reading the download").to_string());
                }
                if n == 0 {
                    break;
                }
                downloaded += u64::from(n);
                if downloaded > max {
                    return Err("the download is too large".into());
                }
                writer
                    .write_all(&buf[..n as usize])
                    .map_err(|e| format!("write: {e}"))?;
                on_progress(downloaded, total);
            }
            writer.flush().map_err(|e| format!("flush: {e}"))?;
            Ok(downloaded)
        })();
        if write_res.is_err() {
            let _ = std::fs::remove_file(dest);
        }
        write_res
    }
}

pub fn post(
    url: &str,
    headers: &[(&str, &str)],
    body: &[u8],
    max: usize,
) -> Result<Vec<u8>, String> {
    let hdr_text = format_headers(headers).map_err(|e| e.to_string())?;
    let http = open_https_request(
        url,
        "POST",
        &hdr_text,
        Some(body),
        (10_000, 10_000, 15_000, 15_000),
        WINHTTP_OPTION_REDIRECT_POLICY_NEVER,
        |code| (200..300).contains(&code),
    )
    .map_err(|e| e.to_string())?;
    read_response_bytes(&http.req, max).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_headers_rejects_control_and_nul_bytes() {
        let ok = format_headers(&[("Accept", "application/json")]).unwrap();
        assert_eq!(
            ok,
            "Accept: application/json\r\nCache-Control: no-cache\r\n"
        );
        assert!(format_headers(&[("Accept", "application/json\r\nX-Inject: 1")]).is_err());
        assert!(format_headers(&[("Accept", "application/json\0")]).is_err());
        assert!(format_headers(&[("Bad\0Key", "val")]).is_err());
    }

    #[test]
    fn parse_https_url_handles_ports_ipv6_queries_and_rejects_bad_input() {
        assert_eq!(
            parse_https_url("https://api.example.com/v1/releases").unwrap(),
            (
                "api.example.com".to_string(),
                INTERNET_DEFAULT_HTTPS_PORT,
                "/v1/releases".to_string()
            )
        );
        assert_eq!(
            parse_https_url("https://example.com:8443/v1?x=1").unwrap(),
            ("example.com".to_string(), 8443, "/v1?x=1".to_string())
        );
        assert_eq!(
            parse_https_url("https://example.com?x=1").unwrap(),
            (
                "example.com".to_string(),
                INTERNET_DEFAULT_HTTPS_PORT,
                "/?x=1".to_string()
            )
        );
        assert_eq!(
            parse_https_url("https://[::1]:9443/health").unwrap(),
            ("::1".to_string(), 9443, "/health".to_string())
        );
        assert!(parse_https_url("http://example.com/").is_err());
        assert!(parse_https_url("https:///missing-host").is_err());
        assert!(parse_https_url("https://example.com:0/").is_err());
        assert!(parse_https_url("https://example.com:99999/").is_err());
        assert!(parse_https_url("https://example.com/\r\nX-Bad: 1").is_err());
        assert!(parse_https_url("https://example.com/\0").is_err());
    }
}
