use super::{send_binary_to_plugin, send_to_all_plugins, send_to_plugin};

use crate::encoder_layouts::generate_encoder_image;
use crate::plugins::{DEVICE_NAMESPACES, info_param::DeviceInfo};

use base64::Engine;
use image::{ImageFormat, RgbaImage};
use serde::Serialize;
use std::io::Cursor;
use std::sync::atomic::{AtomicU32, Ordering};

const BINARY_BATCH_MAGIC: &[u8; 4] = b"ODBF";
const BINARY_BATCH_VERSION: u8 = 1;
static NEXT_BINARY_FRAME_ID: AtomicU32 = AtomicU32::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum BinaryImageFormat {
	None = 0,
	Jpeg = 1,
	Png = 2,
	PreEncodedJpeg = 3,
}

pub struct RawSlotUpdate {
	pub context: crate::shared::Context,
	pub rgba: Option<RgbaImage>,
}

#[derive(Serialize)]
#[allow(non_snake_case)]
struct DeviceBackgroundDidChangeEvent {
	event: &'static str,
	device: String,
	backgroundTransparent: bool,
}

pub async fn device_background_did_change(device: &str, background_transparent: bool) -> Result<(), anyhow::Error> {
	let targets: Vec<String> = crate::plugins::BACKGROUND_EVENT_PLUGINS.read().await.iter().cloned().collect();
	if targets.is_empty() {
		return Ok(());
	}
	let event = DeviceBackgroundDidChangeEvent {
		event: "deviceBackgroundDidChange",
		device: device.to_owned(),
		backgroundTransparent: background_transparent,
	};
	for plugin in targets {
		let _ = send_to_plugin(&plugin, &event).await;
	}
	Ok(())
}

#[derive(Serialize)]
#[allow(non_snake_case)]
struct DeviceDidConnectEvent {
	event: &'static str,
	device: String,
	deviceInfo: DeviceInfo,
}

pub async fn device_did_connect(id: &str, info: DeviceInfo) -> Result<(), anyhow::Error> {
	send_to_all_plugins(&DeviceDidConnectEvent {
		event: "deviceDidConnect",
		device: id.to_owned(),
		deviceInfo: info,
	})
	.await
}

#[derive(Serialize)]
struct DeviceDidDisconnectEvent {
	event: &'static str,
	device: String,
}

pub async fn device_did_disconnect(id: &str) -> Result<(), anyhow::Error> {
	send_to_all_plugins(&DeviceDidDisconnectEvent {
		event: "deviceDidDisconnect",
		device: id.to_owned(),
	})
	.await
}

#[derive(Serialize)]
struct SetImageEvent {
	event: &'static str,
	device: String,
	controller: Option<String>,
	position: Option<u8>,
	image: Option<String>,
}

#[derive(Serialize)]
struct BatchImageItem {
	controller: Option<String>,
	position: Option<u8>,
	image: Option<String>,
}

#[derive(Serialize)]
struct SetImagesEvent {
	event: &'static str,
	device: String,
	images: Vec<BatchImageItem>,
}

/// Show a static image in a slot, stopping any active slot animation.
pub async fn update_image(context: crate::shared::Context, image: Option<String>) -> Result<(), anyhow::Error> {
	if context.controller == "Encoder" && image.is_some() {
		match crate::animations::play_encoder(&context).await {
			Ok(true) => return Ok(()),
			Ok(false) => {}
			Err(error) => log::warn!("Failed to play animated encoder image: {error}"),
		}
	}
	crate::animations::stop(&context);
	write_image(context, image).await
}

/// Write a rendered encoder image without touching animation state.
pub async fn write_encoder_image(context: &crate::shared::Context, image: image::DynamicImage) -> Result<bool, anyhow::Error> {
	if let Some(plugin) = DEVICE_NAMESPACES.read().await.get(&context.device[..2]) {
		let mut buf = Vec::new();
		image.to_rgb8().write_to(&mut Cursor::new(&mut buf), ImageFormat::Jpeg)?;
		let encoded = base64::engine::general_purpose::STANDARD.encode(&buf);
		send_to_plugin(
			plugin,
			&SetImageEvent {
				event: "setImage",
				device: context.device.clone(),
				controller: Some(context.controller.clone()),
				position: Some(context.position),
				image: Some(format!("data:image/jpeg;base64,{encoded}")),
			},
		)
		.await?;
		Ok(true)
	} else if context.device.starts_with("sd-") {
		crate::elgato::write_encoder_image(&context.device, context.position, image).await
	} else {
		Ok(false)
	}
}

pub fn encode_rgba_to_jpeg(rgba: &RgbaImage, rotate_deg: u16) -> Result<Vec<u8>, anyhow::Error> {
	let rotated;
	let source = match rotate_deg % 360 {
		90 => {
			rotated = image::imageops::rotate90(rgba);
			&rotated
		}
		180 => {
			rotated = image::imageops::rotate180(rgba);
			&rotated
		}
		270 => {
			rotated = image::imageops::rotate270(rgba);
			&rotated
		}
		_ => rgba,
	};
	let (w, h) = source.dimensions();
	let mut rgb = Vec::with_capacity((w as usize) * (h as usize) * 3);
	for px in source.as_raw().chunks_exact(4) {
		rgb.extend_from_slice(&px[..3]);
	}
	let mut buf = Vec::new();
	let mut encoder = image::codecs::jpeg::JpegEncoder::new(&mut buf);
	encoder.encode(&rgb, w, h, image::ExtendedColorType::Rgb8)?;
	Ok(buf)
}

fn encode_rgba_to_png(rgba: &RgbaImage) -> Result<Vec<u8>, anyhow::Error> {
	let mut buf = Vec::new();
	rgba.write_to(&mut Cursor::new(&mut buf), ImageFormat::Png)?;
	Ok(buf)
}

pub fn encode_binary_batch(device_id: &str, frame_id: u32, items: &[(Option<String>, Option<u8>, BinaryImageFormat, Vec<u8>)]) -> Vec<u8> {
	let device_bytes = device_id.as_bytes();
	let device_len = u16::try_from(device_bytes.len()).unwrap_or(u16::MAX) as usize;
	let slot_count = u16::try_from(items.len()).unwrap_or(u16::MAX) as usize;
	let payload_total: usize = items.iter().take(slot_count).map(|(_, _, _, data)| 7 + data.len()).sum();

	let mut buf = Vec::with_capacity(14 + device_len + payload_total);
	buf.extend_from_slice(BINARY_BATCH_MAGIC);
	buf.push(BINARY_BATCH_VERSION);
	buf.push(0); // flags
	buf.extend_from_slice(&(device_len as u16).to_be_bytes());
	buf.extend_from_slice(&device_bytes[..device_len]);
	buf.extend_from_slice(&frame_id.to_be_bytes());
	buf.extend_from_slice(&(slot_count as u16).to_be_bytes());

	for (controller, position, format, data) in items.iter().take(slot_count) {
		let controller_tag = match controller.as_deref() {
			Some("Keypad") => 1u8,
			Some("Encoder") => 2u8,
			Some("Infobar") => 3u8,
			_ => 0u8,
		};
		buf.push(controller_tag);
		buf.push(position.unwrap_or(u8::MAX));
		buf.push(*format as u8);
		buf.extend_from_slice(&(data.len() as u32).to_be_bytes());
		buf.extend_from_slice(data);
	}

	buf
}

/// Send a single pre-encoded full-canvas background frame (`controller = None`, `position = None`)
/// to a device plugin that supports `capabilities.hardwareBackgroundLayer`.
pub async fn write_hardware_background_frame(device_id: &str, pre_encoded_jpeg: Vec<u8>) -> Result<(), anyhow::Error> {
	if let Some(plugin) = DEVICE_NAMESPACES.read().await.get(&device_id[..2]).cloned() {
		let frame_id = NEXT_BINARY_FRAME_ID.fetch_add(1, Ordering::Relaxed);
		let frame = encode_binary_batch(device_id, frame_id, &[(None, None, BinaryImageFormat::PreEncodedJpeg, pre_encoded_jpeg)]);
		send_binary_to_plugin(&plugin, frame).await?;
	}
	Ok(())
}

/// Clear the hardware background layer (`controller = None`, `position = None`, `format = None`).
pub async fn write_hardware_background_clear(device_id: &str) -> Result<(), anyhow::Error> {
	if let Some(plugin) = DEVICE_NAMESPACES.read().await.get(&device_id[..2]).cloned() {
		let frame_id = NEXT_BINARY_FRAME_ID.fetch_add(1, Ordering::Relaxed);
		let frame = encode_binary_batch(device_id, frame_id, &[(None, None, BinaryImageFormat::None, Vec::new())]);
		send_binary_to_plugin(&plugin, frame).await?;
	}
	Ok(())
}

/// Send transparent RGBA PNG foreground overlays for changed slots to a device that supports
/// `capabilities.hardwareBackgroundLayer`.
pub async fn write_foreground_png_batch(device_id: &str, updates: Vec<RawSlotUpdate>) -> Result<(), anyhow::Error> {
	if updates.is_empty() {
		return Ok(());
	}
	let Some(plugin) = DEVICE_NAMESPACES.read().await.get(&device_id[..2]).cloned() else {
		return Ok(());
	};
	let device_id_owned = device_id.to_owned();
	let frame = tokio::task::spawn_blocking(move || {
		let mut items = Vec::with_capacity(updates.len());
		for update in updates {
			match update.rgba {
				Some(rgba) => {
					if let Ok(png) = encode_rgba_to_png(&rgba) {
						items.push((Some(update.context.controller), Some(update.context.position), BinaryImageFormat::Png, png));
					}
				}
				None => {
					items.push((Some(update.context.controller), Some(update.context.position), BinaryImageFormat::None, Vec::new()));
				}
			}
		}
		let frame_id = NEXT_BINARY_FRAME_ID.fetch_add(1, Ordering::Relaxed);
		encode_binary_batch(&device_id_owned, frame_id, &items)
	})
	.await?;
	send_binary_to_plugin(&plugin, frame).await
}

/// High-performance raw RGBA batch writer.
///
/// Transport selection (automatic negotiation via `capabilities`):
/// 1. `capabilities.binaryBatch`: encodes raw JPEG bytes directly (pre-rotated for `Keypad` when
///    `capabilities.keyRotation` is set) into a single `ODBF` v1 WebSocket Binary Frame (zero Base64).
/// 2. `capabilities.batchImages`: falls back to JSON `setImages`.
/// 3. Legacy plugins / Elgato: falls back to `setImage` / `elgato::write_image_batch`.
pub async fn write_image_batch_raw(device_id: &str, updates: Vec<RawSlotUpdate>) -> Result<(), anyhow::Error> {
	if updates.is_empty() {
		return Ok(());
	}

	let caps = crate::shared::DEVICES.get(device_id).and_then(|d| d.capabilities.clone()).unwrap_or_default();

	if let Some(plugin) = DEVICE_NAMESPACES.read().await.get(&device_id[..2]).cloned() {
		if caps.binary_batch {
			let device_id_owned = device_id.to_owned();
			let key_rotation = caps.key_rotation;
			let frame = tokio::task::spawn_blocking(move || {
				let mut items = Vec::with_capacity(updates.len());
				for update in updates {
					match update.rgba {
						Some(rgba) => {
							let (format, rotate_deg) = if update.context.controller == "Keypad" && key_rotation.is_some() {
								(BinaryImageFormat::PreEncodedJpeg, key_rotation.unwrap_or(0))
							} else {
								(BinaryImageFormat::Jpeg, 0)
							};
							if let Ok(jpeg) = encode_rgba_to_jpeg(&rgba, rotate_deg) {
								items.push((Some(update.context.controller), Some(update.context.position), format, jpeg));
							}
						}
						None => {
							items.push((Some(update.context.controller), Some(update.context.position), BinaryImageFormat::None, Vec::new()));
						}
					}
				}
				let frame_id = NEXT_BINARY_FRAME_ID.fetch_add(1, Ordering::Relaxed);
				encode_binary_batch(&device_id_owned, frame_id, &items)
			})
			.await?;
			send_binary_to_plugin(&plugin, frame).await?;
			return Ok(());
		}
	}

	let data_url_updates = tokio::task::spawn_blocking(move || -> Result<Vec<_>, anyhow::Error> {
		let mut out = Vec::with_capacity(updates.len());
		for update in updates {
			let data_url = match update.rgba {
				Some(rgba) => {
					let jpeg = encode_rgba_to_jpeg(&rgba, 0)?;
					Some(format!("data:image/jpeg;base64,{}", base64::engine::general_purpose::STANDARD.encode(&jpeg)))
				}
				None => None,
			};
			out.push((update.context, data_url));
		}
		Ok(out)
	})
	.await??;
	write_image_batch(device_id, data_url_updates).await
}

/// Write a full frame batch of images to a device.
///
/// Plugins that advertise `capabilities.batchImages: true` receive a single `setImages`
/// WebSocket message so they can coalesce strip/framebuffer writes and flush once per frame.
/// Other plugins automatically fall back to sequential `setImage` events.
/// Directly connected Elgato devices write all slots and flush once at the end.
pub async fn write_image_batch(device_id: &str, updates: Vec<(crate::shared::Context, Option<String>)>) -> Result<(), anyhow::Error> {
	if updates.is_empty() {
		return Ok(());
	}

	let supports_batch = crate::shared::DEVICES
		.get(device_id)
		.and_then(|descriptor| descriptor.capabilities.as_ref().map(|caps| caps.batch_images))
		.unwrap_or(false);

	if let Some(plugin) = DEVICE_NAMESPACES.read().await.get(&device_id[..2]).cloned() {
		if supports_batch {
			let mut items = Vec::with_capacity(updates.len());
			for (context, image) in updates {
				items.push(BatchImageItem {
					controller: Some(context.controller),
					position: Some(context.position),
					image,
				});
			}
			send_to_plugin(
				&plugin,
				&SetImagesEvent {
					event: "setImages",
					device: device_id.to_owned(),
					images: items,
				},
			)
			.await?;
			return Ok(());
		}

		for (context, image) in updates {
			send_to_plugin(
				&plugin,
				&SetImageEvent {
					event: "setImage",
					device: context.device,
					controller: Some(context.controller),
					position: Some(context.position),
					image,
				},
			)
			.await?;
		}
		return Ok(());
	} else if device_id.starts_with("sd-") {
		crate::elgato::write_image_batch(&updates).await?;
	}

	Ok(())
}

/// Write an image to a slot without touching animation playback.
pub async fn write_image(context: crate::shared::Context, image: Option<String>) -> Result<(), anyhow::Error> {
	if let Some(plugin) = DEVICE_NAMESPACES.read().await.get(&context.device[..2]) {
		let image = match (context.controller.as_str(), image) {
			("Encoder", Some(img)) => Some(to_encoder_jpeg_data_uri(&context, &img).await?),
			(_, img) => img,
		};

		send_to_plugin(
			plugin,
			&SetImageEvent {
				event: "setImage",
				device: context.device,
				controller: Some(context.controller),
				position: Some(context.position),
				image,
			},
		)
		.await?;
	} else if context.device.starts_with("sd-") {
		crate::elgato::update_image(&context, image.as_deref()).await?;
	}

	Ok(())
}

async fn to_encoder_jpeg_data_uri(context: &crate::shared::Context, image: &str) -> Result<String, anyhow::Error> {
	let data = image.split_once(',').unwrap().1;
	let bytes = base64::engine::general_purpose::STANDARD.decode(data)?;

	let img = generate_encoder_image(context, &bytes).await?;

	let mut buf = Vec::new();
	img.write_to(&mut Cursor::new(&mut buf), ImageFormat::Jpeg)?;
	let encoded = base64::engine::general_purpose::STANDARD.encode(&buf);

	Ok(format!("data:image/jpeg;base64,{encoded}"))
}

pub async fn clear_screen(device: String) -> Result<(), anyhow::Error> {
	crate::animations::stop_device(&device);
	crate::deck_background::stop_device(&device);
	if let Some(plugin) = DEVICE_NAMESPACES.read().await.get(&device[..2]) {
		send_to_plugin(
			plugin,
			&SetImageEvent {
				event: "setImage",
				device,
				controller: None,
				position: None,
				image: None,
			},
		)
		.await?;
	} else if device.starts_with("sd-") {
		crate::elgato::clear_screen(&device).await?;
	}

	Ok(())
}

#[derive(Serialize)]
struct SetBrightnessEvent {
	event: &'static str,
	device: String,
	brightness: u8,
}

/// Set the brightness for all devices.
pub async fn set_brightness(brightness: u8) -> Result<(), anyhow::Error> {
	for device in crate::shared::DEVICES.iter() {
		set_device_brightness(&device.id, brightness).await?;
	}

	Ok(())
}

/// Set the brightness for a specific device.
pub async fn set_device_brightness(device: &str, brightness: u8) -> Result<(), anyhow::Error> {
	if crate::device_sleep::is_device_sleeping(device) {
		return Ok(());
	}

	if let Some(plugin) = DEVICE_NAMESPACES.read().await.get(&device[..2]) {
		send_to_plugin(
			plugin,
			&SetBrightnessEvent {
				event: "setBrightness",
				device: device.to_owned(),
				brightness,
			},
		)
		.await?;
	} else if device.starts_with("sd-") {
		crate::elgato::set_brightness(device, brightness).await;
	}

	Ok(())
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn serialises_set_images_batch_event() {
		let payload = serde_json::to_value(SetImagesEvent {
			event: "setImages",
			device: "n4-1".into(),
			images: vec![
				BatchImageItem {
					controller: Some("Keypad".into()),
					position: Some(0),
					image: Some("data:image/jpeg;base64,AAAA".into()),
				},
				BatchImageItem {
					controller: Some("Encoder".into()),
					position: Some(3),
					image: None,
				},
			],
		})
		.unwrap();
		assert_eq!(payload["event"], "setImages");
		assert_eq!(payload["device"], "n4-1");
		assert_eq!(payload["images"].as_array().unwrap().len(), 2);
		assert_eq!(payload["images"][0]["controller"], "Keypad");
		assert_eq!(payload["images"][1]["position"], 3);
		assert!(payload["images"][1]["image"].is_null());
	}

	#[test]
	fn encodes_binary_batch_frame_header_and_slots() {
		let frame = encode_binary_batch(
			"dev-1",
			7,
			&[
				(Some("Keypad".to_owned()), Some(2), BinaryImageFormat::PreEncodedJpeg, vec![0xFF, 0xD8, 0xFF, 0xD9]),
				(Some("Encoder".to_owned()), Some(0), BinaryImageFormat::None, vec![]),
				(None, None, BinaryImageFormat::PreEncodedJpeg, vec![0xAA, 0xBB]),
			],
		);
		assert_eq!(&frame[0..4], b"ODBF");
		assert_eq!(frame[4], 1);
		assert_eq!(u16::from_be_bytes([frame[6], frame[7]]), 5);
		assert_eq!(&frame[8..13], b"dev-1");
		assert_eq!(u32::from_be_bytes([frame[13], frame[14], frame[15], frame[16]]), 7);
		assert_eq!(u16::from_be_bytes([frame[17], frame[18]]), 3);
		// Slot 0: Keypad(1), pos 2, PreEncodedJpeg(3), len 4
		assert_eq!(frame[19], 1);
		assert_eq!(frame[20], 2);
		assert_eq!(frame[21], 3);
		assert_eq!(u32::from_be_bytes([frame[22], frame[23], frame[24], frame[25]]), 4);
		assert_eq!(&frame[26..30], &[0xFF, 0xD8, 0xFF, 0xD9]);
		// Slot 1: Encoder(2), pos 0, None(0), len 0
		assert_eq!(frame[30], 2);
		assert_eq!(frame[31], 0);
		assert_eq!(frame[32], 0);
		assert_eq!(u32::from_be_bytes([frame[33], frame[34], frame[35], frame[36]]), 0);
		// Slot 2: Background(0), pos None(0xFF), PreEncodedJpeg(3), len 2
		assert_eq!(frame[37], 0);
		assert_eq!(frame[38], u8::MAX);
		assert_eq!(frame[39], 3);
		assert_eq!(u32::from_be_bytes([frame[40], frame[41], frame[42], frame[43]]), 2);
		assert_eq!(&frame[44..46], &[0xAA, 0xBB]);
		assert_eq!(frame.len(), 46);
	}
}
