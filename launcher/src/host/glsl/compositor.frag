#version 450
// Full-GPU compositor fragment shader for the Linux/Vulkan session window (vkblit.rs).
// Handles SDR panes (forced opaque), scRGB float16 HDR->SDR tone mapping, HDR10 PQ
// BT.2020->BT.709 tone mapping, and premultiplied-alpha UI overlays in one render pass.
// tools/vk_shaders.py compiles this into launcher/src/host/vkblit_shaders.rs.

layout(location = 0) in vec2 uv;
layout(location = 0) out vec4 color;

layout(set = 0, binding = 0) uniform texture2D tex;
layout(set = 0, binding = 1) uniform sampler linear;

layout(push_constant) uniform Push {
    vec4 dest_ndc;
    vec4 uv_rect;
    uint mode;
    uint rotation;
} pc;

// BT.2408 reference white for HDR->SDR tone mapping, matching gpu/display.rs and tonemap.rs.
const float HDR_WHITE_NITS = 203.0;

vec3 finite3(vec3 c) {
    uvec3 b = floatBitsToUint(c) & 0x7fffffffu;
    vec3 safe = vec3(
        b.x > 0x7f800000u ? 0.0 : c.x,
        b.y > 0x7f800000u ? 0.0 : c.y,
        b.z > 0x7f800000u ? 0.0 : c.z
    );
    return clamp(safe, vec3(-65504.0), vec3(65504.0));
}

vec3 srgb_encode(vec3 c) {
    c = clamp(c, 0.0, 1.0);
    vec3 low = c * 12.92;
    vec3 high = 1.055 * pow(c, vec3(1.0 / 2.4)) - 0.055;
    return mix(low, high, step(vec3(0.0031308), c));
}

vec3 roll_off(vec3 c) {
    float m = max(c.r, max(c.g, c.b));
    if (m <= 0.8) {
        return c;
    }
    float k = (m - 0.8) / 0.2;
    return c * ((0.8 + 0.2 * k / (1.0 + k)) / m);
}

vec3 pq_nits(vec3 p) {
    vec3 e = pow(clamp(p, 0.0, 1.0), vec3(1.0 / 78.84375));
    return 10000.0 * pow(max(e - 0.8359375, vec3(0.0)) / (18.8515625 - 18.6875 * e), vec3(1.0 / 0.1593017578125));
}

vec3 bt2020_to_709(vec3 c) {
    return vec3(
        dot(vec3( 1.660491, -0.587641, -0.072850), c),
        dot(vec3(-0.124550,  1.132900, -0.008349), c),
        dot(vec3(-0.018151, -0.100579,  1.118730), c)
    );
}

void main() {
    vec4 s = texture(sampler2D(tex, linear), uv);
    if (pc.mode == 0u) {
        color = vec4(s.rgb, 1.0);
        return;
    }
    if (pc.mode == 3u) {
        color = s;
        return;
    }
    vec3 c = finite3(s.rgb);
    vec3 nits = (pc.mode == 2u) ? bt2020_to_709(pq_nits(c)) : (c * 80.0);
    color = vec4(srgb_encode(roll_off(max(nits, vec3(0.0)) / HDR_WHITE_NITS)), 1.0);
}
