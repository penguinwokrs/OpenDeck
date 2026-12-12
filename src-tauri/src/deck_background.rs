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
use crate::foreground_renderer::{KeyBackgroundPolicy, apply_key_background_policy};
use crate::shared::{Context, DEVICES, DeviceDescriptor, DeviceLayoutControl, DeviceLayoutSurfaceKind};

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, RwLock};
use std::time::Duration;

use base64::Engine as _;
use image::{RgbaImage, imageops::FilterType};
use tokio::sync::Notify;
use tokio::task::AbortHandle;
use tokio::time::Instant;

/// Stream Deck SDK device types known to have no visual display (Pedal, G-Keys).
const DISPLAYLESS_DEVICE_TYPES: &[u8] = &[5, 6];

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
	profile: Arc<RwLock<String>>,
	policy: Arc<RwLock<KeyBackgroundPolicy>>,
	policy_version: Arc<AtomicU64>,
	foregrounds: Arc<RwLock<HashMap<SlotId, RgbaImage>>>,
	fg_version: Arc<AtomicU64>,
	redraw_notify: Arc<Notify>,
	wake_notify: Arc<Notify>,
	dirty_reset: Arc<AtomicBool>,
	task: Option<AbortHandle>,
}

impl DeviceSession {
	fn new(profile: String) -> Self {
		Self {
			generation: 0,
			profile: Arc::new(RwLock::new(profile)),
			policy: Arc::new(RwLock::new(KeyBackgroundPolicy::default())),
			policy_version: Arc::new(AtomicU64::new(0)),
			foregrounds: Arc::new(RwLock::new(HashMap::new())),
			fg_version: Arc::new(AtomicU64::new(0)),
			redraw_notify: Arc::new(Notify::new()),
			wake_notify: Arc::new(Notify::new()),
			dirty_reset: Arc::new(AtomicBool::new(true)),
			task: None,
		}
	}
}

static SESSIONS: LazyLock<Mutex<HashMap<String, DeviceSession>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// Returns `true` when `device` has at least one visual display slot capable of showing a background.
pub fn device_supports_background(device: &DeviceDescriptor) -> bool {
	if device.capabilities.as_ref().and_then(|caps| caps.has_display) == Some(false) {
		return false;
	}
	if DISPLAYLESS_DEVICE_TYPES.contains(&device.r#type) {
		return false;
	}
	if let Some(layout) = &device.layout {
		return layout.controls.iter().any(|control| match control {
			DeviceLayoutControl::Rect { controller, width, height, .. } => *width > 0 && *height > 0 && matches!(controller.as_str(), "Keypad" | "Infobar" | "Encoder"),
			DeviceLayoutControl::Circle { controller, r, .. } => *r > 0 && matches!(controller.as_str(), "Keypad" | "Infobar" | "Encoder"),
		});
	}
	(device.rows > 0 && device.columns > 0) || device.encoders > 0 || device.infobars > 0
}

/// Resolve normalized `(x, y, width, height)` rectangles in `[0.0, 1.0]` for all visual slots of a device.
pub fn resolve_slot_rects(device: &DeviceDescriptor, bezel_gap_ratio: f32, include_encoders: bool) -> Vec<SlotRect> {
	if !device_supports_background(device) {
		return Vec::new();
	}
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
	let has_infobars = device.infobars > 0;
	let encoder_height = if has_encoders { 0.85 } else { 0.0 };
	let infobar_height = if has_infobars { 0.45 } else { 0.0 };
	let total_width = cols + (cols - 1.0).max(0.0) * gap;
	let mut total_height = rows + (rows - 1.0).max(0.0) * gap;
	if has_encoders {
		if total_height > 0.0 {
			total_height += gap;
		}
		total_height += encoder_height;
	}
	if has_infobars {
		if total_height > 0.0 {
			total_height += gap;
		}
		total_height += infobar_height;
	}
	let total_height = total_height.max(1.0);
	let key_pixels = if device.id.starts_with("sd-") && device.rows == 4 && device.columns == 8 { 192 } else { 144 };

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
				pixel_width: key_pixels,
				pixel_height: key_pixels,
			});
		}
	}

	let mut cursor_y = rows + (rows - 1.0).max(0.0) * gap;
	if has_encoders {
		if cursor_y > 0.0 {
			cursor_y += gap;
		}
		let strip_y = cursor_y / total_height;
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
		cursor_y += encoder_height;
	}

	if has_infobars {
		if cursor_y > 0.0 {
			cursor_y += gap;
		}
		let bar_y = cursor_y / total_height;
		let seg_width = 1.0 / f32::from(device.infobars);
		for i in 0..device.infobars {
			rects.push(SlotRect {
				controller: "Infobar".to_owned(),
				position: i,
				x: f32::from(i) * seg_width,
				y: bar_y,
				width: seg_width,
				height: infobar_height / total_height,
				pixel_width: 248,
				pixel_height: 58,
			});
		}
	}

	rects
}

/// Resize a full-canvas background frame to `(canvas_w, canvas_h)` and optionally black out
/// masked regions (e.g. touchstrip when `include_encoders == false`).
fn prepare_hardware_bg_frame(bg_frame: &RgbaImage, canvas_w: u32, canvas_h: u32, mask_rects: &[(u32, u32, u32, u32)]) -> RgbaImage {
	let mut canvas = if bg_frame.width() == canvas_w && bg_frame.height() == canvas_h {
		bg_frame.clone()
	} else {
		image::imageops::resize(bg_frame, canvas_w, canvas_h, FilterType::Triangle)
	};
	for &(mx, my, mw, mh) in mask_rects {
		let x_end = (mx + mw).min(canvas_w);
		let y_end = (my + mh).min(canvas_h);
		for y in my.min(canvas_h)..y_end {
			for x in mx.min(canvas_w)..x_end {
				canvas.put_pixel(x, y, image::Rgba([0, 0, 0, 255]));
			}
		}
	}
	canvas
}

/// Crop `rect` from `bg_frame` and resize once to slot pixel resolution.
pub fn slice_slot_rgba(bg_frame: &RgbaImage, rect: &SlotRect) -> RgbaImage {
	let fw = bg_frame.width().max(1);
	let fh = bg_frame.height().max(1);
	let sx = ((rect.x * fw as f32).round() as u32).min(fw - 1);
	let sy = ((rect.y * fh as f32).round() as u32).min(fh - 1);
	let sw = ((rect.width * fw as f32).round() as u32).clamp(1, fw - sx);
	let sh = ((rect.height * fh as f32).round() as u32).clamp(1, fh - sy);

	let cropped = image::imageops::crop_imm(bg_frame, sx, sy, sw, sh).to_image();
	if cropped.width() == rect.pixel_width && cropped.height() == rect.pixel_height {
		cropped
	} else {
		image::imageops::resize(&cropped, rect.pixel_width, rect.pixel_height, FilterType::Triangle)
	}
}

/// Composite a pre-styled, pre-sized foreground over a pre-sliced background tile.
pub fn composite_presliced_tile(base_tile: &RgbaImage, styled_fg: Option<&RgbaImage>) -> RgbaImage {
	let mut tile = base_tile.clone();
	if let Some(fg) = styled_fg {
		image::imageops::overlay(&mut tile, fg, 0, 0);
	}
	tile
}

/// Crop `rect` from `bg_frame`, resize to slot resolution, and alpha-composite `foreground` on top.
#[cfg(test)]
pub fn compose_slot_rgba(bg_frame: &RgbaImage, rect: &SlotRect, foreground: Option<&RgbaImage>) -> RgbaImage {
	let mut tile = slice_slot_rgba(bg_frame, rect);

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

/// Fast 64-bit FNV-1a hash over RGBA pixel bytes for dirty-slot diff skipping.
pub fn hash_rgba(img: &RgbaImage) -> u64 {
	let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
	for &b in img.as_raw() {
		hash ^= u64::from(b);
		hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
	}
	hash ^= (u64::from(img.width()) << 32) | u64::from(img.height());
	hash
}

pub fn decode_data_url_rgba(data_url: &str) -> Result<RgbaImage, anyhow::Error> {
	let data = data_url.split_once(',').ok_or_else(|| anyhow::anyhow!("Invalid data URL"))?.1;
	let bytes = base64::engine::general_purpose::STANDARD.decode(data)?;
	Ok(image::load_from_memory(&bytes)?.to_rgba8())
}

/// Returns `true` if a live deck background playback session is currently running on `device`.
pub fn is_running(device: &str) -> bool {
	let sessions = SESSIONS.lock().unwrap_or_else(|e| e.into_inner());
	sessions.get(device).and_then(|s| s.task.as_ref()).is_some_and(|task| !task.is_finished())
}

/// Returns `true` when `device` has an active background session with a transparent/tinted key policy.
pub fn is_background_transparent(device: &str) -> bool {
	let sessions = SESSIONS.lock().unwrap_or_else(|e| e.into_inner());
	let Some(session) = sessions.get(device) else {
		return false;
	};
	let running = session.task.as_ref().is_some_and(|task| !task.is_finished());
	running && session.policy.read().unwrap_or_else(|e| e.into_inner()).is_transparent()
}

/// Wake an active background session immediately when a device returns from sleep.
pub fn notify_wake(device: &str) {
	let notify = {
		let sessions = SESSIONS.lock().unwrap_or_else(|e| e.into_inner());
		sessions.get(device).map(|s| {
			s.dirty_reset.store(true, Ordering::Relaxed);
			(s.wake_notify.clone(), s.redraw_notify.clone())
		})
	};
	if let Some((wake, redraw)) = notify {
		wake.notify_one();
		redraw.notify_one();
	}
}

/// Update the live non-destructive key background policy (`transparent` / `tinted` / `default` + `black_keying`)
/// without restarting background playback or re-extracting video frames.
pub fn set_policy(device: &str, policy: KeyBackgroundPolicy) {
	let prev_transparent = is_background_transparent(device);
	let redraw_notify = {
		let mut sessions = SESSIONS.lock().unwrap_or_else(|e| e.into_inner());
		let session = sessions.entry(device.to_owned()).or_insert_with(|| DeviceSession::new(String::new()));
		*session.policy.write().unwrap_or_else(|e| e.into_inner()) = policy;
		session.policy_version.fetch_add(1, Ordering::Relaxed);
		session.dirty_reset.store(true, Ordering::Relaxed);
		session.redraw_notify.clone()
	};
	redraw_notify.notify_one();

	let next_transparent = is_background_transparent(device);
	if prev_transparent != next_transparent {
		let device_id = device.to_owned();
		tokio::spawn(async move {
			let _ = crate::events::outbound::devices::device_background_did_change(&device_id, next_transparent).await;
		});
	}
}

/// Update or clear the transparent foreground RGBA overlay for a slot.
pub fn set_slot_foreground(context: &Context, image: Option<RgbaImage>) {
	let (foregrounds, fg_version, redraw_notify) = {
		let mut sessions = SESSIONS.lock().unwrap_or_else(|e| e.into_inner());
		let session = sessions.entry(context.device.clone()).or_insert_with(|| DeviceSession::new(context.profile.clone()));
		let mut active_profile = session.profile.write().unwrap_or_else(|e| e.into_inner());
		if *active_profile != context.profile {
			*active_profile = context.profile.clone();
			session.foregrounds.write().unwrap_or_else(|e| e.into_inner()).clear();
			session.dirty_reset.store(true, Ordering::Relaxed);
		}
		drop(active_profile);
		(session.foregrounds.clone(), session.fg_version.clone(), session.redraw_notify.clone())
	};

	let key = (context.controller.clone(), context.position);
	let mut map = foregrounds.write().unwrap_or_else(|e| e.into_inner());
	match image {
		Some(rgba) => {
			map.insert(key, rgba);
		}
		None => {
			map.remove(&key);
		}
	}
	drop(map);
	fg_version.fetch_add(1, Ordering::Relaxed);
	redraw_notify.notify_one();
}

/// Switch the active profile on an already-running deck background session without restarting playback.
/// Returns `true` if a live playback session was updated seamlessly, or `false` if no session is active.
pub fn switch_profile(device: &str, new_profile: String) -> bool {
	let mut sessions = SESSIONS.lock().unwrap_or_else(|e| e.into_inner());
	let Some(session) = sessions.get_mut(device) else {
		return false;
	};
	let is_running = session.task.as_ref().is_some_and(|task| !task.is_finished());
	if !is_running {
		return false;
	}
	let mut active_profile = session.profile.write().unwrap_or_else(|e| e.into_inner());
	if *active_profile != new_profile {
		*active_profile = new_profile;
		session.foregrounds.write().unwrap_or_else(|e| e.into_inner()).clear();
		session.fg_version.fetch_add(1, Ordering::Relaxed);
		session.dirty_reset.store(true, Ordering::Relaxed);
	}
	drop(active_profile);
	session.redraw_notify.notify_one();
	true
}

/// Stop deck background playback on a device while keeping foreground cache for the profile.
pub fn stop_device(device: &str) {
	let was_transparent = is_background_transparent(device);
	let had_task = {
		let mut sessions = SESSIONS.lock().unwrap_or_else(|e| e.into_inner());
		if let Some(session) = sessions.get_mut(device) {
			let running = session.task.take().map(|task| {
				let alive = !task.is_finished();
				task.abort();
				alive
			});
			session.dirty_reset.store(true, Ordering::Relaxed);
			session.generation += 1;
			running.unwrap_or(false)
		} else {
			false
		}
	};
	if had_task
		&& let Some(caps) = DEVICES.get(device).and_then(|d| d.capabilities.clone())
		&& caps.binary_batch
		&& caps.hardware_background_layer
	{
		let device_id = device.to_owned();
		tokio::spawn(async move {
			let _ = crate::events::outbound::devices::write_hardware_background_clear(&device_id).await;
		});
	}
	if was_transparent {
		let device_id = device.to_owned();
		tokio::spawn(async move {
			let _ = crate::events::outbound::devices::device_background_did_change(&device_id, false).await;
		});
	}
}

/// Stop playback and release all cached session state when a device disconnects.
pub fn remove_device(device: &str) {
	let mut sessions = SESSIONS.lock().unwrap_or_else(|e| e.into_inner());
	if let Some(mut session) = sessions.remove(device)
		&& let Some(task) = session.task.take()
	{
		task.abort();
	}
}

struct PlaybackHandles {
	device: String,
	rects: Arc<Vec<SlotRect>>,
	profile: Arc<RwLock<String>>,
	policy: Arc<RwLock<KeyBackgroundPolicy>>,
	policy_version: Arc<AtomicU64>,
	foregrounds: Arc<RwLock<HashMap<SlotId, RgbaImage>>>,
	fg_version: Arc<AtomicU64>,
	redraw_notify: Arc<Notify>,
	wake_notify: Arc<Notify>,
	dirty_reset: Arc<AtomicBool>,
	frame_delay: Duration,
}

async fn wait_for_next_tick(is_static: bool, next: &mut Instant, frame_delay: Duration, redraw_notify: &Notify, wake_notify: &Notify) {
	if is_static {
		tokio::select! {
			_ = redraw_notify.notified() => {}
			_ = wake_notify.notified() => {}
			_ = tokio::time::sleep(Duration::from_secs(1)) => {}
		}
		return;
	}
	*next += frame_delay;
	let now = Instant::now();
	if *next < now {
		*next = now;
	}
	tokio::select! {
		_ = tokio::time::sleep_until(*next) => {}
		_ = redraw_notify.notified() => {}
		_ = wake_notify.notified() => {}
	}
}

async fn run_hw_background_loop(handles: PlaybackHandles, data_urls: Vec<String>, hw_canvas: (u32, u32), hw_mask_rects: Vec<(u32, u32, u32, u32)>, hw_bg_rotation: u16, clamped_fps: u8) {
	let (canvas_w, canvas_h) = hw_canvas;
	let Ok(preencoded_bg_jpegs) = tokio::task::spawn_blocking(move || {
		data_urls
			.into_iter()
			.take(450)
			.filter_map(|url| {
				let bg_frame = decode_data_url_rgba(&url).ok()?;
				let prepared = prepare_hardware_bg_frame(&bg_frame, canvas_w, canvas_h, &hw_mask_rects);
				crate::events::outbound::devices::encode_rgba_to_jpeg(&prepared, hw_bg_rotation).ok()
			})
			.collect::<Vec<_>>()
	})
	.await
	else {
		return;
	};
	if preencoded_bg_jpegs.is_empty() {
		return;
	}
	log::info!(
		"Using hardware 2-layer background mode on {} ({canvas_w}x{canvas_h}, {} pre-encoded frames @ {clamped_fps} fps)",
		handles.device,
		preencoded_bg_jpegs.len()
	);

	let mut next = Instant::now();
	let mut index = 0usize;
	let is_static = preencoded_bg_jpegs.len() == 1;
	let mut last_sent_fg_hashes: Vec<Option<Option<u64>>> = vec![None; handles.rects.len()];
	let mut last_bg_index: Option<usize> = None;
	let mut cached_fg_ver = u64::MAX;
	let mut cached_policy_ver = u64::MAX;

	loop {
		if !DEVICES.contains_key(&handles.device) {
			return;
		}
		if is_device_sleeping(&handles.device) {
			last_sent_fg_hashes.fill(None);
			last_bg_index = None;
			tokio::select! {
				_ = handles.wake_notify.notified() => {}
				_ = tokio::time::sleep(Duration::from_millis(500)) => {}
			}
			next = Instant::now();
			continue;
		}

		let reset_triggered = handles.dirty_reset.swap(false, Ordering::Relaxed);
		if reset_triggered {
			last_sent_fg_hashes.fill(None);
			last_bg_index = None;
		}

		let cur_fg_ver = handles.fg_version.load(Ordering::Relaxed);
		let cur_policy_ver = handles.policy_version.load(Ordering::Relaxed);
		if cur_fg_ver != cached_fg_ver || cur_policy_ver != cached_policy_ver || reset_triggered {
			let active_profile = handles.profile.read().unwrap_or_else(|e| e.into_inner()).clone();
			let active_policy = handles.policy.read().unwrap_or_else(|e| e.into_inner()).clone();
			let fg_snapshot = handles.foregrounds.read().unwrap_or_else(|e| e.into_inner()).clone();
			let rects_for_fg = handles.rects.clone();
			let prev_fg_hashes = last_sent_fg_hashes.clone();
			let device_clone = handles.device.clone();

			if let Ok((fg_updates, next_fg_hashes)) = tokio::task::spawn_blocking(move || {
				let mut updates = Vec::new();
				let mut updated_hashes = prev_fg_hashes;
				for (slot_idx, rect) in rects_for_fg.iter().enumerate() {
					let slot_key = (rect.controller.clone(), rect.position);
					let styled_opt = fg_snapshot.get(&slot_key).map(|fg| {
						let styled = apply_key_background_policy(fg, &active_policy);
						if styled.width() == rect.pixel_width && styled.height() == rect.pixel_height {
							styled
						} else {
							image::imageops::resize(&styled, rect.pixel_width, rect.pixel_height, FilterType::Triangle)
						}
					});
					let next_hash = styled_opt.as_ref().map(hash_rgba);
					if updated_hashes[slot_idx] == Some(next_hash) {
						continue;
					}
					updated_hashes[slot_idx] = Some(next_hash);
					updates.push(crate::events::outbound::devices::RawSlotUpdate {
						context: Context {
							device: device_clone.clone(),
							profile: active_profile.clone(),
							controller: rect.controller.clone(),
							position: rect.position,
						},
						rgba: styled_opt,
					});
				}
				(updates, updated_hashes)
			})
			.await
			{
				last_sent_fg_hashes = next_fg_hashes;
				cached_fg_ver = cur_fg_ver;
				cached_policy_ver = cur_policy_ver;
				if !fg_updates.is_empty()
					&& let Err(error) = crate::events::outbound::devices::write_foreground_png_batch(&handles.device, fg_updates).await
				{
					log::warn!("Failed to write hardware foreground PNG batch: {error}");
					return;
				}
			}
		}

		let frame_idx = index % preencoded_bg_jpegs.len();
		if last_bg_index != Some(frame_idx) {
			if let Err(error) = crate::events::outbound::devices::write_hardware_background_frame(&handles.device, preencoded_bg_jpegs[frame_idx].clone()).await {
				log::warn!("Failed to write hardware background frame: {error}");
				return;
			}
			last_bg_index = Some(frame_idx);
		}

		if !is_static {
			index = (index + 1) % preencoded_bg_jpegs.len();
		}
		wait_for_next_tick(is_static, &mut next, handles.frame_delay, &handles.redraw_notify, &handles.wake_notify).await;
	}
}

async fn run_sw_background_loop(handles: PlaybackHandles, data_urls: Vec<String>) {
	let rects_for_slice = handles.rects.clone();
	let Ok(presliced_frames) = tokio::task::spawn_blocking(move || {
		data_urls
			.into_iter()
			.take(180)
			.filter_map(|url| {
				let bg_frame = decode_data_url_rgba(&url).ok()?;
				Some(rects_for_slice.iter().map(|rect| slice_slot_rgba(&bg_frame, rect)).collect::<Vec<_>>())
			})
			.collect::<Vec<_>>()
	})
	.await
	else {
		return;
	};
	if presliced_frames.is_empty() {
		return;
	}
	let presliced_frames = Arc::new(presliced_frames);

	let mut next = Instant::now();
	let mut index = 0usize;
	let is_static = presliced_frames.len() == 1;
	let mut last_sent_hashes: Vec<Option<u64>> = vec![None; handles.rects.len()];
	let mut cached_fg_ver = u64::MAX;
	let mut cached_policy_ver = u64::MAX;
	let mut styled_slots: Arc<Vec<Option<RgbaImage>>> = Arc::new(vec![None; handles.rects.len()]);

	loop {
		if !DEVICES.contains_key(&handles.device) {
			return;
		}
		if is_device_sleeping(&handles.device) {
			last_sent_hashes.fill(None);
			tokio::select! {
				_ = handles.wake_notify.notified() => {}
				_ = tokio::time::sleep(Duration::from_millis(500)) => {}
			}
			next = Instant::now();
			continue;
		}

		if handles.dirty_reset.swap(false, Ordering::Relaxed) {
			last_sent_hashes.fill(None);
		}

		let cur_fg_ver = handles.fg_version.load(Ordering::Relaxed);
		let cur_policy_ver = handles.policy_version.load(Ordering::Relaxed);
		if cur_fg_ver != cached_fg_ver || cur_policy_ver != cached_policy_ver {
			let active_policy = handles.policy.read().unwrap_or_else(|e| e.into_inner()).clone();
			let fg_snapshot = handles.foregrounds.read().unwrap_or_else(|e| e.into_inner()).clone();
			let rects_for_fg = handles.rects.clone();
			if let Ok(rebuilt) = tokio::task::spawn_blocking(move || {
				rects_for_fg
					.iter()
					.map(|rect| {
						let slot_key = (rect.controller.clone(), rect.position);
						fg_snapshot.get(&slot_key).map(|fg| {
							let styled = apply_key_background_policy(fg, &active_policy);
							if styled.width() == rect.pixel_width && styled.height() == rect.pixel_height {
								styled
							} else {
								image::imageops::resize(&styled, rect.pixel_width, rect.pixel_height, FilterType::Triangle)
							}
						})
					})
					.collect::<Vec<_>>()
			})
			.await
			{
				styled_slots = Arc::new(rebuilt);
				cached_fg_ver = cur_fg_ver;
				cached_policy_ver = cur_policy_ver;
			}
		}

		let active_profile = handles.profile.read().unwrap_or_else(|e| e.into_inner()).clone();
		let frame_idx = index % presliced_frames.len();
		let frames_ref = presliced_frames.clone();
		let styled_ref = styled_slots.clone();
		let rects_ref = handles.rects.clone();
		let prev_hashes = last_sent_hashes.clone();
		let device_clone = handles.device.clone();

		let Ok((dirty_slots, next_hashes)) = tokio::task::spawn_blocking(move || {
			let frame_tiles = &frames_ref[frame_idx];
			let mut dirty = Vec::with_capacity(rects_ref.len());
			let mut updated_hashes = prev_hashes;
			for (slot_idx, rect) in rects_ref.iter().enumerate() {
				let base_tile = &frame_tiles[slot_idx];
				let styled_fg = styled_ref[slot_idx].as_ref();
				let composed = composite_presliced_tile(base_tile, styled_fg);
				let hash = hash_rgba(&composed);
				if updated_hashes[slot_idx] == Some(hash) {
					continue;
				}
				updated_hashes[slot_idx] = Some(hash);
				dirty.push(crate::events::outbound::devices::RawSlotUpdate {
					context: Context {
						device: device_clone.clone(),
						profile: active_profile.clone(),
						controller: rect.controller.clone(),
						position: rect.position,
					},
					rgba: Some(composed),
				});
			}
			(dirty, updated_hashes)
		})
		.await
		else {
			return;
		};
		last_sent_hashes = next_hashes;

		if !dirty_slots.is_empty()
			&& let Err(error) = crate::events::outbound::devices::write_image_batch_raw(&handles.device, dirty_slots).await
		{
			log::warn!("Failed to write deck background frame batch: {error}");
			return;
		}

		if !is_static {
			index = (index + 1) % presliced_frames.len();
		}
		wait_for_next_tick(is_static, &mut next, handles.frame_delay, &handles.redraw_notify, &handles.wake_notify).await;
	}
}

/// Start (or replace) full-deck background playback directly from encoded data URLs,
/// decoding one frame at a time to avoid peak RGBA memory spikes for longer loops (e.g. 360 frames @ 30fps).
pub fn start_from_data_urls(
	device_id: String,
	profile: String,
	data_urls: Vec<String>,
	fps: u8,
	bezel_gap_ratio: f32,
	include_encoders: bool,
	policy: KeyBackgroundPolicy,
) -> Result<(), anyhow::Error> {
	if data_urls.is_empty() {
		stop_device(&device_id);
		return Ok(());
	}

	let Some(descriptor) = DEVICES.get(&device_id).map(|entry| entry.clone()) else {
		return Err(anyhow::anyhow!("device {device_id} not found"));
	};
	let rects = resolve_slot_rects(&descriptor, bezel_gap_ratio, include_encoders);
	if rects.is_empty() {
		stop_device(&device_id);
		return Ok(());
	}

	let prev_transparent = is_background_transparent(&device_id);
	let next_transparent = policy.is_transparent();
	let clamped_fps = fps.clamp(1, 30);
	let frame_delay = Duration::from_millis((1000u64 / u64::from(clamped_fps)).max(33));

	let (generation, profile_handle, policy_handle, policy_version, foregrounds, fg_version, redraw_notify, wake_notify, dirty_reset) = {
		let mut sessions = SESSIONS.lock().unwrap_or_else(|e| e.into_inner());
		let session = sessions.entry(device_id.clone()).or_insert_with(|| DeviceSession::new(profile.clone()));
		if let Some(task) = session.task.take() {
			task.abort();
		}
		let mut active_profile = session.profile.write().unwrap_or_else(|e| e.into_inner());
		if *active_profile != profile {
			*active_profile = profile.clone();
			session.foregrounds.write().unwrap_or_else(|e| e.into_inner()).clear();
			session.fg_version.fetch_add(1, Ordering::Relaxed);
		}
		drop(active_profile);
		*session.policy.write().unwrap_or_else(|e| e.into_inner()) = policy;
		session.policy_version.fetch_add(1, Ordering::Relaxed);
		session.dirty_reset.store(true, Ordering::Relaxed);
		session.generation += 1;
		(
			session.generation,
			session.profile.clone(),
			session.policy.clone(),
			session.policy_version.clone(),
			session.foregrounds.clone(),
			session.fg_version.clone(),
			session.redraw_notify.clone(),
			session.wake_notify.clone(),
			session.dirty_reset.clone(),
		)
	};

	let caps = descriptor.capabilities.clone().unwrap_or_default();
	let use_hw_bg_layer = caps.binary_batch && caps.hardware_background_layer;
	let hw_canvas = descriptor
		.layout
		.as_ref()
		.map(|l| (u32::from(l.canvas.width.max(1)), u32::from(l.canvas.height.max(1))))
		.unwrap_or((800, 480));
	let hw_mask_rects: Vec<(u32, u32, u32, u32)> = if !include_encoders {
		descriptor
			.layout
			.as_ref()
			.map(|l| {
				l.surfaces
					.iter()
					.filter(|s| matches!(s.kind, Some(DeviceLayoutSurfaceKind::TouchStrip)))
					.map(|s| (u32::from(s.x), u32::from(s.y), u32::from(s.width), u32::from(s.height)))
					.collect()
			})
			.unwrap_or_default()
	} else {
		Vec::new()
	};
	let hw_bg_rotation = caps.key_rotation.unwrap_or(0);

	let handles = PlaybackHandles {
		device: device_id.clone(),
		rects: Arc::new(rects),
		profile: profile_handle,
		policy: policy_handle,
		policy_version,
		foregrounds,
		fg_version,
		redraw_notify,
		wake_notify,
		dirty_reset,
		frame_delay,
	};
	let task = tokio::spawn(async move {
		if use_hw_bg_layer {
			run_hw_background_loop(handles, data_urls, hw_canvas, hw_mask_rects, hw_bg_rotation, clamped_fps).await;
		} else {
			run_sw_background_loop(handles, data_urls).await;
		}
	});

	let mut sessions = SESSIONS.lock().unwrap_or_else(|e| e.into_inner());
	if let Some(session) = sessions.get_mut(&device_id)
		&& session.generation == generation
	{
		session.task = Some(task.abort_handle());
	} else {
		task.abort();
	}
	drop(sessions);

	if prev_transparent != next_transparent {
		let notify_device = device_id;
		tokio::spawn(async move {
			let _ = crate::events::outbound::devices::device_background_did_change(&notify_device, next_transparent).await;
		});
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
				id: "td-1".into(),
				plugin: "test".into(),
				name: "Test Deck".into(),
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

	#[test]
	fn skips_displayless_devices_and_handles_neo_and_plus_xl() {
		let pedal = DeviceDescriptor {
			device: DeviceInfo {
				id: "sd-pedal".into(),
				plugin: String::new(),
				name: "Stream Deck Pedal".into(),
				rows: 1,
				columns: 3,
				encoders: 0,
				touchpoints: 0,
				infobars: 0,
				r#type: 5,
			},
			layout_version: None,
			layout: None,
			capabilities: Some(crate::shared::DeviceCapabilities {
				batch_images: false,
				has_display: Some(false),
				..Default::default()
			}),
		};
		assert!(!device_supports_background(&pedal));
		assert!(resolve_slot_rects(&pedal, 0.2, true).is_empty());

		let headless_pad = DeviceDescriptor {
			device: DeviceInfo {
				id: "mp-1".into(),
				plugin: "test".into(),
				name: "Headless Macro Pad".into(),
				rows: 2,
				columns: 3,
				encoders: 0,
				touchpoints: 0,
				infobars: 0,
				r#type: 0,
			},
			layout_version: None,
			layout: None,
			capabilities: Some(crate::shared::DeviceCapabilities {
				batch_images: false,
				has_display: Some(false),
				..Default::default()
			}),
		};
		assert!(!device_supports_background(&headless_pad));

		let neo = DeviceDescriptor {
			device: DeviceInfo {
				id: "sd-neo".into(),
				plugin: String::new(),
				name: "Stream Deck Neo".into(),
				rows: 2,
				columns: 4,
				encoders: 0,
				touchpoints: 2,
				infobars: 1,
				r#type: 9,
			},
			layout_version: None,
			layout: None,
			capabilities: None,
		};
		let neo_rects = resolve_slot_rects(&neo, 0.2, true);
		assert_eq!(neo_rects.len(), 9);
		assert!(neo_rects.iter().any(|r| r.controller == "Infobar" && r.pixel_width == 248 && r.pixel_height == 58));

		let plus_xl = DeviceDescriptor {
			device: DeviceInfo {
				id: "sd-plusxl".into(),
				plugin: String::new(),
				name: "Stream Deck + XL".into(),
				rows: 4,
				columns: 8,
				encoders: 4,
				touchpoints: 0,
				infobars: 0,
				r#type: 13,
			},
			layout_version: None,
			layout: None,
			capabilities: None,
		};
		let plus_xl_rects = resolve_slot_rects(&plus_xl, 0.2, true);
		assert!(plus_xl_rects.iter().any(|r| r.controller == "Keypad" && r.pixel_width == 192 && r.pixel_height == 192));
	}

	#[test]
	fn hash_rgba_detects_single_pixel_change() {
		let img1 = RgbaImage::from_pixel(16, 16, Rgba([10, 20, 30, 255]));
		let mut img2 = img1.clone();
		assert_eq!(hash_rgba(&img1), hash_rgba(&img2));
		img2.put_pixel(7, 7, Rgba([11, 20, 30, 255]));
		assert_ne!(hash_rgba(&img1), hash_rgba(&img2));
	}

	#[test]
	fn prepare_hardware_bg_frame_resizes_and_masks_touchstrip() {
		let src = RgbaImage::from_pixel(40, 24, Rgba([200, 100, 50, 255]));
		let out = prepare_hardware_bg_frame(&src, 80, 48, &[(0, 32, 80, 16)]);
		assert_eq!(out.dimensions(), (80, 48));
		assert_eq!(*out.get_pixel(10, 10), Rgba([200, 100, 50, 255]));
		assert_eq!(*out.get_pixel(10, 40), Rgba([0, 0, 0, 255]));
	}
}
