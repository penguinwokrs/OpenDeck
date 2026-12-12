import { invoke } from "@tauri-apps/api/core";

export type AnimationFrame = {
	/** PNG data URL of the frame. */
	image: string;
	/** Frame display duration in milliseconds. */
	delay: number;
};

const MAX_CACHED = 32;
const cache = new Map<string, Promise<AnimationFrame[] | null>>();

function mayBeAnimated(source: string | null | undefined): source is string {
	if (!source) return false;
	const trimmed = source.trim();
	if (trimmed.startsWith("data:")) return trimmed.slice(5, 14).toLowerCase() == "image/gif";
	return trimmed.split("?")[0].toLowerCase().endsWith(".gif");
}

export function getAnimationFrames(source: string | null | undefined): Promise<AnimationFrame[] | null> {
	if (!mayBeAnimated(source)) return Promise.resolve(null);

	let frames = cache.get(source);
	if (frames) {
		cache.delete(source);
		cache.set(source, frames);
		return frames;
	}

	frames = invoke<AnimationFrame[] | null>("decode_animated_image", { source }).catch((error) => {
		console.error(error);
		return null;
	});
	cache.set(source, frames);
	if (cache.size > MAX_CACHED) cache.delete(cache.keys().next().value!);
	return frames;
}
