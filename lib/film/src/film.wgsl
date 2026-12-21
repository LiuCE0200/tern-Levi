// gfx textures hold premultiplied sRGB. Light, aperture integration and
// shutter weights operate on linear light; re-encode between RGBA8 passes.
fn decoded(c: vec3f) -> vec3f {
	return select(c / 12.92, pow((c + 0.055) / 1.055, vec3f(2.4)), c >= vec3f(0.04045));
}

fn encoded(c: vec3f) -> vec3f {
	return select(c * 12.92, 1.055 * pow(max(c, vec3f(0.0)), vec3f(1.0 / 2.4)) - 0.055, c >= vec3f(0.0031308));
}

fn radiance(c: vec4f) -> vec4f {
	return vec4f(decoded(c.rgb / max(c.a, 1e-6)) * c.a, c.a);
}

fn premultiplied(c: vec4f) -> vec4f {
	return vec4f(encoded(c.rgb / max(c.a, 1e-6)) * c.a, c.a);
}

fn noise(p: vec2f) -> f32 {
	var q = fract(p.xyx * 0.1031);
	q += vec3f(dot(q, q.yzx + 33.33));
	return fract((q.x + q.y) * q.z);
}

// A filter's texture can be larger than its used extent. Keep even the
// bilinear footprint clear of recycled texels to the right and below.
fn texel(at: vec2f, extent: vec2f) -> vec4f {
	let pixel = clamp(at, vec2f(0.5), extent - 0.5);
	return textureSampleLevel(src, lin, pixel / vec2f(textureDimensions(src)), 0.0);
}

fn box4(at: vec2f, extent: vec2f) -> vec4f {
	return 0.25 * (
		radiance(texel(at + vec2f(-1.0, -1.0), extent)) +
		radiance(texel(at + vec2f( 1.0, -1.0), extent)) +
		radiance(texel(at + vec2f(-1.0,  1.0), extent)) +
		radiance(texel(at + vec2f( 1.0,  1.0), extent)));
}

// Store a 4x reduced level in the top left of an intermediate filter target.
fn reduce4(at: vec2f, extent: vec2f) -> vec4f {
	if any(at >= ceil(extent * 0.25)) { return vec4f(0.0); }
	return premultiplied(box4(at * 4.0, extent));
}
