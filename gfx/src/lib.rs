//! D3D11/Vulkan split-screen compositing, DMA-BUF and shared-memory frame rings,
//! HDR tone mapping, pane geometry, and GPU/software egui rendering modularized from `app`.

#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

pub mod dmabuf;
pub mod frame;
pub mod frame_plan;
pub mod geometry;
#[cfg(windows)]
pub mod gpu;
pub mod gpu_egui;
pub mod raster;
pub mod render;
pub mod ring;
#[cfg_attr(not(unix), expect(dead_code, reason = "used only on Unix targets"))]
pub mod tonemap;
pub mod vkblit;
pub mod vkblit_shaders;
