#version 450
// Native Vulkan egui fragment shader for the Linux/SteamOS GPU compositor (vkblit/egui.rs).
// Multiplies premultiplied sRGBA vertex colors by the premultiplied sRGBA texture sample;
// blending is performed in gamma space with (ONE, ONE_MINUS_SRC_ALPHA) to match egui & D3d11Egui.
// tools/vk_shaders.py compiles this into crates/app/gfx/src/vkblit_shaders.rs.

layout(set = 0, binding = 0) uniform texture2D tex;
layout(set = 0, binding = 1) uniform sampler smp;

layout(location = 0) in vec2 in_uv;
layout(location = 1) in vec4 in_color;

layout(location = 0) out vec4 out_color;

void main() {
    out_color = in_color * texture(sampler2D(tex, smp), in_uv);
}
