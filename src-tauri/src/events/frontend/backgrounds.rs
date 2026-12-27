use super::Error;

use crate::shared::{Context, DEVICES, ProfileBackground, config_dir};
use crate::store::profiles::acquire_locks_mut;

use std::path::{Path, PathBuf};

use base64::Engine as _;
use tauri::command;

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
pub async fn upload_background_frames(device: String, profile: String, frames: Vec<String>, fps: u8, bezel_gap_ratio: f32, include_encoders: bool) -> Result<(), Error> {
	if Some(&profile) != crate::store::profiles::DEVICE_STORES.write().await.get_selected_profile(&device).ok().as_ref() {
		return Ok(());
	}

	let decoded = tokio::task::spawn_blocking(move || frames.iter().take(180).map(|frame| crate::deck_background::decode_data_url_rgba(frame)).collect::<Result<Vec<_>, _>>())
		.await
		.map_err(|err| Error::new(err.to_string()))??;

	let frame_count = decoded.len();
	log::info!("Starting deck background on {device} (profile {profile}): {frame_count} frames @ {fps} fps");
	crate::deck_background::start(device, profile, decoded, fps, bezel_gap_ratio, include_encoders)?;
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
		};

		let device_bg = make_bg("shared.mp4", true);
		let profile_bg = make_bg("custom.mp4", true);
		let profile_disabled = make_bg("shared.mp4", false);

		assert_eq!(resolve_effective_background(None, Some(&device_bg)).map(|b| b.source.as_str()), Some("shared.mp4"));
		assert_eq!(resolve_effective_background(Some(&profile_bg), Some(&device_bg)).map(|b| b.source.as_str()), Some("custom.mp4"));
		assert_eq!(resolve_effective_background(Some(&profile_disabled), Some(&device_bg)).map(|b| b.enabled), Some(false));
		assert!(resolve_effective_background(None, None).is_none());
	}
}
