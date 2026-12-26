//! Small shared primitives that belong to no one SDK: the stand-ins (photon/, ugs/,
//! playfab/, demonware/, xboxlive/, eos/, galaxy/) all build on these, and none of them
//! reaches into another stand-in for one.
//!
//! - baas.rs: host pattern matching, bounded `config.json` loading, and SDK detection.
//! - crypto.rs: SHA-256, SHA-1, MD5, AES (CBC, GCM), HMAC-SHA256, random bytes.
//! - encoding.rs: base64 / base64url, GUID-shaped text, random text.
//! - http.rs: HTTP/1.1 message pieces (chunked bodies, status reasons, refusal path normalization).
//! - json.rs: the protocol crate's JSON, for the pipe and the services' REST bodies.
//! - lobbychat.rs: shared lobby chat framing helpers.
//! - local_store.rs: where a stand-in keeps a game's data on disk, and safe file names.
//! - time.rs: Unix time and ISO 8601 dates.
//! - ws.rs: WebSocket (RFC 6455) handshake and framing.

pub mod baas;
pub mod crypto;
pub mod encoding;
pub mod http;
pub mod json;
pub mod lobbychat;
pub mod local_store;
pub mod time;
pub mod ws;
