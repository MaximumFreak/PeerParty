//! Best-effort Windows `Application Error` (Event ID 1000) crash lookup.
//!
//! `__fastfail` (`0xC0000409`) and similar fatal crashes terminate a game process in the
//! kernel without running SEH/VEH handlers or `RtlExitUserProcess`, leaving the hook's
//! exit logger with no stack trace. Windows Error Reporting still records the faulting
//! module, version, path, and offset in the `Application` event log as Event ID 1000.
//! Querying `wevtapi.dll` (loaded strictly from System32 on crash exits only) lets the
//! launcher append that faulting module and offset right next to the exit line in the
//! game's log.

use std::path::Path;

/// Parsed fields from a Windows `Application Error` (Event ID 1000) XML event.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ApplicationErrorEvent {
    /// Faulting application executable file name.
    pub app_name: String,
    /// Faulting module file name.
    pub module_name: String,
    /// Version string reported for the faulting module.
    pub module_version: String,
    /// NTSTATUS or unhandled runtime exception code, if parsed.
    pub exception_code: Option<u32>,
    /// Offset of the fault within the faulting module, if parsed.
    pub fault_offset: Option<u64>,
    /// Process ID recorded for the faulting process, if parsed.
    pub process_id: Option<u32>,
    /// Full path to the faulting application executable.
    pub app_path: String,
    /// Full path to the faulting module.
    pub module_path: String,
}

impl ApplicationErrorEvent {
    /// Whether this Event ID 1000 record matches the exited process (`exe_name`, `pid`,
    /// `code`).
    pub fn matches_process(&self, exe_name: &str, pid: u32, code: u32) -> bool {
        if self.exception_code != Some(code) {
            return false;
        }
        if let Some(ev_pid) = self.process_id {
            if ev_pid != pid {
                return false;
            }
            if !exe_name.is_empty()
                && !self.app_name.is_empty()
                && !self.app_name.eq_ignore_ascii_case(exe_name)
            {
                return false;
            }
            return true;
        }
        !exe_name.is_empty() && self.app_name.eq_ignore_ascii_case(exe_name)
    }

    /// Formats a single diagnostic log line describing the faulting module and offset.
    pub fn format_detail(&self) -> Option<String> {
        let location = match (self.module_name.is_empty(), self.fault_offset) {
            (false, Some(off)) => format!("module={}+{off:#x}", self.module_name),
            (false, None) => format!("module={}", self.module_name),
            (true, Some(off)) => format!("offset={off:#x}"),
            (true, None) if !self.module_path.is_empty() => format!("path={}", self.module_path),
            (true, None) => return None,
        };
        let mut meta = Vec::new();
        if !self.module_version.is_empty() && self.module_version != "0.0.0.0" {
            meta.push(format!("version {}", self.module_version));
        }
        if !self.module_path.is_empty()
            && !self.module_name.is_empty()
            && !self.module_path.eq_ignore_ascii_case(&self.module_name)
        {
            meta.push(format!("path={}", self.module_path));
        }
        if meta.is_empty() {
            Some(format!("crash details (Windows Event Log): {location}"))
        } else {
            let meta = meta.join(", ");
            Some(format!(
                "crash details (Windows Event Log): {location} ({meta})"
            ))
        }
    }
}

/// Whether `code` is a Windows crash NTSTATUS or unhandled runtime exception code for
/// which Windows Error Reporting records an `Application Error` (Event ID 1000) entry.
pub fn is_windows_crash_code(code: u32) -> bool {
    matches!(
        code,
        0xC000_0005 // STATUS_ACCESS_VIOLATION
            | 0xC000_0409 // STATUS_STACK_BUFFER_OVERRUN (__fastfail)
            | 0xC000_0374 // STATUS_HEAP_CORRUPTION
            | 0xC000_00FD // STATUS_STACK_OVERFLOW
            | 0xC000_001D // STATUS_ILLEGAL_INSTRUCTION
            | 0xC000_0094 // STATUS_INTEGER_DIVIDE_BY_ZERO
            | 0x8000_0003 // STATUS_BREAKPOINT
            | 0xE043_4352 // CLR unhandled .NET exception
            | 0xE06D_7363 // MSVC C++ unhandled exception
    )
}

/// Looks up the matching Windows `Application Error` (Event ID 1000) entry for an exited
/// game process and returns a single diagnostic line naming its faulting module and
/// offset. Returns `None` on non-Windows, for non-crash exit codes, during loopback unit
/// tests, or when no matching Event Log entry is available.
pub fn lookup_crash_detail(exe: &Path, pid: u32, code: u32) -> Option<String> {
    if !is_windows_crash_code(code) || peerparty_base::loopback_only() {
        return None;
    }
    #[cfg(windows)]
    {
        win::query_application_error(exe, pid, code)
    }
    #[cfg(not(windows))]
    {
        let _ = (exe, pid);
        None
    }
}

/// Parses an `Application Error` (Event ID 1000) XML document rendered by `EvtRender`,
/// supporting both Windows 11 named `<Data Name="...">` elements and Windows 10
/// positional `<Data>` elements.
pub fn parse_application_error_xml(xml: &str) -> Option<ApplicationErrorEvent> {
    let start = xml.find("<EventData")?;
    let after_open = xml[start..].find('>')? + start + 1;
    let end = xml[after_open..].find("</EventData>")? + after_open;
    let body = &xml[after_open..end];

    let mut ev = ApplicationErrorEvent::default();
    let mut pos = 0usize;
    let mut index = 0usize;
    let mut saw_any = false;

    while let Some(rel) = body[pos..].find("<Data") {
        let tag_start = pos + rel;
        let after_tag_name = tag_start + "<Data".len();
        let next_byte = body.as_bytes().get(after_tag_name).copied();
        if !matches!(next_byte, Some(b'>' | b'/' | b' ' | b'\t' | b'\r' | b'\n')) {
            pos = after_tag_name;
            continue;
        }
        let tag_end = body[after_tag_name..].find('>')? + after_tag_name;
        let header = &body[after_tag_name..tag_end];
        let self_closing = header.trim_end().ends_with('/');
        let name = extract_attr(header, "Name");
        let value = if self_closing {
            pos = tag_end + 1;
            String::new()
        } else {
            let val_start = tag_end + 1;
            let close_rel = body[val_start..].find("</Data>")?;
            let raw = &body[val_start..val_start + close_rel];
            pos = val_start + close_rel + "</Data>".len();
            unescape_xml(raw).trim().to_string()
        };
        saw_any = true;
        apply_data_field(&mut ev, name.as_deref(), index, value);
        index += 1;
    }

    saw_any.then_some(ev)
}

fn apply_data_field(
    ev: &mut ApplicationErrorEvent,
    name: Option<&str>,
    index: usize,
    value: String,
) {
    match name {
        Some("AppName") => ev.app_name = value,
        Some("ModuleName") => ev.module_name = value,
        Some("ModuleVersion") => ev.module_version = value,
        Some("ExceptionCode") => ev.exception_code = parse_hex_u32(&value),
        Some("FaultingOffset" | "MemoryOffset") => ev.fault_offset = parse_hex_u64(&value),
        Some("ProcessId" | "InvalidProcessId") => ev.process_id = parse_hex_u32(&value),
        Some("AppPath") => ev.app_path = value,
        Some("ModulePath") => ev.module_path = value,
        Some(_) => {}
        None => match index {
            0 => ev.app_name = value,
            3 => ev.module_name = value,
            4 => ev.module_version = value,
            6 => ev.exception_code = parse_hex_u32(&value),
            7 => ev.fault_offset = parse_hex_u64(&value),
            8 => ev.process_id = parse_hex_u32(&value),
            10 => ev.app_path = value,
            11 => ev.module_path = value,
            _ => {}
        },
    }
}

fn extract_attr(attrs: &str, attr_name: &str) -> Option<String> {
    let bytes = attrs.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let key_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'/'
        {
            i += 1;
        }
        let key = &attrs[key_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            if i == key_start {
                i += 1;
            }
            continue;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let quote = *bytes.get(i)?;
        if quote != b'"' && quote != b'\'' {
            return None;
        }
        i += 1;
        let val_start = i;
        while i < bytes.len() && bytes[i] != quote {
            i += 1;
        }
        if i >= bytes.len() {
            return None;
        }
        let val = &attrs[val_start..i];
        i += 1;
        if key == attr_name {
            return Some(unescape_xml(val));
        }
    }
    None
}

fn unescape_xml(raw: &str) -> String {
    if !raw.contains('&') {
        return raw.to_string();
    }
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        let Some(semi) = after.find(';') else {
            out.push('&');
            rest = after;
            break;
        };
        let entity = &after[..semi];
        match entity {
            "amp" => out.push('&'),
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            _ => {
                if let Some(ch) = parse_char_entity(entity) {
                    out.push(ch);
                } else {
                    out.push('&');
                    out.push_str(entity);
                    out.push(';');
                }
            }
        }
        rest = &after[semi + 1..];
    }
    out.push_str(rest);
    out
}

fn parse_char_entity(entity: &str) -> Option<char> {
    let body = entity.strip_prefix('#')?;
    let cp = if let Some(hex) = body.strip_prefix(['x', 'X']) {
        u32::from_str_radix(hex, 16).ok()?
    } else {
        body.parse::<u32>().ok()?
    };
    char::from_u32(cp)
}

fn parse_hex_u32(s: &str) -> Option<u32> {
    let trimmed = s.trim();
    let hex = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .unwrap_or(trimmed);
    if hex.is_empty() {
        return None;
    }
    u32::from_str_radix(hex, 16).ok()
}

fn parse_hex_u64(s: &str) -> Option<u64> {
    let trimmed = s.trim();
    let hex = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .unwrap_or(trimmed);
    if hex.is_empty() {
        return None;
    }
    u64::from_str_radix(hex, 16).ok()
}

#[cfg(windows)]
mod win {
    use std::ffi::{CStr, c_void};
    use std::path::Path;
    use std::ptr;
    use std::time::Duration;

    use windows_sys::Win32::Foundation::{FreeLibrary, HMODULE};
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
    };

    use super::parse_application_error_xml;
    use crate::os::windows::wide;

    const EVT_QUERY_CHANNEL_PATH: u32 = 0x1;
    const EVT_QUERY_REVERSE_DIRECTION: u32 = 0x200;
    const EVT_RENDER_EVENT_XML: u32 = 1;
    const EVT_NEXT_TIMEOUT_MS: u32 = 1000;
    const MAX_EVENTS: usize = 16;
    const MAX_EVENT_XML_BYTES: usize = 64 * 1024;
    const RETRY_ATTEMPTS: usize = 3;
    const RETRY_DELAY: Duration = Duration::from_millis(150);

    type EvtQueryFn = unsafe extern "system" fn(isize, *const u16, *const u16, u32) -> isize;
    type EvtNextFn = unsafe extern "system" fn(isize, u32, *mut isize, u32, u32, *mut u32) -> i32;
    type EvtRenderFn =
        unsafe extern "system" fn(isize, isize, u32, u32, *mut c_void, *mut u32, *mut u32) -> i32;
    type EvtCloseFn = unsafe extern "system" fn(isize) -> i32;

    struct WevtApi {
        module: HMODULE,
        query: EvtQueryFn,
        next: EvtNextFn,
        render: EvtRenderFn,
        close: EvtCloseFn,
    }

    impl WevtApi {
        fn load() -> Option<Self> {
            // SAFETY: `wevtapi.dll` is NUL-terminated UTF-16 and `LOAD_LIBRARY_SEARCH_SYSTEM32`
            // restricts lookup to System32; `module` is freed on error or in `Drop`.
            let module = unsafe {
                LoadLibraryExW(
                    wide("wevtapi.dll").as_ptr(),
                    ptr::null_mut(),
                    LOAD_LIBRARY_SEARCH_SYSTEM32,
                )
            };
            if module.is_null() {
                return None;
            }
            let proc = |name: &CStr| {
                // SAFETY: `module` is a live loaded HMODULE and `name` is NUL-terminated ASCII.
                unsafe { GetProcAddress(module, name.as_ptr().cast()) }
            };
            let (Some(q), Some(n), Some(r), Some(c)) = (
                proc(c"EvtQuery"),
                proc(c"EvtNext"),
                proc(c"EvtRender"),
                proc(c"EvtClose"),
            ) else {
                // SAFETY: `module` is a live owned HMODULE loaded above; returning `None` skips `Drop`.
                unsafe { FreeLibrary(module) };
                return None;
            };
            // SAFETY: Symbols come from System32's `wevtapi.dll` and match the documented Windows
            // Event Log C API signatures declared in the `Evt*Fn` aliases above.
            let (query, next, render, close) = unsafe {
                (
                    std::mem::transmute::<unsafe extern "system" fn() -> isize, EvtQueryFn>(q),
                    std::mem::transmute::<unsafe extern "system" fn() -> isize, EvtNextFn>(n),
                    std::mem::transmute::<unsafe extern "system" fn() -> isize, EvtRenderFn>(r),
                    std::mem::transmute::<unsafe extern "system" fn() -> isize, EvtCloseFn>(c),
                )
            };
            Some(Self {
                module,
                query,
                next,
                render,
                close,
            })
        }

        fn render_xml(&self, event: isize) -> Option<String> {
            let mut used = 0u32;
            let mut props = 0u32;
            // SAFETY: Passing a null buffer with size 0 asks `EvtRender` for the required byte count.
            unsafe {
                (self.render)(
                    0,
                    event,
                    EVT_RENDER_EVENT_XML,
                    0,
                    ptr::null_mut(),
                    &mut used,
                    &mut props,
                );
            }
            let bytes = used as usize;
            if !(2..=MAX_EVENT_XML_BYTES).contains(&bytes) {
                return None;
            }
            let mut buf = vec![0u16; bytes.div_ceil(2)];
            let mut written = 0u32;
            // SAFETY: `buf` is writable for `buf.len() * 2` bytes and `written`/`props` are valid out-pointers.
            let ok = unsafe {
                (self.render)(
                    0,
                    event,
                    EVT_RENDER_EVENT_XML,
                    (buf.len() * 2) as u32,
                    buf.as_mut_ptr().cast(),
                    &mut written,
                    &mut props,
                )
            };
            if ok == 0 {
                return None;
            }
            let units = (written as usize / 2).min(buf.len());
            let mut end = units;
            while end > 0 && buf[end - 1] == 0 {
                end -= 1;
            }
            Some(String::from_utf16_lossy(&buf[..end]))
        }

        fn find_once(&self, exe_name: &str, pid: u32, code: u32) -> Option<String> {
            let channel = wide("Application");
            let xpath = wide(
                "*[System[Provider[@Name='Application Error'] and EventID=1000 and TimeCreated[timediff(@SystemTime) <= 600000]]]",
            );
            // SAFETY: `channel` and `xpath` are NUL-terminated UTF-16 strings; non-zero handle is closed below.
            let handle = unsafe {
                (self.query)(
                    0,
                    channel.as_ptr(),
                    xpath.as_ptr(),
                    EVT_QUERY_CHANNEL_PATH | EVT_QUERY_REVERSE_DIRECTION,
                )
            };
            if handle == 0 {
                return None;
            }
            let mut events = [0isize; MAX_EVENTS];
            let mut returned = 0u32;
            // SAFETY: `handle` is open and `events` holds `events.len()` writable `EVT_HANDLE` slots.
            let _ = unsafe {
                (self.next)(
                    handle,
                    events.len() as u32,
                    events.as_mut_ptr(),
                    EVT_NEXT_TIMEOUT_MS,
                    0,
                    &mut returned,
                )
            };
            let count = (returned as usize).min(events.len());
            let mut found = None;
            for &ev in &events[..count] {
                if ev == 0 {
                    continue;
                }
                if found.is_none()
                    && let Some(xml) = self.render_xml(ev)
                    && let Some(parsed) = parse_application_error_xml(&xml)
                    && parsed.matches_process(exe_name, pid, code)
                {
                    found = parsed.format_detail();
                }
                // SAFETY: `ev` is a non-zero owned event handle returned by `EvtNext` above.
                unsafe { (self.close)(ev) };
            }
            // SAFETY: `handle` is a non-zero owned query handle returned by `EvtQuery` above.
            unsafe { (self.close)(handle) };
            found
        }
    }

    impl Drop for WevtApi {
        fn drop(&mut self) {
            if !self.module.is_null() {
                // SAFETY: `self.module` is an owned HMODULE from `LoadLibraryExW`, freed once on drop.
                unsafe { FreeLibrary(self.module) };
            }
        }
    }

    pub(super) fn query_application_error(exe: &Path, pid: u32, code: u32) -> Option<String> {
        let api = WevtApi::load()?;
        let exe_name = exe
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        for attempt in 0..RETRY_ATTEMPTS {
            if let Some(detail) = api.find_once(&exe_name, pid, code) {
                return Some(detail);
            }
            if attempt + 1 < RETRY_ATTEMPTS {
                std::thread::sleep(RETRY_DELAY);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIN11_FASTFAIL_XML: &str = r#"<Event xmlns="http://schemas.microsoft.com/win/2004/08/events/event">
  <System>
    <Provider Name="Application Error" Guid="{a0e9b465-b939-57d7-b27d-95d8e925ff57}" />
    <EventID>1000</EventID>
  </System>
  <EventData>
    <Data Name="AppName">ExampleGame-Win64-Shipping.exe</Data>
    <Data Name="AppVersion">4.19.2.0</Data>
    <Data Name="AppTimeStamp">5d6f1234</Data>
    <Data Name="ModuleName">ExampleLib.dll</Data>
    <Data Name="ModuleVersion">1.2.3.4</Data>
    <Data Name="ModuleTimeStamp">65a1b2c3</Data>
    <Data Name="ExceptionCode">c0000409</Data>
    <Data Name="FaultingOffset">000000000012ab34</Data>
    <Data Name="ProcessId">0x45e0</Data>
    <Data Name="ProcessCreationTime">0x1db4f0000000000</Data>
    <Data Name="AppPath">C:\Games\Example\Binaries\Win64\ExampleGame-Win64-Shipping.exe</Data>
    <Data Name="ModulePath">C:\Games\Example\Engine\Example&amp;Co\ExampleLib.dll</Data>
    <Data Name="IntegratorReportId">00000000-0000-0000-0000-000000000000</Data>
    <Data Name="PackageFullName" />
    <Data Name="PackageRelativeAppId" />
  </EventData>
</Event>"#;

    const WIN10_POSITIONAL_XML: &str = r#"<Event xmlns="http://schemas.microsoft.com/win/2004/08/events/event">
  <System>
    <Provider Name="Application Error" />
    <EventID>1000</EventID>
  </System>
  <EventData>
    <Data>ExampleGame.exe</Data>
    <Data>1.0.0.0</Data>
    <Data>60000000</Data>
    <Data>ucrtbase.dll</Data>
    <Data>10.0.19041.3636</Data>
    <Data>81cf5d89</Data>
    <Data>c0000409</Data>
    <Data>000000000007286e</Data>
    <Data>1a2b</Data>
    <Data>01d9000000000000</Data>
    <Data>C:\Games\Example\ExampleGame.exe</Data>
    <Data>C:\WINDOWS\System32\ucrtbase.dll</Data>
  </EventData>
</Event>"#;

    #[test]
    fn parses_win11_named_event_data_and_formats_detail() {
        let ev = parse_application_error_xml(WIN11_FASTFAIL_XML).expect("parsed win11 xml");
        assert_eq!(ev.app_name, "ExampleGame-Win64-Shipping.exe");
        assert_eq!(ev.module_name, "ExampleLib.dll");
        assert_eq!(ev.module_version, "1.2.3.4");
        assert_eq!(ev.exception_code, Some(0xC000_0409));
        assert_eq!(ev.fault_offset, Some(0x12ab34));
        assert_eq!(ev.process_id, Some(0x45e0));
        assert_eq!(
            ev.module_path,
            r"C:\Games\Example\Engine\Example&Co\ExampleLib.dll"
        );
        assert!(ev.matches_process("examplegame-win64-shipping.exe", 0x45e0, 0xC000_0409));
        assert!(!ev.matches_process("examplegame-win64-shipping.exe", 0x45e1, 0xC000_0409));
        assert!(!ev.matches_process("examplegame-win64-shipping.exe", 0x45e0, 0xC000_0005));
        assert!(!ev.matches_process("OtherGame.exe", 0x45e0, 0xC000_0409));
        let expected = r"crash details (Windows Event Log): module=ExampleLib.dll+0x12ab34 (version 1.2.3.4, path=C:\Games\Example\Engine\Example&Co\ExampleLib.dll)";
        assert_eq!(ev.format_detail().as_deref(), Some(expected));
    }

    #[test]
    fn parses_win10_positional_event_data() {
        let ev = parse_application_error_xml(WIN10_POSITIONAL_XML).expect("parsed win10 xml");
        assert_eq!(ev.app_name, "ExampleGame.exe");
        assert_eq!(ev.module_name, "ucrtbase.dll");
        assert_eq!(ev.module_version, "10.0.19041.3636");
        assert_eq!(ev.exception_code, Some(0xC000_0409));
        assert_eq!(ev.fault_offset, Some(0x7286e));
        assert_eq!(ev.process_id, Some(0x1a2b));
        assert!(ev.matches_process("ExampleGame.exe", 0x1a2b, 0xC000_0409));
        let expected = r"crash details (Windows Event Log): module=ucrtbase.dll+0x7286e (version 10.0.19041.3636, path=C:\WINDOWS\System32\ucrtbase.dll)";
        assert_eq!(ev.format_detail().as_deref(), Some(expected));
    }

    #[test]
    fn parses_memory_offset_and_invalid_process_id_aliases() {
        let xml = r#"<Event><EventData>
            <Data Name="AppName">Example.exe</Data>
            <Data Name="ModuleName">ExampleMod.dll</Data>
            <Data Name="ExceptionCode">0xc0000409</Data>
            <Data Name="MemoryOffset">0000000000004321</Data>
            <Data Name="InvalidProcessId">0x2233</Data>
        </EventData></Event>"#;
        let ev = parse_application_error_xml(xml).expect("parsed alias xml");
        assert_eq!(ev.fault_offset, Some(0x4321));
        assert_eq!(ev.process_id, Some(0x2233));
        assert!(ev.matches_process("Example.exe", 0x2233, 0xC000_0409));
        let expected = "crash details (Windows Event Log): module=ExampleMod.dll+0x4321";
        assert_eq!(ev.format_detail().as_deref(), Some(expected));
    }

    #[test]
    fn falls_back_to_app_name_when_process_id_is_missing() {
        let xml = r#"<Event><EventData>
            <Data Name="AppName">Example.exe</Data>
            <Data Name="ModuleName">Example.exe</Data>
            <Data Name="ModuleVersion">0.0.0.0</Data>
            <Data Name="ExceptionCode">0xc0000005</Data>
            <Data Name="FaultingOffset">0x00000010</Data>
            <Data Name="ModulePath">Example.exe</Data>
        </EventData></Event>"#;
        let ev = parse_application_error_xml(xml).expect("parsed xml");
        assert_eq!(ev.process_id, None);
        assert!(ev.matches_process("example.exe", 9999, 0xC000_0005));
        assert!(!ev.matches_process("other.exe", 9999, 0xC000_0005));
        assert_eq!(
            ev.format_detail().as_deref(),
            Some("crash details (Windows Event Log): module=Example.exe+0x10")
        );
    }

    #[test]
    fn ignores_non_crash_codes_and_malformed_xml() {
        assert!(is_windows_crash_code(0xC000_0409));
        assert!(is_windows_crash_code(0xC000_0005));
        assert!(!is_windows_crash_code(0));
        assert!(!is_windows_crash_code(1));
        assert!(!is_windows_crash_code(0xC000_013A));
        assert!(parse_application_error_xml("<Event></Event>").is_none());
        assert!(parse_application_error_xml("<Event><EventData></EventData></Event>").is_none());
    }
}
