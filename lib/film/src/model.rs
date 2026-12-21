//! The edit is independent of the take: positions use CSS pixels, time uses
//! beats.

use std::{collections::BTreeMap, path::PathBuf};

use serde::{Deserialize, Serialize};

use crate::output::Cue;

/// The director's choices, either scripted or filled in by the automatic edit.
#[derive(Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Movie {
	/// Output dimensions in device pixels.
	pub width:           u32,
	/// Output height in device pixels.
	pub height:          u32,
	/// Output frames per second before preview downsampling.
	pub fps:             u32,
	/// Musical clock shared by the picture and soundtrack.
	pub bpm:             f64,
	/// Default camera treatment (`studio`, `flat`, or `close`).
	pub style:           String,
	/// Source clips, indexed by name so an edit can reuse them.
	pub takes:           BTreeMap<String, Source>,
	/// Source order for an automatic compilation.
	pub order:           Vec<String>,
	/// Optional total beats for an automatic compilation.
	pub duration:        Option<f64>,
	/// Default export, relative to the project.
	pub out:             Option<PathBuf>,
	/// First beat of the published plan.
	pub from:            f64,
	/// End of the published plan, exclusive.
	pub to:              f64,
	/// Generated or explicit shot list.
	pub shots:           Vec<Shot>,
	pub(crate) music:    Option<PathBuf>,
	pub(crate) silent:   bool,
	pub(crate) mixed:    bool,
	pub(crate) cues:     Vec<Cue>,
	pub(crate) sections: Vec<serde_json::Value>,
	pub(crate) tail:     f64,
	pub(crate) card:     Option<Card>,
	#[serde(rename = "fadeIn")]
	pub(crate) fade_in:  f64,
	#[serde(rename = "fadeOut")]
	pub(crate) fade_out: f64,
	pub(crate) shutter:  f64,
	pub(crate) samples:  usize,
}

impl Default for Movie {
	fn default() -> Self {
		Self {
			width:    1920,
			height:   1080,
			fps:      60,
			bpm:      120.,
			style:    "studio".into(),
			takes:    BTreeMap::new(),
			order:    vec![],
			duration: None,
			out:      None,
			from:     0.,
			to:       0.,
			shots:    vec![],
			music:    None,
			silent:   false,
			mixed:    false,
			cues:     vec![],
			sections: vec![],
			tail:     2.5,
			card:     None,
			fade_in:  0.,
			fade_out: 0.,
			shutter:  0.65,
			samples:  64,
		}
	}
}

/// One continuous source, before the editor cuts or retimes it.
#[derive(Default, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Source {
	/// A scenario file relative to the script.
	pub source:      Option<PathBuf>,
	/// A recording imported by the host application.
	pub session:     Option<PathBuf>,
	/// Inline scenario, including ordinary `wait` lines.
	pub steps:       Vec<String>,
	/// Camera instructions attached to one-based scenario lines.
	pub direct:      Vec<Instruction>,
	/// Commands to run before time zero.
	pub setup:       Vec<String>,
	/// Timed app actions or camera marks.
	pub events:      Vec<Event>,
	/// CSS viewport width.
	pub width:       Option<f32>,
	/// CSS viewport height.
	pub height:      Option<f32>,
	/// Source capture resolution, device px per CSS px.
	pub scale:       Option<f32>,
	/// Appearance for the source window.
	pub dark:        Option<bool>,
	/// Radius of the window on the stage.
	pub radius:      Option<f32>,
	/// End of the take, in beats; holds after the last input.
	pub duration:    Option<f64>,
	/// Named points of interest, queried at capture time.
	pub tracks:      BTreeMap<String, Track>,
	/// Native image feeds for surfaces outside the document's paint tree.
	pub inlays:      Vec<Inlay>,
	/// Overrides isolated to this take's child process.
	pub env:         BTreeMap<String, String>,
	/// Optional extra cache identity for inputs external to the script.
	pub revision:    String,
	/// A native typography card in place of app input.
	pub title:       Option<String>,
	/// Second line on a title card.
	pub subtitle:    Option<String>,
	pub(crate) cues: Vec<Cue>,
}

/// An image placed into a tracked viewport before subject extraction.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Inlay {
	/// The viewport track in the same take.
	pub track:    String,
	/// Raster or SVG, resolved relative to the project file.
	pub file:     PathBuf,
	/// First visible take beat.
	#[serde(default)]
	pub from:     f64,
	/// Fit this aspect inside the viewport, then crop the image to cover it.
	/// With no aspect, stretch to the viewport.
	pub aspect:   Option<f32>,
	/// Fractional crop alignment, left/top to right/bottom.
	#[serde(default = "center")]
	pub position: [f32; 2],
}

const fn center() -> [f32; 2] {
	[0.5; 2]
}

/// A timed interaction and optional direction. `speed` retimes the following
/// app interval.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Event {
	/// Take-local beat.
	pub at:        f64,
	/// One scenario command, or empty for a mark.
	pub cmd:       String,
	/// Named track or selector.
	pub target:    Option<String>,
	/// Height in CSS pixels for a raised subject.
	pub height:    Option<f32>,
	/// Local beats for an emphasis or camera move.
	pub duration:  Option<f64>,
	/// Underlay brightness while the subject is lifted.
	pub dim:       Option<f32>,
	/// Framing, emphasis, cut or privacy instruction.
	pub direction: Direction,
	/// App time divided by presentation time (zero holds a frame).
	pub speed:     Option<f64>,
	/// Omit elapsed application time during this command.
	pub sync:      bool,
}

/// A Recorder row's camera instruction.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Instruction {
	/// One-based line number in the source.
	pub step:      usize,
	/// Subject name or selector.
	pub target:    Option<String>,
	/// What to do when the step plays.
	pub direction: Direction,
}

/// A high-level edit operation.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
	/// Choose framing from the interaction.
	#[default]
	Auto,
	/// Frame the target's position at the mark.
	Frame,
	/// Track the target as its box changes.
	Follow,
	/// Raise the subject over its own window.
	Lift,
	/// Jump to a new framing without travel.
	Cut,
	/// Obscure the target throughout the take before caching.
	Redact,
}

/// Target geometry, either a selector or a fixed CSS region for non-DOM
/// surfaces.
#[derive(Clone, Default, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Track {
	/// CSS selector or `@focus`.
	pub selector: Option<String>,
	/// Fixed region as x, y, width, height.
	#[serde(rename = "box")]
	pub region:   Option<[f32; 4]>,
	/// Selector match policy.
	pub pick:     Option<Pick>,
	/// Isolate this subtree even before a lift is authored.
	pub isolate:  bool,
	/// Mask this region before caching a frame.
	pub redact:   bool,
}

/// Pick one match by zero-based index or `first`, `last`, `all`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Pick {
	/// Zero-based match index.
	Index(usize),
	/// Named match policy.
	Name(String),
}

/// One interval of the film, pointing at a trim of a named take.
#[derive(Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Shot {
	/// Main source name.
	pub take:              String,
	/// Start in the film.
	pub from:              f64,
	/// End in the film, exclusive.
	pub to:                f64,
	/// Take beat at `from`.
	pub start:             f64,
	pub(crate) rate:       f64,
	/// Piecewise-linear playback clock: pairs of film beat and source beat.
	pub(crate) media:      Vec<[f64; 2]>,
	pub(crate) transition: Transition,
	pub(crate) camera:     Vec<Key>,
	pub(crate) lifts:      Vec<Lift>,
	pub(crate) over:       Option<Over>,
	pub(crate) cues:       Vec<Cue>,
}
impl Default for Shot {
	fn default() -> Self {
		Self {
			take:       String::new(),
			from:       0.,
			to:         0.,
			start:      0.,
			rate:       1.,
			media:      vec![],
			transition: Transition::Cut,
			camera:     vec![],
			lifts:      vec![],
			over:       None,
			cues:       vec![],
		}
	}
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Transition {
	#[default]
	Cut,
	Whip,
	Dissolve,
	Match,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Over {
	pub take:  String,
	#[serde(default)]
	pub start: f64,
	pub mix:   Vec<ValueKey>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Key {
	pub beat:     f64,
	pub target:   Option<String>,
	pub follow:   bool,
	pub look:     Option<Point>,
	pub focus:    Option<Focus>,
	pub zoom:     Option<f32>,
	pub pitch:    Option<f32>,
	pub yaw:      Option<f32>,
	pub roll:     Option<f32>,
	pub aperture: Option<f32>,
	pub ambient:  Option<f32>,
	pub dim:      Option<f32>,
	pub ease:     Ease,
	pub padding:  Option<f32>,
	pub z:        Option<f32>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub(crate) enum Focus {
	Target(String),
	Point(Point),
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub(crate) enum Point {
	Plane([f32; 2]),
	Space([f32; 3]),
}
impl Point {
	pub fn xyz(self) -> [f32; 3] {
		match self {
			Self::Plane([x, y]) => [x, y, 0.],
			Self::Space(v) => v,
		}
	}
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Ease {
	Linear,
	In,
	Out,
	Whip,
	Land,
	Spring,
	#[default]
	Inout,
	Step,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(untagged)]
pub(crate) enum ValueKey {
	Plain(f64, f32),
	Eased(f64, f32, Ease),
}
impl ValueKey {
	pub fn parts(self, default: Ease) -> (f64, f32, Ease) {
		match self {
			Self::Plain(t, v) => (t, v, default),
			Self::Eased(t, v, e) => (t, v, e),
		}
	}
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(untagged)]
pub(crate) enum Position {
	Plain(f64, f32, f32),
	Eased(f64, f32, f32, Ease),
}

impl Position {
	pub fn beat(&self) -> f64 {
		match self {
			Self::Plain(t, ..) | Self::Eased(t, ..) => *t,
		}
	}
}

#[derive(Default, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Lift {
	pub track:   Option<String>,
	#[serde(rename = "box")]
	pub region:  Option<[f32; 4]>,
	pub height:  Vec<ValueKey>,
	pub radius:  Option<f32>,
	pub tint:    f32,
	pub fly:     Vec<Position>,
	pub to:      Option<Landing>,
	pub reel:    Option<Reel>,
	pub picture: Option<PathBuf>,
	pub shown:   Vec<ValueKey>,
	pub quiet:   bool,
}
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Landing {
	pub track:  Option<String>,
	#[serde(rename = "box")]
	pub region: Option<[f32; 4]>,
	pub at:     Vec<ValueKey>,
	pub radius: Option<f32>,
}
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Reel {
	pub takes: Vec<String>,
	pub turn:  Vec<ValueKey>,
	pub slide: Option<f32>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Card {
	pub from:    f64,
	pub to:      f64,
	pub title:   String,
	pub icon:    Option<PathBuf>,
	pub morph:   Option<Morph>,
	pub hinge:   String,
	pub claims:  Vec<Claim>,
	pub install: Option<Install>,
}
/// Transition from a keyed silhouette in the last shot into the title icon.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Morph {
	pub isolate:     f64,
	pub settle:      f64,
	pub channel:     Channel,
	pub threshold:   f32,
	pub icon_height: Option<f32>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Channel {
	BlueRed,
	GreenRed,
	Luma,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Claim {
	pub beat: f64,
	pub who:  String,
	pub what: String,
}
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Install {
	pub beat: f64,
	pub text: String,
}
