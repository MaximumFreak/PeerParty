//! GPU `egui` mesh & texture renderer shared by the compositor's UI layers:
//! Layer 0 (underlay / launcher shell) and Layer 2 (live overlay / Layout Studio / Input Stage).
//!
//! Keeps a CPU mirror of every uploaded `egui` texture (`EguiTextureCache`) so device resets
//! or multi-GPU adapter migrations restore fonts and covers automatically without asking `egui`
//! to re-emit its atlas. On Windows, `D3d11Egui` renders premultiplied-alpha tessellated
//! triangles directly onto the compositor's D3D11 swap chain (both SDR `BGRA8` and HDR scRGB
//! `RGBA16F` at Windows' SDR white level) using only System32 `d3d11.dll` and `d3dcompiler_47.dll`.
//! On Linux/SteamOS, `vkblit::egui::VulkanEgui` renders the same `EguiLayer` meshes directly
//! onto the Vulkan compositor swap chain.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

pub use egui::{TextureId, TexturesDelta};

static NEXT_TEXTURE_CACHE_ID: AtomicU64 = AtomicU64::new(1);

/// One tessellated `egui` frame ready for GPU composition.
#[derive(Clone)]
pub struct EguiLayer {
    /// Tessellated clipped primitives produced by `egui::Context::tessellate`.
    pub shapes: Vec<egui::ClippedPrimitive>,
    /// Scale factor mapping logical points to physical target pixels.
    pub pixels_per_point: f32,
}

/// CPU-side RGBA8 mirror of an `egui` texture (font atlas, cover art, icons).
#[derive(Clone)]
pub struct CachedTexture {
    /// Texture width in pixels.
    pub width: u32,
    /// Texture height in pixels.
    pub height: u32,
    /// Premultiplied sRGBA8 pixels (`width * height * 4` bytes).
    pub rgba: Vec<u8>,
    /// Filtering and wrap options supplied with the latest `ImageDelta`.
    pub options: egui::TextureOptions,
    /// Monotonic revision incremented on every create/sub-rect update.
    pub rev: u64,
}

impl CachedTexture {
    /// Returns the tight RGBA8 byte size (`width * height * 4`) when the texture has
    /// non-zero dimensions and `rgba` contains at least that many bytes.
    pub fn byte_len(&self) -> Option<usize> {
        if self.width == 0 || self.height == 0 {
            return None;
        }
        let bytes = (self.width as usize)
            .checked_mul(self.height as usize)?
            .checked_mul(4)?;
        (self.rgba.len() >= bytes).then_some(bytes)
    }

    /// Whether this texture should be sampled with bilinear filtering (`true`) or nearest-neighbor (`false`).
    pub fn uses_linear_filter(&self) -> bool {
        self.options.magnification != egui::TextureFilter::Nearest
    }
}

/// Shared GPU vertex layout for tessellated `egui` meshes across both D3D11 and Vulkan.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EguiVertex {
    /// Vertex position `[x, y]` in physical target pixels.
    pub pos: [f32; 2],
    /// Normalized texture coordinates `[u, v]`.
    pub uv: [f32; 2],
    /// Premultiplied sRGBA8 vertex color.
    pub color: [u8; 4],
}

const _: () = assert!(std::mem::size_of::<EguiVertex>() == 20);

/// Clipped pixel scissor rectangle in target-space coordinates (`[x, y, width, height]`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EguiScissor {
    /// Left pixel coordinate.
    pub x: u32,
    /// Top pixel coordinate.
    pub y: u32,
    /// Scissor width in pixels.
    pub width: u32,
    /// Scissor height in pixels.
    pub height: u32,
}

impl EguiScissor {
    /// Vulkan `VkRect2D` layout: `[offset.x, offset.y, extent.width, extent.height]`.
    pub const fn to_vk(self) -> [u32; 4] {
        [self.x, self.y, self.width, self.height]
    }

    /// D3D11 `D3D11_RECT` layout: `[left, top, right, bottom]`.
    pub const fn to_d3d11(self) -> [i32; 4] {
        let left = self.x as i32;
        let top = self.y as i32;
        [
            left,
            top,
            left.saturating_add(self.width as i32),
            top.saturating_add(self.height as i32),
        ]
    }
}

/// Coalesced GPU draw batch sharing a single `(scissor, tex_id)` state with base-vertex
/// offsets already baked into `idxs`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EguiDrawBatch {
    /// Scissor rectangle applied while drawing this batch.
    pub scissor: EguiScissor,
    /// `egui` texture bound for this batch.
    pub tex_id: egui::TextureId,
    /// Starting offset into the flattened index buffer.
    pub index_start: u32,
    /// Number of indices in this draw call.
    pub index_count: u32,
}

/// Returns `true` when cached GPU vertex/index buffers can be reused without re-flattening
/// or re-uploading `egui` meshes (`layer_rev == 0` disables caching).
pub fn egui_mesh_cache_hit<K: Eq>(
    layer_rev: u64,
    cached_key: &K,
    current_key: &K,
    buffers_ready: bool,
) -> bool {
    layer_rev != 0 && buffers_ready && cached_key == current_key
}

/// Backend-agnostic geometry preparation: flattens tessellated `egui` meshes into `verts`,
/// `idxs` (with base vertex baked in), and coalesced `(scissor, tex_id)` draw batches
/// clipped to `target_size`.
pub fn build_egui_batches(
    layer: &EguiLayer,
    target_size: (u32, u32),
    verts: &mut Vec<EguiVertex>,
    idxs: &mut Vec<u32>,
    batches: &mut Vec<EguiDrawBatch>,
) {
    verts.clear();
    idxs.clear();
    batches.clear();
    if target_size.0 == 0 || target_size.1 == 0 || layer.shapes.is_empty() {
        return;
    }
    let ppp = layer.pixels_per_point.max(0.25);
    let (tw, th) = (
        i32::try_from(target_size.0).unwrap_or(i32::MAX),
        i32::try_from(target_size.1).unwrap_or(i32::MAX),
    );

    for clipped in &layer.shapes {
        let egui::epaint::Primitive::Mesh(mesh) = &clipped.primitive else {
            continue;
        };
        if mesh.vertices.is_empty() || mesh.indices.is_empty() {
            continue;
        }
        let r = clipped.clip_rect;
        let left = (r.min.x * ppp).floor().clamp(0.0, tw as f32) as i32;
        let top = (r.min.y * ppp).floor().clamp(0.0, th as f32) as i32;
        let right = (r.max.x * ppp).ceil().clamp(0.0, tw as f32) as i32;
        let bottom = (r.max.y * ppp).ceil().clamp(0.0, th as f32) as i32;
        if right <= left || bottom <= top {
            continue;
        }
        let Ok(base) = u32::try_from(verts.len()) else {
            break;
        };
        let Ok(index_start) = u32::try_from(idxs.len()) else {
            break;
        };
        let Some(max_idx) = mesh.indices.iter().copied().max() else {
            continue;
        };
        if base.checked_add(max_idx).is_none() {
            break;
        }
        let Ok(index_len) = u32::try_from(mesh.indices.len()) else {
            break;
        };
        verts.reserve(mesh.vertices.len());
        for v in &mesh.vertices {
            verts.push(EguiVertex {
                pos: [v.pos.x * ppp, v.pos.y * ppp],
                uv: [v.uv.x, v.uv.y],
                color: v.color.to_array(),
            });
        }
        idxs.reserve(mesh.indices.len());
        for &idx in &mesh.indices {
            idxs.push(base + idx);
        }
        let scissor = EguiScissor {
            x: left as u32,
            y: top as u32,
            width: (right - left) as u32,
            height: (bottom - top) as u32,
        };
        if let Some(prev) = batches.last_mut()
            && prev.scissor == scissor
            && prev.tex_id == mesh.texture_id
            && let Some(new_count) = prev.index_count.checked_add(index_len)
        {
            prev.index_count = new_count;
        } else {
            batches.push(EguiDrawBatch {
                scissor,
                tex_id: mesh.texture_id,
                index_start,
                index_count: index_len,
            });
        }
    }
}

/// CPU mirror of all live textures for one `egui::Context` (underlay, overlay, or HUD/toast).
pub struct EguiTextureCache {
    id: u64,
    textures: HashMap<egui::TextureId, CachedTexture>,
    next_rev: u64,
    rev: u64,
}

impl Default for EguiTextureCache {
    fn default() -> Self {
        Self {
            id: NEXT_TEXTURE_CACHE_ID.fetch_add(1, Ordering::Relaxed),
            textures: HashMap::new(),
            next_rev: 0,
            rev: 0,
        }
    }
}

impl EguiTextureCache {
    /// Globally unique identifier for this cache instance so GPU backends can keep
    /// multiple independent `egui::Context` texture caches warm without `TextureId` collisions.
    pub fn id(&self) -> u64 {
        self.id
    }

    /// Monotonic mutation revision bumped whenever textures are inserted, patched,
    /// removed, or cleared in this cache.
    pub fn rev(&self) -> u64 {
        self.rev
    }

    /// Applies incoming `egui::TexturesDelta` updates and frees into the CPU mirror.
    pub fn apply_delta(&mut self, mut delta: egui::TexturesDelta) {
        self.apply_delta_ref(&delta);
        delta.clear();
    }

    /// Applies a borrowed `egui::TexturesDelta` into the CPU mirror without requiring
    /// callers that subsequently forward or append `delta` to deep-clone it first.
    pub fn apply_delta_ref(&mut self, delta: &egui::TexturesDelta) {
        for (id, deltas) in &delta.set {
            for img_delta in deltas {
                let (w, h, src) = image_delta_rgba(&img_delta.image);
                if w == 0 || h == 0 {
                    continue;
                }
                self.next_rev = self.next_rev.wrapping_add(1).max(1);
                let rev = self.next_rev;
                self.rev = self.rev.wrapping_add(1).max(1);
                if let Some(pos) = img_delta.pos {
                    if let Some(existing) = self.textures.get_mut(id) {
                        let ew = existing.width as usize;
                        let eh = existing.height as usize;
                        for row in 0..h {
                            let dy = pos[1] + row;
                            if dy >= eh {
                                break;
                            }
                            let copy_w = w.min(ew.saturating_sub(pos[0]));
                            if copy_w == 0 {
                                continue;
                            }
                            let Some(dst_off) = dy
                                .checked_mul(ew)
                                .and_then(|n| n.checked_add(pos[0]))
                                .and_then(|n| n.checked_mul(4))
                            else {
                                break;
                            };
                            let Some(src_off) = row.checked_mul(w).and_then(|n| n.checked_mul(4))
                            else {
                                break;
                            };
                            let Some(byte_len) = copy_w.checked_mul(4) else {
                                break;
                            };
                            let (Some(dst_end), Some(src_end)) =
                                (dst_off.checked_add(byte_len), src_off.checked_add(byte_len))
                            else {
                                break;
                            };
                            let (Some(dst_slice), Some(src_slice)) = (
                                existing.rgba.get_mut(dst_off..dst_end),
                                src.get(src_off..src_end),
                            ) else {
                                break;
                            };
                            dst_slice.copy_from_slice(src_slice);
                        }
                        existing.options = img_delta.options;
                        existing.rev = rev;
                        continue;
                    }
                    peerparty_rt::logging::shell_note(&format!(
                        "gpu_egui: partial texture patch ({w}x{h} at {},{}) arrived for missing texture {id:?}; GPU device was likely recreated without resetting egui::Context",
                        pos[0], pos[1]
                    ));
                }
                self.textures.insert(
                    *id,
                    CachedTexture {
                        width: w as u32,
                        height: h as u32,
                        rgba: src,
                        options: img_delta.options,
                        rev,
                    },
                );
            }
        }
        for id in &delta.free {
            if self.textures.remove(id).is_some() {
                self.rev = self.rev.wrapping_add(1).max(1);
            }
        }
    }

    /// Looks up a mirrored texture by its `egui::TextureId`.
    pub fn get(&self, id: &egui::TextureId) -> Option<&CachedTexture> {
        self.textures.get(id)
    }

    /// Evicts all CPU-mirrored textures for this layer (e.g., freeing launcher cover art
    /// when transitioning the persistent window into gameplay, or overlay textures on exit).
    pub fn clear(&mut self) {
        if !self.textures.is_empty() {
            self.textures.clear();
            self.rev = self.rev.wrapping_add(1).max(1);
        }
    }

    /// Iterates over all mirrored `(TextureId, CachedTexture)` entries.
    pub fn iter(&self) -> impl Iterator<Item = (&egui::TextureId, &CachedTexture)> {
        self.textures.iter()
    }

    /// Builds a full `TexturesDelta` containing every live texture in this cache,
    /// suitable for seeding another monitor's GPU overlay cache without asking `egui`
    /// to re-emit its font atlas or cover textures.
    pub fn snapshot_delta(&self) -> egui::TexturesDelta {
        let mut delta = egui::TexturesDelta::default();
        for (&id, c) in &self.textures {
            let expected = (c.width as usize)
                .saturating_mul(c.height as usize)
                .saturating_mul(4);
            if c.width == 0 || c.height == 0 || c.rgba.len() != expected {
                continue;
            }
            let img = egui::ColorImage::from_rgba_premultiplied(
                [c.width as usize, c.height as usize],
                &c.rgba,
            );
            delta.push(
                id,
                egui::epaint::ImageDelta::full(
                    egui::ImageData::Color(std::sync::Arc::new(img)),
                    c.options,
                ),
            );
        }
        delta
    }
}

/// Converts an `egui::ImageData` (`ColorImage`) into premultiplied sRGBA8 bytes.
fn image_delta_rgba(img: &egui::ImageData) -> (usize, usize, Vec<u8>) {
    match img {
        egui::ImageData::Color(c) => {
            let mut out = Vec::with_capacity(c.pixels.len() * 4);
            for p in &c.pixels {
                out.extend_from_slice(&p.to_array());
            }
            (c.width(), c.height(), out)
        }
    }
}

#[cfg(windows)]
mod d3d11;
#[cfg(windows)]
pub use d3d11::{D3d11DrawContext, D3d11DrawTarget, D3d11Egui, D3d11PipelineState};

#[cfg(test)]
mod tests;
