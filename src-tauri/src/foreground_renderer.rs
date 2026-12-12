//! Native Rust foreground renderer for action slots.
//!
//! Renders icons (SVG via `resvg`/`tiny-skia` and raster via `image`), titles (via `fontdb` +
//! `ab_glyph`), rotation, pressed feedback, and unified key background policies (`transparent`,
//! `tinted`, `default`, plus optional black-background luminance keying) directly to RGBA buffers
//! without requiring the Tauri WebView to be visible.

use crate::shared::{ActionInstance, ActionState, Context, DEVICES, DeviceDescriptor, DeviceLayoutControl, Profile, ProfileBackground, config_dir};

use std::path::Path;
use std::sync::LazyLock;

use ab_glyph::{Font, FontRef, PxScale, ScaleFont};
use base64::Engine as _;
use image::{Rgba, RgbaImage, imageops::FilterType};
use serde::{Deserialize, Serialize};

/// Non-destructive key background policy applied across all keys on a device/profile.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyBackgroundPolicy {
	/// `"transparent"` (icon drawn directly over the deck background) or `"tinted"` (translucent dark backing).
	/// `"none"` is used internally when no deck background is active (keys are opaque).
	/// A non-black `state.background_colour` is always respected in every mode.
	pub mode: String,
	/// Backdrop opacity in `[0.0, 1.0]` used when `mode == "tinted"`.
	pub opacity: f32,
	/// Optional smooth black-keying threshold (`0` = disabled, `1..=64` = smoothly removes near-black opaque pixels).
	pub black_keying: u8,
}

impl Default for KeyBackgroundPolicy {
	fn default() -> Self {
		Self {
			mode: "transparent".to_owned(),
			opacity: 0.0,
			black_keying: 0,
		}
	}
}

impl KeyBackgroundPolicy {
	/// Normalise a user-selected mode. Unknown or legacy values (e.g. `"default"`) fall back to `"transparent"`.
	pub fn normalize_mode(mode: &str) -> String {
		if mode == "tinted" { "tinted" } else { "transparent" }.to_owned()
	}

	pub fn from_profile_background(bg: Option<&ProfileBackground>) -> Self {
		match bg {
			Some(bg) if bg.enabled => Self {
				mode: Self::normalize_mode(&bg.key_bg_mode),
				opacity: bg.key_bg_opacity.clamp(0.0, 1.0),
				black_keying: bg.black_keying.min(64),
			},
			_ => Self {
				mode: "none".to_owned(),
				opacity: 0.0,
				black_keying: 0,
			},
		}
	}

	pub fn is_transparent(&self) -> bool {
		self.mode != "none"
	}
}

static SYSTEM_FONTS: LazyLock<fontdb::Database> = LazyLock::new(|| {
	let mut db = fontdb::Database::new();
	db.load_system_fonts();
	db
});

/// Smoothly removes baked-in solid black backgrounds from legacy opaque action icons.
///
/// Pixels with `max(r, g, b) <= threshold` become fully transparent; pixels between `threshold`
/// and `threshold * 2` ramp smoothly to preserve anti-aliased icon edges; brighter pixels keep
/// their original alpha unchanged.
pub fn apply_black_keying(rgba: &mut RgbaImage, threshold: u8) {
	if threshold == 0 {
		return;
	}
	let low = f32::from(threshold);
	let high = (low * 2.0).min(255.0);
	let span = (high - low).max(1.0);

	for pixel in rgba.pixels_mut() {
		if pixel[3] == 0 {
			continue;
		}
		let peak = f32::from(pixel[0].max(pixel[1]).max(pixel[2]));
		if peak <= low {
			pixel[3] = 0;
		} else if peak < high {
			let factor = (peak - low) / span;
			pixel[3] = (f32::from(pixel[3]) * factor).round().clamp(0.0, 255.0) as u8;
		}
	}
}

/// Applies non-destructive key background policy (`black_keying` + optional `tinted` backing)
/// on top of a transparent foreground RGBA buffer.
pub fn apply_key_background_policy(fg: &RgbaImage, policy: &KeyBackgroundPolicy) -> RgbaImage {
	let mut icon = fg.clone();
	if policy.black_keying > 0 {
		apply_black_keying(&mut icon, policy.black_keying);
	}

	if policy.mode == "tinted" && policy.opacity > 0.001 {
		let alpha = (policy.opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
		let mut tinted = RgbaImage::from_pixel(icon.width(), icon.height(), Rgba([0, 0, 0, alpha]));
		image::imageops::overlay(&mut tinted, &icon, 0, 0);
		return tinted;
	}

	icon
}

/// Resolve the native render resolution `(width, height)` for a slot on `device`.
pub fn resolve_slot_render_size(device: &DeviceDescriptor, controller: &str, position: u8) -> (u32, u32) {
	if let Some(layout) = &device.layout {
		for control in &layout.controls {
			let (c, pos, w, h, px_w, px_h, surf_id) = match control {
				DeviceLayoutControl::Rect {
					controller,
					position,
					width,
					height,
					pixel_width,
					pixel_height,
					surface,
					..
				} => (controller.as_str(), *position, *width, *height, *pixel_width, *pixel_height, surface.as_deref()),
				DeviceLayoutControl::Circle {
					controller,
					position,
					r,
					pixel_width,
					pixel_height,
					surface,
					..
				} => (
					controller.as_str(),
					*position,
					r.saturating_mul(2),
					r.saturating_mul(2),
					*pixel_width,
					*pixel_height,
					surface.as_deref(),
				),
			};
			if c == controller && pos == position {
				let surface = surf_id.and_then(|id| layout.surfaces.iter().find(|s| s.id == id));
				let rw = px_w
					.map(u32::from)
					.or_else(|| surface.and_then(|s| s.pixel_width.map(|pw| (u32::from(w) * u32::from(pw) / u32::from(s.width.max(1))).max(1))))
					.unwrap_or_else(|| if controller == "Infobar" { 248 } else { u32::from(w.max(1)) });
				let rh = px_h
					.map(u32::from)
					.or_else(|| surface.and_then(|s| s.pixel_height.map(|ph| (u32::from(h) * u32::from(ph) / u32::from(s.height.max(1))).max(1))))
					.unwrap_or_else(|| if controller == "Infobar" { 58 } else { u32::from(h.max(1)) });
				return (rw.max(1), rh.max(1));
			}
		}
	}

	match controller {
		"Encoder" => (200, 100),
		"Infobar" => (248, 58),
		_ => {
			let size = if device.id.starts_with("sd-") && device.rows == 4 && device.columns == 8 { 192 } else { 144 };
			(size, size)
		}
	}
}

fn parse_hex_color(raw: &str) -> Option<Rgba<u8>> {
	let hex = raw.trim().trim_start_matches('#');
	match hex.len() {
		6 => {
			let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
			let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
			let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
			Some(Rgba([r, g, b, 255]))
		}
		8 => {
			let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
			let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
			let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
			let a = u8::from_str_radix(&hex[6..8], 16).ok()?;
			Some(Rgba([r, g, b, a]))
		}
		_ => None,
	}
}

fn render_svg_bytes(svg_bytes: &[u8], width: u32, height: u32) -> Option<RgbaImage> {
	let opt = resvg::usvg::Options::default();
	let tree = resvg::usvg::Tree::from_data(svg_bytes, &opt).ok()?;
	let size = tree.size();
	if size.width() <= 0.0 || size.height() <= 0.0 {
		return None;
	}

	let mut pixmap = tiny_skia::Pixmap::new(width.max(1), height.max(1))?;
	let sx = width as f32 / size.width();
	let sy = height as f32 / size.height();
	let transform = tiny_skia::Transform::from_scale(sx, sy);
	resvg::render(&tree, transform, &mut pixmap.as_mut());

	// Convert premultiplied RGBA from tiny-skia back to straight RGBA for `image::RgbaImage`.
	let mut out = RgbaImage::new(width.max(1), height.max(1));
	for (dst, src) in out.chunks_exact_mut(4).zip(pixmap.data().chunks_exact(4)) {
		let a = src[3];
		if a == 0 {
			dst.copy_from_slice(&[0, 0, 0, 0]);
		} else if a == 255 {
			dst.copy_from_slice(src);
		} else {
			let inv = 255.0 / f32::from(a);
			dst[0] = (f32::from(src[0]) * inv).round().min(255.0) as u8;
			dst[1] = (f32::from(src[1]) * inv).round().min(255.0) as u8;
			dst[2] = (f32::from(src[2]) * inv).round().min(255.0) as u8;
			dst[3] = a;
		}
	}
	Some(out)
}

fn decode_source_rgba(source: &str, width: u32, height: u32) -> Option<RgbaImage> {
	let trimmed = source.trim();
	if trimmed.is_empty() {
		return None;
	}

	if let Some(rest) = trimmed.strip_prefix("data:") {
		let (meta, payload) = rest.split_once(',')?;
		let is_svg = meta.contains("image/svg+xml");
		let raw_bytes = if meta.contains(";base64") {
			base64::engine::general_purpose::STANDARD.decode(payload.trim()).ok()?
		} else {
			urlencoding::decode(payload).ok()?.into_owned().into_bytes()
		};
		if is_svg {
			return render_svg_bytes(&raw_bytes, width, height);
		}
		return image::load_from_memory(&raw_bytes).ok().map(|img| img.to_rgba8());
	}

	let candidate_path = if Path::new(trimmed).is_file() {
		std::path::PathBuf::from(trimmed)
	} else {
		let joined = config_dir().join(trimmed.trim_start_matches('/'));
		if joined.is_file() { joined } else { return None }
	};

	let bytes = std::fs::read(&candidate_path).ok()?;
	if candidate_path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("svg")) {
		return render_svg_bytes(&bytes, width, height);
	}
	image::load_from_memory(&bytes).ok().map(|img| img.to_rgba8())
}

fn load_font_data(family: &str, bold: bool, italic: bool) -> Option<(Vec<u8>, u32)> {
	let weight = if bold { fontdb::Weight::BOLD } else { fontdb::Weight::NORMAL };
	let style = if italic { fontdb::Style::Italic } else { fontdb::Style::Normal };
	let families = [fontdb::Family::Name(family), fontdb::Family::SansSerif];
	let query = fontdb::Query {
		families: &families,
		weight,
		stretch: fontdb::Stretch::Normal,
		style,
	};
	let face_id = SYSTEM_FONTS.query(&query)?;
	let face = SYSTEM_FONTS.face(face_id)?;
	match &face.source {
		fontdb::Source::Binary(data) => Some((data.as_ref().as_ref().to_vec(), face.index)),
		fontdb::Source::File(path) => std::fs::read(path).ok().map(|bytes| (bytes, face.index)),
		fontdb::Source::SharedFile(path, _) => std::fs::read(path).ok().map(|bytes| (bytes, face.index)),
	}
}

fn blend_pixel(dst: &mut Rgba<u8>, color: Rgba<u8>, coverage: f32) {
	let src_a = (f32::from(color[3]) / 255.0) * coverage.clamp(0.0, 1.0);
	if src_a <= 0.001 {
		return;
	}
	let dst_a = f32::from(dst[3]) / 255.0;
	let out_a = src_a + dst_a * (1.0 - src_a);
	if out_a <= 0.001 {
		return;
	}
	for c in 0..3 {
		let s = f32::from(color[c]);
		let d = f32::from(dst[c]);
		dst[c] = ((s * src_a + d * dst_a * (1.0 - src_a)) / out_a).round().clamp(0.0, 255.0) as u8;
	}
	dst[3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
}

fn draw_title_text(canvas: &mut RgbaImage, state: &ActionState) {
	if !state.show {
		return;
	}
	let text = state.text_override.as_deref().filter(|s| !s.is_empty()).unwrap_or(&state.text);
	if text.trim().is_empty() {
		return;
	}

	let bold = state.style.contains("Bold");
	let italic = state.style.contains("Italic");
	let Some((font_bytes, face_index)) = load_font_data(&state.family, bold, italic) else {
		return;
	};
	let Ok(font) = FontRef::try_from_slice_and_index(&font_bytes, face_index) else {
		return;
	};

	let scale_factor = (canvas.height() as f32 / 144.0).max(0.25);
	let px_size = (f32::from(state.size.0.max(6)) * 2.0 * scale_factor).max(8.0);
	let px_scale = PxScale::from(px_size);
	let scaled = font.as_scaled(px_scale);
	let fill = parse_hex_color(&state.colour).unwrap_or(Rgba([255, 255, 255, 255]));
	let stroke = parse_hex_color(&state.stroke_colour).unwrap_or(Rgba([0, 0, 0, 255]));
	let stroke_r = ((f32::from(state.stroke_size.0) * scale_factor) * 0.5).round().clamp(0.0, 4.0) as i32;

	let lines: Vec<&str> = text.split('\n').collect();
	let line_height = px_size;
	let total_h = line_height * lines.len() as f32;
	let start_y = match state.alignment.as_str() {
		"top" => (stroke_r as f32).max(2.0),
		"bottom" => (canvas.height() as f32 - total_h - (stroke_r as f32).max(2.0)).max(0.0),
		_ => ((canvas.height() as f32 - total_h) * 0.5).max(0.0),
	};

	let cw = canvas.width() as i32;
	let ch = canvas.height() as i32;

	for (idx, line) in lines.iter().enumerate() {
		let mut line_width = 0.0f32;
		let mut prev_gid = None;
		let mut glyphs = Vec::new();
		for ch_char in line.chars() {
			let gid = font.glyph_id(ch_char);
			if let Some(prev) = prev_gid {
				line_width += scaled.kern(prev, gid);
			}
			let advance = scaled.h_advance(gid);
			glyphs.push((gid, line_width));
			line_width += advance;
			prev_gid = Some(gid);
		}

		let start_x = ((canvas.width() as f32 - line_width) * 0.5).max(0.0);
		let baseline_y = start_y + (idx as f32) * line_height + scaled.ascent();

		// Draw stroke halo first, then fill pass.
		for (pass_color, offsets) in [
			(
				stroke,
				if stroke_r > 0 {
					vec![(-stroke_r, 0), (stroke_r, 0), (0, -stroke_r), (0, stroke_r)]
				} else {
					vec![]
				},
			),
			(fill, vec![(0, 0)]),
		] {
			for (ox, oy) in offsets {
				for &(gid, gx) in &glyphs {
					let glyph = gid.with_scale_and_position(px_scale, ab_glyph::point(start_x + gx + ox as f32, baseline_y + oy as f32));
					if let Some(outlined) = font.outline_glyph(glyph) {
						let bounds = outlined.px_bounds();
						outlined.draw(|x, y, cov| {
							let px = bounds.min.x as i32 + x as i32;
							let py = bounds.min.y as i32 + y as i32;
							if px >= 0 && py >= 0 && px < cw && py < ch {
								blend_pixel(canvas.get_pixel_mut(px as u32, py as u32), pass_color, cov);
							}
						});
					}
				}
			}
		}
	}
}

/// Render an `ActionInstance` natively in Rust into a transparent RGBA foreground buffer
/// (without applying `KeyBackgroundPolicy` so callers like `deck_background` never double-apply keying).
pub fn render_instance_foreground(instance: &ActionInstance, width: u32, height: u32, rotation: u16, pressed: bool) -> RgbaImage {
	let w = width.max(1);
	let h = height.max(1);
	let mut canvas = RgbaImage::from_pixel(w, h, Rgba([0, 0, 0, 0]));

	let state_idx = (instance.current_state as usize).min(instance.states.len().saturating_sub(1));
	let Some(state) = instance.states.get(state_idx) else {
		return canvas;
	};

	// A non-black action background colour is an explicit user choice: respect it in every mode
	// (matches the WebView renderer). Black is treated as "no fill" so the deck background shows through.
	if !state.background_colour.starts_with("#000000")
		&& let Some(bg_rgba) = parse_hex_color(&state.background_colour)
	{
		for px in canvas.pixels_mut() {
			*px = bg_rgba;
		}
	}

	let fallback = instance
		.action
		.states
		.get(state_idx)
		.map(|s| s.image.as_str())
		.filter(|s| !s.is_empty())
		.unwrap_or(&instance.action.icon);
	let primary = state.image_override.as_deref().unwrap_or(&state.image);

	let decoded = decode_source_rgba(primary, w, h).or_else(|| decode_source_rgba(fallback, w, h));
	if let Some(icon) = decoded {
		let img_scale = (f32::from(state.image_scale.max(10)) / 100.0).clamp(0.1, 2.0);
		let dst_w = ((w as f32 * img_scale).round() as u32).max(1);
		let dst_h = ((h as f32 * img_scale).round() as u32).max(1);
		let resized = if icon.width() == dst_w && icon.height() == dst_h {
			icon
		} else {
			image::imageops::resize(&icon, dst_w, dst_h, FilterType::Triangle)
		};
		let ox = (w as i64 - dst_w as i64) / 2;
		let oy = (h as i64 - dst_h as i64) / 2;
		image::imageops::overlay(&mut canvas, &resized, ox, oy);
	}

	draw_title_text(&mut canvas, state);

	if pressed {
		let margin_x = ((w as f32) * 0.1).round() as u32;
		let margin_y = ((h as f32) * 0.1).round() as u32;
		let inner_w = w.saturating_sub(margin_x * 2).max(1);
		let inner_h = h.saturating_sub(margin_y * 2).max(1);
		let shrunk = image::imageops::resize(&canvas, inner_w, inner_h, FilterType::Triangle);
		let mut pressed_canvas = RgbaImage::from_pixel(w, h, Rgba([0, 0, 0, 0]));
		image::imageops::overlay(&mut pressed_canvas, &shrunk, i64::from(margin_x), i64::from(margin_y));
		canvas = pressed_canvas;
	}

	match rotation % 360 {
		90 => image::imageops::rotate90(&canvas),
		180 => image::imageops::rotate180(&canvas),
		270 => image::imageops::rotate270(&canvas),
		_ => canvas,
	}
}

/// Render all slots of `profile` natively in Rust and push them to the active deck background
/// compositor (or directly to hardware when no background session is running).
///
/// Enables full headless operation (tray-only, profile switching via hardware key/plugin) without
/// requiring the frontend WebView to render canvases first.
pub async fn render_profile_headless(device_id: &str, profile: &Profile, policy: &KeyBackgroundPolicy) {
	let Some(descriptor) = DEVICES.get(device_id).map(|entry| entry.clone()) else {
		return;
	};
	let rotation = crate::store::get_settings().value.rotation;
	let bg_active = crate::deck_background::is_running(device_id);
	let profile_id = profile.id.clone();

	let slots: Vec<(String, u8, Option<ActionInstance>)> = profile
		.keys
		.iter()
		.enumerate()
		.map(|(i, slot)| ("Keypad".to_owned(), i as u8, slot.clone()))
		.chain(profile.sliders.iter().enumerate().map(|(i, slot)| ("Encoder".to_owned(), i as u8, slot.clone())))
		.chain(profile.infobars.iter().enumerate().map(|(i, slot)| ("Infobar".to_owned(), i as u8, slot.clone())))
		.collect();

	let policy_clone = policy.clone();
	let rendered = tokio::task::spawn_blocking(move || {
		let mut out = Vec::with_capacity(slots.len());
		for (controller, position, slot) in slots {
			let (w, h) = resolve_slot_render_size(&descriptor, &controller, position);
			let rgba = slot.as_ref().map(|inst| {
				let raw = render_instance_foreground(inst, w, h, rotation, false);
				if bg_active { raw } else { apply_key_background_policy(&raw, &policy_clone) }
			});
			out.push((controller, position, rgba));
		}
		out
	})
	.await;

	let Ok(rendered) = rendered else {
		return;
	};

	if bg_active {
		for (controller, position, rgba) in rendered {
			let ctx = Context {
				device: device_id.to_owned(),
				profile: profile_id.clone(),
				controller,
				position,
			};
			crate::deck_background::set_slot_foreground(&ctx, rgba);
		}
	} else {
		let updates: Vec<crate::events::outbound::devices::RawSlotUpdate> = rendered
			.into_iter()
			.map(|(controller, position, rgba)| crate::events::outbound::devices::RawSlotUpdate {
				context: Context {
					device: device_id.to_owned(),
					profile: profile_id.clone(),
					controller,
					position,
				},
				rgba,
			})
			.collect();
		let _ = crate::events::outbound::devices::write_image_batch_raw(device_id, updates).await;
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn black_keying_removes_solid_black_and_preserves_bright_pixels() {
		let mut img = RgbaImage::from_pixel(4, 1, Rgba([0, 0, 0, 255]));
		img.put_pixel(0, 0, Rgba([0, 0, 0, 255]));
		img.put_pixel(1, 0, Rgba([16, 16, 16, 255]));
		img.put_pixel(2, 0, Rgba([24, 24, 24, 255]));
		img.put_pixel(3, 0, Rgba([220, 40, 40, 255]));

		apply_black_keying(&mut img, 16);

		assert_eq!(img.get_pixel(0, 0)[3], 0);
		assert_eq!(img.get_pixel(1, 0)[3], 0);
		assert!(img.get_pixel(2, 0)[3] > 100 && img.get_pixel(2, 0)[3] < 160);
		assert_eq!(img.get_pixel(3, 0)[3], 255);
	}

	#[test]
	fn tinted_policy_adds_translucent_backdrop_behind_icon() {
		let mut fg = RgbaImage::from_pixel(8, 8, Rgba([0, 0, 0, 0]));
		fg.put_pixel(4, 4, Rgba([255, 100, 50, 255]));

		let policy = KeyBackgroundPolicy {
			mode: "tinted".to_owned(),
			opacity: 0.5,
			black_keying: 0,
		};
		let out = apply_key_background_policy(&fg, &policy);
		assert_eq!(out.get_pixel(0, 0)[0], 0);
		assert!(out.get_pixel(0, 0)[3] >= 127 && out.get_pixel(0, 0)[3] <= 128);
		assert_eq!(*out.get_pixel(4, 4), Rgba([255, 100, 50, 255]));
	}

	#[test]
	fn normalizes_legacy_and_unknown_modes_to_transparent() {
		assert_eq!(KeyBackgroundPolicy::normalize_mode("tinted"), "tinted");
		assert_eq!(KeyBackgroundPolicy::normalize_mode("transparent"), "transparent");
		assert_eq!(KeyBackgroundPolicy::normalize_mode("default"), "transparent");
		assert_eq!(KeyBackgroundPolicy::normalize_mode(""), "transparent");
		assert!(!KeyBackgroundPolicy::from_profile_background(None).is_transparent());
	}

	#[test]
	fn renders_svg_data_url_with_transparency() {
		let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><rect x="3" y="3" width="4" height="4" fill="#ff0000"/></svg>"##;
		let data_url = format!("data:image/svg+xml;base64,{}", base64::engine::general_purpose::STANDARD.encode(svg.as_bytes()));
		let rendered = decode_source_rgba(&data_url, 20, 20).expect("svg should render");
		assert_eq!(rendered.width(), 20);
		assert_eq!(rendered.height(), 20);
		assert_eq!(rendered.get_pixel(0, 0)[3], 0);
		assert_eq!(*rendered.get_pixel(10, 10), Rgba([255, 0, 0, 255]));
	}
}
