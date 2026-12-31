//! Has the game take PeerParty's certificate where Ubisoft's sign-in sends one signed by
//! Ubisoft (hook_ubisoft's `agora`): the game's own check of that signature, linked into it,
//! is found by its bytes and answers "good" for that one certificate. Any other is checked
//! as it was. The games that have it are 32-bit.

#[cfg(target_arch = "x86")]
mod x86 {
    use std::sync::Once;

    use crate::log;
    use crate::sys::detour::{Armed, DetourSlot};
    use crate::sys::scan::{self, Found, Pattern};
    use crate::sys::win::LastErrorGuard;

    /// (signature, its length, what it is over, its length, the key) -> 0 when it is good.
    type Verify = unsafe extern "C" fn(*const u8, u32, *const u8, u32, usize) -> i32;

    static VERIFY: DetourSlot<Verify> = DetourSlot::new();

    /// The start of the function, its addresses left open: SHA-256 of the body, then
    /// LibTomCrypt's check with PSS padding and 8 bytes of salt.
    const PATTERN: &str = "55 8B EC 83 EC 50 A1 ?? ?? ?? ?? 33 C5 89 45 FC 83 65 B8 00 53 8B 5D 18 \
         56 8B 75 10 57 FF 35 ?? ?? ?? ?? 8B 7D 08 C7 45 B4 40 00 00 00 E8 ?? ?? ?? ?? 8D 4D B4 51";

    /// Longer than any certificate the game takes.
    const MAX_CERTIFICATE: u32 = 0x2000;

    crate::sys::ffi::ffi_fn! {
        unsafe extern "C" fn verify(
            signature: *const u8,
            signature_len: u32,
            body: *const u8,
            len: u32,
            key: usize,
        ) -> i32 = 1; {
            {
                let _last_err = LastErrorGuard::new();
                if !body.is_null()
                    && len > 0
                    && len <= MAX_CERTIFICATE
                    && crate::sys::read::readable(body as usize, len as usize)
                {
                    // SAFETY: `body` is non-null, `len` is in `1..=MAX_CERTIFICATE`, checked
                    // readable just above, and kept alive by the game until this returns.
                    let body = unsafe { std::slice::from_raw_parts(body, len as usize) };
                    if peerparty_hook_ubisoft::is_our_certificate(body) {
                        log!("ubisoft agora: PeerParty's certificate taken");
                        return 0;
                    }
                }
            }
            // SAFETY: the game's own function, given the arguments it was called with.
            VERIFY.call_or(1, |d| unsafe {
                d.call(signature, signature_len, body, len, key)
            })
        }
    }

    /// Looks for the check in the game's own program, once.
    pub(crate) fn arm() {
        static ONCE: Once = Once::new();
        ONCE.call_once(|| {
            use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
            // SAFETY: a null name asks for the program's own module, always loaded.
            let base = unsafe { GetModuleHandleW(std::ptr::null()) } as usize;
            let Ok(pattern) = Pattern::parse(PATTERN) else {
                return;
            };
            let Found::At(at) = scan::find(base, &pattern) else {
                log!("ubisoft agora: no certificate check in this game");
                return;
            };
            // SAFETY: `at` was matched by `PATTERN` in the game module as the certificate check entry.
            let armed =
                unsafe { VERIFY.try_arm_at(at, verify, "ubisoft", "agora certificate", true) };
            if armed != Armed::Hooked {
                log!("ubisoft agora: the game's certificate check could not be hooked");
            }
        });
    }
}

/// Called when the game looks for Ubisoft's matchmaking, well before it signs in.
pub(crate) fn arm() {
    #[cfg(target_arch = "x86")]
    x86::arm();
}
