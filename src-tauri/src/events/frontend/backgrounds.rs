use super::Error;

use crate::shared::{Context, DEVICES, ProfileBackground, config_dir};
use crate::store::profiles::acquire_locks_mut;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use serde::Serialize;
use tauri::command;

static NEXT_IMPORT_REQUEST_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportedBackgroundSource {
	pub path: String,
	pub title: Option<String>,
	pub media_type: Option<String>,
	pub duration: Option<f64>,
}

fn prune_unused_files(dir: &Path, keep: Option<&Path>) {
	let Ok(entries) = std::fs::read_dir(dir) else {
		return;
	};
	let keep_canonical = keep.and_then(|p| p.canonicalize().ok());
	let keep_name = keep.and_then(|p| p.file_name().map(|n| n.to_os_string()));

	for entry in entries.flatten() {
		let path = entry.path();
		if !path.is_file() {
			continue;
		}
		let matches_keep = match (&keep_canonical, path.canonicalize().ok()) {
			(Some(a), Some(b)) => a == &b,
			_ => keep_name.as_deref() == path.file_name(),
		};
		if !matches_keep {
			if let Err(err) = std::fs::remove_file(&path) {
				log::warn!("Failed to remove stale background asset {}: {err}", path.display());
			}
		}
	}
}

pub fn resolve_effective_background<'a>(profile_bg: Option<&'a ProfileBackground>, device_bg: Option<&'a ProfileBackground>) -> Option<&'a ProfileBackground> {
	profile_bg.or(device_bg)
}

#[command]
pub async fn get_device_background(device: String) -> Result<Option<ProfileBackground>, Error> {
	let mut locks = acquire_locks_mut().await;
	if !DEVICES.contains_key(&device) {
		return Err(Error::new(format!("device {device} not found")));
	}
	Ok(locks.device_stores.get_device_background(&device)?)
}

#[command]
pub async fn set_device_background(device: String, background: Option<ProfileBackground>) -> Result<(), Error> {
	let mut locks = acquire_locks_mut().await;
	let Some(descriptor) = DEVICES.get(&device).map(|entry| entry.clone()) else {
		return Err(Error::new(format!("device {device} not found")));
	};
	let selected_profile = locks.device_stores.get_selected_profile(&device)?;
	let active_override = locks
		.profile_stores
		.get_profile_store(&descriptor, &selected_profile)
		.ok()
		.and_then(|store| store.value.background.clone());
	let effective_active = resolve_effective_background(active_override.as_ref(), background.as_ref()).is_some_and(|bg| bg.enabled && !bg.source.is_empty());
	let keep_source = background.as_ref().filter(|bg| !bg.source.is_empty()).map(|bg| PathBuf::from(&bg.source));
	locks.device_stores.set_device_background(&device, background)?;
	drop(locks);

	if !effective_active {
		crate::deck_background::stop_device(&device);
	}

	let asset_dir = background_asset_dir(&device, None);
	let _ = tokio::task::spawn_blocking(move || prune_unused_files(&asset_dir, keep_source.as_deref())).await;

	Ok(())
}

#[command]
pub async fn set_profile_background(device: String, profile: String, background: Option<ProfileBackground>) -> Result<(), Error> {
	let mut locks = acquire_locks_mut().await;
	let Some(descriptor) = DEVICES.get(&device).map(|entry| entry.clone()) else {
		return Err(Error::new(format!("device {device} not found")));
	};
	let is_selected = locks.device_stores.get_selected_profile(&device).ok().as_deref() == Some(profile.as_str());
	let device_bg = locks.device_stores.get_device_background(&device)?;
	let store = locks.profile_stores.get_profile_store_mut(&descriptor, &profile).await?;
	let effective_active = resolve_effective_background(background.as_ref(), device_bg.as_ref()).is_some_and(|bg| bg.enabled && !bg.source.is_empty());
	let keep_source = background.as_ref().filter(|bg| !bg.source.is_empty()).map(|bg| PathBuf::from(&bg.source));
	store.value.background = background;
	store.save()?;
	drop(locks);

	if is_selected && !effective_active {
		crate::deck_background::stop_device(&device);
	}

	let asset_dir = background_asset_dir(&device, Some(&profile));
	let _ = tokio::task::spawn_blocking(move || prune_unused_files(&asset_dir, keep_source.as_deref())).await;

	Ok(())
}

#[command]
pub async fn cleanup_unused_background_assets(device: String, profile: Option<String>) -> Result<(), Error> {
	let mut locks = acquire_locks_mut().await;
	let keep_source = match profile.as_deref() {
		Some(profile_id) => DEVICES
			.get(&device)
			.and_then(|descriptor| locks.profile_stores.get_profile_store(&descriptor, profile_id).ok())
			.and_then(|store| store.value.background.as_ref())
			.filter(|bg| !bg.source.is_empty())
			.map(|bg| PathBuf::from(&bg.source)),
		None => locks
			.device_stores
			.get_device_background(&device)
			.ok()
			.flatten()
			.filter(|bg| !bg.source.is_empty())
			.map(|bg| PathBuf::from(&bg.source)),
	};
	drop(locks);

	let asset_dir = background_asset_dir(&device, profile.as_deref());
	let _ = tokio::task::spawn_blocking(move || prune_unused_files(&asset_dir, keep_source.as_deref())).await;
	Ok(())
}

fn background_asset_dir(device: &str, profile: Option<&str>) -> std::path::PathBuf {
	let base = config_dir().join("images").join(device);
	match profile {
		Some(profile_id) => {
			#[cfg(target_os = "windows")]
			let profile_segment = profile_id.replace('/', "\\");
			#[cfg(not(target_os = "windows"))]
			let profile_segment = profile_id.to_owned();

			base.join(profile_segment).join("background")
		}
		None => base.join("background"),
	}
}

fn sanitize_asset_name(file_name: &str) -> String {
	let safe_name: String = file_name.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' }).collect();
	if safe_name.is_empty() { "background.bin".to_owned() } else { safe_name }
}

#[command]
pub async fn import_background_asset(device: String, profile: Option<String>, source_path: String) -> Result<String, Error> {
	let src = std::path::PathBuf::from(&source_path);
	let meta = tokio::fs::metadata(&src).await.map_err(|err| Error::new(format!("failed to access media file: {err}")))?;
	if !meta.is_file() {
		return Err(Error::new("selected path is not a file".to_owned()));
	}

	let raw_name = src.file_name().and_then(|n| n.to_str()).unwrap_or("background.bin");
	let safe_name = sanitize_asset_name(raw_name);
	let dir = background_asset_dir(&device, profile.as_deref());
	tokio::fs::create_dir_all(&dir).await?;
	let dest = dir.join(safe_name);

	// Avoid copying a file onto itself when the user re-picks an already imported asset.
	let same_file = match (src.canonicalize(), dest.canonicalize()) {
		(Ok(a), Ok(b)) => a == b,
		_ => false,
	};
	if !same_file {
		tokio::fs::copy(&src, &dest).await?;
	}
	Ok(dest.to_string_lossy().into_owned())
}

#[command]
pub async fn save_background_asset(device: String, profile: Option<String>, file_name: String, data_base64: String) -> Result<String, Error> {
	let safe_name = sanitize_asset_name(&file_name);
	let dir = background_asset_dir(&device, profile.as_deref());
	tokio::fs::create_dir_all(&dir).await?;
	let dest = dir.join(safe_name);
	let bytes = base64::engine::general_purpose::STANDARD
		.decode(data_base64)
		.map_err(|err| Error::new(format!("invalid base64 payload: {err}")))?;
	tokio::fs::write(&dest, bytes).await?;
	Ok(dest.to_string_lossy().into_owned())
}

#[command]
pub async fn switch_background_profile(device: String, profile: String) -> Result<bool, Error> {
	if Some(&profile) != crate::store::profiles::DEVICE_STORES.write().await.get_selected_profile(&device).ok().as_ref() {
		return Ok(false);
	}
	Ok(crate::deck_background::switch_profile(&device, profile))
}

#[command]
pub async fn set_background_policy(device: String, mode: String, opacity: f32, black_keying: u8) -> Result<(), Error> {
	crate::deck_background::set_policy(
		&device,
		crate::foreground_renderer::KeyBackgroundPolicy {
			mode: crate::foreground_renderer::KeyBackgroundPolicy::normalize_mode(&mode),
			opacity: opacity.clamp(0.0, 1.0),
			black_keying: black_keying.min(64),
		},
	);
	Ok(())
}

#[command]
pub async fn upload_background_frames(
	device: String,
	profile: String,
	frames: Vec<String>,
	fps: u8,
	bezel_gap_ratio: f32,
	include_encoders: bool,
	key_bg_mode: Option<String>,
	key_bg_opacity: Option<f32>,
	black_keying: Option<u8>,
) -> Result<(), Error> {
	if Some(&profile) != crate::store::profiles::DEVICE_STORES.write().await.get_selected_profile(&device).ok().as_ref() {
		return Ok(());
	}

	let decoded = tokio::task::spawn_blocking(move || frames.iter().take(180).map(|frame| crate::deck_background::decode_data_url_rgba(frame)).collect::<Result<Vec<_>, _>>())
		.await
		.map_err(|err| Error::new(err.to_string()))??;

	let policy = crate::foreground_renderer::KeyBackgroundPolicy {
		mode: crate::foreground_renderer::KeyBackgroundPolicy::normalize_mode(key_bg_mode.as_deref().unwrap_or_default()),
		opacity: key_bg_opacity.unwrap_or(0.0).clamp(0.0, 1.0),
		black_keying: black_keying.unwrap_or(0).min(64),
	};
	let frame_count = decoded.len();
	log::info!("Starting deck background on {device} (profile {profile}): {frame_count} frames @ {fps} fps");
	crate::deck_background::start(device, profile, decoded, fps, bezel_gap_ratio, include_encoders, policy)?;
	Ok(())
}

#[command]
pub async fn update_slot_foreground(context: Context, image: Option<String>) -> Result<(), Error> {
	if Some(&context.profile) != crate::store::profiles::DEVICE_STORES.write().await.get_selected_profile(&context.device).ok().as_ref() {
		return Ok(());
	}

	let decoded = match image {
		Some(data_url) => Some(
			tokio::task::spawn_blocking(move || crate::deck_background::decode_data_url_rgba(&data_url))
				.await
				.map_err(|err| Error::new(err.to_string()))??,
		),
		None => None,
	};

	crate::deck_background::set_slot_foreground(&context, decoded);
	Ok(())
}

#[command]
pub async fn stop_deck_background(device: String) {
	crate::deck_background::stop_device(&device);
}

#[command]
pub async fn list_background_sources() -> Vec<crate::plugins::RegisteredBackgroundSource> {
	crate::plugins::BACKGROUND_SOURCES.read().await.clone()
}

const ALLOWED_BACKGROUND_EXTENSIONS: &[&str] = &["mp4", "webm", "mov", "m4v", "ogv", "gif", "png", "jpg", "jpeg", "webp", "bmp"];

fn validate_plugin_background_path(output_dir: &Path, returned_path: &Path) -> Result<PathBuf, String> {
	let dir_canon = output_dir.canonicalize().map_err(|err| format!("failed to resolve background output directory: {err}"))?;
	let file_canon = returned_path.canonicalize().map_err(|err| format!("imported file could not be accessed: {err}"))?;
	if !file_canon.is_file() {
		return Err("plugin returned a path that is not a file".to_owned());
	}
	let rel = file_canon
		.strip_prefix(&dir_canon)
		.map_err(|_| "plugin returned a file outside the assigned background directory".to_owned())?;
	let ext = file_canon.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).unwrap_or_default();
	if !ALLOWED_BACKGROUND_EXTENSIONS.contains(&ext.as_str()) {
		return Err(format!("unsupported background media extension '.{ext}'"));
	}
	Ok(output_dir.join(rel))
}

#[command]
pub async fn import_background_from_source(device: String, profile: Option<String>, plugin: String, source_id: String, input: String) -> Result<ImportedBackgroundSource, Error> {
	let registered = crate::plugins::BACKGROUND_SOURCES.read().await.iter().any(|entry| entry.plugin == plugin && entry.spec.id == source_id);
	if !registered {
		return Err(Error::new(format!("background source '{source_id}' from plugin '{plugin}' is not registered")));
	}

	let output_dir = background_asset_dir(&device, profile.as_deref());
	tokio::fs::create_dir_all(&output_dir).await?;

	let seq = NEXT_IMPORT_REQUEST_ID.fetch_add(1, Ordering::Relaxed);
	let now_ms = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
	let request_id = format!("bgsrc-{now_ms}-{seq}");

	let rx = crate::events::inbound::background_sources::register_pending(request_id.clone(), plugin.clone()).await;
	if let Err(err) = crate::events::outbound::background_sources::import_background_source(&plugin, request_id.clone(), source_id, input, output_dir.to_string_lossy().into_owned()).await {
		crate::events::inbound::background_sources::remove_pending(&request_id).await;
		return Err(Error::new(format!("failed to send import request to plugin '{plugin}': {err}")));
	}

	let result = match tokio::time::timeout(Duration::from_secs(300), rx).await {
		Ok(Ok(payload)) => payload,
		Ok(Err(_)) => return Err(Error::new(format!("plugin '{plugin}' disconnected before completing import"))),
		Err(_) => {
			crate::events::inbound::background_sources::remove_pending(&request_id).await;
			return Err(Error::new("background source import timed out".to_owned()));
		}
	};

	if !result.ok {
		return Err(Error::new(
			result.error.filter(|msg| !msg.trim().is_empty()).unwrap_or_else(|| "plugin reported import failure".to_owned()),
		));
	}

	let raw_path = result
		.path
		.filter(|p| !p.trim().is_empty())
		.ok_or_else(|| Error::new("plugin succeeded without returning a media file path".to_owned()))?;
	let returned_path = PathBuf::from(&raw_path);
	let validated = validate_plugin_background_path(&output_dir, &returned_path).map_err(Error::new)?;

	Ok(ImportedBackgroundSource {
		path: validated.to_string_lossy().into_owned(),
		title: result.title,
		media_type: result.media_type,
		duration: result.duration,
	})
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn prunes_unused_background_assets_and_keeps_active() {
		let dir = std::env::temp_dir().join(format!("opendeck-bg-prune-{}", std::process::id()));
		let _ = std::fs::remove_dir_all(&dir);
		std::fs::create_dir_all(&dir).unwrap();

		let active = dir.join("active.mp4");
		let stale = dir.join("old.mp4");
		std::fs::write(&active, b"keep").unwrap();
		std::fs::write(&stale, b"remove").unwrap();

		prune_unused_files(&dir, Some(&active));
		assert!(active.exists());
		assert!(!stale.exists());

		prune_unused_files(&dir, None);
		assert!(!active.exists());

		let _ = std::fs::remove_dir_all(&dir);
	}

	#[test]
	fn resolves_profile_override_over_device_default() {
		let make_bg = |source: &str, enabled: bool| ProfileBackground {
			enabled,
			source: source.to_owned(),
			media_type: "video".to_owned(),
			fps: 10,
			fit: "cover".to_owned(),
			bezel_gap_ratio: 0.2,
			include_encoders: true,
			scale: 1.0,
			offset_x: 0.0,
			offset_y: 0.0,
			start_sec: None,
			end_sec: None,
			..ProfileBackground::default()
		};

		let device_bg = make_bg("shared.mp4", true);
		let profile_bg = make_bg("custom.mp4", true);
		let profile_disabled = make_bg("shared.mp4", false);

		assert_eq!(resolve_effective_background(None, Some(&device_bg)).map(|b| b.source.as_str()), Some("shared.mp4"));
		assert_eq!(resolve_effective_background(Some(&profile_bg), Some(&device_bg)).map(|b| b.source.as_str()), Some("custom.mp4"));
		assert_eq!(resolve_effective_background(Some(&profile_disabled), Some(&device_bg)).map(|b| b.enabled), Some(false));
		assert!(resolve_effective_background(None, None).is_none());
	}

	#[test]
	fn rejects_plugin_paths_outside_output_dir_or_disallowed_extensions() {
		let base = std::env::temp_dir().join(format!("opendeck-bg-sec-{}", std::process::id()));
		let _ = std::fs::remove_dir_all(&base);
		let out_dir = base.join("background");
		std::fs::create_dir_all(&out_dir).unwrap();

		let valid = out_dir.join("clip.mp4");
		let bad_ext = out_dir.join("payload.html");
		let outside = base.join("escape.mp4");
		std::fs::write(&valid, b"ok").unwrap();
		std::fs::write(&bad_ext, b"<html></html>").unwrap();
		std::fs::write(&outside, b"escape").unwrap();

		assert!(validate_plugin_background_path(&out_dir, &valid).is_ok());
		assert!(validate_plugin_background_path(&out_dir, &bad_ext).is_err());
		assert!(validate_plugin_background_path(&out_dir, &outside).is_err());

		let _ = std::fs::remove_dir_all(&base);
	}
}
