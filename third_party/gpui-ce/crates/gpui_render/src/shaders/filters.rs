#[wgsl_rs::wgsl]
pub mod surface {
    use super::super::common::*;
    use wgsl_rs::std::*;

    #[repr(C)]
    #[derive(Clone, Copy, Wgsl)]
    pub struct SurfaceUniforms {
        pub bounds: Bounds,
        pub content_mask: ContentMask,
        pub color_format: SurfaceColorFormat,
        pub opacity: f32,
        pub padding0: u32,
        pub padding1: u32,
        pub padding2: u32,
        pub padding3: u32,
        pub padding4: u32,
        pub padding5: u32,
    }
    uniform!(group(1), binding(0), SURFACE_LOCALS: SurfaceUniforms);
    texture!(group(1), binding(1), SURFACE_TEXTURE: Texture2D<f32>);
    texture!(group(1), binding(2), SURFACE_CHROMA_TEXTURE: Texture2D<f32>);
    sampler!(group(1), binding(3), SURFACE_SAMPLER: Sampler);

    pub const YCBCR_TO_LINEAR_RGB: Mat4x4f = mat4x4f(
        vec4f(1.0000, 1.0000, 1.0000, 0.0),
        vec4f(0.0000, -0.3441, 1.7720, 0.0),
        vec4f(1.4020, -0.7141, 0.0000, 0.0),
        vec4f(-0.7010, 0.5291, -0.8860, 1.0),
    );

    pub fn sample_yuv_surface(texture_position: Vec2f) -> Vec4f {
        let luma = texture_sample_level(SURFACE_TEXTURE, SURFACE_SAMPLER, texture_position, 0.0).x;
        let chroma = texture_sample_level(
            SURFACE_CHROMA_TEXTURE,
            SURFACE_SAMPLER,
            texture_position,
            0.0,
        )
        .xy();
        YCBCR_TO_LINEAR_RGB * vec4f(luma, chroma.x, chroma.y, 1.0)
    }

    #[derive(Wgsl)]
    pub struct SurfaceVarying {
        #[builtin(position)]
        pub position: Vec4f,
        #[location(0)]
        pub texture_position: Vec2f,
        #[location(3)]
        pub clip_distances: Vec4f,
    }

    #[vertex]
    pub fn vertex_surface(#[builtin(vertex_index)] vertex_id: u32) -> SurfaceVarying {
        let vertex = rectangle_vertex(vertex_id, get!(SURFACE_LOCALS).bounds);
        SurfaceVarying {
            position: vertex.clip_position,
            texture_position: vertex.unit_position,
            clip_distances: clip_distances(
                vertex.viewport_position,
                get!(SURFACE_LOCALS).content_mask.bounds,
            ),
        }
    }

    #[fragment]
    pub fn fragment_surface(input: SurfaceVarying) -> Vec4f {
        if is_clipped(input.clip_distances) {
            return transparent();
        }
        let locals = get!(SURFACE_LOCALS);
        let fade = ContentMask::alpha(locals.content_mask, input.position.xy());
        if locals.color_format == SurfaceColorFormat::Yuv {
            return sample_yuv_surface(input.texture_position) * locals.opacity * fade;
        }
        texture_sample_level(
            SURFACE_TEXTURE,
            SURFACE_SAMPLER,
            input.texture_position,
            0.0,
        ) * locals.opacity
            * fade
    }
}

#[wgsl_rs::wgsl]
pub mod blur {
    use super::super::common::*;
    use super::super::corner_smoothing::*;
    use wgsl_rs::std::*;

    #[repr(C)]
    #[derive(Clone, Copy, Wgsl)]
    pub struct BlurUniforms {
        pub bounds: Bounds,
        pub content_mask: Bounds,
        pub corner_radii: Corners,
        pub direction: Vec2f,
        pub standard_deviation: f32,
        pub opacity: f32,
        pub sample_count: u32,
        pub sample_step: f32,
        pub composite_clip: BlurCompositeClip,
        pub downsample_mode: DownsampleMode,
        pub source_size: Vec2f,
        pub target_size: Vec2f,
        pub corner_smoothing: f32,
        pub padding0: u32,
        pub padding1: u32,
        pub padding2: u32,
        // MeshX: glass (`gpui::ScaledGlass`). Its colour: straight sRGB,
        // transparent for plain glass.
        pub glass_tint: Vec4f,
        // The lens's reach in and depth, a point, and 1 when this is glass.
        pub glass_lens: Vec4f,
        // 1 when dark; how it's toned (`ScaledGlass::kind`); how far it's
        // gone from an active window's; nothing.
        pub glass_look: Vec4f,
        // MeshX: a scroller's edges (`gpui::ScaledEdge`), in the frame: where
        // its box starts and ends along its axis, and how far in the start's
        // and the end's edge reach (0: not cut).
        pub edge_box: Vec4f,
        // 1 faded, 2 blurred, 3 AppKit's soft (0: no edges); 1 when along x;
        // the wash; the blur at the very edge (a deviation, in the frame).
        pub edge_look: Vec4f,
        // The wash's colour: straight sRGB.
        pub edge_tint: Vec4f,
    }
    uniform!(group(1), binding(0), BLUR_LOCALS: BlurUniforms);
    texture!(group(1), binding(1), BLUR_TEXTURE: Texture2D<f32>);
    // MeshX: the content unblurred, where a composite of edges needs it;
    // elsewhere BLUR_TEXTURE again.
    texture!(group(1), binding(2), BLUR_SHARP_TEXTURE: Texture2D<f32>);
    sampler!(group(1), binding(3), BLUR_SAMPLER: Sampler);

    #[derive(Clone, Copy, Wgsl)]
    pub struct BlurCompositeVertexData {
        pub position: Vec4f,
        pub texture_coordinates: Vec2f,
        pub clip_distances: Vec4f,
    }

    pub fn prepare_blur_composite_vertex(vertex_id: u32) -> BlurCompositeVertexData {
        let vertex = rectangle_vertex(vertex_id, get!(BLUR_LOCALS).bounds);
        BlurCompositeVertexData {
            position: vertex.clip_position,
            texture_coordinates: vertex.unit_position,
            clip_distances: clip_distances(
                vertex.viewport_position,
                get!(BLUR_LOCALS).content_mask,
            ),
        }
    }

    // MeshX: glass, a port of `kGlassSkSL` in MeshX's gfx/glass.cc (UIKit's
    // regular glass, and AppKit's: a bar's, clear or tinted, and a panel's,
    // in an active window or not), with no hump. BLUR_TEXTURE is
    // what's behind, blurred; the lens reads it up to `glass_lens.x` in from
    // the rim, so the blur passes cover that much more.

    // What's behind, blurred, at a point in the frame.
    pub fn glass_soft(position: Vec2f) -> Vec3f {
        let sampled = texture_sample_level(
            BLUR_TEXTURE,
            BLUR_SAMPLER,
            position / get!(BLUR_LOCALS).target_size,
            0.0,
        );
        vec3f(sampled.x, sampled.y, sampled.z)
    }

    // The SkSL's `wide` (blurred by half the glass's height) is only read
    // for how bright it is behind: nine samples of the soft blur across that
    // much stand in.
    pub fn glass_wide(position: Vec2f, spread: f32) -> Vec3f {
        let mut sum = vec3f(0.0, 0.0, 0.0);
        let mut row = 0u32;
        while row < 3u32 {
            let mut column = 0u32;
            while column < 3u32 {
                let offset = vec2f(column as f32 - 1.0, row as f32 - 1.0) * spread;
                sum = sum + glass_soft(position + offset);
                column += 1u32;
            }
            row += 1u32;
        }
        sum / 9.0
    }

    // `color` with its saturation scaled by `amount`.
    pub fn glass_saturate(color: Vec3f, amount: f32) -> Vec3f {
        let gray = dot(color, LINEAR_RGB_LUMA_WEIGHTS);
        let flat = vec3f(gray, gray, gray);
        flat + (color - flat) * amount
    }

    // Apple's tone: black and white mapped to two levels, then a fill over
    // it. `kind` (`ScaledGlass::kind`): a panel's (0); a control's (1), which
    // follows how bright what's behind it is (`bright`); a Mac's bar (2),
    // the same with no fill, a little more saturated; its tinted (3); a Mac's
    // panel (4), the same over anything; a Mac's sidebar (5), nearly opaque
    // (fitted in sRGB to AppKit's over greys: 0.094 + 0.129 of what's behind
    // in dark, 0.948 + 0.031 in light); a Mac's popover (6), which tones
    // what's behind's luma and keeps its colour (`glass_popover`).
    // `inactive`: flatter, and nothing held brighter than white.
    pub fn glass_tone(color: Vec3f, bright: f32, kind: f32, dark: bool, inactive: f32) -> Vec3f {
        let mut c = color;
        let mut black = select(0.5, 0.2, dark);
        let mut white = select(1.03, 0.6, dark);
        let mut fill = 0.4;
        let mut over = 0.985;
        if kind > 4.5 && kind < 5.5 {
            black = select(0.948, 0.094, dark);
            white = select(0.979, 0.223, dark);
            fill = 0.0;
            over = 1.0;
        } else if kind > 3.5 {
            black = select(0.85 - 0.05 * inactive, 0.1, dark);
            white = select(1.03 - 0.06 * inactive, 0.45 + 0.05 * inactive, dark);
            fill = 0.25;
            over = 0.97;
        } else if kind > 2.5 {
            black = select(0.25, 0.2 + 0.2 * inactive, dark);
            white = select(1.03 - 0.28 * inactive, 0.75, dark);
            fill = select(0.8, 0.6, dark);
            over = 0.97;
            c = glass_saturate(c, 2.0);
        } else if kind > 0.5 {
            let less = select(-0.05 * inactive, 0.05 * inactive, dark);
            black = clamp(bright - 0.15 + less, 0.1, 0.85);
            white = min(0.45 + bright + less, select(1.03 - 0.06 * inactive, 0.9, dark));
            fill = select(
                min(0.75 - 0.5 * bright, 0.6),
                0.19 * smoothstep(0.3, 0.5, bright),
                dark,
            );
            over = 0.97;
            if kind > 1.5 {
                fill = 0.0;
                c = glass_saturate(c, select(1.1, 1.3, dark));
            }
        }
        over = over + (1.0 - over) * inactive;
        let toned = vec3f(black, black, black) + c * (white - black);
        let base = select(1.0, 0.0, dark);
        let filled = toned + (vec3f(base, base, base) - toned) * fill;
        let mut face = saturate(filled * over);
        if kind > 5.5 {
            face = glass_popover(color, dark);
        }
        face
    }

    // AppKit 26's popover over what's behind it (fitted in sRGB to
    // NSPopover's over greys and colours, within 5 of 255): its luma `l`
    // toned to `a + b l^q`, each channel that times its share of the luma,
    // `((c + k) / (l + k))^e`: deeper in dark (e 1.2), paler in light (0.5).
    pub fn glass_popover(color: Vec3f, dark: bool) -> Vec3f {
        let c = max(color, vec3f(0.0, 0.0, 0.0));
        let l = dot(c, LINEAR_RGB_LUMA_WEIGHTS);
        let a = select(0.694, 0.060, dark);
        let b = select(0.285, 0.317, dark);
        let q = select(0.78, 0.88, dark);
        let e = select(0.5, 1.2, dark);
        let k = select(0.12, 0.002, dark);
        let toned = a + b * pow(l, q);
        let share = (c + vec3f(k, k, k)) / (l + k);
        saturate(pow(share, vec3f(e, e, e)) * toned)
    }

    pub fn glass_color(position: Vec2f) -> Vec3f {
        let uniforms = get!(BLUR_LOCALS);
        let lens_amount = uniforms.glass_lens.x;
        let lens_depth = uniforms.glass_lens.y;
        let unit = uniforms.glass_lens.z;
        let dark = uniforms.glass_look.x > 0.5;
        let kind = uniforms.glass_look.y;
        let inactive = uniforms.glass_look.z;
        let tint = uniforms.glass_tint;

        let half_size = Bounds::half_size(uniforms.bounds);
        let middle = Bounds::center(uniforms.bounds);
        let from_middle = position - middle;
        let side = vec2f(
            select(1.0, -1.0, from_middle.x < 0.0),
            select(1.0, -1.0, from_middle.y < 0.0),
        );
        let radius = min(
            pick_corner_radius(from_middle, uniforms.corner_radii),
            min(half_size.x, half_size.y),
        );

        // How deep inside the shape, and which way is out.
        let q = abs(from_middle) - (half_size - vec2f(radius, radius));
        let depth = radius - length(max(q, vec2f(0.0, 0.0))) - min(max(q.x, q.y), 0.0);
        let mut out_way = select(vec2f(0.0, 1.0), vec2f(1.0, 0.0), q.x > q.y);
        if q.x > 0.0 && q.y > 0.0 {
            out_way = normalize(q);
        }
        out_way = out_way * side;

        // A circular lens: nothing until `lens_depth` from the rim, then
        // looking further and further in.
        let t = saturate(1.0 - depth / lens_depth);
        let bend = lens_amount * (1.0 - inactive) * (1.0 - sqrt(max(1.0 - t * t, 0.0)));
        let color = glass_soft(position - out_way * bend);

        // The backdrop's brightness, along the shape's length.
        let along = select(
            vec2f(0.0, half_size.y),
            vec2f(half_size.x, 0.0),
            half_size.x > half_size.y,
        );
        let spread = min(half_size.x, half_size.y);
        let lit = (glass_wide(middle, spread)
            + glass_wide(middle - along * 0.6, spread)
            + glass_wide(middle + along * 0.6, spread))
            / 3.0;
        let measured = dot(lit, LINEAR_RGB_LUMA_WEIGHTS);
        // It stays its own kind, light or dark, where UIKit's would turn.
        let bright = select(max(measured, 0.258), min(measured, 0.75), dark);
        let mut face = glass_tone(color, bright, kind, dark, inactive);
        let own = vec3f(tint.x, tint.y, tint.z);
        let tinted = tint.w > 0.0;
        if tinted {
            if kind > 4.5 && kind < 5.5 {
                // A Mac's sidebar's (NSGlassEffectView's tintColor): its
                // colour over the glass, as much as it's opaque.
                face = face + (own - face) * tint.w;
            } else if kind > 1.5 && kind < 3.5 {
                // A Mac's tinted button (NSButton's glass with a bezel
                // colour): its colour a little lighter, over the glass as
                // much as it's opaque; an inactive window's has none.
                let lighter = pow(own, vec3f(0.78, 0.78, 0.78));
                face = face + (lighter - face) * (tint.w * (1.0 - inactive));
            } else {
                // UIKit's prominent glass, its colour over the glass as much
                // as it's opaque: a faint tint is the glass tinted, not
                // filled.
                let prominent = select(
                    own * (0.81 + 0.19 * bright),
                    own + (vec3f(1.0, 1.0, 1.0) - own) * (0.133 * bright),
                    dark,
                );
                face = face + (prominent - face) * tint.w;
            }
        }

        // Lit along the rim from the top left and the bottom right, by the
        // angle to that diagonal; a point deep.
        // A Mac's sidebar's is the same all round, a point deep (its inner
        // half a little less): white at 0.18 over it in dark, white in light.
        let diagonal = sqrt(0.5);
        let facing = abs(dot(out_way, vec2f(diagonal, diagonal)));
        let mut rim = min(0.66 * facing, 0.62)
            * (1.0 - smoothstep(0.55, 1.15, depth / unit))
            * (1.0 - inactive);
        if kind > 4.5 && kind < 5.5 {
            rim = select(1.0, 0.18, dark) * (1.0 - smoothstep(0.6, 1.0, depth / unit)) * (1.0 - inactive);
        }
        let gray = dot(face, vec3f(0.3333, 0.3333, 0.3333));
        let level = saturate(select(0.9 + 0.1 * gray, 0.21 + 1.35 * gray, dark));
        let mut light = vec3f(level, level, level);
        if kind > 4.5 && kind < 5.5 {
            light = vec3f(1.0, 1.0, 1.0);
        }
        if tinted {
            light = select(face * 1.49 + vec3f(0.353, 0.353, 0.353), face * 2.0, dark);
        }
        saturate(face + (light - face) * rim)
    }

    // MeshX: a scroller's edges, a port of `FadeEdges` and `kEdgeBlurSkSL` in
    // MeshX's gfx/tree_painter.cc. Where along its axis a point in the frame
    // is, and how far in from the start and from the end.
    pub fn edge_depths(position: Vec2f) -> Vec2f {
        let edge = get!(BLUR_LOCALS).edge_box;
        let along = select(position.y, position.x, get!(BLUR_LOCALS).edge_look.y > 0.5);
        vec2f(along - edge.x, edge.y - along)
    }

    pub fn edge_ease(t: f32) -> f32 {
        1.0 - (1.0 - t) * (1.0 - t)
    }

    // How strongly an edge takes a point: 1 at it, eased to 0 at its reach.
    pub fn edge_strength(position: Vec2f) -> f32 {
        let edge = get!(BLUR_LOCALS).edge_box;
        let depths = edge_depths(position);
        let mut strength = 0.0;
        if edge.z > 0.0 {
            strength = max(strength, edge_ease(clamp(1.0 - depths.x / edge.z, 0.0, 1.0)));
        }
        if edge.w > 0.0 {
            strength = max(strength, edge_ease(clamp(1.0 - depths.y / edge.w, 0.0, 1.0)));
        }
        strength
    }

    // The fade's opacity `t` of its reach in: `FadeEdges`'s stops, 1 - (1 - t)³
    // at seven points, joined straight.
    pub fn edge_fade_at(t: f32) -> f32 {
        if t <= 0.0 {
            return 0.0;
        }
        if t < 0.15 {
            return mix(0.0, 0.386, t / 0.15);
        }
        if t < 0.3 {
            return mix(0.386, 0.657, (t - 0.15) / 0.15);
        }
        if t < 0.45 {
            return mix(0.657, 0.834, (t - 0.3) / 0.15);
        }
        if t < 0.6 {
            return mix(0.834, 0.936, (t - 0.45) / 0.15);
        }
        if t < 0.75 {
            return mix(0.936, 0.984, (t - 0.6) / 0.15);
        }
        if t < 1.0 {
            return mix(0.984, 1.0, (t - 0.75) / 0.25);
        }
        1.0
    }

    pub fn edge_fade(position: Vec2f) -> f32 {
        let edge = get!(BLUR_LOCALS).edge_box;
        let depths = edge_depths(position);
        let mut opacity = 1.0;
        if edge.z > 0.0 {
            opacity = opacity * edge_fade_at(depths.x / edge.z);
        }
        if edge.w > 0.0 {
            opacity = opacity * edge_fade_at(depths.y / edge.w);
        }
        opacity
    }

    // AppKit 26's soft edge `t` of its reach in, as measured in a Mail-like
    // split view (meshx-shell-native docs/rust.md): a box 0.514 of the reach
    // in, its side a Gaussian 0.18 of it wide (P((0.514 - t) / 0.18), P the
    // normal distribution, as `kEdgeBlurSkSL`'s `Mask` takes it).
    pub fn edge_soft_at(t: f32) -> f32 {
        let z = (0.514 - t) / 0.18;
        0.5 + 0.5 * sign(z) * sqrt(1.0 - exp(-0.63662 * z * z))
    }

    // How strongly the soft edges take a point: where either takes it most.
    pub fn edge_soft(position: Vec2f) -> f32 {
        let edge = get!(BLUR_LOCALS).edge_box;
        let depths = edge_depths(position);
        let mut mask = 0.0;
        if edge.z > 0.0 {
            mask = max(mask, edge_soft_at(max(depths.x, 0.0) / edge.z));
        }
        if edge.w > 0.0 {
            mask = max(mask, edge_soft_at(max(depths.y, 0.0) / edge.w));
        }
        mask
    }

    // How strongly a blurred or soft edge takes a point, 0 to 1.
    pub fn edge_mask(position: Vec2f) -> f32 {
        if get!(BLUR_LOCALS).edge_look.x > 2.5 {
            return edge_soft(position);
        }
        edge_strength(position)
    }

    // The content at its edges: faded; or blurred, the blur's deviation the
    // strength of the most (the blur passes' per point, so the copies
    // `kEdgeBlurSkSL` mixes between come out as one), the unblurred mixed in
    // where the blur is slight (the half-size blur can't be sharp: over the
    // first twelfth, or for soft edges, whose blur is small, until it's two
    // pixels), and the wash over it all, where there's content, on the same
    // ramp.
    pub fn edge_color(position: Vec2f) -> Vec4f {
        let coordinates = position / get!(BLUR_LOCALS).target_size;
        let sharp = texture_sample_level(BLUR_SHARP_TEXTURE, BLUR_SAMPLER, coordinates, 0.0);
        if get!(BLUR_LOCALS).edge_look.x < 1.5 {
            return sharp * edge_fade(position);
        }
        let strength = edge_mask(position);
        if strength <= 0.0 {
            return sharp;
        }
        let blurred = texture_sample_level(BLUR_TEXTURE, BLUR_SAMPLER, coordinates, 0.0);
        let mut sharpness = min(strength * 12.0, 1.0);
        if get!(BLUR_LOCALS).edge_look.x > 2.5 {
            sharpness = clamp(strength * get!(BLUR_LOCALS).edge_look.w / 2.0, 0.0, 1.0);
        }
        let color = mix(sharp, blurred, vec4f(sharpness, sharpness, sharpness, sharpness));
        let tint = get!(BLUR_LOCALS).edge_tint;
        let wash = get!(BLUR_LOCALS).edge_look.z * strength * tint.w;
        let washed = mix(
            vec3f(color.x, color.y, color.z),
            vec3f(tint.x, tint.y, tint.z) * color.w,
            vec3f(wash, wash, wash),
        );
        vec4f(washed.x, washed.y, washed.z, color.w)
    }

    pub fn blur_composite_color(position: Vec2f, coverage: f32) -> Vec4f {
        if get!(BLUR_LOCALS).edge_look.x > 0.5 {
            return edge_color(position) * (coverage * get!(BLUR_LOCALS).opacity);
        }
        if get!(BLUR_LOCALS).glass_lens.w > 0.5 {
            let factor = coverage * get!(BLUR_LOCALS).opacity;
            let glass = glass_color(position);
            return vec4f(glass.x * factor, glass.y * factor, glass.z * factor, factor);
        }
        let blurred = texture_sample_level(
            BLUR_TEXTURE,
            BLUR_SAMPLER,
            position / get!(BLUR_LOCALS).target_size,
            0.0,
        );
        let factor = coverage * get!(BLUR_LOCALS).opacity;
        vec4f(
            blurred.x * factor,
            blurred.y * factor,
            blurred.z * factor,
            blurred.w * factor,
        )
    }

    #[derive(Wgsl)]
    pub struct BlurVarying {
        #[builtin(position)]
        pub position: Vec4f,
        #[location(0)]
        pub texture_coordinates: Vec2f,
        #[location(3)]
        pub clip_distances: Vec4f,
    }

    #[vertex]
    pub fn vertex_blur_fullscreen(#[builtin(vertex_index)] vertex_id: u32) -> BlurVarying {
        let vertex = fullscreen_vertex(vertex_id);
        BlurVarying {
            position: vertex.clip_position,
            texture_coordinates: vertex.texture_coordinates,
            clip_distances: unclipped_distances(),
        }
    }

    #[fragment]
    pub fn fragment_blur_downsample(input: BlurVarying) -> Vec4f {
        if get!(BLUR_LOCALS).downsample_mode == DownsampleMode::HalfResolution {
            let destination = floor(input.position.xy());
            let source_coordinates = min(
                (destination + 0.5) / get!(BLUR_LOCALS).target_size,
                (get!(BLUR_LOCALS).source_size - 0.5) / get!(BLUR_LOCALS).source_size,
            );
            return texture_sample_level(BLUR_TEXTURE, BLUR_SAMPLER, source_coordinates, 0.0);
        }
        texture_sample_level(BLUR_TEXTURE, BLUR_SAMPLER, input.texture_coordinates, 0.0)
    }

    pub fn sample_blur_texture(texture_coordinates: Vec2f) -> Vec4f {
        texture_sample_level(BLUR_TEXTURE, BLUR_SAMPLER, texture_coordinates, 0.0)
    }

    // `position` is in the (half-size) target. MeshX: a blur of edges is as
    // strong at a point as the edge takes it there.
    pub fn gaussian_blur(texture_coordinates: Vec2f, position: Vec2f) -> Vec4f {
        let uniforms = get!(BLUR_LOCALS);
        let mut standard_deviation = uniforms.standard_deviation;
        if uniforms.edge_look.x > 1.5 {
            // Back in the frame: the blur's target is half its size.
            standard_deviation = standard_deviation * edge_mask(position * 2.0);
            if standard_deviation < 0.05 {
                return sample_blur_texture(texture_coordinates);
            }
        }
        let center_weight = gaussian(0.0, standard_deviation);
        let mut weighted_color = sample_blur_texture(texture_coordinates) * center_weight;
        let mut weight_sum = center_weight;
        let mut sample_index = 1u32;

        while sample_index <= uniforms.sample_count {
            let distance = sample_index as f32 * uniforms.sample_step;
            let weight = gaussian(distance, standard_deviation);
            let coordinate_offset = uniforms.direction * distance;
            let symmetric_pair = sample_blur_texture(texture_coordinates - coordinate_offset)
                + sample_blur_texture(texture_coordinates + coordinate_offset);
            weighted_color = weighted_color + symmetric_pair * weight;
            weight_sum += 2.0 * weight;
            sample_index += 1u32;
        }
        weighted_color / max(weight_sum, MIN_NORMALIZED_WEIGHT)
    }

    #[fragment]
    pub fn fragment_blur(input: BlurVarying) -> Vec4f {
        gaussian_blur(input.texture_coordinates, input.position.xy())
    }

    #[vertex]
    pub fn vertex_blur_composite(#[builtin(vertex_index)] vertex_id: u32) -> BlurVarying {
        let vertex = prepare_blur_composite_vertex(vertex_id);
        BlurVarying {
            position: vertex.position,
            texture_coordinates: vertex.texture_coordinates,
            clip_distances: vertex.clip_distances,
        }
    }

    #[fragment]
    pub fn fragment_blur_composite(input: BlurVarying) -> Vec4f {
        if is_clipped(input.clip_distances) {
            return transparent();
        }
        let coverage = select(
            1.0,
            antialiased_coverage(rounded_rectangle_signed_distance(
                input.position.xy(),
                get!(BLUR_LOCALS).bounds,
                get!(BLUR_LOCALS).corner_radii,
            )),
            get!(BLUR_LOCALS).composite_clip == BlurCompositeClip::RoundedBounds,
        );
        blur_composite_color(input.position.xy(), coverage)
    }

    #[derive(Wgsl)]
    pub struct SmoothedBlurVarying {
        #[builtin(position)]
        pub position: Vec4f,
        #[location(0)]
        pub texture_coordinates: Vec2f,
        #[location(1)]
        #[interpolate(flat)]
        pub horizontal_corner_reaches: Vec4f,
        #[location(2)]
        #[interpolate(flat)]
        pub vertical_corner_reaches: Vec4f,
        #[location(3)]
        pub clip_distances: Vec4f,
        #[location(4)]
        #[interpolate(flat)]
        pub smoothing_factors: Vec4f,
        #[location(5)]
        #[interpolate(flat)]
        pub superellipse_power: f32,
    }

    #[vertex]
    pub fn vertex_smoothed_blur_composite(
        #[builtin(vertex_index)] vertex_id: u32,
    ) -> SmoothedBlurVarying {
        let vertex = prepare_blur_composite_vertex(vertex_id);
        let prepared = prepare_corners(
            get!(BLUR_LOCALS).bounds.size,
            get!(BLUR_LOCALS).corner_radii,
            get!(BLUR_LOCALS).corner_smoothing,
            true,
        );
        SmoothedBlurVarying {
            position: vertex.position,
            texture_coordinates: vertex.texture_coordinates,
            horizontal_corner_reaches: prepared.horizontal_reaches,
            vertical_corner_reaches: prepared.vertical_reaches,
            clip_distances: vertex.clip_distances,
            smoothing_factors: prepared.smoothing_factors,
            superellipse_power: prepared.superellipse_power,
        }
    }

    #[fragment]
    pub fn fragment_smoothed_blur_composite(input: SmoothedBlurVarying) -> Vec4f {
        if is_clipped(input.clip_distances) {
            return transparent();
        }
        let coverage = select(
            1.0,
            antialiased_coverage(prepared_corner_signed_distance(
                input.position.xy(),
                get!(BLUR_LOCALS).bounds,
                get!(BLUR_LOCALS).corner_radii,
                get!(BLUR_LOCALS).corner_smoothing,
                PreparedCorners {
                    horizontal_reaches: input.horizontal_corner_reaches,
                    vertical_reaches: input.vertical_corner_reaches,
                    smoothing_factors: input.smoothing_factors,
                    superellipse_power: input.superellipse_power,
                },
            )),
            get!(BLUR_LOCALS).composite_clip == BlurCompositeClip::RoundedBounds,
        );
        blur_composite_color(input.position.xy(), coverage)
    }
}
