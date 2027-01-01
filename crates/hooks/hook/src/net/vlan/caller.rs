use super::state::HOOKS as VLAN_HOOKS;
use super::state::*;

static IN_LOADER: std::sync::OnceLock<fn() -> bool> = std::sync::OnceLock::new();

pub(crate) fn register_in_loader(f: fn() -> bool) {
    if IN_LOADER.set(f).is_err() {
        crate::log!(
            "warning: net::vlan::register_in_loader called more than once; ignoring duplicate"
        );
    }
}

/// Returns `(base, end)` of `peerparty_hook.dll` in memory (cached once).
fn hook_image_range() -> (usize, usize) {
    *RUNTIME.hook_range.get_or_init(|| {
        let mut m = std::ptr::null_mut();
        let flags =
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
        // SAFETY: `hook_image_range` is a valid code address inside this DLL, and `m` is valid out-memory.
        if unsafe { GetModuleHandleExW(flags, hook_image_range as *const () as *const u16, &mut m) }
            == 0
            || m.is_null()
        {
            return (0, 0);
        }
        let base = m as usize;
        // Read SizeOfImage from the PE optional header (offset 0x50 from PE signature).
        // SAFETY: `base` is the mapped base address of this loaded DLL with valid PE headers.
        let size = unsafe {
            let e_lfanew = std::ptr::read_unaligned((base + 0x3c) as *const u32) as usize;
            std::ptr::read_unaligned((base + e_lfanew + 0x50) as *const u32) as usize
        };
        (base, base.saturating_add(size))
    })
}

fn is_system_net_module(addr: usize) -> bool {
    let mut m = std::ptr::null_mut();
    let flags =
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
    // SAFETY: `addr` is a return address captured from the stack; `GetModuleHandleExW` handles non-module addresses safely.
    if unsafe { GetModuleHandleExW(flags, addr as *const u16, &mut m) } == 0 || m.is_null() {
        return false;
    }
    let base = m as usize;
    if let Some((_, is_net)) = crate::sys::lock_order::lock_ordered(
        &RUNTIME.module_net_cache,
        crate::sys::lock_order::LockLevel::Net,
        "vlan.module_net_cache",
    )
    .iter()
    .find(|(b, _)| *b == base)
    {
        return *is_net;
    }
    let mut buf = [0u16; 260];
    // SAFETY: `m` is a valid module handle (non-null, unchanged refcount while executing) and `buf` is 260 `u16`s.
    let len = unsafe { GetModuleFileNameW(m, buf.as_mut_ptr(), buf.len() as u32) } as usize;
    let name = String::from_utf16_lossy(buf.get(..len).unwrap_or(&buf)).to_ascii_lowercase();
    let file = name.rsplit('\\').next().unwrap_or(&name);
    let is_net = matches!(
        file,
        "ws2_32.dll"
            | "mswsock.dll"
            | "iphlpapi.dll"
            | "dnsapi.dll"
            | "nsi.dll"
            | "winnsi.dll"
            | "fwpuclnt.dll"
    );
    let mut cache = crate::sys::lock_order::lock_ordered(
        &RUNTIME.module_net_cache,
        crate::sys::lock_order::LockLevel::Net,
        "vlan.module_net_cache",
    );
    if cache.len() < 128 && !cache.iter().any(|(b, _)| *b == base) {
        cache.push((base, is_net));
    }
    is_net
}

/// Whether the immediate non-Winsock caller of a hooked control-plane API is inside
/// `peerparty_hook.dll` (PeerParty's own mesh, forwarder, HTTPS, STUN, DHT or IPC),
/// rather than the game (even when the game is running inside an SDK callback we invoked).
#[inline(never)]
pub(crate) fn caller_is_peerparty() -> bool {
    if bypassed() {
        return true;
    }
    if game_caller() {
        return false;
    }
    let (base, end) = hook_image_range();
    if base == 0 {
        return false;
    }
    let mut frames = [std::ptr::null_mut(); 10];
    // Skip `caller_is_peerparty` itself (`frames[0]` is our `#[inline(never)]` detour,
    // `frames[1]` is the detour's caller).
    // SAFETY: `frames` is a valid writable array of 10 pointers and `back_trace_hash` is null.
    let n = unsafe {
        RtlCaptureStackBackTrace(
            1,
            frames.len() as u32,
            frames.as_mut_ptr(),
            std::ptr::null_mut(),
        )
    } as usize;
    let start = 1.min(n);
    for &f in frames.get(start..n).unwrap_or(&[]) {
        let a = f as usize;
        if a == 0 {
            return false;
        }
        if a >= base && a < end {
            return true;
        }
        if is_system_net_module(a) {
            continue;
        }
        return false;
    }
    false
}

/// Synthetic RFC-safe hostname used in Public Sessions mode so games that put
/// `gethostname()` into LAN server names don't leak the PC's computer name.
pub(super) fn public_synthetic_hostname(peer: &PeerId) -> Option<String> {
    if crate::config::HookConfig::global().net.public != Some(true) {
        return None;
    }
    if let Ok(raw) = std::env::var(peerparty_protocol::env::PUBLIC_NAME)
        && !raw.trim().is_empty()
    {
        let clean: String = raw
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
            .take(24)
            .collect();
        if !clean.is_empty() {
            return Some(clean);
        }
    }
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(13);
    out.push_str("player-");
    for &b in peer.0.iter().take(3) {
        if let Some(&hi) = HEX.get((b >> 4) as usize) {
            out.push(hi as char);
        }
        if let Some(&lo) = HEX.get((b & 0x0f) as usize) {
            out.push(lo as char);
        }
    }
    Some(out)
}

pub(super) fn real_hostname() -> String {
    let mut buf = [0u16; 256];
    let mut len = buf.len() as u32;
    // SAFETY: `buf` is a writable buffer of `len` UTF-16 code units.
    let ok = unsafe {
        windows_sys::Win32::System::SystemInformation::GetComputerNameExW(
            windows_sys::Win32::System::SystemInformation::ComputerNameDnsHostname,
            buf.as_mut_ptr(),
            &mut len,
        )
    };
    if ok != 0 && len > 0 {
        String::from_utf16_lossy(buf.get(..len as usize).unwrap_or(&buf))
    } else {
        String::new()
    }
}

/// Lazily snapshots the PC's real non-loopback IPv4 addresses and directed subnet
/// broadcasts outside the Windows loader lock, calling the unhooked `GetAdaptersAddresses`.
pub(super) fn real_interfaces(st: &State) -> (&[Ipv4Addr], &[Ipv4Addr]) {
    if let Some((ips, subs)) = st.real_ifaces.get() {
        return (ips, subs);
    }
    if IN_LOADER.get().is_some_and(|f| f()) {
        return (&[], &[]);
    }
    let (ips, subs) = st.real_ifaces.get_or_init(|| {
        let _bypass = BypassGuard::enter();
        snapshot_real_interfaces()
    });
    (ips, subs)
}

fn snapshot_real_interfaces() -> (Vec<Ipv4Addr>, Vec<Ipv4Addr>) {
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST,
        GetAdaptersAddresses,
    };
    let mut ips = Vec::new();
    let mut subnets = Vec::new();
    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut len = 16384u32;
    // Use a `u64`-backed buffer so `IP_ADAPTER_ADDRESSES_LH` is always 8-byte aligned.
    let mut buf = vec![0u64; (len as usize).div_ceil(size_of::<u64>())];
    let call_gaa = |buf: &mut [u64], len: &mut u32| -> u32 {
        match VLAN_HOOKS.get_adapters_addresses.get() {
            // SAFETY: `buf` is 8-byte aligned and writable for `*len` bytes (allocated to cover `len`).
            Some(real) => unsafe {
                real.call(
                    AF_INET as u32,
                    flags,
                    std::ptr::null_mut(),
                    buf.as_mut_ptr().cast(),
                    len,
                )
            },
            // SAFETY: `buf` is 8-byte aligned and writable for `*len` bytes (allocated to cover `len`).
            None => unsafe {
                GetAdaptersAddresses(
                    AF_INET as u32,
                    flags,
                    std::ptr::null_mut(),
                    buf.as_mut_ptr().cast(),
                    len,
                )
            },
        }
    };
    let mut rc = call_gaa(&mut buf, &mut len);
    if rc == 111 && len > 0 && len <= 1_048_576 {
        buf.resize((len as usize).div_ceil(size_of::<u64>()), 0);
        rc = call_gaa(&mut buf, &mut len);
    }
    if rc == 0 {
        let mut p = buf.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
        while !p.is_null() {
            // SAFETY: `GetAdaptersAddresses` succeeded and returned a valid linked list inside `buf`.
            let a = unsafe { &*p };
            if a.IfType != IF_TYPE_SOFTWARE_LOOPBACK {
                let mut u = a.FirstUnicastAddress;
                while !u.is_null() {
                    // SAFETY: `FirstUnicastAddress` links valid entries inside `buf`.
                    let ua = unsafe { &*u };
                    if !ua.Address.lpSockaddr.is_null()
                        && ua.Address.iSockaddrLength >= size_of::<SOCKADDR_IN>() as i32
                    {
                        // SAFETY: `lpSockaddr` is non-null with length at least `size_of::<SOCKADDR_IN>()`.
                        let sin =
                            unsafe { ua.Address.lpSockaddr.cast::<SOCKADDR_IN>().read_unaligned() };
                        if sin.sin_family == AF_INET {
                            // SAFETY: `sin_family == AF_INET`, so `S_addr` is the active union field.
                            let ip =
                                Ipv4Addr::from(unsafe { sin.sin_addr.S_un.S_addr }.to_ne_bytes());
                            if !ip.is_loopback() && !ip.is_unspecified() && !ips.contains(&ip) {
                                ips.push(ip);
                            }
                            if ua.OnLinkPrefixLength > 0 && ua.OnLinkPrefixLength < 32 {
                                let mask = !0u32 << (32 - ua.OnLinkPrefixLength);
                                let bcast = Ipv4Addr::from(u32::from(ip) | !mask);
                                if !subnets.contains(&bcast) {
                                    subnets.push(bcast);
                                }
                            }
                        }
                    }
                    u = ua.Next;
                }
            }
            p = a.Next;
        }
    }
    (ips, subnets)
}
