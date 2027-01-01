//! TLS for the local HTTPS server (mod.rs), with nothing but Windows' own crypto.
//!
//! - A self-signed certificate for every name the services on the server answer for
//!   (`HttpsService::cert_names`: `*.playfabapi.com`, Unity Gaming Services' hosts,
//!   Demonware's sign-in hosts, the Xbox Live friends hosts), made once per process. Its
//!   RSA key lives in the user's key container `peerparty-playfab` (SChannel needs a
//!   persisted key; it's reused on later runs).
//! - An SChannel server stream (`AcceptSecurityContext` / `EncryptMessage` /
//!   `DecryptMessage`) over a loopback TCP connection; the client side (client.rs) uses
//!   the same stream.
//! - Trust: crypt32's `CertGetCertificateChain` is hooked, and only for that exact
//!   certificate it builds the chain with an engine whose sole root is the certificate
//!   itself. Every other chain, and every other process, is untouched; nothing goes into
//!   a certificate store.
//! - Trust for Unity's TLS (UnityTls verifies against the root list it reads itself):
//!   crypt32's `CertOpenStore` is hooked, and a ROOT system store the game opens comes
//!   back as a collection of the real store and an in-memory store with the certificate.
//!   Windows' stores aren't written; see "trust for Unity's own TLS" below.

mod ca_bundle;
mod cache;
mod mint;
mod root_store;
mod stream;
#[cfg(test)]
mod tests;
mod trust;
mod types;

pub(crate) use ca_bundle::preseed_ca_bundle_env;
pub(crate) use cache::session_ca_pem_path;
#[cfg(test)]
pub(super) use cache::{cert, cert_for_host, root_ca};
pub(crate) use root_store::{arm_root_store, note_open_store};
pub(crate) use stream::TlsStream;
pub(super) use stream::{buf, desc, read_more};
pub(crate) use trust::{arm_crypt32, curl_pin, is_peerparty, note_crypt32};
#[cfg(test)]
use types::{
    CERT_STORE_PROV_MEMORY, CERT_STORE_PROV_SYSTEM_W, Cert, CertCache, MAX_DYNAMIC_CERTS, STATE,
    X509_ASN_ENCODING,
};
pub(super) use types::{
    MAX_HANDSHAKE, SEC_E_INCOMPLETE_MESSAGE, SEC_E_OK, SEC_I_CONTINUE_NEEDED, SECBUFFER_EMPTY,
    SECBUFFER_EXTRA, SECBUFFER_TOKEN, SECPKG_ATTR_STREAM_SIZES, os_error,
};

pub fn ready() -> bool {
    cache::cert().is_some()
}
