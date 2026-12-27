//! Linux OpenGL / EGL / GLX capture implementation.

mod capture;
mod export;
mod hooks;
mod surface;
mod symbols;
mod sys;
mod vk_alloc;

pub use hooks::{
    eglDestroyContext, eglGetProcAddress, eglSwapBuffers, glXDestroyContext, glXGetProcAddress,
    glXGetProcAddressARB, glXSwapBuffers,
};

#[cfg(test)]
pub(super) use vk_alloc::{GlxVkAllocator, TestImageFuncs, TestMemoryFuncs, TestSyncRelayFuncs};

use std::sync::OnceLock;

use peerparty_protocol::env;

use super::{check_gl_skip_swap, is_gl_layer_enabled};

fn gl_layer_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(is_gl_layer_enabled)
}

fn gl_skip_swap_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        let val = std::env::var(env::GL_SKIP_SWAP).ok();
        check_gl_skip_swap(val.as_deref())
    })
}
