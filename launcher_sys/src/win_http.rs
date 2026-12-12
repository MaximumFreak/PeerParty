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
            unsafe { WinHttpCloseHandle(self.0) };
        }
    }
}

fn w(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn err(what: &str) -> String {
    format!("{what}: {}", std::io::Error::last_os_error())
}

fn format_headers(headers: &[(&str, &str)]) -> Result<String, String> {
    let mut hdr_text = String::new();
    for (k, v) in headers {
        if k.contains(['\0', '\r', '\n']) || v.contains(['\0', '\r', '\n']) {
            return Err("invalid header".into());
        }
        hdr_text.push_str(k);
        hdr_text.push_str(": ");
        hdr_text.push_str(v);
        hdr_text.push_str("\r\n");
    }
    hdr_text.push_str("Cache-Control: no-cache\r\n");
    Ok(hdr_text)
}

pub fn get(url: &str, accept: &str, max: usize) -> Result<Vec<u8>, String> {
    let rest = url.strip_prefix("https://").ok_or("only https")?;
    let hdr_text = format_headers(&[("Accept", accept)])?;
    let (host, path) = match rest.split_once('/') {
        Some((h, p)) => (h, format!("/{p}")),
        None => (rest, "/".to_string()),
    };
    unsafe {
        let agent = w(&format!("PeerParty/{}", env!("CARGO_PKG_VERSION")));
        let session = H(WinHttpOpen(agent.as_ptr(), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, std::ptr::null(), std::ptr::null(), 0));
        if session.0.is_null() {
            return Err(err("WinHttpOpen"));
        }
        WinHttpSetTimeouts(session.0, 10_000, 10_000, 15_000, 15_000);
        let conn = H(WinHttpConnect(session.0, w(host).as_ptr(), INTERNET_DEFAULT_HTTPS_PORT, 0));
        if conn.0.is_null() {
            return Err(err("WinHttpConnect"));
        }
        let req = H(WinHttpOpenRequest(conn.0, w("GET").as_ptr(), w(&path).as_ptr(), std::ptr::null(), std::ptr::null(), std::ptr::null(), WINHTTP_FLAG_SECURE));
        if req.0.is_null() {
            return Err(err("WinHttpOpenRequest"));
        }
        let policy = WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP;
        if WinHttpSetOption(req.0, WINHTTP_OPTION_REDIRECT_POLICY, (&policy as *const u32).cast(), std::mem::size_of::<u32>() as u32) == 0 {
            return Err(err("WinHttpSetOption"));
        }
        let headers = w(&hdr_text);
        if WinHttpSendRequest(req.0, headers.as_ptr(), u32::MAX, std::ptr::null(), 0, 0, 0) == 0 || WinHttpReceiveResponse(req.0, std::ptr::null_mut()) == 0 {
            return Err(err("the request failed"));
        }
        let mut code = 0u32;
        let mut len = 4u32;
        WinHttpQueryHeaders(req.0, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, std::ptr::null(), (&mut code as *mut u32).cast(), &mut len, std::ptr::null_mut());
        if code != 200 {
            return Err(format!("HTTP {code}"));
        }
        let mut out = Vec::new();
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            let mut n = 0u32;
            if WinHttpReadData(req.0, buf.as_mut_ptr().cast(), buf.len() as u32, &mut n) == 0 {
                return Err(err("reading the answer"));
            }
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n as usize]);
            if out.len() > max {
                return Err("the answer is too long".into());
            }
        }
        Ok(out)
    }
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
    let rest = url.strip_prefix("https://").ok_or("only https")?;
    let (host, path) = match rest.split_once('/') {
        Some((h, p)) => (h, format!("/{p}")),
        None => (rest, "/".to_string()),
    };
    unsafe {
        let agent = w(&format!("PeerParty/{}", env!("CARGO_PKG_VERSION")));
        let session = H(WinHttpOpen(agent.as_ptr(), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, std::ptr::null(), std::ptr::null(), 0));
        if session.0.is_null() {
            return Err(err("WinHttpOpen"));
        }
        WinHttpSetTimeouts(session.0, 15_000, 15_000, 30_000, 60_000);
        let conn = H(WinHttpConnect(session.0, w(host).as_ptr(), INTERNET_DEFAULT_HTTPS_PORT, 0));
        if conn.0.is_null() {
            return Err(err("WinHttpConnect"));
        }
        let req = H(WinHttpOpenRequest(conn.0, w("GET").as_ptr(), w(&path).as_ptr(), std::ptr::null(), std::ptr::null(), std::ptr::null(), WINHTTP_FLAG_SECURE));
        if req.0.is_null() {
            return Err(err("WinHttpOpenRequest"));
        }
        let policy = WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP;
        if WinHttpSetOption(req.0, WINHTTP_OPTION_REDIRECT_POLICY, (&policy as *const u32).cast(), std::mem::size_of::<u32>() as u32) == 0 {
            return Err(err("WinHttpSetOption"));
        }
        let headers = w("Accept: application/octet-stream\r\nCache-Control: no-cache\r\n");
        if WinHttpSendRequest(req.0, headers.as_ptr(), u32::MAX, std::ptr::null(), 0, 0, 0) == 0 || WinHttpReceiveResponse(req.0, std::ptr::null_mut()) == 0 {
            return Err(err("the request failed"));
        }
        let mut code = 0u32;
        let mut len = 4u32;
        WinHttpQueryHeaders(req.0, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, std::ptr::null(), (&mut code as *mut u32).cast(), &mut len, std::ptr::null_mut());
        if code != 200 {
            return Err(format!("HTTP {code}"));
        }
        let mut content_len = 0u32;
        let mut cl_len = 4u32;
        let total = (WinHttpQueryHeaders(
            req.0,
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
        let file = std::fs::OpenOptions::new().write(true).create_new(true).open(dest).map_err(|e| format!("create: {e}"))?;
        let mut writer = std::io::BufWriter::with_capacity(64 * 1024, file);
        let mut buf = vec![0u8; 64 * 1024];
        let mut downloaded = 0u64;
        loop {
            if cancelled.load(Ordering::Relaxed) {
                return Err("cancelled".into());
            }
            let mut n = 0u32;
            if WinHttpReadData(req.0, buf.as_mut_ptr().cast(), buf.len() as u32, &mut n) == 0 {
                return Err(err("reading the download"));
            }
            if n == 0 {
                break;
            }
            downloaded += u64::from(n);
            if downloaded > max {
                return Err("the download is too large".into());
            }
            writer.write_all(&buf[..n as usize]).map_err(|e| format!("write: {e}"))?;
            on_progress(downloaded, total);
        }
        writer.flush().map_err(|e| format!("flush: {e}"))?;
        Ok(downloaded)
    }
}

pub fn post(url: &str, headers: &[(&str, &str)], body: &[u8], max: usize) -> Result<Vec<u8>, String> {
    let rest = url.strip_prefix("https://").ok_or("only https")?;
    let (host, path) = match rest.split_once('/') {
        Some((h, p)) => (h, format!("/{p}")),
        None => (rest, "/".to_string()),
    };
    let hdr_text = format_headers(headers)?;
    let body_len = u32::try_from(body.len()).map_err(|_| "request body too large".to_string())?;
    unsafe {
        let agent = w(&format!("PeerParty/{}", env!("CARGO_PKG_VERSION")));
        let session = H(WinHttpOpen(agent.as_ptr(), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, std::ptr::null(), std::ptr::null(), 0));
        if session.0.is_null() {
            return Err(err("WinHttpOpen"));
        }
        WinHttpSetTimeouts(session.0, 10_000, 10_000, 15_000, 15_000);
        let conn = H(WinHttpConnect(session.0, w(host).as_ptr(), INTERNET_DEFAULT_HTTPS_PORT, 0));
        if conn.0.is_null() {
            return Err(err("WinHttpConnect"));
        }
        let req = H(WinHttpOpenRequest(conn.0, w("POST").as_ptr(), w(&path).as_ptr(), std::ptr::null(), std::ptr::null(), std::ptr::null(), WINHTTP_FLAG_SECURE));
        if req.0.is_null() {
            return Err(err("WinHttpOpenRequest"));
        }
        let policy = WINHTTP_OPTION_REDIRECT_POLICY_NEVER;
        if WinHttpSetOption(req.0, WINHTTP_OPTION_REDIRECT_POLICY, (&policy as *const u32).cast(), std::mem::size_of::<u32>() as u32) == 0 {
            return Err(err("WinHttpSetOption"));
        }
        let hdrs = w(&hdr_text);
        let body_ptr = if body.is_empty() { std::ptr::null() } else { body.as_ptr().cast() };
        if WinHttpSendRequest(req.0, hdrs.as_ptr(), u32::MAX, body_ptr, body_len, body_len, 0) == 0 || WinHttpReceiveResponse(req.0, std::ptr::null_mut()) == 0 {
            return Err(err("the request failed"));
        }
        let mut code = 0u32;
        let mut len = 4u32;
        WinHttpQueryHeaders(req.0, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, std::ptr::null(), (&mut code as *mut u32).cast(), &mut len, std::ptr::null_mut());
        if !(200..300).contains(&code) {
            return Err(format!("HTTP {code}"));
        }
        let mut out = Vec::new();
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            let mut n = 0u32;
            if WinHttpReadData(req.0, buf.as_mut_ptr().cast(), buf.len() as u32, &mut n) == 0 {
                return Err(err("reading the answer"));
            }
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n as usize]);
            if out.len() > max {
                return Err("the answer is too long".into());
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_headers_rejects_control_and_nul_bytes() {
        let ok = format_headers(&[("Accept", "application/json")]).unwrap();
        assert_eq!(ok, "Accept: application/json\r\nCache-Control: no-cache\r\n");
        assert!(format_headers(&[("Accept", "application/json\r\nX-Inject: 1")]).is_err());
        assert!(format_headers(&[("Accept", "application/json\0")]).is_err());
        assert!(format_headers(&[("Bad\0Key", "val")]).is_err());
    }
}
