// Appended after each shader so its bindings come last: wgpu's Metal backend assigns slots
// in declaration order for auto layouts, so bindings must be declared in increasing order.

// ---- sun shadows (shared by the composite and the transparent pass) ----
@group(1) @binding(20) var shadow_map: texture_depth_2d_array;
@group(1) @binding(21) var shadow_cmp: sampler_comparison;

// one cascade, 3x3 PCF; -1 when the point is outside its map
fn cascade_lookup(c: u32, rel: vec3<f32>, n: vec3<f32>) -> f32 {
    let ts = 1.0 / g.misc.x;
    // normal offset: ~1.5 shadow texels along the surface normal
    let texel = 2.0 * g.cascade_r[c] / g.misc.x;
    let p = rel + n * texel * 1.5;
    let s = g.shadow[c] * vec4<f32>(p, 1.0);
    let uv = vec2<f32>(s.x * 0.5 + 0.5, 0.5 - s.y * 0.5);
    if (any(uv < vec2<f32>(ts * 2.0)) || any(uv > vec2<f32>(1.0 - ts * 2.0)) || s.z > 1.0 || s.z < 0.0) {
        return -1.0;
    }
    var sum = 0.0;
    for (var y = -1; y <= 1; y++) {
        for (var x = -1; x <= 1; x++) {
            sum += textureSampleCompareLevel(shadow_map, shadow_cmp, uv + vec2<f32>(f32(x), f32(y)) * ts, i32(c), s.z - 0.0005);
        }
    }
    return sum / 9.0;
}

// single tap of the smallest covering cascade (splats: evaluated per vertex, millions per frame)
fn shadow_point(rel: vec3<f32>, n: vec3<f32>) -> f32 {
    let d = length(rel);
    for (var c = 0u; c < 4u; c++) {
        if (d >= g.cascades[c] * 0.92) {
            continue;
        }
        let texel = 2.0 * g.cascade_r[c] / g.misc.x;
        let s = g.shadow[c] * vec4<f32>(rel + n * texel * 1.5, 1.0);
        let uv = vec2<f32>(s.x * 0.5 + 0.5, 0.5 - s.y * 0.5);
        if (any(uv < vec2<f32>(0.0)) || any(uv > vec2<f32>(1.0)) || s.z > 1.0 || s.z < 0.0) {
            continue;
        }
        return textureSampleCompareLevel(shadow_map, shadow_cmp, uv, i32(c), s.z - 0.0005);
    }
    return 1.0;
}

fn shadow_at(rel: vec3<f32>, n: vec3<f32>) -> f32 {
    let d = length(rel);
    // smallest cascade that covers the point (far cascades may be a few frames old); over the
    // last 20 % of a cascade's range it blends into the next one, so detail fades instead of
    // switching at a visible line
    for (var c = 0u; c < 4u; c++) {
        let lim = g.cascades[c] * 0.92;
        if (d >= lim) {
            continue;
        }
        var sh = cascade_lookup(c, rel, n);
        if (sh < 0.0) {
            continue;
        }
        let t = smoothstep(lim * 0.8, lim, d);
        if (t > 0.0) {
            var next = 1.0;
            if (c < 3u) {
                next = cascade_lookup(c + 1u, rel, n);
                if (next < 0.0) {
                    next = sh;
                }
            }
            sh = mix(sh, next, t);
        }
        return sh;
    }
    return 1.0;
}

fn ambient(n: vec3<f32>) -> vec3<f32> {
    let skyc = vec3<f32>(0.42, 0.55, 0.85);
    let ground = vec3<f32>(0.30, 0.27, 0.24);
    let side = 0.9 + 0.1 * abs(n.x) - 0.05 * abs(n.z);
    return mix(ground, skyc, n.y * 0.5 + 0.5) * g.sun.w * side;
}

