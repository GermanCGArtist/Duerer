// Shared by shader.wgsl (geometry) and post.wgsl (screen passes).

struct Globals {
    viewproj: mat4x4<f32>,       // camera-relative (no translation), reverse-Z, infinite far
    inv_viewproj: mat4x4<f32>,
    shadow: array<mat4x4<f32>, 4>, // camera-relative sun projections per cascade
    sun: vec4<f32>,              // xyz direction to the sun, w ambient strength
    sun_color: vec4<f32>,        // rgb, w intensity
    cam: vec4<f32>,              // world xyz (wrapped, for waves), w time in s
    params: vec4<f32>,           // x atlas pages, y debug tint, z pbr on (0/1), w emission scale
    cascades: vec4<f32>,         // far distance of each cascade
    cascade_r: vec4<f32>,        // radius of each cascade's ortho box
    misc: vec4<f32>,             // x shadow map size, y exposure, z bloom strength, w AO strength
    screen: vec4<f32>,           // w, h, 1/w, 1/h
    fog: vec4<f32>,              // x density (1/blocks), y AO radius, z pbr pages (0 if fallback)
};

@group(0) @binding(0) var<uniform> g: Globals;

const NEAR: f32 = 0.1;

// interleaved gradient noise (Jimenez 2014)
fn ign(p: vec2<f32>) -> f32 {
    return fract(52.9829189 * fract(dot(floor(p), vec2<f32>(0.06711056, 0.00583715))));
}

fn sky(v: vec3<f32>) -> vec3<f32> {
    let zen = vec3<f32>(0.16, 0.32, 0.78);
    let hor = vec3<f32>(0.62, 0.74, 0.92);
    var c: vec3<f32>;
    if (v.y >= 0.0) {
        c = mix(hor, zen, pow(v.y, 0.55));
    } else {
        c = mix(hor, vec3<f32>(0.32, 0.36, 0.42), clamp(-v.y * 3.0, 0.0, 1.0));
    }
    let mu = max(dot(v, g.sun.xyz), 0.0);
    c += vec3<f32>(1.0, 0.82, 0.55) * (pow(mu, 6.0) * 0.18 + pow(mu, 48.0) * 0.35);
    c += vec3<f32>(1.0, 0.95, 0.85) * smoothstep(0.9994, 0.9997, mu) * 40.0;
    return c;
}

fn fog_color(v: vec3<f32>) -> vec3<f32> {
    let h = normalize(vec3<f32>(v.x, max(v.y, 0.0) * 0.6 + 0.02, v.z));
    // no sun disk in the fog
    let mu = max(dot(h, g.sun.xyz), 0.0);
    return sky(h) - vec3<f32>(1.0, 0.95, 0.85) * smoothstep(0.9994, 0.9997, mu) * 40.0;
}

fn apply_fog(c: vec3<f32>, rel: vec3<f32>) -> vec3<f32> {
    let d = length(rel);
    let x = d * g.fog.x;
    let f = 1.0 - exp(-x * x);
    return mix(c, fog_color(rel / max(d, 1e-4)), f);
}

