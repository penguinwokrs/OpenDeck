use super::Error;

use crate::shared::DEVICES;
use crate::store::profiles::{PROFILE_STORES, acquire_locks_mut, get_device_profiles, save_profile_now};

use tauri::{AppHandle, Emitter, Manager, command};

#[command]
pub fn get_profiles(device: &str) -> Result<Vec<String>, Error> {
	Ok(get_device_profiles(device)?)
}

#[command]
pub async fn get_selected_profile(device: String) -> Result<crate::shared::Profile, Error> {
	let mut locks = acquire_locks_mut().await;
	if !DEVICES.contains_key(&device) {
		return Err(Error::new(format!("device {device} not found")));
	}

	let selected_profile = locks.device_stores.get_selected_profile(&device)?;
	let profile = locks.profile_stores.get_profile_store(&DEVICES.get(&device).unwrap(), &selected_profile)?;

	Ok(profile.value.clone())
}

#[allow(clippy::flat_map_identity)]
#[command]
pub async fn set_selected_profile(device: String, id: String) -> Result<(), Error> {
	let mut locks = acquire_locks_mut().await;
	if !DEVICES.contains_key(&device) {
		return Err(Error::new(format!("device {device} not found")));
	}

	// If a profile save is pending for this device, save it immediately to prevent losing profile data
	if let Err(error) = save_profile_now(&device, &mut locks).await {
		log::error!("Failed to save profile for device {device}: {error}");
	}

	let selected_profile = locks.device_stores.get_selected_profile(&device)?;
	let device_bg = locks.device_stores.get_device_background(&device).ok().flatten();
	let mut old_profile_bg = None;

	if selected_profile != id {
		let old_profile = &locks.profile_stores.get_profile_store(&DEVICES.get(&device).unwrap(), &selected_profile)?.value;
		old_profile_bg = old_profile.background.clone();
		for instance in old_profile
			.keys
			.iter()
			.flatten()
			.chain(&mut old_profile.sliders.iter().flatten())
			.chain(&mut old_profile.infobars.iter().flatten())
		{
			if !matches!(instance.action.uuid.as_str(), "opendeck.multiaction" | "opendeck.toggleaction") {
				let _ = crate::events::outbound::will_appear::will_disappear(instance, false).await;
			} else {
				for child in instance.children.as_ref().unwrap() {
					let _ = crate::events::outbound::will_appear::will_disappear(child, false).await;
				}
			}
		}
	}

	// We must use the mutable version of get_profile_store in order to create the store if it does not exist.
	let store = locks.profile_stores.get_profile_store_mut(&DEVICES.get(&device).unwrap(), &id).await?;
	if selected_profile != id {
		let old_effective = crate::events::frontend::backgrounds::resolve_effective_background(old_profile_bg.as_ref(), device_bg.as_ref());
		let new_effective = crate::events::frontend::backgrounds::resolve_effective_background(store.value.background.as_ref(), device_bg.as_ref());
		let seamless_bg = new_effective.is_some_and(|bg| bg.enabled && !bg.source.is_empty()) && old_effective == new_effective;
		if !seamless_bg || !crate::deck_background::switch_profile(&device, id.clone()) {
			crate::deck_background::stop_device(&device);
			let _ = crate::events::outbound::devices::clear_screen(device.clone()).await;
		}
	}
	let new_profile = &store.value;
	for instance in new_profile
		.keys
		.iter()
		.flatten()
		.chain(&mut new_profile.sliders.iter().flatten())
		.chain(&mut new_profile.infobars.iter().flatten())
	{
		if !matches!(instance.action.uuid.as_str(), "opendeck.multiaction" | "opendeck.toggleaction") {
			let _ = crate::events::outbound::will_appear::will_appear(instance).await;
		} else {
			for child in instance.children.as_ref().unwrap() {
				let _ = crate::events::outbound::will_appear::will_appear(child).await;
			}
		}
	}
	let new_profile_clone = store.value.clone();
	let effective_bg = crate::events::frontend::backgrounds::resolve_effective_background(new_profile_clone.background.as_ref(), device_bg.as_ref()).cloned();
	store.save()?;

	locks.device_stores.set_selected_profile(&device, id)?;
	drop(locks);

	// Headless-capable Rust foreground rendering: only run when main WebView is hidden in tray so
	// visible WebView rendering and native rendering never race or flicker.
	let is_visible = crate::APP_HANDLE.get().and_then(|app| app.get_webview_window("main")).and_then(|w| w.is_visible().ok()).unwrap_or(true);
	if !is_visible {
		let policy = crate::foreground_renderer::KeyBackgroundPolicy::from_profile_background(effective_bg.as_ref());
		let render_device = device.clone();
		tokio::spawn(async move {
			crate::foreground_renderer::render_profile_headless(&render_device, &new_profile_clone, &policy).await;
		});
	}

	Ok(())
}

#[command]
pub async fn delete_profile(device: String, profile: String) {
	let mut profile_stores = PROFILE_STORES.write().await;
	profile_stores.delete_profile(&device, &profile);
}

#[command]
pub async fn rename_profile(device: String, old_id: String, new_id: String, retain: bool) -> Result<(), Error> {
	let mut locks = acquire_locks_mut().await;
	if !DEVICES.contains_key(&device) {
		return Err(Error::new(format!("device {device} not found")));
	}

	locks.profile_stores.rename_profile(&DEVICES.get(&device).unwrap(), &old_id, &new_id, retain).await?;

	Ok(())
}

pub async fn rerender_images(app: &AppHandle) -> Result<(), anyhow::Error> {
	let window = app.get_webview_window("main").unwrap();
	window.emit("rerender_images", ())?;
	Ok(())
}
