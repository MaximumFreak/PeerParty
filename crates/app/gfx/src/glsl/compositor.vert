#version 450
// Full-GPU compositor quad for the Linux/Vulkan session window (vkblit.rs).
// Drawn with 4 vertices (TRIANGLE_STRIP, no vertex buffer): push constants supply
// destination NDC rect, source UV crop, tone-map/blend mode, and 90-degree rotation.
// tools/vk_shaders.py compiles this into crates/app/gfx/src/vkblit_shaders.rs.

layout(push_constant) uniform Push {
    vec4 dest_ndc;
    vec4 uv_rect;
    vec2 src_inv;
    float sharpen;
    uint mode;
    uint rotation;
} pc;

layout(location = 0) out vec2 out_uv;

void main() {
    float x = float(gl_VertexIndex & 1);
    float y = float((gl_VertexIndex >> 1) & 1);
    vec2 pos = mix(pc.dest_ndc.xy, pc.dest_ndc.zw, vec2(x, y));
    vec2 q = vec2(x, y);
    if (pc.rotation == 1u) {
        q = vec2(y, 1.0 - x);
    } else if (pc.rotation == 2u) {
        q = vec2(1.0 - x, 1.0 - y);
    } else if (pc.rotation == 3u) {
        q = vec2(1.0 - y, x);
    }
    out_uv = pc.uv_rect.xy + q * pc.uv_rect.zw;
    gl_Position = vec4(pos, 0.0, 1.0);
}
