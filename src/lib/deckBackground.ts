import type { DeviceDescriptor } from "$lib/DeviceInfo";
import type { Profile, ProfileBackground } from "$lib/Profile";

import { getAnimationFrames } from "$lib/animation";
import { getControlBounds, getDeviceCanvasSize, getExplicitLayout } from "$lib/deviceLayout";
import { getWebserverUrl } from "$lib/ports";

import { invoke } from "@tauri-apps/api/core";

export const MAX_EXTRACTED_FRAMES = 360;
const DISPLAYLESS_DEVICE_TYPES = new Set([5, 6]); // Stream Deck Pedal, Corsair G-Keys

export function deviceSupportsBackground(device: DeviceDescriptor | null | undefined): boolean {
	if (!device) return false;
	if (device.capabilities?.hasDisplay === false) return false;
	if (DISPLAYLESS_DEVICE_TYPES.has(device.type)) return false;
	const layout = getExplicitLayout(device);
	if (layout) {
		return layout.controls.some((control) => {
			if (control.controller != "Keypad" && control.controller != "Infobar" && control.controller != "Encoder") return false;
			const b = getControlBounds(control);
			return b.width > 0 && b.height > 0;
		});
	}
	return (device.rows > 0 && device.columns > 0) || device.encoders > 0 || device.infobars > 0;
}
const MAX_EXTRACT_DIMENSION = 800;
const MIN_SCALE = 0.25;
const MAX_SCALE = 4.0;
const MAX_OFFSET = 1.0;

export function resolveVideoTrimRange(
	duration: number,
	startSec: number | null | undefined,
	endSec: number | null | undefined,
): { start: number; end: number; span: number } {
	const safeDuration = Number.isFinite(duration) && duration > 0 ? duration : 0;
	if (safeDuration <= 0) {
		return { start: 0, end: 0, span: 0 };
	}
	const rawStart = typeof startSec == "number" && Number.isFinite(startSec) ? startSec : 0;
	const start = Math.max(0, Math.min(Math.max(0, safeDuration - 0.05), rawStart));
	const rawEnd = typeof endSec == "number" && Number.isFinite(endSec) && endSec > start ? endSec : safeDuration;
	const end = Math.max(Math.min(safeDuration, start + 0.05), Math.min(safeDuration, rawEnd));
	return {
		start,
		end,
		span: Math.max(0.05, end - start),
	};
}

export function clampBackgroundScale(scale: number | undefined): number {
	const value = typeof scale == "number" && Number.isFinite(scale) ? scale : 1;
	return Math.max(MIN_SCALE, Math.min(MAX_SCALE, value));
}

export function clampBackgroundOffset(offset: number | undefined): number {
	const value = typeof offset == "number" && Number.isFinite(offset) ? offset : 0;
	return Math.max(-MAX_OFFSET, Math.min(MAX_OFFSET, value));
}

export function computeBackgroundDrawRect(
	srcWidth: number,
	srcHeight: number,
	dstWidth: number,
	dstHeight: number,
	fit: string,
	scale?: number,
	offsetX?: number,
	offsetY?: number,
): { x: number; y: number; width: number; height: number } {
	if (srcWidth <= 0 || srcHeight <= 0 || dstWidth <= 0 || dstHeight <= 0) {
		return { x: 0, y: 0, width: dstWidth, height: dstHeight };
	}
	const baseScale = fit == "contain" ? Math.min(dstWidth / srcWidth, dstHeight / srcHeight) : Math.max(dstWidth / srcWidth, dstHeight / srcHeight);
	const zoom = clampBackgroundScale(scale);
	const width = srcWidth * baseScale * zoom;
	const height = srcHeight * baseScale * zoom;
	const x = (dstWidth - width) / 2 + clampBackgroundOffset(offsetX) * dstWidth;
	const y = (dstHeight - height) / 2 + clampBackgroundOffset(offsetY) * dstHeight;
	return { x, y, width, height };
}

export function getBackgroundMediaBoxStyle(
	srcWidth: number,
	srcHeight: number,
	dstWidth: number,
	dstHeight: number,
	bg: Pick<ProfileBackground, "fit" | "scale" | "offsetX" | "offsetY"> | null | undefined,
): string {
	if (srcWidth > 0 && srcHeight > 0 && dstWidth > 0 && dstHeight > 0) {
		const rect = computeBackgroundDrawRect(srcWidth, srcHeight, dstWidth, dstHeight, bg?.fit ?? "cover", bg?.scale, bg?.offsetX, bg?.offsetY);
		return `left: ${((rect.x / dstWidth) * 100).toFixed(3)}%; top: ${((rect.y / dstHeight) * 100).toFixed(3)}%; width: ${((rect.width / dstWidth) * 100).toFixed(3)}%; height: ${((rect.height / dstHeight) * 100).toFixed(3)}%; max-width: none; max-height: none;`;
	}
	const scale = clampBackgroundScale(bg?.scale);
	const offsetX = clampBackgroundOffset(bg?.offsetX);
	const offsetY = clampBackgroundOffset(bg?.offsetY);
	return `left: 0; top: 0; width: 100%; height: 100%; transform: translate(${(offsetX * 100).toFixed(3)}%, ${(offsetY * 100).toFixed(3)}%) scale(${scale.toFixed(4)}); transform-origin: center center;`;
}

export function getBackgroundPreviewUrl(source: string | undefined): string {
	if (!source) return "";
	if (source.startsWith("data:") || source.startsWith("http://") || source.startsWith("https://")) return source;
	return getWebserverUrl(source);
}

function resolveExtractDimensions(device: DeviceDescriptor): { width: number; height: number } {
	const canvas = getDeviceCanvasSize(device);
	const scale = Math.min(1, MAX_EXTRACT_DIMENSION / Math.max(canvas.width, canvas.height, 1));
	return {
		width: Math.max(64, Math.round(canvas.width * scale)),
		height: Math.max(64, Math.round(canvas.height * scale)),
	};
}

function drawFitted(
	ctx: CanvasRenderingContext2D,
	source: CanvasImageSource,
	srcWidth: number,
	srcHeight: number,
	dstWidth: number,
	dstHeight: number,
	fit: string,
	scale?: number,
	offsetX?: number,
	offsetY?: number,
) {
	ctx.fillStyle = "#000000";
	ctx.fillRect(0, 0, dstWidth, dstHeight);
	if (srcWidth <= 0 || srcHeight <= 0) return;

	const rect = computeBackgroundDrawRect(srcWidth, srcHeight, dstWidth, dstHeight, fit, scale, offsetX, offsetY);
	ctx.drawImage(source, rect.x, rect.y, rect.width, rect.height);
}

async function extractImageFrames(
	url: string,
	width: number,
	height: number,
	fit: string,
	scale?: number,
	offsetX?: number,
	offsetY?: number,
): Promise<string[]> {
	const img = document.createElement("img");
	img.crossOrigin = "anonymous";
	img.src = url;
	await new Promise<void>((resolve, reject) => {
		img.onload = () => resolve();
		img.onerror = () => reject(new Error("Failed to load background image"));
	});

	const canvas = document.createElement("canvas");
	canvas.width = width;
	canvas.height = height;
	const ctx = canvas.getContext("2d");
	if (!ctx) return [];
	drawFitted(ctx, img, img.naturalWidth, img.naturalHeight, width, height, fit, scale, offsetX, offsetY);
	return [canvas.toDataURL("image/jpeg", 0.85)];
}

export type BackgroundSyncStatus = {
	phase: "idle" | "extracting" | "ready" | "error";
	done?: number;
	total?: number;
	message?: string;
};

type ExtractHooks = {
	isCancelled?: () => boolean;
	onFirstFrame?: (frame: string) => Promise<void> | void;
	onProgress?: (done: number, total: number) => void;
};

function appendCacheKey(url: string, key: string): string {
	if (url.startsWith("data:") || url.startsWith("blob:")) return url;
	return url.includes("?") ? `${url}&${key}` : `${url}?${key}`;
}

async function extractVideoFrames(
	url: string,
	width: number,
	height: number,
	fps: number,
	fit: string,
	scale?: number,
	offsetX?: number,
	offsetY?: number,
	startSec?: number | null,
	endSec?: number | null,
	hooks?: ExtractHooks,
): Promise<string[]> {
	const video = document.createElement("video");
	video.crossOrigin = "anonymous";
	video.muted = true;
	video.playsInline = true;
	video.preload = "auto";
	// Dedicated query parameter prevents colliding with any non-CORS cached media response.
	video.src = appendCacheKey(url, "extract=1");

	try {
		await new Promise<void>((resolve, reject) => {
			const timer = setTimeout(() => reject(new Error("Timed out loading background video")), 20_000);
			const cleanup = () => {
				clearTimeout(timer);
				video.onloadeddata = null;
				video.onerror = null;
			};
			video.onloadeddata = () => {
				cleanup();
				resolve();
			};
			video.onerror = () => {
				cleanup();
				reject(new Error("Failed to load background video"));
			};
			video.load();
		});

		const clampedFps = Math.max(1, Math.min(30, Math.round(fps || 10)));
		const duration = Number.isFinite(video.duration) && video.duration > 0 ? video.duration : 1 / clampedFps;
		const { start, end, span } = resolveVideoTrimRange(duration, startSec, endSec);
		const totalFrames = Math.max(1, Math.min(MAX_EXTRACTED_FRAMES, Math.ceil(span * clampedFps)));

		const canvas = document.createElement("canvas");
		canvas.width = width;
		canvas.height = height;
		const ctx = canvas.getContext("2d");
		if (!ctx) return [];

		const frames: string[] = [];
		for (let i = 0; i < totalFrames; i++) {
			if (hooks?.isCancelled?.()) return [];
			const targetTime = Math.max(start, Math.min(Math.max(start, end - 0.001), start + i / clampedFps));
			if (Math.abs(video.currentTime - targetTime) > 0.005) {
				await new Promise<void>((resolve) => {
					let settled = false;
					const done = () => {
						if (settled) return;
						settled = true;
						clearTimeout(timer);
						video.removeEventListener("seeked", done);
						video.removeEventListener("error", done);
						resolve();
					};
					const timer = setTimeout(done, 4_000);
					video.addEventListener("seeked", done);
					video.addEventListener("error", done);
					video.currentTime = targetTime;
				});
			}
			if (video.readyState < 2) {
				await new Promise<void>((resolve) => {
					const timer = setTimeout(resolve, 1_500);
					video.addEventListener(
						"loadeddata",
						() => {
							clearTimeout(timer);
							resolve();
						},
						{ once: true },
					);
				});
			}
			drawFitted(ctx, video, video.videoWidth, video.videoHeight, width, height, fit, scale, offsetX, offsetY);
			const jpeg = canvas.toDataURL("image/jpeg", 0.75);
			frames.push(jpeg);
			hooks?.onProgress?.(i + 1, totalFrames);
			if (i == 0 && hooks?.onFirstFrame) {
				await hooks.onFirstFrame(jpeg);
			}
		}

		return frames;
	} finally {
		video.pause();
		video.removeAttribute("src");
		video.load();
	}
}

export async function extractBackgroundFrames(device: DeviceDescriptor, background: ProfileBackground, hooks?: ExtractHooks): Promise<string[]> {
	const { width, height } = resolveExtractDimensions(device);
	const url = getBackgroundPreviewUrl(background.source);
	if (!url) return [];

	if (background.mediaType == "gif" || background.source.toLowerCase().endsWith(".gif")) {
		const decoded = await getAnimationFrames(background.source);
		if (decoded && decoded.length > 0) {
			const canvas = document.createElement("canvas");
			canvas.width = width;
			canvas.height = height;
			const ctx = canvas.getContext("2d");
			if (!ctx) return [];
			const out: string[] = [];
			for (const frame of decoded.slice(0, MAX_EXTRACTED_FRAMES)) {
				const img = document.createElement("img");
				img.src = frame.image;
				await new Promise<void>((resolve, reject) => {
					img.onload = () => resolve();
					img.onerror = () => reject(new Error("Failed to load GIF frame"));
				});
				drawFitted(ctx, img, img.naturalWidth, img.naturalHeight, width, height, background.fit, background.scale, background.offsetX, background.offsetY);
				out.push(canvas.toDataURL("image/jpeg", 0.85));
			}
			return out;
		}
		return extractImageFrames(url, width, height, background.fit, background.scale, background.offsetX, background.offsetY);
	}

	if (background.mediaType == "video" || /\.(mp4|webm|mov|m4v|ogv)$/i.test(background.source)) {
		return extractVideoFrames(
			url,
			width,
			height,
			background.fps,
			background.fit,
			background.scale,
			background.offsetX,
			background.offsetY,
			background.startSec,
			background.endSec,
			hooks,
		);
	}

	return extractImageFrames(url, width, height, background.fit, background.scale, background.offsetX, background.offsetY);
}

const syncGenerations = new Map<string, number>();
const activeBackgroundSpecs = new Map<string, string>();

function backgroundMediaSpecKey(bg: ProfileBackground): string {
	return JSON.stringify({
		enabled: bg.enabled,
		source: bg.source,
		mediaType: bg.mediaType,
		fps: bg.fps,
		fit: bg.fit,
		bezelGapRatio: bg.bezelGapRatio,
		includeEncoders: bg.includeEncoders,
		scale: bg.scale ?? 1,
		offsetX: bg.offsetX ?? 0,
		offsetY: bg.offsetY ?? 0,
		startSec: bg.startSec ?? null,
		endSec: bg.endSec ?? null,
	});
}

export function resolveEffectiveBackground(
	profileBackground: ProfileBackground | null | undefined,
	deviceBackground: ProfileBackground | null | undefined,
): ProfileBackground | null {
	return profileBackground ?? deviceBackground ?? null;
}

export async function syncDeckBackground(
	device: DeviceDescriptor,
	profile: Profile,
	effectiveBackground: ProfileBackground | null,
	onStatus?: (status: BackgroundSyncStatus) => void,
): Promise<void> {
	const gen = (syncGenerations.get(device.id) ?? 0) + 1;
	syncGenerations.set(device.id, gen);

	const bg = effectiveBackground;
	if (!deviceSupportsBackground(device) || !bg || !bg.enabled || !bg.source) {
		activeBackgroundSpecs.delete(device.id);
		onStatus?.({ phase: "idle" });
		await invoke("stop_deck_background", { device: device.id });
		return;
	}

	const keyBgMode = bg.keyBgMode == "tinted" ? "tinted" : "transparent";
	const keyBgOpacity = Math.max(0, Math.min(1, bg.keyBgOpacity ?? 0));
	const blackKeying = Math.max(0, Math.min(64, Math.round(bg.blackKeying ?? 0)));

	const specKey = backgroundMediaSpecKey(bg);
	if (activeBackgroundSpecs.get(device.id) == specKey) {
		try {
			const switched: boolean = await invoke("switch_background_profile", {
				device: device.id,
				profile: profile.id,
			});
			if (syncGenerations.get(device.id) != gen) return;
			if (switched) {
				await invoke("set_background_policy", {
					device: device.id,
					mode: keyBgMode,
					opacity: keyBgOpacity,
					blackKeying,
				});
				onStatus?.({ phase: "ready", done: 1, total: 1 });
				return;
			}
		} catch {}
	}

	const clampedFps = Math.max(1, Math.min(30, Math.round(bg.fps || 10)));
	const bezelGapRatio = bg.bezelGapRatio ?? 0.2;
	const includeEncoders = bg.includeEncoders ?? true;
	const isVideo = bg.mediaType == "video" || /\.(mp4|webm|mov|m4v|ogv)$/i.test(bg.source);
	if (isVideo) {
		onStatus?.({ phase: "extracting", done: 0, total: 1 });
	}

	try {
		const frames = await extractBackgroundFrames(device, bg, {
			isCancelled: () => syncGenerations.get(device.id) != gen,
			onFirstFrame: async (firstFrame) => {
				if (syncGenerations.get(device.id) != gen) return;
				// Immediately paint the first frame on the hardware so playback feels instant while extracting the rest.
				await invoke("upload_background_frames", {
					device: device.id,
					profile: profile.id,
					frames: [firstFrame],
					fps: clampedFps,
					bezelGapRatio,
					includeEncoders,
					keyBgMode,
					keyBgOpacity,
					blackKeying,
				});
			},
			onProgress: (done, total) => {
				if (syncGenerations.get(device.id) != gen) return;
				onStatus?.({ phase: "extracting", done, total });
			},
		});
		if (syncGenerations.get(device.id) != gen) return;
		if (frames.length == 0) {
			activeBackgroundSpecs.delete(device.id);
			onStatus?.({ phase: "idle" });
			await invoke("stop_deck_background", { device: device.id });
			return;
		}
		await invoke("upload_background_frames", {
			device: device.id,
			profile: profile.id,
			frames,
			fps: clampedFps,
			bezelGapRatio,
			includeEncoders,
			keyBgMode,
			keyBgOpacity,
			blackKeying,
		});
		activeBackgroundSpecs.set(device.id, specKey);
		onStatus?.({ phase: "ready", done: frames.length, total: frames.length });
	} catch (error: any) {
		console.error("Failed to synchronize deck background:", error);
		activeBackgroundSpecs.delete(device.id);
		if (syncGenerations.get(device.id) == gen) {
			onStatus?.({ phase: "error", message: String(error?.description ?? error?.message ?? error) });
		}
	}
}
