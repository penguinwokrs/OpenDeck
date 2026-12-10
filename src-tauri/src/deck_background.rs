//! Full-deck background playback and alpha-compositing engine.
//!
//! Renders a profile-level static image, GIF, or pre-extracted video frame sequence across all
//! visual slots on a device. When a device declares an explicit physical layout (`layoutVersion: 1`),
//! each slot crops the exact hardware region on the layout canvas; otherwise a virtual grid with
//! configurable bezel gap ratio is used as fallback.
//!
//! Action slot overlays are stored as RGBA images with true alpha transparency and composited on
//! top of each background tile via Porter-Duff `source-over` (`image::imageops::overlay`), avoiding
//! lossy luminance-keying hacks in device drivers.

use crate::device_sleep::is_device_sleeping;
use crate::shared::{Context, DEVICES, DeviceDescriptor, DeviceLayoutControl};

use std::collections::HashMap;
use std::io::Cursor;
use std::sync::{Arc, LazyLock, Mutex, RwLock};
use std::time::Duration;

use base64::Engine as _;
use image::{DynamicImage, ImageFormat, RgbaImage, imageops::FilterType};
use tokio::task::AbortHandle;
use tokio::time::Instant;

type SlotId = (String, u8);

#[derive(Clone, Debug, PartialEq)]
pub struct SlotRect {
	pub controller: String,
	pub position: u8,
	pub x: f32,
	pub y: f32,
	pub width: f32,
	pub height: f32,
	pub pixel_width: u32,
	pub pixel_height: u32,
}

struct DeviceSession {
	generation: u64,
	profile: String,
	foregrounds: Arc<RwLock<HashMap<SlotId, RgbaImage>>>,
	task: Option<AbortHandle>,
}

static SESSIONS: LazyLock<Mutex<HashMap<String, DeviceSession>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// Resolve normalized `(x, y, width, height)` rectangles in `[0.0, 1.0]` for all visual slots of a device.
pub fn resolve_slot_rects(device: &DeviceDescriptor, bezel_gap_ratio: f32, include_encoders: bool) -> Vec<SlotRect> {
	if let Some(layout) = &device.layout {
		let cw = f32::from(layout.canvas.width.max(1));
		let ch = f32::from(layout.canvas.height.max(1));
		let mut rects = Vec::new();
		for control in &layout.controls {
			let (controller, position, x, y, width, height, px_w, px_h) = match control {
				DeviceLayoutControl::Rect {
					controller,
					position,
					x,
					y,
					width,
					height,
					pixel_width,
					pixel_height,
					..
				} => (controller, *position, *x, *y, *width, *height, *pixel_width, *pixel_height),
				DeviceLayoutControl::Circle {
					controller,
					position,
					cx,
					cy,
					r,
					pixel_width,
					pixel_height,
					..
				} => (
					controller,
					*position,
					cx.saturating_sub(*r),
					cy.saturating_sub(*r),
					r.saturating_mul(2),
					r.saturating_mul(2),
					*pixel_width,
					*pixel_height,
				),
			};
			if width == 0 || height == 0 {
				continue;
			}
			let allowed = match controller.as_str() {
				"Keypad" | "Infobar" => true,
				"Encoder" => include_encoders,
				_ => false,
			};
			if !allowed {
				continue;
			}
			let (default_w, default_h) = match controller.as_str() {
				"Encoder" => (200u32, 100u32),
				"Infobar" => (248u32, 58u32),
				_ => (144u32, 144u32),
			};
			rects.push(SlotRect {
				controller: controller.clone(),
				position,
				x: (f32::from(x) / cw).clamp(0.0, 1.0),
				y: (f32::from(y) / ch).clamp(0.0, 1.0),
				width: (f32::from(width) / cw).clamp(0.0, 1.0),
				height: (f32::from(height) / ch).clamp(0.0, 1.0),
				pixel_width: px_w.map(u32::from).unwrap_or(default_w),
				pixel_height: px_h.map(u32::from).unwrap_or(default_h),
			});
		}
		if !rects.is_empty() {
			return rects;
		}
	}

	let gap = bezel_gap_ratio.clamp(0.0, 1.0);
	let cols = f32::from(device.columns.max(1));
	let rows = f32::from(device.rows);
	let has_encoders = include_encoders && device.encoders > 0;
	let encoder_height = if has_encoders { 0.85 } else { 0.0 };
	let total_width = cols + (cols - 1.0).max(0.0) * gap;
	let total_height = (rows + (rows - 1.0).max(0.0) * gap + if has_encoders { (if rows > 0.0 { gap } else { 0.0 }) + encoder_height } else { 0.0 }).max(1.0);

	let mut rects = Vec::new();
	for r in 0..device.rows {
		for c in 0..device.columns {
			rects.push(SlotRect {
				controller: "Keypad".to_owned(),
				position: r * device.columns + c,
				x: (f32::from(c) * (1.0 + gap)) / total_width,
				y: (f32::from(r) * (1.0 + gap)) / total_height,
				width: 1.0 / total_width,
				height: 1.0 / total_height,
				pixel_width: 144,
				pixel_height: 144,
			});
		}
	}

	if has_encoders {
		let strip_y = (rows * (1.0 + gap)) / total_height;
		let seg_width = 1.0 / f32::from(device.encoders);
		for i in 0..device.encoders {
			rects.push(SlotRect {
				controller: "Encoder".to_owned(),
				position: i,
				x: f32::from(i) * seg_width,
				y: strip_y,
				width: seg_width,
				height: encoder_height / total_height,
				pixel_width: 200,
				pixel_height: 100,
			});
		}
	}

	rects
}

/// Crop `rect` from `bg_frame`, resize to slot resolution, and alpha-composite `foreground` on top.
pub fn compose_slot_rgba(bg_frame: &RgbaImage, rect: &SlotRect, foreground: Option<&RgbaImage>) -> RgbaImage {
	let fw = bg_frame.width().max(1);
	let fh = bg_frame.height().max(1);
	let sx = ((rect.x * fw as f32).round() as u32).min(fw - 1);
	let sy = ((rect.y * fh as f32).round() as u32).min(fh - 1);
	let sw = ((rect.width * fw as f32).round() as u32).clamp(1, fw - sx);
	let sh = ((rect.height * fh as f32).round() as u32).clamp(1, fh - sy);

	let cropped = image::imageops::crop_imm(bg_frame, sx, sy, sw, sh).to_image();
	let mut tile = if cropped.width() == rect.pixel_width && cropped.height() == rect.pixel_height {
		cropped
	} else {
		image::imageops::resize(&cropped, rect.pixel_width, rect.pixel_height, FilterType::Triangle)
	};

	if let Some(fg) = foreground {
		if fg.width() == rect.pixel_width && fg.height() == rect.pixel_height {
			image::imageops::overlay(&mut tile, fg, 0, 0);
		} else {
			let resized_fg = image::imageops::resize(fg, rect.pixel_width, rect.pixel_height, FilterType::Triangle);
			image::imageops::overlay(&mut tile, &resized_fg, 0, 0);
		}
	}

	tile
}

fn encode_jpeg_data_url(rgba: &RgbaImage) -> Result<String, anyhow::Error> {
	let rgb = DynamicImage::ImageRgba8(rgba.clone()).to_rgb8();
	let mut buf = Vec::new();
	rgb.write_to(&mut Cursor::new(&mut buf), ImageFormat::Jpeg)?;
	Ok(format!("data:image/jpeg;base64,{}", base64::engine::general_purpose::STANDARD.encode(&buf)))
}

pub fn decode_data_url_rgba(data_url: &str) -> Result<RgbaImage, anyhow::Error> {
	let data = data_url.split_once(',').ok_or_else(|| anyhow::anyhow!("Invalid data URL"))?.1;
	let bytes = base64::engine::general_purpose::STANDARD.decode(data)?;
	Ok(image::load_from_memory(&bytes)?.to_rgba8())
}

/// Update or clear the transparent foreground RGBA overlay for a slot.
pub fn set_slot_foreground(context: &Context, image: Option<RgbaImage>) {
	let foregrounds = {
		let mut sessions = SESSIONS.lock().unwrap();
		let session = sessions.entry(context.device.clone()).or_insert_with(|| DeviceSession {
			generation: 0,
			profile: context.profile.clone(),
			foregrounds: Arc::new(RwLock::new(HashMap::new())),
			task: None,
		});
		if session.profile != context.profile {
			session.profile = context.profile.clone();
			session.foregrounds.write().unwrap().clear();
		}
		session.foregrounds.clone()
	};

	let key = (context.controller.clone(), context.position);
	let mut map = foregrounds.write().unwrap();
	match image {
		Some(rgba) => {
			map.insert(key, rgba);
		}
		None => {
			map.remove(&key);
		}
	}
}

/// Stop deck background playback on a device.
pub fn stop_device(device: &str) {
	let mut sessions = SESSIONS.lock().unwrap();
	if let Some(session) = sessions.get_mut(device) {
		if let Some(task) = session.task.take() {
			task.abort();
		}
		session.generation += 1;
	}
}

/// Start (or replace) full-deck background playback for a device/profile.
pub fn start(device_id: String, profile: String, frames: Vec<RgbaImage>, fps: u8, bezel_gap_ratio: f32, include_encoders: bool) -> Result<(), anyhow::Error> {
	if frames.is_empty() {
		stop_device(&device_id);
		return Ok(());
	}

	let Some(descriptor) = DEVICES.get(&device_id).map(|entry| entry.clone()) else {
		return Err(anyhow::anyhow!("device {device_id} not found"));
	};
	let rects = resolve_slot_rects(&descriptor, bezel_gap_ratio, include_encoders);
	if rects.is_empty() {
		return Ok(());
	}

	let clamped_fps = fps.clamp(1, 30);
	let frame_delay = Duration::from_millis((1000u64 / u64::from(clamped_fps)).max(33));
	let frames = Arc::new(frames);

	let (generation, foregrounds) = {
		let mut sessions = SESSIONS.lock().unwrap();
		let session = sessions.entry(device_id.clone()).or_insert_with(|| DeviceSession {
			generation: 0,
			profile: profile.clone(),
			foregrounds: Arc::new(RwLock::new(HashMap::new())),
			task: None,
		});
		if let Some(task) = session.task.take() {
			task.abort();
		}
		if session.profile != profile {
			session.profile = profile.clone();
			session.foregrounds.write().unwrap().clear();
		}
		session.generation += 1;
		(session.generation, session.foregrounds.clone())
	};

	let device_for_task = device_id.clone();
	let profile_for_task = profile.clone();
	let task = tokio::spawn(async move {
		let mut next = Instant::now();
		let mut index = 0usize;
		let is_static = frames.len() == 1;

		loop {
			if !DEVICES.contains_key(&device_for_task) {
				return;
			}

			if !is_device_sleeping(&device_for_task) {
				let bg_frame = &frames[index % frames.len()];
				let fg_snapshot = foregrounds.read().unwrap().clone();
				let mut rendered_slots = Vec::with_capacity(rects.len());
				for rect in &rects {
					let fg = fg_snapshot.get(&(rect.controller.clone(), rect.position));
					let composed = compose_slot_rgba(bg_frame, rect, fg);
					if let Ok(data_url) = encode_jpeg_data_url(&composed) {
						rendered_slots.push((
							Context {
								device: device_for_task.clone(),
								profile: profile_for_task.clone(),
								controller: rect.controller.clone(),
								position: rect.position,
							},
							Some(data_url),
						));
					}
				}

				if let Err(error) = crate::events::outbound::devices::write_image_batch(&device_for_task, rendered_slots).await {
					log::warn!("Failed to write deck background frame batch: {error}");
					return;
				}
			}

			if is_static {
				// Re-check periodically so foreground updates on a static wallpaper stay responsive.
				tokio::time::sleep(Duration::from_millis(120)).await;
				continue;
			}

			index = (index + 1) % frames.len();
			next += frame_delay;
			let now = Instant::now();
			if next < now {
				next = now;
			}
			tokio::time::sleep_until(next).await;
		}
	});

	let mut sessions = SESSIONS.lock().unwrap();
	if let Some(session) = sessions.get_mut(&device_id)
		&& session.generation == generation
	{
		session.task = Some(task.abort_handle());
	} else {
		task.abort();
	}

	Ok(())
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::shared::{DEVICE_LAYOUT_VERSION, DeviceInfo, DeviceLayout, DeviceLayoutCanvas};
	use image::Rgba;

	#[test]
	fn resolves_explicit_layout_slots_and_filters_encoders() {
		let descriptor = DeviceDescriptor {
			device: DeviceInfo {
				id: "n4-1".into(),
				plugin: "test".into(),
				name: "Mirabox N4 Pro E".into(),
				rows: 2,
				columns: 5,
				encoders: 4,
				touchpoints: 0,
				infobars: 0,
				r#type: 7,
			},
			layout_version: Some(DEVICE_LAYOUT_VERSION),
			layout: Some(DeviceLayout {
				canvas: DeviceLayoutCanvas {
					width: 800,
					height: 480,
					unit: Some("px".into()),
				},
				surfaces: vec![],
				controls: vec![
					DeviceLayoutControl::Rect {
						controller: "Keypad".into(),
						position: 0,
						x: 40,
						y: 32,
						width: 112,
						height: 112,
						pixel_width: Some(112),
						pixel_height: Some(112),
						surface: None,
					},
					DeviceLayoutControl::Rect {
						controller: "Encoder".into(),
						position: 0,
						x: 0,
						y: 344,
						width: 200,
						height: 130,
						pixel_width: Some(200),
						pixel_height: Some(100),
						surface: None,
					},
				],
			}),
			capabilities: None,
		};

		let with_encoders = resolve_slot_rects(&descriptor, 0.2, true);
		assert_eq!(with_encoders.len(), 2);
		assert_eq!((with_encoders[0].pixel_width, with_encoders[0].pixel_height), (112, 112));
		assert_eq!((with_encoders[1].pixel_width, with_encoders[1].pixel_height), (200, 100));

		let keys_only = resolve_slot_rects(&descriptor, 0.2, false);
		assert_eq!(keys_only.len(), 1);
		assert_eq!(keys_only[0].controller, "Keypad");
	}

	#[test]
	fn falls_back_to_virtual_grid_when_layout_absent() {
		let descriptor = DeviceDescriptor {
			device: DeviceInfo {
				id: "sd-1".into(),
				plugin: String::new(),
				name: "Stream Deck".into(),
				rows: 2,
				columns: 5,
				encoders: 4,
				touchpoints: 0,
				infobars: 0,
				r#type: 7,
			},
			layout_version: None,
			layout: None,
			capabilities: None,
		};
		let rects = resolve_slot_rects(&descriptor, 0.2, true);
		assert_eq!(rects.len(), 14);
	}

	#[test]
	fn alpha_composites_transparent_foreground_over_background() {
		let bg = RgbaImage::from_pixel(100, 100, Rgba([20, 40, 200, 255]));
		let mut fg = RgbaImage::from_pixel(10, 10, Rgba([0, 0, 0, 0]));
		fg.put_pixel(5, 5, Rgba([255, 0, 0, 255]));
		fg.put_pixel(2, 2, Rgba([255, 255, 255, 128]));

		let rect = SlotRect {
			controller: "Keypad".into(),
			position: 0,
			x: 0.0,
			y: 0.0,
			width: 1.0,
			height: 1.0,
			pixel_width: 10,
			pixel_height: 10,
		};

		let out = compose_slot_rgba(&bg, &rect, Some(&fg));
		// Transparent pixel keeps background color.
		assert_eq!(*out.get_pixel(0, 0), Rgba([20, 40, 200, 255]));
		// Opaque foreground pixel replaces background.
		assert_eq!(*out.get_pixel(5, 5), Rgba([255, 0, 0, 255]));
		// Semi-transparent pixel blends smoothly.
		let blended = out.get_pixel(2, 2);
		assert!(blended[0] > 100 && blended[0] < 200);
		assert!(blended[2] > 200);
	}
}
