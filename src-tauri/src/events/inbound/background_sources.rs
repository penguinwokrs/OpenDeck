use super::PayloadEvent;

use std::collections::HashMap;
use std::sync::LazyLock;

use serde::Deserialize;
use tokio::sync::{Mutex, oneshot};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackgroundSourceResultPayload {
	pub request_id: String,
	pub ok: bool,
	#[serde(default)]
	pub path: Option<String>,
	#[serde(default)]
	pub title: Option<String>,
	#[serde(default)]
	pub media_type: Option<String>,
	#[serde(default)]
	pub duration: Option<f64>,
	#[serde(default)]
	pub error: Option<String>,
}

struct PendingImport {
	plugin_uuid: String,
	sender: oneshot::Sender<BackgroundSourceResultPayload>,
}

static PENDING_IMPORTS: LazyLock<Mutex<HashMap<String, PendingImport>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

pub async fn register_pending(request_id: String, plugin_uuid: String) -> oneshot::Receiver<BackgroundSourceResultPayload> {
	let (tx, rx) = oneshot::channel();
	PENDING_IMPORTS.lock().await.insert(request_id, PendingImport { plugin_uuid, sender: tx });
	rx
}

pub async fn remove_pending(request_id: &str) {
	PENDING_IMPORTS.lock().await.remove(request_id);
}

pub async fn cancel_for_plugin(plugin_uuid: &str) {
	PENDING_IMPORTS.lock().await.retain(|_, pending| pending.plugin_uuid != plugin_uuid);
}

pub async fn handle_result(plugin_uuid: &str, event: PayloadEvent<BackgroundSourceResultPayload>) -> Result<(), anyhow::Error> {
	let payload = event.payload;
	let mut pending = PENDING_IMPORTS.lock().await;
	let Some(entry) = pending.get(&payload.request_id) else {
		return Ok(());
	};
	if !plugin_uuid.is_empty() && entry.plugin_uuid != plugin_uuid {
		log::warn!("Ignoring backgroundSourceResult for request {} from unauthorized plugin {}", payload.request_id, plugin_uuid);
		return Ok(());
	}
	if let Some(entry) = pending.remove(&payload.request_id) {
		let _ = entry.sender.send(payload);
	}
	Ok(())
}
