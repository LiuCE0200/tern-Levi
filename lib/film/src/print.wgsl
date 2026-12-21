fn filter_main(q: vec2i, pos: vec4f) -> vec4f {
	let extent = fp.v[14].xy;
	if fp.n == 0 { return reduce4(pos.xy, extent); }
	if fp.n == 1 { return reduce4(pos.xy, ceil(extent * 0.25)); }

	let at = pos.xy / 16.0;
	let level = ceil(extent / 16.0);
	let glow = 0.5 * (decoded(texel(at, level).rgb) + box4(at, level).rgb);
	let color = decoded(textureLoad(aux, q, 0).rgb) + glow * 0.05;
	let corner = (pos.xy / extent - 0.5) * vec2f(1.0, 0.82);
	let vignette = mix(1.0, 0.55, smoothstep(0.28, 0.78, length(corner)));
	let frame = fp.v[0].x;
	let speck = noise(pos.xy + frame * 17.0) + noise(pos.yx + frame * 29.0) - 1.0;
	return vec4f(encoded(min(color * vignette, vec3f(1.0))) + speck * 0.011, 1.0);
}
