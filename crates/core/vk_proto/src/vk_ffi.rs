//! Hand-rolled Vulkan ABI types, constants, `#[repr(C)]` structs, and function pointer aliases.
//!
//! Split across sibling files (`vk_ffi_consts.rs`, `vk_ffi_pfn.rs`, `vk_ffi_structs.rs`,
//! `vk_ffi_ext.rs`, `vk_ffi_raw*.rs`) to keep every source file under the 1,000-line ceiling while
//! re-exporting the exact `peerparty_vk_proto::vk_ffi::*` namespace.

#[path = "vk_ffi_consts.rs"]
mod consts;
#[path = "vk_ffi_ext.rs"]
mod ext;
#[path = "vk_ffi_pfn.rs"]
mod pfn;
#[path = "vk_ffi_structs.rs"]
mod structs;

#[path = "vk_ffi_raw.rs"]
pub mod raw;

#[cfg(test)]
#[path = "vk_ffi_tests.rs"]
mod tests;

pub use consts::*;
pub use ext::*;
pub use pfn::*;
pub use structs::*;
