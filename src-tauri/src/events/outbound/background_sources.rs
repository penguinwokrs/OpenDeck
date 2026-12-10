use serde::Serialize;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ImportBackgroundSourcePayload {
	request_id: String,
	source_id: String,
	input: String,
	output_dir: String,
}

#[derive(Serialize)]
struct ImportBackgroundSourceEvent {
	event: &'static str,
	payload: ImportBackgroundSourcePayload,
}

pub async fn import_background_source(plugin: &str, request_id: String, source_id: String, input: String, output_dir: String) -> Result<(), anyhow::Error> {
	let event = ImportBackgroundSourceEvent {
		event: "importBackgroundSource",
		payload: ImportBackgroundSourcePayload {
			request_id,
			source_id,
			input,
			output_dir,
		},
	};
	super::send_to_plugin(plugin, &event).await
}
