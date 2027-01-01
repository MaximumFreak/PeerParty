//! A player's long-term signing key (Ed25519), the key its `PeerId` is the hash of, and
//! the proofs made with it: the mesh hello's, a relayed connection's, a sign-in ticket's,
//! and generic application signatures (`sign_bytes`). Crate-level so identity, the mesh
//! and the engine use it without going through the internet layer.

use std::fmt;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use sha2::{Digest, Sha256};
use zeroize::Zeroize;

use crate::{hex, unhex};
use peerparty_base::PeerId;

/// Length in bytes of an Ed25519 public key.
pub const KEY_LEN: usize = 32;
/// Length in bytes of an Ed25519 signature.
pub const SIG_LEN: usize = 64;
/// What a copy signs to prove its key to the copy it shakes hands with on the mesh.
const HELLO_CONTEXT: &[u8] = b"peerparty mesh hello v3";
const TICKET_CONTEXT: &[u8] = b"peerparty auth ticket v1";
/// What a copy signs to set up a connection through another player (`lan::relay`).
const RELAY_CONTEXT: &[u8] = b"peerparty relay v1\0";
/// What `sign_bytes` puts before a caller's context and message: nothing else PeerParty
/// signs starts with it, so an application signature is never a hello's, a relay's or a
/// ticket's proof.
const APP_CONTEXT: &[u8] = b"peerparty app v1\0";

/// A player's long-term signing key.
pub struct IdentityKey {
    key: SigningKey,
}

impl fmt::Debug for IdentityKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "IdentityKey({})", self.fingerprint())
    }
}

impl IdentityKey {
    /// Generates a new random Ed25519 identity key.
    pub fn generate() -> IdentityKey {
        IdentityKey::from_seed(crate::crypto::random_array())
    }

    /// Constructs an identity key from a 32-byte secret seed.
    pub fn from_seed(mut seed: [u8; 32]) -> IdentityKey {
        let key = SigningKey::from_bytes(&seed);
        seed.zeroize();
        IdentityKey { key }
    }

    /// The key in a key file's text (its 32-byte seed in hex), as `load_or_create`
    /// reads it.
    pub fn from_text(text: &str) -> Option<IdentityKey> {
        let mut seed = unhex::<32>(text)?;
        let key = IdentityKey::from_seed(seed);
        seed.zeroize();
        Some(key)
    }

    /// Loads the key at `path`, or makes one and saves it there. A key that can't be
    /// saved still works for this run.
    ///
    /// A player's id is this key's hash, and games keep saves under ids made from it, so
    /// a key is never written over while it might still be read: a file that is there but
    /// can't be read now (another program has it open) gets a key for this run only. One
    /// that reads as something else is kept beside it as `.bad`. A new key is written
    /// whole or not at all.
    pub fn load_or_create(path: &Path) -> IdentityKey {
        match std::fs::read_to_string(path) {
            Ok(mut s) => {
                let parsed = IdentityKey::from_text(&s);
                s.zeroize();
                if let Some(k) = parsed {
                    tighten_private_permissions(path);
                    return k;
                }
                let _ = std::fs::rename(path, path.with_extension("bad"));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return IdentityKey::generate(),
        }
        let k = IdentityKey::generate();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        static KEY_NONCE: AtomicU64 = AtomicU64::new(0);
        let mut key_hex = hex(k.key.as_bytes());
        let pid = std::process::id();
        let mut written_tmp = None;
        for _ in 0..16 {
            let n = KEY_NONCE.fetch_add(1, Ordering::Relaxed);
            let tmp = path.with_extension(format!("new-{pid}-{n}"));
            match write_private_new(&tmp, key_hex.as_bytes()) {
                Ok(()) => {
                    written_tmp = Some(tmp);
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(_) => break,
            }
        }
        key_hex.zeroize();
        let Some(tmp) = written_tmp else {
            return k;
        };
        match std::fs::hard_link(&tmp, path) {
            Ok(()) => {
                let _ = std::fs::remove_file(&tmp);
                k
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                let _ = std::fs::remove_file(&tmp);
                if let Ok(mut s) = std::fs::read_to_string(path) {
                    let parsed = IdentityKey::from_text(&s);
                    s.zeroize();
                    if let Some(existing) = parsed {
                        tighten_private_permissions(path);
                        return existing;
                    }
                }
                k
            }
            Err(_) => {
                if !path.exists() {
                    let _ = std::fs::rename(&tmp, path);
                }
                let _ = std::fs::remove_file(&tmp);
                k
            }
        }
    }

    /// Proof for the mesh's hello that the signer holds this key: its signature over
    /// the game, and over both sides' ids and the numbers each made up for this one
    /// connection (so it is no use on another connection, or to anyone but `to`).
    pub fn sign_hello(
        &self,
        game: &str,
        mine: (PeerId, &[u8; 16]),
        to: (PeerId, &[u8; 16]),
    ) -> [u8; SIG_LEN] {
        self.sign(&hello_transcript(game, mine, to))
    }

    /// Returns the 32-byte Ed25519 public key corresponding to this signing key.
    pub fn public(&self) -> [u8; KEY_LEN] {
        self.key.verifying_key().to_bytes()
    }

    /// A game's sign-in ticket's proof (`Lan::auth_ticket`): this key's signature over
    /// the game and a number made up for this ticket.
    pub fn sign_ticket(&self, game: &str, nonce: &[u8; 16]) -> [u8; SIG_LEN] {
        self.sign(&ticket_transcript(game, nonce))
    }

    /// A relayed connection's offer or answer (`lan::relay`): this key's signature over
    /// `t`, under a context nothing else is signed with.
    pub fn sign_relay(&self, t: &[u8]) -> [u8; SIG_LEN] {
        self.sign(&[RELAY_CONTEXT, t].concat())
    }

    /// A signature over `msg` for `context` (a front end's own name for what it signs),
    /// apart from everything PeerParty itself signs (see APP_CONTEXT). `verify_bytes`
    /// checks it.
    pub fn sign_bytes(&self, context: &str, msg: &[u8]) -> [u8; SIG_LEN] {
        self.sign(&app_transcript(context, msg))
    }

    /// Returns the short shareable fingerprint for this identity key.
    pub fn fingerprint(&self) -> String {
        fingerprint(&self.public())
    }

    pub(crate) fn sign(&self, msg: &[u8]) -> [u8; SIG_LEN] {
        self.key.sign(msg).to_bytes()
    }
}

fn hello_transcript(
    game: &str,
    signer: (PeerId, &[u8; 16]),
    verifier: (PeerId, &[u8; 16]),
) -> Vec<u8> {
    let mut t = Vec::with_capacity(HELLO_CONTEXT.len() + 4 + game.len() + 64);
    t.extend_from_slice(HELLO_CONTEXT);
    t.extend_from_slice(&(game.len() as u32).to_le_bytes());
    t.extend_from_slice(game.as_bytes());
    for (id, nonce) in [signer, verifier] {
        t.extend_from_slice(&id.0);
        t.extend_from_slice(nonce);
    }
    t
}

fn ticket_transcript(game: &str, nonce: &[u8; 16]) -> Vec<u8> {
    let mut t = Vec::with_capacity(TICKET_CONTEXT.len() + 4 + game.len() + 16);
    t.extend_from_slice(TICKET_CONTEXT);
    t.extend_from_slice(&(game.len() as u32).to_le_bytes());
    t.extend_from_slice(game.as_bytes());
    t.extend_from_slice(nonce);
    t
}

/// Whether `sig` is `IdentityKey::sign_ticket` by the holder of `key`; the id it proves
/// is `PeerId::of_key(key)`.
pub fn ticket_proves(
    key: &[u8; KEY_LEN],
    sig: &[u8; SIG_LEN],
    game: &str,
    nonce: &[u8; 16],
) -> bool {
    VerifyingKey::from_bytes(key).is_ok_and(|vk| {
        vk.verify_strict(&ticket_transcript(game, nonce), &Signature::from_bytes(sig))
            .is_ok()
    })
}

/// Whether `sig` is `IdentityKey::sign_hello` by the holder of `key`, as `signer`, for
/// `verifier` (us), and `key` is the one `signer`'s id comes from.
pub fn hello_proves(
    key: &[u8; KEY_LEN],
    sig: &[u8; SIG_LEN],
    game: &str,
    signer: (PeerId, &[u8; 16]),
    verifier: (PeerId, &[u8; 16]),
) -> bool {
    PeerId::of_key(key) == signer.0
        && VerifyingKey::from_bytes(key).is_ok_and(|vk| {
            vk.verify_strict(
                &hello_transcript(game, signer, verifier),
                &Signature::from_bytes(sig),
            )
            .is_ok()
        })
}

/// Whether `sig` is `IdentityKey::sign_relay` of `t` by the holder of `key`.
pub fn relay_proves(key: &[u8; KEY_LEN], sig: &[u8; SIG_LEN], t: &[u8]) -> bool {
    VerifyingKey::from_bytes(key).is_ok_and(|vk| {
        vk.verify_strict(&[RELAY_CONTEXT, t].concat(), &Signature::from_bytes(sig))
            .is_ok()
    })
}

fn app_transcript(context: &str, msg: &[u8]) -> Vec<u8> {
    let mut t = Vec::with_capacity(APP_CONTEXT.len() + 4 + context.len() + msg.len());
    t.extend_from_slice(APP_CONTEXT);
    t.extend_from_slice(&(context.len() as u32).to_le_bytes());
    t.extend_from_slice(context.as_bytes());
    t.extend_from_slice(msg);
    t
}

/// Whether `sig` is `IdentityKey::sign_bytes(context, msg)` by the holder of `key`.
pub fn verify_bytes(key: &[u8; KEY_LEN], context: &str, msg: &[u8], sig: &[u8; SIG_LEN]) -> bool {
    VerifyingKey::from_bytes(key).is_ok_and(|vk| {
        vk.verify_strict(&app_transcript(context, msg), &Signature::from_bytes(sig))
            .is_ok()
    })
}

/// A public key's short, shareable form: "3fa9-c1d2-0b7e-55aa" (64 bits of a hash).
pub fn fingerprint(key: &[u8; KEY_LEN]) -> String {
    let h = Sha256::new()
        .chain_update(b"peerparty public id")
        .chain_update(key)
        .finalize();
    let s = hex(h.get(..8).unwrap_or_default());
    let mut out = String::with_capacity(19);
    for (i, chunk) in s.as_bytes().as_chunks::<4>().0.iter().take(4).enumerate() {
        if i > 0 {
            out.push('-');
        }
        out.push_str(std::str::from_utf8(chunk).unwrap_or_default());
    }
    out
}

/// A fingerprint as typed (any case, with or without dashes), in its usual form.
pub fn normalize_fingerprint(s: &str) -> Option<String> {
    let mut h: String = s
        .chars()
        .filter(|c| !matches!(c, '-' | ' ' | ':'))
        .collect();
    h.make_ascii_lowercase();
    if h.len() != 16 || !h.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = String::with_capacity(19);
    for (i, chunk) in h.as_bytes().as_chunks::<4>().0.iter().take(4).enumerate() {
        if i > 0 {
            out.push('-');
        }
        out.push_str(std::str::from_utf8(chunk).unwrap_or_default());
    }
    Some(out)
}

fn write_private_new(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;

    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = f.set_permissions(std::fs::Permissions::from_mode(0o600));
    }
    if let Err(e) = f.write_all(data) {
        drop(f);
        let _ = std::fs::remove_file(path);
        return Err(e);
    }
    Ok(())
}

#[cfg(unix)]
fn tighten_private_permissions(path: &Path) {
    use std::os::unix::fs::PermissionsExt;

    if let Ok(meta) = std::fs::metadata(path)
        && meta.permissions().mode() & 0o077 != 0
    {
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
}

#[cfg(not(unix))]
fn tighten_private_permissions(_path: &Path) {
    // On Windows, identity keys live under the user's profile directory (e.g.
    // `%APPDATA%` / `%LOCALAPPDATA%`), which inherits a per-user ACL restricting
    // access to the owning account, SYSTEM, and Administrators.
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn application_signatures_hold_only_for_their_context_and_message() {
        let (k, other) = (IdentityKey::generate(), IdentityKey::generate());
        let sig = k.sign_bytes("ctx", b"msg");
        assert!(verify_bytes(&k.public(), "ctx", b"msg", &sig));
        assert!(!verify_bytes(&other.public(), "ctx", b"msg", &sig));
        assert!(!verify_bytes(&k.public(), "ctx2", b"msg", &sig));
        assert!(!verify_bytes(&k.public(), "ctx", b"msh", &sig));
        // Never one of PeerParty's own proofs.
        let nonce = [7u8; 16];
        assert!(!ticket_proves(
            &k.public(),
            &k.sign_bytes("", &nonce),
            "",
            &nonce
        ));
    }

    #[cfg(unix)]
    #[test]
    fn load_or_create_uses_owner_only_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("pp-idkey-perms-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("slot-0.ed25519");

        let created = IdentityKey::load_or_create(&path);
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "new key file should be 0600, got {mode:o}");

        // Existing world-readable key files are tightened on load while keeping the key.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let loaded = IdentityKey::load_or_create(&path);
        assert_eq!(created.public(), loaded.public());
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode, 0o600,
            "loaded key file should be tightened to 0600, got {mode:o}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn concurrent_load_or_create_agrees_on_one_key_without_leaking_temps() {
        let dir = std::env::temp_dir().join(format!("pp-idkey-race-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("slot-0.ed25519");
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));
        let handles: Vec<_> = (0..4)
            .map(|_| {
                let p = path.clone();
                let b = std::sync::Arc::clone(&barrier);
                std::thread::spawn(move || {
                    b.wait();
                    IdentityKey::load_or_create(&p).public()
                })
            })
            .collect();
        let keys: Vec<[u8; KEY_LEN]> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        for k in &keys[1..] {
            assert_eq!(k, &keys[0], "concurrent creators must converge on one key");
        }
        let entries: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec!["slot-0.ed25519"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
