#version 450
// Native Vulkan egui vertex shader for the Linux/SteamOS GPU compositor (vkblit/egui.rs).
// Vertices are in physical pixels (already scaled by pixels_per_point); push constants supply
// the swapchain target dimensions. tools/vk_shaders.py compiles this into crates/app/gfx/src/vkblit_shaders.rs.

layout(push_constant) uniform Push {
    vec2 screen_size;
} pc;

layout(location = 0) in vec2 in_pos;
layout(location = 1) in vec2 in_uv;
layout(location = 2) in vec4 in_color;

layout(location = 0) out vec2 out_uv;
layout(location = 1) out vec4 out_color;

void main() {
    vec2 ndc = (in_pos / max(pc.screen_size, vec2(1.0))) * 2.0 - 1.0;
    gl_Position = vec4(ndc, 0.0, 1.0);
    out_uv = in_uv;
    out_color = in_color;
}
