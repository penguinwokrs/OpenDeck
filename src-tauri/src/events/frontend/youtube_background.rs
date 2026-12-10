use super::Error;
use super::backgrounds::background_asset_dir;

use std::path::PathBuf;

use serde::Serialize;
use tauri::command;
use tokio::process::Command;

/// Maximum allowed YouTube video length (30 minutes) to prevent downloading multi-hour VODs.
const MAX_YOUTUBE_DURATION_SECS: f64 = 30.0 * 60.0;
/// Single-file H.264 MP4 preference (video-only first so FFmpeg merging is never required).
const YT_DLP_FORMAT: &str = "bestvideo[ext=mp4][vcodec^=avc1][height<=480]/bestvideo[ext=mp4][vcodec^=avc1][height<=720]/best[ext=mp4][vcodec^=avc1][height<=720]/best[ext=mp4][height<=720]";

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct YoutubeImportResult {
	pub path: String,
	pub title: String,
	pub duration: f64,
}

fn validate_youtube_url(raw: &str) -> Result<String, String> {
	let trimmed = raw.trim();
	if trimmed.is_empty() || trimmed.starts_with('-') {
		return Err("Please enter a valid YouTube URL.".to_owned());
	}
	let rest = trimmed
		.strip_prefix("https://")
		.or_else(|| trimmed.strip_prefix("http://"))
		.ok_or_else(|| "URL must start with https:// or http://".to_owned())?;
	let host = rest
		.split(['/', '?', '#'])
		.next()
		.unwrap_or("")
		.split(':')
		.next()
		.unwrap_or("")
		.to_ascii_lowercase();

	let allowed = matches!(
		host.as_str(),
		"youtube.com" | "www.youtube.com" | "m.youtube.com" | "music.youtube.com" | "youtu.be" | "www.youtu.be"
	);
	if !allowed {
		return Err("Only YouTube URLs (youtube.com / youtu.be) are supported.".to_owned());
	}
	Ok(trimmed.to_owned())
}

fn validate_youtube_metadata(meta: &serde_json::Value) -> Result<(String, String, f64), String> {
	if meta.get("is_live").and_then(|v| v.as_bool()).unwrap_or(false)
		|| meta.get("live_status").and_then(|v| v.as_str()) == Some("is_live")
	{
		return Err("Live streams cannot be imported as loop backgrounds.".to_owned());
	}

	let duration = meta.get("duration").and_then(|v| v.as_f64()).unwrap_or(0.0);
	if duration <= 0.0 {
		return Err("Could not determine video duration.".to_owned());
	}
	if duration > MAX_YOUTUBE_DURATION_SECS {
		let mins = (duration / 60.0).floor() as u64;
		let secs = (duration % 60.0).round() as u64;
		return Err(format!(
			"Video is {mins}m {secs:02}s long (limit is {}m to avoid huge downloads).",
			(MAX_YOUTUBE_DURATION_SECS / 60.0) as u64
		));
	}

	let raw_id = meta.get("id").and_then(|v| v.as_str()).unwrap_or("video");
	let safe_id: String = raw_id
		.chars()
		.map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') { c } else { '_' })
		.collect();
	let safe_id = if safe_id.is_empty() { "video".to_owned() } else { safe_id };
	let title = meta.get("title").and_then(|v| v.as_str()).unwrap_or(&safe_id).to_owned();
	Ok((safe_id, title, duration))
}

fn resolve_yt_dlp_binary() -> PathBuf {
	#[cfg(target_os = "windows")]
	{
		let mut candidates = Vec::new();
		if let Ok(local) = std::env::var("LOCALAPPDATA") {
			let winget = PathBuf::from(&local).join("Microsoft").join("WinGet");
			candidates.push(winget.join("Links").join("yt-dlp.exe"));
			if let Ok(entries) = std::fs::read_dir(winget.join("Packages")) {
				for entry in entries.flatten() {
					if entry.file_name().to_string_lossy().to_ascii_lowercase().starts_with("yt-dlp") {
						candidates.push(entry.path().join("yt-dlp.exe"));
					}
				}
			}
		}
		if let Ok(profile) = std::env::var("USERPROFILE") {
			candidates.push(PathBuf::from(&profile).join("scoop").join("shims").join("yt-dlp.exe"));
		}
		candidates.push(crate::shared::config_dir().join("tools").join("yt-dlp.exe"));
		for candidate in candidates {
			if candidate.is_file() {
				return candidate;
			}
		}
		PathBuf::from("yt-dlp.exe")
	}
	#[cfg(not(target_os = "windows"))]
	{
		PathBuf::from("yt-dlp")
	}
}

fn build_yt_dlp_command(binary: &PathBuf) -> Command {
	let mut cmd = Command::new(binary);
	#[cfg(target_os = "windows")]
	{
		const CREATE_NO_WINDOW: u32 = 0x0800_0000;
		cmd.creation_flags(CREATE_NO_WINDOW);
	}
	cmd
}

#[command]
pub async fn import_youtube_background(device: String, profile: String, url: String) -> Result<YoutubeImportResult, Error> {
	let url = validate_youtube_url(&url).map_err(Error::new)?;
	let binary = resolve_yt_dlp_binary();

	// 1. Pre-flight metadata probe (rejects live streams and long VODs before downloading).
	let probe = build_yt_dlp_command(&binary)
		.args(["--no-playlist", "--dump-single-json", "--skip-download", "--no-warnings", "--", &url])
		.output()
		.await
		.map_err(|err| {
			if err.kind() == std::io::ErrorKind::NotFound {
				Error::new("yt-dlp was not found. Install it (e.g. `winget install yt-dlp.yt-dlp`) and try again.".to_owned())
			} else {
				Error::new(format!("Failed to launch yt-dlp: {err}"))
			}
		})?;

	if !probe.status.success() {
		let stderr = String::from_utf8_lossy(&probe.stderr).trim().to_owned();
		let detail = stderr.lines().last().unwrap_or("yt-dlp metadata fetch failed");
		return Err(Error::new(format!("YouTube metadata failed: {detail}")));
	}

	let meta: serde_json::Value =
		serde_json::from_slice(&probe.stdout).map_err(|err| Error::new(format!("Failed to parse yt-dlp metadata: {err}")))?;
	let (safe_id, title, duration) = validate_youtube_metadata(&meta).map_err(Error::new)?;

	// 2. Download a single low-res H.264 MP4 stream (video-only preferred, no FFmpeg needed).
	let dir = background_asset_dir(&device, &profile);
	tokio::fs::create_dir_all(&dir).await?;
	let dest = dir.join(format!("yt_{safe_id}.mp4"));

	log::info!("Downloading YouTube background {safe_id} ({duration:.1}s) via {}", binary.display());
	let download = build_yt_dlp_command(&binary)
		.args([
			"--no-playlist",
			"--no-part",
			"--force-overwrites",
			"--no-warnings",
			"--max-filesize",
			"200M",
			"-f",
			YT_DLP_FORMAT,
			"-o",
			dest.to_string_lossy().as_ref(),
			"--",
			&url,
		])
		.output()
		.await
		.map_err(|err| Error::new(format!("Failed to run yt-dlp download: {err}")))?;

	if !download.status.success() || !tokio::fs::try_exists(&dest).await.unwrap_or(false) {
		let stderr = String::from_utf8_lossy(&download.stderr).trim().to_owned();
		let detail = stderr.lines().last().unwrap_or("yt-dlp download failed");
		return Err(Error::new(format!("YouTube download failed: {detail}")));
	}

	Ok(YoutubeImportResult {
		path: dest.to_string_lossy().into_owned(),
		title,
		duration,
	})
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn validates_youtube_urls_strictly() {
		assert!(validate_youtube_url("https://www.youtube.com/watch?v=dQw4w9WgXcQ").is_ok());
		assert!(validate_youtube_url("https://youtu.be/dQw4w9WgXcQ?t=42").is_ok());
		assert!(validate_youtube_url("https://music.youtube.com/watch?v=abc").is_ok());
		assert!(validate_youtube_url("https://example.com/video.mp4").is_err());
		assert!(validate_youtube_url("--exec=calc").is_err());
		assert!(validate_youtube_url("file:///C:/test.mp4").is_err());
	}

	#[test]
	fn enforces_duration_and_live_guardrails() {
		let ok_meta = serde_json::json!({ "id": "abc_123", "title": "Clip", "duration": 185.0, "is_live": false });
		let (id, title, dur) = validate_youtube_metadata(&ok_meta).unwrap();
		assert_eq!(id, "abc_123");
		assert_eq!(title, "Clip");
		assert_eq!(dur, 185.0);

		let live_meta = serde_json::json!({ "id": "live1", "title": "Live", "duration": 0.0, "is_live": true });
		assert!(validate_youtube_metadata(&live_meta).is_err());

		let long_vod = serde_json::json!({ "id": "vod1", "title": "VOD", "duration": 7200.0, "is_live": false });
		assert!(validate_youtube_metadata(&long_vod).is_err());
	}
}
