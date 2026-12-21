//! Film is a side render of the captured textures. Each face has its own
//! projective layer and, above it, a screen-space layer for the optics. Blur
//! therefore spreads past the silhouette, never across depth discontinuities.

use std::sync::LazyLock;

use smallvec::{SmallVec, smallvec};
use stencil_color::{Rgb8, Rgba};
use stencil_gfx::{self as gfx, Filter, FilterKind, Layer, Rect, Scene};
use stencil_math::{Mat3, Mat4, Vec2, Vec3, Vec4};

/// One instantaneous view. Coordinates are CSS px, y down, z toward the lens.
#[derive(Clone, Copy, Debug)]
pub struct Camera {
	/// Point at the center of the frame.
	pub look:     [f32; 3],
	/// Point held sharp, also the center of the key light.
	pub focus:    [f32; 3],
	/// Output pixels per CSS pixel at `look` (already scaled for draft).
	pub zoom:     f32,
	/// Lean the top away, in degrees.
	pub pitch:    f32,
	/// Turn the right edge away, in degrees.
	pub yaw:      f32,
	/// Clockwise rotation in degrees.
	pub roll:     f32,
	/// Lens opening in CSS px; zero is a pinhole.
	pub aperture: f32,
	/// Minimum illumination, from zero to one. One with a pinhole is flat.
	pub ambient:  f32,
	/// Gain on the base under raised planes.
	pub dim:      f32,
}

impl Default for Camera {
	fn default() -> Self {
		Self {
			look:     [0.; 3],
			focus:    [0.; 3],
			zoom:     1.,
			pitch:    0.,
			yaw:      0.,
			roll:     0.,
			aperture: 14.,
			ambient:  0.05,
			dim:      1.,
		}
	}
}

impl Camera {
	fn flat(&self) -> bool {
		self.ambient >= 1. && self.aperture <= 0.
	}
}

/// A patch of a captured image. The caller owns `image` through [`render`].
#[derive(Clone, Debug)]
pub struct Plane {
	/// Image in the supplied renderer.
	pub image:   gfx::ImageId,
	/// Physical face in CSS px, before the camera transform. Casts the shadow.
	pub rect:    Rect,
	/// Texture extent relative to the face, including CSS shadow and outline.
	pub ink:     Option<Rect>,
	/// Normalized crop of the image.
	pub uv:      Rect,
	/// Isolated subjects lying flush again, in this face's local coordinates.
	/// Composite these before projection so the lens sees one continuous
	/// surface.
	pub patches: Vec<(Rect, gfx::ImageId, Rect)>,
	/// Opaque fields under lifted parts of a raster surface, in source CSS px.
	pub cutouts: Vec<(Rect, f32, Rgba)>,
	/// Optional stationary aperture in window CSS px, e.g. for a sliding patch.
	pub clip:    Option<Rect>,
	/// Height over the window, in CSS px.
	pub z:       f32,
	/// Opacity of this face and the shadows it casts.
	pub opacity: f32,
	/// Corner radius of the aperture (or face) in CSS px.
	pub radius:  f32,
	/// Light added to the face, squared in linear color.
	pub tint:    f32,
	/// Extra disc radius in CSS px, independent of focus.
	pub soften:  f32,
	/// Fraction written from the left, zero hidden and one fully visible.
	pub reveal:  f32,
}

impl Plane {
	/// The full image at ground level, uncovered and opaque.
	pub fn new(image: gfx::ImageId, rect: Rect) -> Self {
		Self {
			image,
			rect,
			ink: None,
			uv: Rect::new(0., 0., 1., 1.),
			patches: Vec::new(),
			cutouts: Vec::new(),
			clip: None,
			z: 0.,
			opacity: 1.,
			radius: 0.,
			tint: 0.,
			soften: 0.,
			reveal: 1.,
		}
	}

	/// A subject carries all its painted pixels, but transparent padding,
	/// shadows and glows are not themselves solid objects that block light.
	pub fn place_subject(&mut self, border: Rect) {
		let extent = self.rect;
		if border != extent {
			self.ink = Some(Rect::new(
				(extent.x - border.x) / border.w,
				(extent.y - border.y) / border.h,
				extent.w / border.w,
				extent.h / border.h,
			));
			self.rect = border;
		}
	}

	fn extent(&self) -> Rect {
		let r = self.rect;
		self
			.ink
			.map_or(r, |ink| Rect::new(r.x + ink.x * r.w, r.y + ink.y * r.h, ink.w * r.w, ink.h * r.h))
	}

	fn visible(&self) -> Rect {
		self
			.clip
			.map_or(self.rect, |clip| self.rect.intersect(&clip))
	}
}

/// A group viewed through a single lens.
#[derive(Clone, Debug)]
pub struct Stage {
	/// The lens and lighting for this group.
	pub camera:  Camera,
	/// Faces in paint order, back to front. Equal heights do not cast on each
	/// other.
	pub planes:  Vec<Plane>,
	/// Group opacity over the preceding stages, or black for the first stage.
	pub opacity: f32,
}

impl Default for Stage {
	fn default() -> Self {
		Self { camera: Camera::default(), planes: Vec::new(), opacity: 1. }
	}
}

/// One instant while the shutter is open.
#[derive(Clone, Debug, Default)]
pub struct Exposure {
	/// Camera groups in paint order.
	pub stages: Vec<Stage>,
}

fn register(label: &'static str, wgsl: &'static str, passes: u8) -> FilterKind {
	gfx::register_filter(gfx::FilterDesc {
		label,
		wgsl: wgsl.into(),
		passes,
		margin: |_| 0.,
		spatial: None,
	})
}

macro_rules! shader {
	($file:literal) => {
		concat!(include_str!("film.wgsl"), "\n", include_str!($file))
	};
}

static LIGHT: LazyLock<FilterKind> =
	LazyLock::new(|| register("film light", shader!("light.wgsl"), 1));
static LENS: LazyLock<FilterKind> =
	LazyLock::new(|| register("film lens", shader!("lens.wgsl"), 1));
static WIDE_LENS: LazyLock<FilterKind> =
	LazyLock::new(|| register("film wide lens", shader!("lens.wgsl"), 2));
static SHUTTER: LazyLock<FilterKind> =
	LazyLock::new(|| register("film shutter", shader!("shutter.wgsl"), 1));
static PRINT: LazyLock<FilterKind> =
	LazyLock::new(|| register("film print", shader!("print.wgsl"), 3));

struct View<'a> {
	camera:   &'a Camera,
	turn:     Mat3,
	distance: f32,
	sharp:    f32,
	screen:   Rect,
	draft:    bool,
}

impl<'a> View<'a> {
	fn new(camera: &'a Camera, screen: Rect, draft: bool) -> Result<Self, String> {
		let turn = Mat3::from_rotation_z(camera.roll.to_radians())
			* Mat3::from_rotation_y(-camera.yaw.to_radians())
			* Mat3::from_rotation_x(-camera.pitch.to_radians());
		let focal = screen.h * 0.5 / 12_f32.to_radians().tan(); // 24° vertical field of view
		let distance = focal / camera.zoom;
		let [x, y, z] = camera.look;
		let [fx, fy, fz] = camera.focus;
		let sharp = distance + (turn * Vec3::new(fx - x, fy - y, z - fz)).z;
		if !distance.is_finite() || distance <= 0. || !sharp.is_finite() || sharp <= 0. {
			return Err("film camera needs positive zoom and focus in front of the lens".into());
		}
		Ok(Self { camera, turn, distance, sharp, screen, draft })
	}

	/// Homogeneous CSS -> output px. Normalize w to 1 at the look point:
	/// w = depth / distance, so the inverse's last row is distance / depth.
	fn projection(&self, height: f32) -> Mat3 {
		let project = |v: Vec3| {
			let w = v.z / self.distance;
			(v.truncate() * self.camera.zoom + self.screen.center() * w).extend(w)
		};
		let [x, y, z] = self.camera.look;
		let origin = self.turn * Vec3::new(-x, -y, z - height) + Vec3::Z * self.distance;
		Mat3::from_cols(project(self.turn.x_axis), project(self.turn.y_axis), project(origin))
	}

	fn plane(&self, scene: &mut Scene, plane: &Plane, above: &[Plane], base: bool) {
		let extent = plane.extent();
		let visible = plane.clip.map_or(extent, |clip| extent.intersect(&clip));
		if visible.is_empty() || plane.opacity <= 0. || plane.reveal <= 0. {
			return;
		}
		let projection = self.projection(plane.z);
		if projection.determinant().abs() < 1e-8 {
			return;
		}
		let corners = visible.corners().map(|p| projection * p.extend(1.));
		if corners.iter().all(|p| p.z <= 0.) {
			return;
		}
		let projected = if corners.iter().all(|p| p.z > 0.) {
			Rect::from_points(corners.map(|p| p.truncate() / p.z)).unwrap()
		} else {
			// Straddling the eye: gfx clips the homogeneous quad at the horizon.
			self.screen
		};
		let inverse = projection.inverse();
		let camera = self.camera;
		let cap = 70. * self.screen.h / 1080.;
		let aperture = camera.aperture.max(0.) * camera.zoom;
		let focus = self.distance / self.sharp;
		let soften = plane.soften.max(0.) * camera.zoom;
		// Reciprocal depth is affine in screen space. Its extrema are at the
		// corners, even on a tilted face. Reserve transparent pixels for bokeh.
		let reciprocal = inverse.transpose().z_axis;
		let spread = projected
			.corners()
			.into_iter()
			.map(|p| {
				let d = reciprocal.dot(p.extend(1.));
				((aperture * (focus - d).abs() - 0.45).max(0.) + soften).min(cap)
			})
			.fold(0., f32::max);
		let area = projected.outset(spread.ceil() + 1.).intersect(&self.screen);
		if area.is_empty() {
			return;
		}
		let bounds = Rect::from_corners(area.origin().floor(), area.max().ceil());
		let mut optics = Layer::new(bounds);
		let local = inverse * Mat3::from_translation(bounds.origin());
		self.light(&mut optics, local, plane, above, base);
		if spread >= 0.5 {
			let row = local.transpose().z_axis;
			optics.filters.push(Filter::Custom {
				kind:   if spread > 8. { *WIDE_LENS } else { *LENS },
				params: smallvec![row.extend(focus).to_array(), [
					aperture,
					soften,
					cap,
					if self.draft { 16. } else { 72. }
				]],
				aux:    None,
				shape:  None,
			});
		}
		let filtered = !optics.filters.is_empty();
		let mut face = Layer::new(extent);
		let col = |p: Vec3| Vec4::new(p.x, p.y, 0., p.z);
		face.transform = Mat4::from_cols(
			col(projection.x_axis),
			col(projection.y_axis),
			Vec4::Z,
			col(projection.z_axis),
		);
		face.clip = Some((plane.clip.unwrap_or(extent), gfx::Radii::all(plane.radius)));
		// Keep fractional translations during a pan instead of snapping at 1:1.
		face.raster_offset = Some(Vec2::ZERO);
		if filtered {
			optics.opacity = plane.opacity;
			scene.push_layer(optics);
		} else {
			face.opacity = plane.opacity;
		}
		scene.push_layer(face);
		scene.image_patch(extent, plane.image, plane.uv, gfx::Sampling::HighQuality);
		for &(area, radius, ground) in &plane.cutouts {
			scene.fill(area, gfx::Radii::all(radius), &gfx::Paint::Solid(ground));
		}
		for &(mut patch, image, uv) in &plane.patches {
			patch.x += plane.rect.x;
			patch.y += plane.rect.y;
			scene.image_patch(patch, image, uv, gfx::Sampling::HighQuality);
		}
		scene.pop_layer();
		if filtered {
			scene.pop_layer();
		}
	}

	fn light(&self, layer: &mut Layer, local: Mat3, plane: &Plane, above: &[Plane], base: bool) {
		let camera = self.camera;
		let mut casters = above
			.iter()
			.filter(|other| {
				other.z >= 1.
					&& other.z > plane.z
					&& other.opacity > 0.
					&& other.reveal > 0.
					&& !other.visible().is_empty()
			})
			.peekable();
		let gain = if base && casters.peek().is_some() {
			camera.dim
		} else {
			1.
		};
		if camera.flat() && plane.tint == 0. && plane.reveal >= 1. && casters.peek().is_none() {
			return;
		}
		let rim = if !camera.flat() && (base || plane.z >= 1.) {
			0.5
		} else {
			0.
		};
		// Four casters fit beside the camera in a gfx custom pass. Chain more
		// passes when needed; only the last applies the lamp, rim and wipe.
		loop {
			let mut params: SmallVec<[[f32; 4]; 4]> = smallvec![
				local.x_axis.extend(0.).to_array(),
				local.y_axis.extend(rim).to_array(),
				local.z_axis.extend(0.).to_array(),
				plane.clip.unwrap_or(plane.rect).to_array(),
				[plane.radius, plane.tint, plane.reveal, gain],
				[
					camera.focus[0],
					camera.focus[1],
					camera.zoom / (0.62 * self.screen.w),
					camera.ambient
				],
			];
			for other in casters.by_ref().take((gfx::MAX_FILTER_PARAMS - 6) / 2) {
				let mut rect = other.visible();
				rect.w *= other.reveal.min(1.);
				params.push(rect.to_array());
				params.push([other.radius, other.z - plane.z, other.opacity, 0.]);
				params[0][3] += 1.;
			}
			let last = casters.peek().is_none();
			params[2][3] = if last { 1. } else { 0. };
			layer
				.filters
				.push(Filter::Custom { kind: *LIGHT, params, aux: None, shape: None });
			if last {
				break;
			}
		}
	}
}

struct NoGlyphs;
impl gfx::GlyphSource for NoGlyphs {
	fn rasterize(&mut self, _: gfx::GlyphKey) -> Option<gfx::GlyphImage> {
		None
	}
}

/// Output treatment, applied once to the complete exposure, never a sub-sample.
pub(super) struct Finish {
	pub print: Option<u64>,
	pub matte: Option<Filter>,
	pub fade:  f32,
}

impl Default for Finish {
	fn default() -> Self {
		Self { print: None, matte: None, fade: 1. }
	}
}

struct Shutter<'a> {
	gpu:      &'a gfx::Gpu,
	renderer: &'a mut gfx::Renderer,
	size:     [u32; 2],
	screen:   Rect,
	draft:    bool,
}

impl Shutter<'_> {
	/// Reduce pairs in linear light instead of adding many tiny, rounded
	/// contributions to an RGBA8 target. Only a left subtree needs a texture;
	/// the right subtree merges it in its own filter chain. O(log n) leases.
	fn compose(
		&mut self,
		mut samples: &[Exposure],
		finish: Finish,
	) -> Result<(Scene, Vec<gfx::ImageLease>), String> {
		let mut output = Layer::new(self.screen);
		let mut held = Vec::new();
		while samples.len() > 1 {
			let (left, right) = samples.split_at(samples.len() / 2);
			let (scene, sources) = self.compose(left, Finish::default())?;
			let image = self
				.renderer
				.prepare_image(self.gpu, &scene, &mut NoGlyphs, self.size, 1., Rgba::BLACK)
				.and_then(|image| self.renderer.adopt_image(self.gpu, image))
				.ok_or("film: could not render shutter sample")?;
			drop(sources);
			output.filters.push(Filter::Custom {
				kind:   *SHUTTER,
				params: smallvec![[left.len() as f32 / samples.len() as f32, 0., 0., 0.]],
				aux:    Some(image.id()),
				shape:  None,
			});
			held.push(image);
			samples = right;
		}
		output.filters.reverse();
		if let Some(frame) = finish.print {
			output.filters.push(Filter::Custom {
				kind:   *PRINT,
				params: smallvec![[(frame % 1024) as f32, 0., 0., 0.]],
				aux:    None,
				shape:  None,
			});
		}
		if let Some(matte) = finish.matte {
			output.filters.push(matte);
		}
		let mut scene = Scene::new(Rgb8::BLACK.opaque());
		// The fade covers the developed picture, including bloom and grain.
		// Applying it to individual stages would also change a dissolve's mix.
		output.opacity = finish.fade;
		let grouped = !output.filters.is_empty() || finish.fade < 1.;
		if grouped {
			scene.push_layer(output);
			scene.fill(self.screen, gfx::Radii::ZERO, &gfx::Paint::Solid(Rgba::BLACK));
		}
		for stage in &samples[0].stages {
			if stage.opacity <= 0. {
				continue;
			}
			let view = View::new(&stage.camera, self.screen, self.draft)?;
			if stage.opacity < 1. {
				let mut group = Layer::new(self.screen);
				group.opacity = stage.opacity;
				scene.push_layer(group);
			}
			for (i, plane) in stage.planes.iter().enumerate() {
				if self.renderer.image_version(plane.image).is_none() {
					return Err("film: plane references an unavailable capture".into());
				}
				view.plane(&mut scene, plane, &stage.planes[i + 1..], i == 0 && plane.z == 0.);
			}
			if stage.opacity < 1. {
				scene.pop_layer();
			}
		}
		if grouped {
			scene.pop_layer();
		}
		Ok((scene, held))
	}
}

/// Develop equally weighted shutter instants to an opaque, top-first sRGB
/// frame. The application is never redrawn. Only the finished frame is read
/// back.
pub fn render(
	gpu: &gfx::Gpu,
	renderer: &mut gfx::Renderer,
	size: [u32; 2],
	samples: &[Exposure],
	finish: Finish,
	draft: bool,
) -> Result<gfx::Image, String> {
	if samples.is_empty() {
		return Err("film: the shutter needs at least one sample".into());
	}
	let [width, height] = size;
	let screen = Rect::new(0., 0., width as f32, height as f32);
	let mut shutter = Shutter { gpu, renderer, size, screen, draft };
	let (scene, _held) = shutter.compose(samples, finish)?;
	let pixels = renderer
		.render_to_premul_rgba(gpu, &scene, &mut NoGlyphs, size, 1., Rgba::BLACK)
		.ok_or_else(|| format!("film: could not render {width}×{height} frame"))?;
	// The black clear makes every pixel opaque, so premultiplied and straight
	// bytes already agree. Keep the readback allocation.
	Ok(gfx::Image { width, height, pixels: bytemuck::cast_vec(pixels) })
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn an_isolated_cards_transparent_padding_does_not_cast_a_shadow() {
		let Ok(gpu) = gfx::Gpu::new() else { return };
		let mut renderer = gfx::Renderer::new(&gpu);
		let upload = |renderer: &mut gfx::Renderer, pixels: Vec<stencil_color::Rgba8>| {
			renderer.upload_image(&gpu, &gfx::ImageData {
				width:  200,
				height: 120,
				format: gfx::ImageFormat::Rgba8Premul,
				bytes:  bytemuck::cast_vec(pixels),
			})
		};
		let surface = Rect::new(0., 0., 200., 120.);
		let base = upload(&mut renderer, vec![Rgb8::WHITE.opaque(); 200 * 120]);
		let mut pixels = vec![stencil_color::Rgba8::TRANSPARENT; 200 * 120];
		for row in pixels.chunks_exact_mut(200).take(52).skip(28) {
			row[48..152].fill(Rgb8::BLACK.opaque());
		}
		let mut face = Plane::new(upload(&mut renderer, pixels), surface);
		face.place_subject(Rect::new(48., 28., 104., 24.));
		face.z = 16.;
		let stage = Stage {
			camera:  Camera {
				look: [100., 60., 0.],
				focus: [100., 60., 0.],
				ambient: 1.,
				aperture: 0.,
				..Camera::default()
			},
			planes:  vec![Plane::new(base, surface), face],
			opacity: 1.,
		};
		let frame = render(
			&gpu,
			&mut renderer,
			[200, 120],
			&[Exposure { stages: vec![stage] }],
			Finish::default(),
			false,
		)
		.unwrap();
		assert!(frame.pixel(100, 56).rgb().luma() < 0.85, "contact shadow under the face");
		assert_eq!(frame.pixel(100, 86), Rgb8::WHITE.opaque(), "clear floor within the ink extent");
	}
}
