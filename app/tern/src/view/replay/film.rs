//! Local `tern record` import. Only scenario verbs chosen here can reach the
//! harness; never splice a recording's debug strings into a command.

use std::{fmt, fs, path::Path};

use serde::Deserialize;
use serde_json::Value;
use stencil_harness::synth::parse_combo;
use stencil_window::grammar::quoted;

use crate::settings::Layout;

struct Quote<'a>(&'a str);

impl fmt::Display for Quote<'_> {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		quoted(f, self.0)
	}
}

pub(in crate::view) fn film_session(path: &Path) -> Result<Vec<String>, String> {
	let dir = path
		.canonicalize()
		.map_err(|e| format!("cannot open recording: {e}"))?;
	let path = dir
		.to_str()
		.filter(|s| s.trim_end() == *s && !s.contains(['\n', '\r']))
		.ok_or("recording directory cannot be represented in a scenario")?;
	let meta: Value = serde_json::from_slice(
		&fs::read(dir.join("meta.json")).map_err(|e| format!("meta.json: {e}"))?,
	)
	.map_err(|_| "invalid recording meta.json")?;
	let input =
		fs::read_to_string(dir.join("input.jsonl")).map_err(|e| format!("input.jsonl: {e}"))?;
	let (lines, skipped) = convert(path, &meta, &input)?;
	stencil_trace::errln!(
		"tern film: local replay includes recorded text and terminal output. Review exports before \
		 sharing. Only layout, font sizes, weight and appearance are restored from settings. \
		 Skipped {skipped} unsupported inputs (such as menus or gestures)."
	);
	Ok(lines)
}

fn size(w: &Value, h: &Value, scale: &Value) -> Option<String> {
	let (w, h) = (w.as_f64()?, h.as_f64()?);
	let scale = if scale.is_null() {
		1.0
	} else {
		scale.as_f64()?
	};
	(w >= 1.0
		&& h >= 1.0
		&& scale > 0.0
		&& scale <= 8.0
		&& w * scale <= 16384.0
		&& h * scale <= 16384.0)
		.then(|| format!("size {w} {h} {scale}"))
}

fn convert(path: &str, meta: &Value, input: &str) -> Result<(Vec<String>, usize), String> {
	let window = &meta["window"];
	let viewport = &window["viewport"];
	let mut lines = vec![
		size(&viewport[0], &viewport[1], &window["scale"]).ok_or("invalid recorded viewport")?,
		"ready".into(),
	];
	if let Some(theme @ ("dark" | "light")) = window["theme"].as_str() {
		lines.push(format!("appearance {theme}"));
	}
	// Never install a recording's full settings (shell, plugins, credentials…).
	let settings = &window["settings"];
	if let Some(layout) = settings["layout"]
		.as_str()
		.and_then(|s| s.to_ascii_lowercase().parse::<Layout>().ok())
	{
		lines.push(format!("layout {layout}"));
	}
	for (field, verb) in
		[("font_size", "font"), ("ui_font_size", "ui-font-size"), ("font_weight", "font-weight")]
	{
		if let Some(n) = settings[field].as_u64().and_then(|v| u16::try_from(v).ok()) {
			lines.push(format!("{verb} {n}"));
		}
	}
	lines.push(format!("session-replay {}", Quote(path)));
	// Applying appearance and layout can advance app time. The picture
	// starts when the recorded hosts are attached, not at window boot.
	lines.push("record start session".into());
	let mut events = Vec::new();
	for (i, line) in input.lines().enumerate() {
		if line.trim().is_empty() {
			continue;
		}
		let invalid = || format!("invalid input.jsonl at line {}", i + 1);
		let e: Value = serde_json::from_str(line).map_err(|_| invalid())?;
		events.push((e["t"].as_u64().ok_or_else(invalid)?, e));
	}
	if !events.is_sorted_by_key(|(t, _)| *t) {
		events.sort_by_key(|(t, _)| *t);
	}
	let mut clock = 0;
	let mut skipped = 0;
	let mut held = [false; 2];
	let mut end = meta["ms"].as_u64().unwrap_or_default().saturating_mul(1000);
	for (t, e) in events {
		end = end.max(t);
		let Some(command) = command(&e, &mut held) else {
			skipped += 1;
			continue;
		};
		if command.is_empty() {
			continue;
		}
		if t > clock {
			lines.push(wait(t - clock));
			clock = t;
		}
		if e["kind"] == "scroll"
			&& let Some(pos) = point(&e)
		{
			lines.push(format!("move {pos}"));
		}
		lines.push(command);
	}
	// `ms` includes replies arriving after the final input. Hold the last frame.
	lines.push(wait((end - clock).saturating_add(1_000_000)));
	lines.push("record stop".into());
	Ok((lines, skipped))
}

fn wait(us: u64) -> String {
	format!("wait {}.{:03}", us / 1000, us % 1000)
}

fn point(e: &Value) -> Option<String> {
	let [x, y] = <[f32; 2]>::deserialize(&e["pos"]).ok()?;
	(x.is_finite() && y.is_finite()).then(|| format!("{x} {y}"))
}

/// Empty means a supported event handled by its partner (text or release).
fn command(e: &Value, held: &mut [bool; 2]) -> Option<String> {
	let kind = e["kind"].as_str()?;
	let mods = &e["mods"];
	Some(match kind {
		"pointer-move" => format!("move {}", point(e)?),
		"smart-magnify" => format!("smart-magnify {}", point(e)?),
		"pointer-down" | "pointer-up" => {
			let down = kind == "pointer-down";
			let button = e["button"].as_str()?;
			if button == "Primary" {
				format!("{} {}", if down { "down" } else { "up" }, point(e)?)
			} else {
				let (slot, name) = match button {
					"Secondary" => (0, "right"),
					"Middle" => (1, "middle"),
					_ => return None,
				};
				if std::mem::replace(&mut held[slot], down) && !down {
					format!("click {} {name}", point(e)?)
				} else {
					String::new()
				}
			}
		},
		"scroll" => {
			let mut line = format!("wheel {} {}", e["dx"].as_f64()?, e["dy"].as_f64()?);
			for (key, word) in
				[("secondary", " ctrl"), ("primary", " meta"), ("alt", " alt"), ("shift", " shift")]
			{
				if mods[key] == true {
					line.push_str(word);
				}
			}
			for field in ["phase", "momentum"] {
				let phase = match e[field].as_str() {
					None | Some("None") => continue,
					Some("Began") => " began",
					Some("Changed") => " changed",
					Some("Ended") => " ended",
					Some("Canceled") => " canceled",
					_ => return None,
				};
				line.push(' ');
				line.push_str(field);
				line.push_str(phase);
			}
			if e["precise"] != true {
				line.push_str(" lines");
			}
			line
		},
		"key" => return key(e, mods),
		"text" | "preedit" => format!(
			"{} {}",
			if kind == "text" { "commit" } else { "preedit" },
			Quote(e["text"].as_str()?)
		),
		"window-focus" => format!("window-focus {}", if e["on"].as_bool()? { "on" } else { "off" }),
		"appearance" => format!(
			"appearance {}",
			if e["dark"].as_bool()? {
				"dark"
			} else {
				"light"
			}
		),
		"resized" => size(&e["w"], &e["h"], &e["scale"])?,
		_ => return None,
	})
}

fn key(e: &Value, mods: &Value) -> Option<String> {
	let verb = if e["down"].as_bool()? {
		"keydown"
	} else {
		"keyup"
	};
	let modifier = match e["code"].as_str() {
		Some("ShiftLeft" | "ShiftRight") => "Shift",
		Some("ControlLeft" | "ControlRight") => "Control",
		Some("MetaLeft" | "MetaRight") => "Meta",
		Some("AltLeft") => "Alt",
		Some("AltRight") => "AltRight",
		_ => "",
	};
	if !modifier.is_empty() {
		return Some(format!("{verb} {modifier}"));
	}
	let key = e["key"].as_str()?;
	let mut combo = String::new();
	if mods["primary"] == true {
		combo.push_str("Meta+");
	}
	if mods["secondary"] == true {
		combo.push_str("Control+");
	}
	if mods["alt"] == true {
		combo.push_str(if mods["alt_right"] == true {
			"AltRight+"
		} else {
			"Alt+"
		});
	}
	if let Some(body) = key
		.strip_prefix("Char('")
		.and_then(|s| s.strip_suffix("')"))
	{
		if combo.is_empty() {
			return Some(String::new());
		}
		let ch = match body {
			"\\'" => '\'',
			"\\\\" => '\\',
			"\\\"" => '"',
			s if s.chars().count() == 1 => s.chars().next()?,
			_ => return None,
		};
		if ch.is_control() || ch.is_whitespace() {
			return None;
		}
		combo.push(ch);
	} else {
		if mods["shift"] == true {
			combo.push_str("Shift+");
		}
		if let Some(n) = key.strip_prefix("F(").and_then(|s| s.strip_suffix(')')) {
			combo.push('F');
			combo.push_str(&n.parse::<u8>().ok()?.to_string());
		} else {
			if !key.bytes().all(|b| b.is_ascii_alphabetic()) {
				return None;
			}
			combo.push_str(key);
		}
	}
	parse_combo(&combo)?;
	Some(format!("{verb} {}", Quote(&combo)))
}

#[cfg(test)]
mod tests {
	use serde_json::json;
	use stencil_window::grammar::tokenize;

	use super::*;

	#[test]
	fn text_and_paths_are_single_arguments_and_shortcuts_do_not_double_type() {
		let path = "/local/a \"#\\b";
		let text = "x\"\nquit\n# \\テスト\t";
		let events = [
			json!({"kind":"text","t":1510,"text":text}),
			json!({"kind":"key","t":500,"key":"Char('x')","down":true}),
			json!({"kind":"window-focus","t":10,"on":false}),
			json!({"kind":"key","t":1510,"key":"Char('a')","mods":{"primary":true},"down":true}),
		];
		let meta = json!({"window":{"viewport":[900,600],"scale":2},"ms":900});
		let input = events
			.iter()
			.map(Value::to_string)
			.collect::<Vec<_>>()
			.join("\n");
		let (lines, skipped) = convert(path, &meta, &input).unwrap();
		assert_eq!(skipped, 0);
		assert_eq!(tokenize(&lines[2]).unwrap()[1].text, path);
		let (_, events) = lines.split_at(
			lines
				.iter()
				.position(|line| line.starts_with("record start"))
				.unwrap()
				+ 1,
		);
		assert_eq!(&events[..3], ["wait 0.010", "window-focus off", "wait 1.500"]);
		assert!(!events[3].contains('\n'));
		assert_eq!(tokenize(&events[3]).unwrap()[1].text, text);
		assert_eq!(tokenize(&events[4]).unwrap()[1].text, "Meta+a");
		assert_eq!(events[5], "wait 1898.490");
	}

	#[test]
	fn untrusted_debug_names_are_not_commands() {
		for event in [
			json!({"kind":"key","key":"Enter\nquit","down":true}),
			json!({"kind":"key","key":"Char('x\nquit')","mods":{"alt":true},"down":true}),
			json!({"kind":"scroll","dx":1,"dy":0,"phase":"Began\nquit"}),
		] {
			assert!(command(&event, &mut [false; 2]).is_none());
		}
	}
}
