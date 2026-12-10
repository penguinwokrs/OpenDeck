//! Playback of animated images for action slots.
//!
//! Keys and infobars pre-render each frame once on the frontend and hand the rendered
//! sequence to this module. Encoders animate by swapping the icon inside a snapshot of
//! their `StripRenderer` layout. Playback runs on a backend tokio timer so animations
//! keep playing even when the main window is hidden.

use crate::device_sleep::is_device_sleeping;
use crate::elgato::PreparedImages;
use crate::events::frontend::images::{AnimationFrame, decoded_frames};
use crate::shared::Context;

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use streamdeck_strip_render::strip_renderer::StripRenderer;
use tokio::task::AbortHandle;
use tokio::time::Instant;

type SlotKey = (String, String, u8);

struct Playback {
	generation: u64,
	task: Option<AbortHandle>,
	encoder: Option<(String, Arc<Mutex<StripRenderer>>)>,
}

static PLAYBACKS: LazyLock<Mutex<HashMap<SlotKey, Playback>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn slot_key(context: &Context) -> SlotKey {
	(context.device.clone(), context.controller.clone(), context.position)
}

fn supersede(key: SlotKey) -> u64 {
	let mut playbacks = PLAYBACKS.lock().unwrap();
	let playback = playbacks.entry(key).or_insert(Playback {
		generation: 0,
		task: None,
		encoder: None,
	});
	if let Some(task) = playback.task.take() {
		task.abort();
	}
	playback.encoder = None;
	playback.generation += 1;
	playback.generation
}

/// Stop any animation playing in a slot.
pub fn stop(context: &Context) {
	supersede(slot_key(context));
}

/// Stop all animations playing on a device.
pub fn stop_device(device: &str) {
	PLAYBACKS.lock().unwrap().retain(|(id, _, _), playback| {
		if id != device {
			return true;
		}
		if let Some(task) = playback.task.take() {
			task.abort();
		}
		playback.encoder = None;
		playback.generation += 1;
		true
	});
}

enum Frames {
	Prepared(PreparedImages),
	DataUrls(Vec<String>),
	Encoder(Arc<Vec<AnimationFrame>>, Arc<Mutex<StripRenderer>>),
}

async fn write_frame(context: &Context, frames: &Frames, index: usize) -> bool {
	let written = match frames {
		Frames::Prepared(PreparedImages::Key(frames)) => crate::elgato::write_key_image(&context.device, context.position, &frames[index]).await,
		Frames::Prepared(PreparedImages::Infobar(frames)) => crate::elgato::write_infobar_image(&context.device, &frames[index]).await,
		Frames::Prepared(PreparedImages::Unanimated) => Ok(false),
		Frames::DataUrls(frames) => crate::events::outbound::devices::write_image(context.clone(), Some(frames[index].clone())).await.map(|_| true),
		Frames::Encoder(icons, renderer) => {
			let image = {
				let mut renderer = renderer.lock().unwrap();
				renderer.set_icon_override(Some(icons[index].image.clone()));
				image::DynamicImage::ImageRgba8(renderer.get_image())
			};
			crate::events::outbound::devices::write_encoder_image(context, image).await
		}
	};
	match written {
		Ok(written) => written,
		Err(error) => {
			log::warn!("Failed to write animation frame: {error}");
			false
		}
	}
}

fn start(key: SlotKey, generation: u64, context: Context, frames: Frames, delays: Vec<Duration>, encoder: Option<(String, Arc<Mutex<StripRenderer>>)>) {
	let mut playbacks = PLAYBACKS.lock().unwrap();
	let Some(playback) = playbacks.get_mut(&key) else { return };
	if playback.generation != generation {
		return;
	}

	let task = tokio::spawn(async move {
		let mut next = Instant::now();
		loop {
			for (index, delay) in delays.iter().enumerate() {
				if !is_device_sleeping(&context.device) && !write_frame(&context, &frames, index).await {
					return;
				}

				next += *delay;
				let now = Instant::now();
				if next < now {
					next = now;
				}
				tokio::time::sleep_until(next).await;
			}
		}
	});
	playback.task = Some(task.abort_handle());
	playback.encoder = encoder;
}

fn is_touchpoint(context: &Context) -> bool {
	context.controller == "Keypad"
		&& crate::shared::DEVICES
			.get(&context.device)
			.is_some_and(|device| u16::from(context.position) >= u16::from(device.rows) * u16::from(device.columns))
}

/// Play a rendered sequence of frames in a key or infobar slot.
pub async fn play(context: Context, frames: Vec<(String, Duration)>) -> Result<(), anyhow::Error> {
	let key = slot_key(&context);
	let generation = supersede(key.clone());
	if frames.is_empty() {
		return Ok(());
	}
	if is_touchpoint(&context) {
		return crate::events::outbound::devices::write_image(context, frames.into_iter().next().map(|(image, _)| image)).await;
	}

	let (images, delays): (Vec<String>, Vec<Duration>) = frames.into_iter().unzip();
	let frames = match crate::elgato::prepare_images(&context, &images).await {
		Some(Ok(PreparedImages::Unanimated)) => {
			return crate::events::outbound::devices::write_image(context, images.into_iter().next()).await;
		}
		Some(prepared) => Frames::Prepared(prepared?),
		None => Frames::DataUrls(images),
	};

	start(key, generation, context, frames, delays, None);
	Ok(())
}

/// Animate an encoder's icon if its source is an animated GIF.
pub async fn play_encoder(context: &Context) -> Result<bool, anyhow::Error> {
	let Some(snapshot) = crate::encoder_layouts::snapshot_encoder_renderer(context).await? else {
		return Ok(false);
	};
	let source = snapshot.icon_source;
	let Some(icons) = decoded_frames(&source).await? else { return Ok(false) };

	let key = slot_key(context);
	{
		let playbacks = PLAYBACKS.lock().unwrap();
		if let Some(Playback {
			task: Some(task),
			encoder: Some((playing, renderer)),
			..
		}) = playbacks.get(&key)
			&& *playing == source
			&& !task.is_finished()
		{
			*renderer.lock().unwrap() = snapshot.renderer;
			return Ok(true);
		}
	}

	let generation = supersede(key.clone());
	let renderer = Arc::new(Mutex::new(snapshot.renderer));
	let delays = icons.iter().map(|frame| Duration::from_millis(frame.delay.into())).collect();
	let frames = Frames::Encoder(icons, renderer.clone());
	start(key, generation, context.clone(), frames, delays, Some((source, renderer)));
	Ok(true)
}
