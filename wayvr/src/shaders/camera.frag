#version 310 es
precision highp float;

// the picture of a fisheye camera of the headset on a flat quad

layout (location = 0) in vec2 in_uv;
layout (location = 0) out vec4 out_color;

// 960 x 960, one texel = two pixels: Y0 U Y1 V
layout (set = 0, binding = 0) uniform sampler2D in_texture;

layout (set = 1, binding = 0) uniform Params {
    vec4 dx;     // camera-space vector along the quad (left to right)
    vec4 dy;     // ... top to bottom
    vec4 origin; // the top left corner of the quad
    vec4 lens;   // focal xy, center xy
    vec4 k;
    vec4 misc;   // x: first pixel of this camera, y: fade, z: 1 = colours multiplied by alpha
};

vec3 pixel(ivec2 p) {
    p = clamp(p, ivec2(0), ivec2(959));
    int x = p.x + int(misc.x);
    vec4 t = texelFetch(in_texture, ivec2(x / 2, p.y), 0);
    return vec3((x & 1) == 0 ? t.r : t.b, t.g, t.a);
}

void main()
{
    vec3 p = origin.xyz + dx.xyz * in_uv.x + dy.xyz * in_uv.y;
    float r = length(p.xy);
    float t = atan(r, p.z);
    float t2 = t * t;
    float d = t * (1.0 + t2 * (k.x + t2 * (k.y + t2 * (k.z + t2 * k.w))));
    vec2 at = lens.zw + (r > 1e-6 ? lens.xy * d * p.xy / r : vec2(0.0));

    // by hand between four pixels: a sampler would mix the two brightnesses of a texel
    vec2 q = at - 0.5;
    ivec2 i = ivec2(floor(q));
    vec2 f = fract(q);
    vec3 yuv = mix(mix(pixel(i), pixel(i + ivec2(1, 0)), f.x), mix(pixel(i + ivec2(0, 1)), pixel(i + ivec2(1, 1)), f.x), f.y);

    float y = 1.164 * (yuv.x - 0.0627);
    vec2 c = yuv.yz - 0.502;
    vec3 rgb = clamp(vec3(y + 1.596 * c.y, y - 0.392 * c.x - 0.813 * c.y, y + 2.017 * c.x), 0.0, 1.0);
    rgb = mix(pow((rgb + 0.055) / 1.055, vec3(2.4)), rgb / 12.92, lessThan(rgb, vec3(0.04045)));

    // soft edge of the quad, nothing outside of the camera picture
    vec2 e = min(in_uv, 1.0 - in_uv);
    vec2 b = min(at, 960.0 - at);
    float a = misc.y * smoothstep(0.0, 0.12, min(e.x, e.y)) * smoothstep(0.0, 40.0, min(b.x, b.y));
    out_color = vec4(rgb * (misc.z > 0.5 ? a : 1.0), a);
}
