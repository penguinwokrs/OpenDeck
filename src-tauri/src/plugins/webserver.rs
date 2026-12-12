use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use tiny_http::{Header, Method, Response, Server, StatusCode};

fn mime(extension: &str) -> String {
	match extension.to_ascii_lowercase().as_str() {
		"htm" | "html" | "xhtml" => "text/html".to_owned(),
		"js" | "cjs" | "mjs" => "text/javascript".to_owned(),
		"css" => "text/css".to_owned(),
		"png" | "jpeg" | "gif" | "webp" | "bmp" => format!("image/{}", extension.to_ascii_lowercase()),
		"jpg" => "image/jpeg".to_owned(),
		"svg" => "image/svg+xml".to_owned(),
		"mp4" | "m4v" => "video/mp4".to_owned(),
		"webm" => "video/webm".to_owned(),
		"mov" => "video/quicktime".to_owned(),
		"ogv" => "video/ogg".to_owned(),
		_ => "application/octet-stream".to_owned(),
	}
}

const MAX_OPEN_RANGE_CHUNK: u64 = 2 * 1024 * 1024;

fn parse_byte_range(header_value: &str, total_len: u64) -> Option<(u64, u64)> {
	if total_len == 0 {
		return None;
	}
	let spec = header_value.trim().strip_prefix("bytes=")?;
	let first = spec.split(',').next()?.trim();
	let (start_str, end_str) = first.split_once('-')?;
	if start_str.is_empty() {
		let suffix: u64 = end_str.parse().ok()?;
		if suffix == 0 {
			return None;
		}
		let start = total_len.saturating_sub(suffix);
		return Some((start, total_len - 1));
	}
	let start: u64 = start_str.parse().ok()?;
	if start >= total_len {
		return None;
	}
	let end = if end_str.is_empty() {
		(start.saturating_add(MAX_OPEN_RANGE_CHUNK - 1)).min(total_len - 1)
	} else {
		end_str.parse::<u64>().ok()?.min(total_len - 1)
	};
	if end < start {
		return None;
	}
	Some((start, end))
}

/// Start a simple webserver to serve files of plugins that run in a browser environment.
pub async fn init_webserver(prefix: PathBuf) {
	let prefix = prefix.canonicalize().unwrap();
	let server = {
		let listener = std::net::TcpListener::bind(format!("127.0.0.1:{}", *super::PORT_BASE + 2)).unwrap();

		#[cfg(windows)]
		{
			use std::os::windows::io::AsRawSocket;
			use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};

			unsafe { SetHandleInformation(listener.as_raw_socket() as _, HANDLE_FLAG_INHERIT, 0) };
		}

		Server::from_listener(listener, None).unwrap()
	};

	for request in server.incoming_requests() {
		let Ok(decoded_url) = urlencoding::decode(request.url()) else {
			let _ = request.respond(Response::empty(400));
			continue;
		};
		let mut url = decoded_url.into_owned();
		if let Some((base, _)) = url.split_once('?') {
			url = base.to_owned();
		}
		#[cfg(target_os = "windows")]
		let url = url.strip_prefix('/').unwrap_or(&url).replace('/', "\\");
		let path = Path::new(url.trim_end_matches("|opendeck_property_inspector").trim_end_matches("|opendeck_property_inspector_child"));

		if !matches!(tokio::fs::try_exists(path).await, Ok(true)) {
			let _ = request.respond(Response::empty(404));
			continue;
		}

		// Ensure the requested path is within the config directory to prevent unrestricted access to the filesystem.
		let developer = crate::store::get_settings().value.developer;
		if !developer && !path.canonicalize().is_ok_and(|p| p.starts_with(&prefix)) {
			let _ = request.respond(Response::empty(403));
			continue;
		}

		let access_control_allow_origin = Header {
			field: "Access-Control-Allow-Origin".parse().unwrap(),
			value: "*".parse().unwrap(),
		};

		// The Svelte frontend cannot call the connectElgatoStreamDeckSocket function on property inspector frames
		// because they are served from a different origin (this webserver on port 57118).
		// Instead, we have to inject a script onto all property inspector frames that receives a message
		// from the Svelte frontend over window.postMessage.

		// Additionally, Tauri cannot support window.open as seperate Tauri windows have seperate JavaScript contexts.
		// However, plugin property inspectors expect access to this function.
		// Instead, we have to inject a replacement window.open implementation that creates an IFrame element
		// and requests the Svelte frontend to maximise the property inspector.

		if url.ends_with("|opendeck_property_inspector") {
			let path = &url[..url.len() - 28];

			let mut content = tokio::fs::read_to_string(path).await.unwrap_or_default();
			content += r#"
				<div id="opendeck_iframe_container" style="position: absolute; z-index: 100; top: 0; left: 0; width: 100%; height: 100%; display: none;"></div>
				<script>
					const opendeck_window_open = window.open;
					const opendeck_iframe_container = document.getElementById("opendeck_iframe_container");

					window.addEventListener("message", (event) => {
						const data = event.data;
						if (data.event == "connect") {
							event.stopImmediatePropagation();
							if (typeof connectOpenActionSocket === "function") connectOpenActionSocket(...data.payload);
							else connectElgatoStreamDeckSocket(...data.payload);
						} else if (data.event == "windowClosed") {
							event.stopImmediatePropagation();
							if (opendeck_iframe_container.firstElementChild) opendeck_iframe_container.firstElementChild.remove();
							opendeck_iframe_container.style.display = "none";
						}
					});

					window.open = (url, target) => {
						if (target && !(target == "_self" || target == "_top")) {
							top.postMessage({ event: "openUrl", payload: url.startsWith("http") ? url : new URL(url, window.location.href).href }, "*");
							return;
						}
						let iframe = document.createElement("iframe");
						iframe.style.flexGrow = "1";
						iframe.onload = () => {
							iframe.contentWindow.opener = window;
							iframe.contentWindow.onbeforeunload = () => top.postMessage({ event: "windowClosed", payload: window.name }, "*");
							iframe.contentWindow.close = () => { iframe.contentWindow.onbeforeunload(); iframe.remove(); };
							iframe.contentWindow.document.body.style.overflowY = "auto";
						};
						iframe.src = url.startsWith("http") ? url : url + "|opendeck_property_inspector_child";
						if (opendeck_iframe_container.firstElementChild) opendeck_iframe_container.firstElementChild.remove();
						opendeck_iframe_container.appendChild(iframe);
						opendeck_iframe_container.style.display = "flex";
						top.postMessage({ event: "windowOpened", payload: window.name }, "*");
						return iframe.contentWindow;
					};

					const opendeck_window_fetch = window.fetch;
					let opendeck_fetch_count = 0;
					let opendeck_fetch_promises = {};
					window.addEventListener("message", (event) => {
						const data = event.data;
						if (data.event == "fetchResponse") {
							event.stopImmediatePropagation();
							const response = new Response(data.payload.response.body, data.payload.response);
							Object.defineProperty(response, "url", { value: data.payload.response.url });
							opendeck_fetch_promises[data.payload.id].resolve(response);
							delete opendeck_fetch_promises[data.payload.id];
						} else if (data.event == "fetchError") {
							event.stopImmediatePropagation();
							opendeck_fetch_promises[data.payload.id].reject(data.payload.error);
							delete opendeck_fetch_promises[data.payload.id];
						}
					});
					window.fetch = (...args) => {
						if (args.length) args[0] = new URL(args[0], window.location.href).href;
						top.postMessage({ event: "fetch", payload: { args, context: window.name, id: ++opendeck_fetch_count }}, "*");
						return new Promise((resolve, reject) => { opendeck_fetch_promises[opendeck_fetch_count] = { resolve, reject }; });
					};
				</script>
			"#;

			let mut response = Response::from_string(content);
			response.add_header(access_control_allow_origin);
			response.add_header(Header {
				field: "Content-Type".parse().unwrap(),
				value: "text/html".parse().unwrap(),
			});
			let _ = request.respond(response);
		} else if url.ends_with("|opendeck_property_inspector_child") {
			let path = &url[..url.len() - 34];

			let mut content = tokio::fs::read_to_string(path).await.unwrap_or_default();
			content = format!("<script>window.opener ??= window.parent;</script>{content}");

			let mut response = Response::from_string(content);
			response.add_header(access_control_allow_origin);
			response.add_header(Header {
				field: "Content-Type".parse().unwrap(),
				value: "text/html".parse().unwrap(),
			});
			let _ = request.respond(response);
		} else {
			let mime_type = mime(&match Path::new(&url).extension() {
				Some(extension) => extension.to_string_lossy().into_owned(),
				None => "html".to_owned(),
			});

			let content_type = Header {
				field: "Content-Type".parse().unwrap(),
				value: mime_type.parse().unwrap(),
			};

			if mime_type.starts_with("text/") || mime_type == "image/svg+xml" {
				let mut response = Response::from_string(tokio::fs::read_to_string(url).await.unwrap_or_default());
				response.add_header(access_control_allow_origin);
				response.add_header(content_type);
				let _ = request.respond(response);
			} else {
				let file_path = url;
				let is_head = *request.method() == Method::Head;
				let range_header = request.headers().iter().find(|h| h.field.equiv("Range")).map(|h| h.value.as_str().to_owned());

				tokio::task::spawn_blocking(move || {
					let Ok(mut file) = std::fs::File::open(&file_path) else {
						let _ = request.respond(Response::empty(404));
						return;
					};
					let Ok(meta) = file.metadata() else {
						let _ = request.respond(Response::empty(500));
						return;
					};
					let total_len = meta.len();
					let accept_ranges = Header {
						field: "Accept-Ranges".parse().unwrap(),
						value: "bytes".parse().unwrap(),
					};
					let vary_origin = Header {
						field: "Vary".parse().unwrap(),
						value: "Origin".parse().unwrap(),
					};

					if let Some(range_value) = range_header {
						let Some((start, end)) = parse_byte_range(&range_value, total_len) else {
							let mut response = Response::empty(StatusCode(416));
							response.add_header(access_control_allow_origin);
							response.add_header(Header {
								field: "Content-Range".parse().unwrap(),
								value: format!("bytes */{total_len}").parse().unwrap(),
							});
							let _ = request.respond(response);
							return;
						};
						let chunk_len = end - start + 1;
						let content_range = Header {
							field: "Content-Range".parse().unwrap(),
							value: format!("bytes {start}-{end}/{total_len}").parse().unwrap(),
						};
						if is_head {
							let mut response = Response::empty(StatusCode(206));
							response.add_header(access_control_allow_origin);
							response.add_header(content_type);
							response.add_header(accept_ranges);
							response.add_header(content_range);
							let _ = request.respond(response);
							return;
						}
						if file.seek(SeekFrom::Start(start)).is_err() {
							let _ = request.respond(Response::empty(500));
							return;
						}
						let response = Response::new(
							StatusCode(206),
							vec![access_control_allow_origin, vary_origin, content_type, accept_ranges, content_range],
							file.take(chunk_len),
							Some(chunk_len as usize),
							None,
						);
						let _ = request.respond(response);
					} else if is_head {
						let mut response = Response::empty(StatusCode(200));
						response.add_header(access_control_allow_origin);
						response.add_header(content_type);
						response.add_header(accept_ranges);
						let _ = request.respond(response);
					} else {
						let mut response = Response::from_file(file);
						response.add_header(access_control_allow_origin);
						response.add_header(vary_origin);
						response.add_header(content_type);
						response.add_header(accept_ranges);
						let _ = request.respond(response);
					}
				});
			}
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn parses_http_byte_ranges() {
		assert_eq!(parse_byte_range("bytes=0-", 1000), Some((0, 999)));
		assert_eq!(parse_byte_range("bytes=0-", 10 * 1024 * 1024), Some((0, MAX_OPEN_RANGE_CHUNK - 1)));
		assert_eq!(parse_byte_range("bytes=0-1023", 500), Some((0, 499)));
		assert_eq!(parse_byte_range("bytes=100-199", 1000), Some((100, 199)));
		assert_eq!(parse_byte_range("bytes=-200", 1000), Some((800, 999)));
		assert_eq!(parse_byte_range("bytes=1000-", 1000), None);
		assert_eq!(parse_byte_range("bytes=500-100", 1000), None);
	}

	#[test]
	fn detects_video_mime_types_case_insensitively() {
		assert_eq!(mime("MP4"), "video/mp4");
		assert_eq!(mime("webm"), "video/webm");
		assert_eq!(mime("MOV"), "video/quicktime");
		assert_eq!(mime("JPG"), "image/jpeg");
	}
}
