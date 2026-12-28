// One triangle per clipped panel. All geometry and optical distances are in
// logical points; the fragment position stays screen-relative during scrolling.
@group(0) @binding(0) var canvas: texture_2d<f32>;
@group(0) @binding(1) var linear_sampler: sampler;
@group(1) @binding(0) var page: texture_2d<f32>;
@group(1) @binding(1) var page_sampler: sampler;
override srgb_target: bool = false;

struct PageVertex {
    @builtin(position) position: vec4f,
    @location(0) uv: vec2f,
    @location(1) color: vec4f,
}

@vertex
fn page_vertex(@location(0) pos: vec2f, @location(1) uv: vec2f, @location(2) color: vec4f) -> PageVertex {
    return PageVertex(vec4f(pos * vec2f(2, -2) + vec2f(-1, 1), 0, 1), uv, color);
}

@fragment
fn page_fragment(v: PageVertex) -> @location(0) vec4f {
    return v.color * textureSampleLevel(canvas, linear_sampler, v.uv, 0.0);
}

struct Panel {
    @builtin(position) position: vec4f,
    @location(0) @interpolate(flat) rect: vec4f,
    @location(1) @interpolate(flat) backdrop: vec4f,
    @location(2) @interpolate(flat) lens: vec4f, // radius, pixels/point, transmission, opacity
    @location(3) @interpolate(flat) accent: vec4f, // RGB, dark mode
    @location(4) @interpolate(flat) flags: vec4f, // texture, cover, transport, artwork (+1) or page (-1)
    @location(5) @interpolate(flat) tint: vec4f,
}

@vertex
fn vertex(@builtin(vertex_index) i: u32, @location(0) rect: vec4f,
          @location(1) backdrop: vec4f, @location(2) lens: vec4f,
          @location(3) accent: vec4f, @location(4) flags: vec4f, @location(5) tint: vec4f) -> Panel {
    let corners = array(vec2f(-1, -1), vec2f(3, -1), vec2f(-1, 3));
    return Panel(vec4f(corners[i], 0, 1), rect, backdrop, lens, accent, flags, tint);
}

@fragment
fn fragment(p: Panel) -> @location(0) vec4f {
    let pixel = 1.0 / p.lens.y;
    let screen = p.position.xy * pixel;
    let size = p.rect.zw;
    let uv = (screen - p.rect.xy) / size;
    let half_size = size * 0.5;
    let local = screen - p.rect.xy - half_size;
    let radius = min(p.lens.x, min(half_size.x, half_size.y));
    let q = abs(local) - half_size + radius;
    let corner = max(q, vec2f(0));
    let distance = radius - length(corner) - min(max(q.x, q.y), 0.0);
    let coverage = saturate(distance / pixel + 0.5);
    let dark = p.accent.a > 0.5;
    let cover = p.flags.y > 0.5;
    let transport = p.flags.z > 0.5;
    let artwork = p.flags.w > 0.5;

    // Magnify through the crown and fold the image just inside the rim.
    let width = min(clamp(radius * 0.9, 13.0, 40.0), min(half_size.x, half_size.y) * 0.72);
    let magnification = min(0.065, width * 0.55 / max(half_size.x, half_size.y));
    var bend = select(local * magnification, vec2f(0), artwork);
    var shine = vec3f(0);
    if distance < width {
        // Smooth the normals through the inside of tight corners too.
        let edge = max(abs(local) - half_size + max(width, radius), vec2f(0));
        let normal = sign(local) * edge * inverseSqrt(max(dot(edge, edge), 0.0001));
        let slope = saturate(1.0 - distance / width);
        let curve = slope * slope;
        // Vary magnification along the edge too. With only normal displacement,
        // even a strongly refracted perpendicular grid line stays straight.
        let tangent = vec2f(-normal.y, normal.x);
        let roll = dot(tangent, local / half_size) * 0.96;
        let ray = select(1.85 * normal + roll * tangent, 1.15 * normal, artwork);
        bend += ray * (curve * width);

        // A narrow reflection over a softer bevel. Let the highlight turn
        // into a shadow on the sides, even over a completely flat canvas.
        let light = dot(normal, vec2f(0.32, -0.947));
        let glint = light * light * (1.0 - 0.65 * (uv.x - 0.5) * light);
        let rim = saturate((1.2 - distance) / pixel + 0.5);
        let reflection = rim * (0.13 + 0.34 * glint) + curve * curve * (0.15 + 0.09 * light);
        let shadow = 0.11 * curve + rim * (0.10 - 0.06 * glint);
        shine = vec3f(reflection - shadow);
        if !dark { shine = vec3f(0.65 * reflection - 1.8 * shadow); }
        if radius == 0.0 { shine *= 0.5; }
    }

    let pos = screen - p.backdrop.xy - bend;
    var sample_uv = pos / p.backdrop.zw;
    // The bottom bar reflects the aurora from above, even below its natural
    // 420pt falloff. Now Playing instead refracts the cover directly behind it.
    if transport && !cover { sample_uv.y = 0.12 + (uv.y - bend.y / size.y) * 0.68; }
    var scene = select(vec3f(0.96, 0.96, 0.97), vec3f(0.071), dark);
    if p.flags.x > 0.5 {
        // Soft focus for full-resolution imagery. The small, already blurred
        // aurora and Now Playing canvases only need one bilinear tap.
        if cover && (!artwork || distance < width) && f32(textureDimensions(canvas).x) >= p.backdrop.z * 0.75 {
            let d = vec2f(0.86, 0.37) / p.backdrop.zw;
            let e = vec2f(0.37, -0.86) / p.backdrop.zw;
            scene = 0.25 * (textureSampleLevel(canvas, linear_sampler, sample_uv + d, 0.0).rgb
                          + textureSampleLevel(canvas, linear_sampler, sample_uv - d, 0.0).rgb
                          + textureSampleLevel(canvas, linear_sampler, sample_uv + e, 0.0).rgb
                          + textureSampleLevel(canvas, linear_sampler, sample_uv - e, 0.0).rgb);
        } else {
            scene = textureSampleLevel(canvas, linear_sampler, sample_uv, 0.0).rgb;
        }
    } else if p.tint.a > 0.0 {
        scene = mix(scene, p.tint.rgb, saturate(1.0 - sample_uv.y));
    }
    if p.flags.w < -0.5 {
        // Sample premultiplied page colors along the same bent ray as the canvas.
        // Broader diffusion in the centre keeps labels clear of album detail.
        let at = uv - bend / size;
        let d = vec2f(1, 1) * mix(1.5, 3.2, saturate(distance / width)) / size;
        let other = vec2f(d.x, -d.y);
        let layer = 0.20 * (textureSampleLevel(page, page_sampler, at, 0.0)
                         + textureSampleLevel(page, page_sampler, at + d, 0.0)
                         + textureSampleLevel(page, page_sampler, at - d, 0.0)
                         + textureSampleLevel(page, page_sampler, at + other, 0.0)
                         + textureSampleLevel(page, page_sampler, at - other, 0.0));
        scene += (layer.rgb - layer.a * scene) * 0.82;
        // Limit glare behind small popup labels without desaturating artwork.
        let ink = select(1.0 - scene, scene, dark);
        let luma = dot(ink, vec3f(0.21, 0.72, 0.07));
        let toned = ink * (0.36 / max(0.36, luma));
        scene = select(1.0 - toned, toned, dark);
    }
    let base = select(vec3f(0.88, 0.89, 0.92), vec3f(0.098, 0.098, 0.12), dark);
    var rgb = mix(base, scene, p.lens.z);
    let wash = (1.0 - uv.y) * (1.0 - uv.y);
    if !artwork {
        let tint = mix(vec3f(1), p.accent.rgb, 0.08);
        rgb += tint * select(-0.035 + 0.04 * wash, 0.06 + 0.052 * wash, dark);
    }
    rgb = saturate(rgb + shine);
    let alpha = coverage * p.lens.w;
    if srgb_target {
        rgb = select(rgb / 12.92, pow(max((rgb + 0.055) / 1.055, vec3f(0)), vec3f(2.4)), rgb > vec3f(0.04045));
    }
    return vec4f(rgb * alpha, alpha);
}
