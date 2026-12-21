fn filter_main(q: vec2i, pos: vec4f) -> vec4f {
	let a = decoded(textureLoad(src, q, 0).rgb);
	let b = decoded(textureLoad(aux, q, 0).rgb);
	return vec4f(encoded(mix(a, b, fp.v[0].x)), 1.0);
}
