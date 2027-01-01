//! D3D11/Vulkan split-screen compositing, DMA-BUF and shared-memory frame rings,
//! HDR tone mapping, pane geometry, and GPU/software egui rendering modularized from `app`.

#![deny(clippy::undocumented_unsafe_blocks)]
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::panic, clippy::unreachable)
)]

pub mod dmabuf;
pub mod frame;
pub mod frame_plan;
/// Pane layout and viewport geometry calculations.
pub mod geometry;
#[cfg(windows)]
pub mod gpu;
pub mod gpu_egui;
pub mod raster;
pub mod render;
pub mod ring;
pub mod tonemap;
pub mod vkblit;
pub mod vkblit_shaders;
