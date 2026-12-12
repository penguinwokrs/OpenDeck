<script lang="ts">
	import type { DeviceDescriptor } from "$lib/DeviceInfo";
	import type { Profile, ProfileBackground } from "$lib/Profile";

	import ArrowCounterClockwise from "phosphor-svelte/lib/ArrowCounterClockwise";
	import CheckCircle from "phosphor-svelte/lib/CheckCircle";
	import CircleNotch from "phosphor-svelte/lib/CircleNotch";
	import CloudArrowDown from "phosphor-svelte/lib/CloudArrowDown";
	import CornersOut from "phosphor-svelte/lib/CornersOut";
	import Eye from "phosphor-svelte/lib/Eye";
	import EyeSlash from "phosphor-svelte/lib/EyeSlash";
	import FileArrowUp from "phosphor-svelte/lib/FileArrowUp";
	import FilmStrip from "phosphor-svelte/lib/FilmStrip";
	import FloppyDisk from "phosphor-svelte/lib/FloppyDisk";
	import FrameCorners from "phosphor-svelte/lib/FrameCorners";
	import GridFour from "phosphor-svelte/lib/GridFour";
	import ImageIcon from "phosphor-svelte/lib/Image";
	import Minus from "phosphor-svelte/lib/Minus";
	import Pause from "phosphor-svelte/lib/Pause";
	import Play from "phosphor-svelte/lib/Play";
	import Plus from "phosphor-svelte/lib/Plus";
	import Sliders from "phosphor-svelte/lib/Sliders";
	import Trash from "phosphor-svelte/lib/Trash";
	import WarningCircle from "phosphor-svelte/lib/WarningCircle";
	import X from "phosphor-svelte/lib/X";

	import Popup from "./Popup.svelte";
	import VideoTimelineSlider from "./VideoTimelineSlider.svelte";

	import {
		MAX_EXTRACTED_FRAMES,
		clampBackgroundOffset,
		clampBackgroundScale,
		getBackgroundMediaBoxStyle,
		getBackgroundPreviewUrl,
		resolveVideoTrimRange,
	} from "$lib/deckBackground";
	import { getControlBounds, getDeviceCanvasSize, getExplicitLayout } from "$lib/deviceLayout";
	import { t } from "$lib/i18n";

	import { invoke } from "@tauri-apps/api/core";
	import { open } from "@tauri-apps/plugin-dialog";

	export let show: boolean = false;
	export let device: DeviceDescriptor;
	export let profile: Profile;
	export let deviceBackground: ProfileBackground | null = null;

	type RegisteredBackgroundSource = {
		plugin: string;
		id: string;
		name: string;
		placeholder: string;
		actionLabel: string;
		loadingLabel: string;
		badges: string[];
		icon?: string | null;
		accentColor?: string | null;
	};

	const FPS_PRESETS = [5, 10, 15, 20];

	type BackgroundScope = "device" | "profile";

	let saving = false;
	let scope: BackgroundScope = "device";
	let importedScopes = new Set<BackgroundScope>();
	let importingSource = false;
	let backgroundSources: RegisteredBackgroundSource[] = [];
	let activeSourceKey = "local";
	let sourceInput = "";
	let importedTitle = "";
	let errorMessage = "";
	let showKeyGuides = true;
	let videoPaused = false;
	let previewEl: HTMLDivElement | null = null;
	let previewVideoEl: HTMLVideoElement | null = null;
	let dragging = false;
	let dragPointerId: number | null = null;
	let dragStartX = 0;
	let dragStartY = 0;
	let dragOriginOffsetX = 0;
	let dragOriginOffsetY = 0;

	let draft: ProfileBackground = defaultBackground();
	let loadedProfileKey = "";
	let mediaWidth = 0;
	let mediaHeight = 0;
	let videoDuration = 0;
	let videoCurrentTime = 0;
	let lastMediaUrl = "";

	function defaultBackground(): ProfileBackground {
		return {
			enabled: false,
			source: "",
			mediaType: "image",
			fps: 10,
			fit: "cover",
			bezelGapRatio: 0.2,
			includeEncoders: true,
			scale: 1,
			offsetX: 0,
			offsetY: 0,
			startSec: null,
			endSec: null,
			keyBgMode: "transparent",
			keyBgOpacity: 0,
			blackKeying: 0,
		};
	}

	function loadDraftForScope(targetScope: BackgroundScope) {
		const sourceBg = targetScope == "device" ? deviceBackground : (profile?.background ?? deviceBackground);
		const next = sourceBg ? { ...defaultBackground(), ...sourceBg } : defaultBackground();
		next.scale = clampBackgroundScale(next.scale);
		next.offsetX = clampBackgroundOffset(next.offsetX);
		next.offsetY = clampBackgroundOffset(next.offsetY);
		draft = next;
	}

	function switchScope(nextScope: BackgroundScope) {
		if (scope == nextScope || saving || importingSource) return;
		scope = nextScope;
		videoPaused = false;
		importedTitle = "";
		errorMessage = "";
		loadDraftForScope(nextScope);
	}

	$: {
		const key = `${device?.id}:${profile?.id}:${show}`;
		if (show && profile && key != loadedProfileKey) {
			loadedProfileKey = key;
			importedScopes = new Set();
			videoPaused = false;
			activeSourceKey = "local";
			sourceInput = "";
			importedTitle = "";
			scope = profile.background != null ? "profile" : "device";
			loadDraftForScope(scope);
			errorMessage = "";
			refreshBackgroundSources();
		} else if (!show) {
			loadedProfileKey = "";
		}
	}

	async function refreshBackgroundSources() {
		try {
			const list: RegisteredBackgroundSource[] = await invoke("list_background_sources");
			backgroundSources = Array.isArray(list) ? list : [];
			if (activeSourceKey != "local" && !backgroundSources.some((s) => `${s.plugin}:${s.id}` == activeSourceKey)) {
				activeSourceKey = "local";
			}
		} catch {
			backgroundSources = [];
		}
	}

	$: activeSource = backgroundSources.find((s) => `${s.plugin}:${s.id}` == activeSourceKey) ?? null;

	$: explicitLayout = device ? getExplicitLayout(device) : null;
	$: hasExplicitLayout = Boolean(explicitLayout);
	$: canvasSize = device ? getDeviceCanvasSize(device) : { width: 800, height: 480 };
	$: previewUrl = getBackgroundPreviewUrl(draft.source);
	$: if (previewUrl != lastMediaUrl) {
		lastMediaUrl = previewUrl;
		mediaWidth = 0;
		mediaHeight = 0;
		videoDuration = 0;
		videoCurrentTime = 0;
		videoPaused = false;
	}
	$: isVideoPreview = draft.mediaType == "video" || /\.(mp4|webm|mov|m4v|ogv)$/i.test(draft.source);
	$: isGifPreview = draft.mediaType == "gif" || draft.source.toLowerCase().endsWith(".gif");
	$: mediaBoxStyle = getBackgroundMediaBoxStyle(mediaWidth, mediaHeight, canvasSize.width, canvasSize.height, draft);
	$: clampedFps = Math.max(1, Math.min(30, Math.round(draft.fps || 10)));
	$: maxLoopSeconds = MAX_EXTRACTED_FRAMES / clampedFps;
	$: trimRange = resolveVideoTrimRange(
		videoDuration,
		draft.startSec,
		draft.endSec != null ? Math.min(draft.endSec, (draft.startSec ?? 0) + maxLoopSeconds) : Math.min(videoDuration, (draft.startSec ?? 0) + maxLoopSeconds),
	);
	$: sourceFileName = draft.source ? (draft.source.split(/[/\\]/).pop() ?? draft.source) : "";
	$: mediaKindLabel = !draft.source ? "" : isVideoPreview ? "VIDEO" : isGifPreview ? "GIF" : "IMAGE";
	$: hasTransformChanges = Math.abs((draft.scale ?? 1) - 1) > 0.005 || Math.abs(draft.offsetX ?? 0) > 0.005 || Math.abs(draft.offsetY ?? 0) > 0.005;
	$: hasDeviceDefault = Boolean(deviceBackground?.enabled && deviceBackground?.source);
	$: hasProfileOverride = profile?.background != null;
	$: isInheritingDeviceDefault = scope == "profile" && !hasProfileOverride;
	$: canToggleEnabled = Boolean(draft.source) || (scope == "profile" && hasDeviceDefault);
	$: isDirty = (() => {
		const baselineSource = scope == "device" ? deviceBackground : (profile?.background ?? deviceBackground);
		const saved = baselineSource ? { ...defaultBackground(), ...baselineSource } : defaultBackground();
		return (
			saved.enabled != draft.enabled ||
			saved.source != draft.source ||
			saved.fit != draft.fit ||
			saved.fps != clampedFps ||
			saved.includeEncoders != draft.includeEncoders ||
			Math.abs((saved.bezelGapRatio ?? 0.2) - (draft.bezelGapRatio ?? 0.2)) > 0.005 ||
			Math.abs((saved.scale ?? 1) - (draft.scale ?? 1)) > 0.005 ||
			Math.abs((saved.offsetX ?? 0) - (draft.offsetX ?? 0)) > 0.005 ||
			Math.abs((saved.offsetY ?? 0) - (draft.offsetY ?? 0)) > 0.005 ||
			(saved.startSec ?? null) != (draft.startSec ?? null) ||
			(saved.endSec ?? null) != (draft.endSec ?? null)
		);
	})();

	function formatDurationShort(seconds: number): string {
		const clamped = Math.max(0, Number.isFinite(seconds) ? seconds : 0);
		const mins = Math.floor(clamped / 60);
		const secs = Math.floor(clamped % 60);
		return `${mins}:${String(secs).padStart(2, "0")}`;
	}

	function stepZoom(delta: number) {
		if (!draft.source) return;
		const nextScale = clampBackgroundScale((draft.scale ?? 1) + delta);
		draft = { ...draft, scale: Number(nextScale.toFixed(2)) };
	}

	function handleWindowKeydown(event: KeyboardEvent) {
		if (!show) return;
		const target = event.target as HTMLElement | null;
		const typing = target != null && (target.tagName == "INPUT" || target.tagName == "TEXTAREA" || target.isContentEditable);
		if (event.key == "Escape") {
			event.preventDefault();
			event.stopPropagation();
			if (!saving && !importingSource) closeEditor();
		} else if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() == "s") {
			event.preventDefault();
			if (!saving && !importingSource) save();
		} else if (event.code == "Space" && !typing && isVideoPreview && previewUrl) {
			event.preventDefault();
			toggleVideoPlay();
		}
	}

	function applyFps(nextRaw: number) {
		const nextFps = Math.max(1, Math.min(30, Math.round(nextRaw || 10)));
		if (!isVideoPreview || videoDuration <= 0) {
			draft = { ...draft, fps: nextFps };
			return;
		}
		const nextMaxSpan = Math.min(videoDuration, MAX_EXTRACTED_FRAMES / nextFps);
		const curStart = draft.startSec ?? 0;
		const nextStart = Number(Math.max(0, Math.min(videoDuration - nextMaxSpan, curStart)).toFixed(1));
		const nextEnd = Number(Math.min(videoDuration, nextStart + nextMaxSpan).toFixed(1));
		draft = {
			...draft,
			fps: nextFps,
			startSec: nextStart <= 0 ? null : nextStart,
			endSec: nextEnd >= videoDuration - 0.05 ? null : nextEnd,
		};
		if (previewVideoEl && (previewVideoEl.currentTime < nextStart || previewVideoEl.currentTime >= nextEnd)) {
			previewVideoEl.currentTime = nextStart;
			videoCurrentTime = nextStart;
		}
	}

	function handleFpsInput(event: Event) {
		applyFps(Number((event.currentTarget as HTMLInputElement).value));
	}

	function detectMediaType(filePath: string): "video" | "gif" | "image" {
		const lower = filePath.toLowerCase();
		if (/\.(mp4|webm|mov|m4v|ogv)$/.test(lower)) return "video";
		if (lower.endsWith(".gif")) return "gif";
		return "image";
	}

	async function chooseMedia() {
		if (!device || !profile || saving) return;
		errorMessage = "";
		try {
			const selected = await open({
				multiple: false,
				filters: [
					{
						name: "Background Media",
						extensions: ["mp4", "webm", "mov", "m4v", "ogv", "gif", "png", "jpg", "jpeg", "webp", "bmp"],
					},
				],
			});
			if (!selected || Array.isArray(selected)) return;

			saving = true;
			const savedPath: string = await invoke("import_background_asset", {
				device: device.id,
				profile: scope == "profile" ? profile.id : null,
				sourcePath: selected,
			});
			importedScopes.add(scope);
			importedTitle = "";
			draft = {
				...draft,
				enabled: true,
				source: savedPath,
				mediaType: detectMediaType(savedPath),
				scale: 1,
				offsetX: 0,
				offsetY: 0,
				startSec: null,
				endSec: null,
			};
		} catch (error: any) {
			errorMessage = String(error?.description ?? error?.message ?? error);
		} finally {
			saving = false;
		}
	}

	function sourceTabClasses(source: RegisteredBackgroundSource, selected: boolean): string {
		if (!selected) return "text-neutral-400 hover:text-neutral-200";
		if (source.accentColor == "red") return "bg-red-500/20 text-red-200 border border-red-500/35";
		if (source.accentColor == "emerald") return "bg-emerald-500/20 text-emerald-200 border border-emerald-500/35";
		return "bg-blue-500/20 text-blue-200 border border-blue-500/35";
	}

	function sourceButtonClasses(source: RegisteredBackgroundSource): string {
		if (source.accentColor == "red") {
			return "bg-red-600 hover:bg-red-500 text-white shadow-[0_3px_12px_rgba(220,38,38,0.35)]";
		}
		if (source.accentColor == "emerald") {
			return "bg-emerald-600 hover:bg-emerald-500 text-white shadow-[0_3px_12px_rgba(16,185,129,0.35)]";
		}
		return "bg-blue-600 hover:bg-blue-500 text-white shadow-[0_3px_12px_rgba(37,99,235,0.35)]";
	}

	function sourceShimmerClasses(source: RegisteredBackgroundSource): string {
		if (source.accentColor == "red") return "from-red-500 via-rose-400 to-red-500";
		if (source.accentColor == "emerald") return "from-emerald-500 via-teal-400 to-emerald-500";
		return "from-blue-500 via-cyan-400 to-blue-500";
	}

	async function importFromActiveSource() {
		if (!device || !profile || !activeSource || saving || importingSource) return;
		const input = sourceInput.trim();
		if (!input) return;
		errorMessage = "";
		importedTitle = "";
		importingSource = true;
		try {
			const imported: { path: string; title?: string | null; mediaType?: string | null; duration?: number | null } = await invoke(
				"import_background_from_source",
				{
					device: device.id,
					profile: scope == "profile" ? profile.id : null,
					plugin: activeSource.plugin,
					sourceId: activeSource.id,
					input,
				},
			);
			importedScopes.add(scope);
			importedTitle = imported.title ?? "";
			const resolvedMediaType =
				imported.mediaType == "video" || imported.mediaType == "gif" || imported.mediaType == "image" ? imported.mediaType : detectMediaType(imported.path);
			draft = {
				...draft,
				enabled: true,
				source: imported.path,
				mediaType: resolvedMediaType,
				scale: 1,
				offsetX: 0,
				offsetY: 0,
				startSec: null,
				endSec: null,
			};
		} catch (error: any) {
			errorMessage = String(error?.description ?? error?.message ?? error);
		} finally {
			importingSource = false;
		}
	}

	function handlePreviewImageLoad(event: Event) {
		const img = event.currentTarget as HTMLImageElement;
		mediaWidth = img.naturalWidth;
		mediaHeight = img.naturalHeight;
	}

	function handlePreviewVideoMetadata(event: Event) {
		const video = event.currentTarget as HTMLVideoElement;
		mediaWidth = video.videoWidth;
		mediaHeight = video.videoHeight;
		videoDuration = Number.isFinite(video.duration) && video.duration > 0 ? video.duration : 0;
		errorMessage = "";
		if (videoDuration > 0) {
			const start = draft.startSec ?? 0;
			const defaultEnd = Math.min(videoDuration, start + maxLoopSeconds);
			if (draft.endSec == null && videoDuration > maxLoopSeconds + 0.05) {
				draft = { ...draft, endSec: Number(defaultEnd.toFixed(1)) };
			}
			const range = resolveVideoTrimRange(videoDuration, draft.startSec, draft.endSec ?? defaultEnd);
			if (video.currentTime < range.start || video.currentTime >= range.end) {
				video.currentTime = range.start;
			}
			videoCurrentTime = video.currentTime;
		}
	}

	function handlePreviewVideoTimeUpdate(event: Event) {
		if (videoDuration <= 0) return;
		const video = event.currentTarget as HTMLVideoElement;
		const range = trimRange;
		if (video.currentTime < range.start - 0.05 || video.currentTime >= range.end) {
			video.currentTime = range.start;
		}
		videoCurrentTime = video.currentTime;
	}

	function toggleVideoPlay() {
		if (!previewVideoEl) return;
		if (previewVideoEl.paused) {
			previewVideoEl.play().catch(() => {});
			videoPaused = false;
		} else {
			previewVideoEl.pause();
			videoPaused = true;
		}
	}

	function handleTimelineChange(nextStart: number, nextEnd: number, seekTo: number) {
		if (videoDuration <= 0) return;
		draft = {
			...draft,
			startSec: nextStart <= 0 ? null : Number(nextStart.toFixed(1)),
			endSec: nextEnd >= videoDuration - 0.05 ? null : Number(nextEnd.toFixed(1)),
		};
		if (previewVideoEl) {
			previewVideoEl.currentTime = seekTo;
			videoCurrentTime = seekTo;
		}
	}

	function resetTransform() {
		draft = {
			...draft,
			scale: 1,
			offsetX: 0,
			offsetY: 0,
		};
	}

	function handlePreviewPointerDown(event: PointerEvent) {
		if (!previewEl || event.button != 0) return;
		dragging = true;
		dragPointerId = event.pointerId;
		dragStartX = event.clientX;
		dragStartY = event.clientY;
		dragOriginOffsetX = clampBackgroundOffset(draft.offsetX);
		dragOriginOffsetY = clampBackgroundOffset(draft.offsetY);
		previewEl.setPointerCapture(event.pointerId);
	}

	function handlePreviewPointerMove(event: PointerEvent) {
		if (!dragging || dragPointerId != event.pointerId || !previewEl) return;
		const rect = previewEl.getBoundingClientRect();
		if (rect.width <= 0 || rect.height <= 0) return;
		const dx = (event.clientX - dragStartX) / rect.width;
		const dy = (event.clientY - dragStartY) / rect.height;
		draft = {
			...draft,
			offsetX: Number(clampBackgroundOffset(dragOriginOffsetX + dx).toFixed(3)),
			offsetY: Number(clampBackgroundOffset(dragOriginOffsetY + dy).toFixed(3)),
		};
	}

	function handlePreviewPointerUp(event: PointerEvent) {
		if (dragPointerId != event.pointerId) return;
		dragging = false;
		dragPointerId = null;
		if (previewEl?.hasPointerCapture(event.pointerId)) {
			previewEl.releasePointerCapture(event.pointerId);
		}
	}

	function handlePreviewWheel(event: WheelEvent) {
		const delta = event.deltaY < 0 ? 0.08 : -0.08;
		const nextScale = clampBackgroundScale((draft.scale ?? 1) + delta);
		draft = {
			...draft,
			scale: Number(nextScale.toFixed(2)),
		};
	}

	function toggleEnabled() {
		if (!canToggleEnabled) return;
		if (!draft.enabled && !draft.source && scope == "profile" && deviceBackground?.source) {
			const next = { ...defaultBackground(), ...deviceBackground, enabled: true };
			next.scale = clampBackgroundScale(next.scale);
			next.offsetX = clampBackgroundOffset(next.offsetX);
			next.offsetY = clampBackgroundOffset(next.offsetY);
			draft = next;
			return;
		}
		draft = { ...draft, enabled: !draft.enabled };
	}

	async function save() {
		if (!device || !profile) return;
		if (scope == "profile" && !hasProfileOverride && !isDirty) {
			show = false;
			return;
		}
		saving = true;
		errorMessage = "";
		try {
			const trimmed = isVideoPreview && videoDuration > 0 ? trimRange : null;
			const isProfileDisableOverride = scope == "profile" && !draft.enabled && (!draft.source || draft.source == deviceBackground?.source);
			const payload: ProfileBackground | null = isProfileDisableOverride
				? { ...defaultBackground(), enabled: false, source: "" }
				: draft.source
					? {
							...draft,
							fps: clampedFps,
							scale: clampBackgroundScale(draft.scale),
							offsetX: clampBackgroundOffset(draft.offsetX),
							offsetY: clampBackgroundOffset(draft.offsetY),
							startSec: trimmed && trimmed.start > 0 ? Number(trimmed.start.toFixed(2)) : null,
							endSec: trimmed && trimmed.end < videoDuration - 0.05 ? Number(trimmed.end.toFixed(2)) : null,
						}
					: null;
			if (scope == "device") {
				await invoke("set_device_background", {
					device: device.id,
					background: payload,
				});
				deviceBackground = payload;
			} else {
				await invoke("set_profile_background", {
					device: device.id,
					profile: profile.id,
					background: payload,
				});
				profile = { ...profile, background: payload };
			}
			importedScopes.delete(scope);
			show = false;
		} catch (error: any) {
			errorMessage = String(error?.description ?? error?.message ?? error);
		} finally {
			saving = false;
		}
	}

	async function clearBackground() {
		if (!device || !profile) return;
		saving = true;
		errorMessage = "";
		try {
			if (scope == "device") {
				await invoke("set_device_background", {
					device: device.id,
					background: null,
				});
				deviceBackground = null;
				draft = defaultBackground();
			} else {
				await invoke("set_profile_background", {
					device: device.id,
					profile: profile.id,
					background: null,
				});
				profile = { ...profile, background: null };
				loadDraftForScope("profile");
			}
			importedScopes.delete(scope);
			show = false;
		} catch (error: any) {
			errorMessage = String(error?.description ?? error?.message ?? error);
		} finally {
			saving = false;
		}
	}

	async function closeEditor() {
		show = false;
		if (importedScopes.size > 0 && device && profile) {
			const scopesToClean = [...importedScopes];
			importedScopes = new Set();
			for (const targetScope of scopesToClean) {
				try {
					await invoke("cleanup_unused_background_assets", {
						device: device.id,
						profile: targetScope == "profile" ? profile.id : null,
					});
				} catch {}
			}
		}
	}
</script>

<svelte:window on:keydown={handleWindowKeydown} />

<Popup {show} label={$t("profile_background.title")}>
	<!-- Sticky header -->
	<div slot="header" class="flex items-center justify-between pb-3.5 mb-4 border-b border-neutral-700/80">
		<div class="flex items-center space-x-3 min-w-0">
			<div
				class="w-9 h-9 rounded-xl bg-gradient-to-br from-blue-500/25 to-indigo-500/20 border border-blue-400/35 shadow-inner flex items-center justify-center text-blue-300 shrink-0"
			>
				{#if isVideoPreview}
					<FilmStrip size={19} />
				{:else}
					<ImageIcon size={19} />
				{/if}
			</div>
			<div class="min-w-0">
				<div class="flex items-center space-x-2">
					<h2 class="text-base font-semibold tracking-tight text-neutral-100 truncate">{$t("profile_background.title")}</h2>
					{#if mediaKindLabel}
						<span class="px-1.5 py-0.5 text-[10px] font-semibold tracking-wider rounded-md bg-blue-500/15 border border-blue-400/30 text-blue-200">
							{mediaKindLabel}
						</span>
					{/if}
				</div>
				<p class="text-xs text-neutral-400 truncate">
					{device.name} · {scope == "device" ? $t("profile_background.scope_device") : profile?.id}
				</p>
			</div>
		</div>

		<div class="flex items-center space-x-3 shrink-0">
			<label
				class="flex items-center space-x-2.5 px-2.5 py-1 rounded-full bg-neutral-900/70 border border-neutral-700/80 cursor-pointer"
				class:opacity-50={!canToggleEnabled}
			>
				<span class="text-xs font-medium text-neutral-300">{$t("profile_background.enabled")}</span>
				<button
					type="button"
					role="switch"
					aria-checked={draft.enabled}
					disabled={!canToggleEnabled}
					on:click={toggleEnabled}
					class="relative inline-flex h-5 w-9 items-center rounded-full transition-colors focus:outline-none"
					class:bg-blue-500={draft.enabled && draft.source}
					class:bg-neutral-600={!draft.enabled || !draft.source}
				>
					<span
						class={`inline-block h-3.5 w-3.5 transform rounded-full bg-white shadow transition-transform ${draft.enabled && draft.source ? "translate-x-4" : "translate-x-1"}`}
					></span>
				</button>
			</label>

			<button
				type="button"
				class="p-1.5 rounded-lg text-neutral-400 hover:text-neutral-100 hover:bg-neutral-700/80 transition-colors"
				on:click={closeEditor}
				disabled={saving || importingSource}
				aria-label={$t("settings.close")}
			>
				<X size={18} />
			</button>
		</div>
	</div>

	<!-- Main responsive studio body -->
	<div class="grid grid-cols-1 lg:grid-cols-[1.4fr_1fr] gap-5 text-neutral-200 pb-2">
		<!-- Left column: Hardware Bezel Preview Stage + Video Timeline -->
		<div class="space-y-3.5 min-w-0">
			{#if previewUrl}
				<div
					class="p-3 rounded-2xl bg-gradient-to-b from-neutral-900 via-neutral-950 to-black border border-neutral-700/80 shadow-[0_14px_36px_rgba(0,0,0,0.45)] ring-1 ring-white/5 space-y-2.5"
				>
					<div
						bind:this={previewEl}
						role="application"
						aria-label="Deck background framing canvas"
						class="studio-checkerboard relative mx-auto w-full rounded-xl overflow-hidden border border-neutral-700/90 shadow-inner select-none touch-none"
						class:cursor-grab={!dragging}
						class:cursor-grabbing={dragging}
						style={`aspect-ratio: ${canvasSize.width} / ${canvasSize.height};`}
						on:pointerdown={handlePreviewPointerDown}
						on:pointermove={handlePreviewPointerMove}
						on:pointerup={handlePreviewPointerUp}
						on:pointercancel={handlePreviewPointerUp}
						on:dblclick={resetTransform}
						on:wheel|preventDefault={handlePreviewWheel}
					>
						{#if isVideoPreview}
							<video
								bind:this={previewVideoEl}
								src={previewUrl}
								crossorigin="anonymous"
								class="absolute pointer-events-none"
								class:object-cover={mediaWidth == 0 && draft.fit != "contain"}
								class:object-contain={mediaWidth == 0 && draft.fit == "contain"}
								style={mediaBoxStyle}
								on:loadedmetadata={handlePreviewVideoMetadata}
								on:timeupdate={handlePreviewVideoTimeUpdate}
								on:error={() => {
									errorMessage = "Failed to load video preview (try H.264 MP4 or WebM).";
								}}
								autoplay
								loop
								muted
								playsinline
							/>
						{:else}
							<img
								src={previewUrl}
								crossorigin="anonymous"
								alt={$t("profile_background.preview")}
								class="absolute pointer-events-none"
								class:object-cover={mediaWidth == 0 && draft.fit != "contain"}
								class:object-contain={mediaWidth == 0 && draft.fit == "contain"}
								style={mediaBoxStyle}
								on:load={handlePreviewImageLoad}
								draggable="false"
							/>
						{/if}

						{#if explicitLayout && showKeyGuides}
							<div class="absolute inset-0 pointer-events-none">
								{#each explicitLayout.controls as control}
									{#if control.controller != "Encoder" || draft.includeEncoders}
										{@const b = getControlBounds(control)}
										<div
											class="absolute border border-white/55 bg-black/15 shadow-[inset_0_0_0_1px_rgba(0,0,0,0.4)] flex items-end justify-end p-1"
											class:rounded-full={control.shape == "circle"}
											class:rounded-lg={control.shape != "circle" && control.controller != "Encoder"}
											style={`left: ${(b.x / explicitLayout.canvas.width) * 100}%; top: ${(b.y / explicitLayout.canvas.height) * 100}%; width: ${(b.width / explicitLayout.canvas.width) * 100}%; height: ${(b.height / explicitLayout.canvas.height) * 100}%;`}
										>
											{#if control.controller == "Keypad"}
												<span class="px-1 rounded bg-black/45 text-[9px] font-medium text-white/75 tabular-nums leading-tight">
													{control.position + 1}
												</span>
											{/if}
										</div>
									{/if}
								{/each}
							</div>
						{/if}

						<!-- Floating glassmorphic stage HUD -->
						<div
							class={`absolute top-2.5 right-2.5 flex items-center space-x-1 p-1 rounded-xl bg-black/70 backdrop-blur-md border border-white/15 shadow-lg transition-opacity ${
								dragging ? "opacity-25" : "opacity-100"
							}`}
							on:pointerdown|stopPropagation
						>
							{#if isVideoPreview}
								<button
									type="button"
									class="p-1.5 rounded-lg text-neutral-100 hover:bg-white/15 transition-colors"
									on:click={toggleVideoPlay}
									title={videoPaused ? $t("profile_background.play") : $t("profile_background.pause")}
								>
									{#if videoPaused}
										<Play size={13} weight="fill" />
									{:else}
										<Pause size={13} weight="fill" />
									{/if}
								</button>
								<div class="w-px h-4 bg-white/15"></div>
							{/if}

							<button
								type="button"
								class="p-1.5 rounded-lg text-neutral-200 hover:bg-white/15 transition-colors"
								on:click={() => stepZoom(-0.1)}
								title="Zoom out"
								aria-label="Zoom out"
							>
								<Minus size={12} />
							</button>
							<button
								type="button"
								class="px-1.5 py-0.5 rounded-md text-[11px] font-medium text-neutral-100 hover:bg-white/15 tabular-nums transition-colors"
								on:click={resetTransform}
								title={$t("profile_background.reset_transform")}
							>
								{Math.round((draft.scale ?? 1) * 100)}%
							</button>
							<button
								type="button"
								class="p-1.5 rounded-lg text-neutral-200 hover:bg-white/15 transition-colors"
								on:click={() => stepZoom(0.1)}
								title="Zoom in"
								aria-label="Zoom in"
							>
								<Plus size={12} />
							</button>

							{#if explicitLayout}
								<div class="w-px h-4 bg-white/15"></div>
								<button
									type="button"
									class={`p-1.5 rounded-lg transition-colors ${showKeyGuides ? "text-blue-300 bg-blue-500/25" : "text-neutral-300 hover:bg-white/15"}`}
									on:click={() => (showKeyGuides = !showKeyGuides)}
									title={$t("profile_background.toggle_guides")}
								>
									{#if showKeyGuides}
										<Eye size={13} />
									{:else}
										<EyeSlash size={13} />
									{/if}
								</button>
							{/if}
						</div>

						<!-- Canvas resolution badge -->
						<div
							class={`absolute bottom-2.5 left-2.5 px-2 py-0.5 rounded-lg bg-black/70 backdrop-blur-md border border-white/10 text-[10px] text-neutral-300 tabular-nums pointer-events-none transition-opacity ${
								dragging ? "opacity-25" : "opacity-100"
							}`}
						>
							{canvasSize.width}×{canvasSize.height}
							{#if mediaWidth > 0 && mediaHeight > 0}
								· Source {mediaWidth}×{mediaHeight}
							{/if}
						</div>
					</div>

					<p class="text-[11px] text-neutral-400 text-center">{$t("profile_background.drag_hint")}</p>
				</div>

				{#if isVideoPreview && videoDuration > 0}
					<VideoTimelineSlider
						duration={videoDuration}
						startSec={trimRange.start}
						endSec={trimRange.end}
						maxSpan={maxLoopSeconds}
						fps={clampedFps}
						currentTime={videoCurrentTime}
						paused={videoPaused}
						onTogglePlay={toggleVideoPlay}
						onChange={handleTimelineChange}
					/>
				{/if}
			{:else}
				<!-- Empty hardware stage -->
				<div
					class="p-3 rounded-2xl bg-gradient-to-b from-neutral-900 via-neutral-950 to-black border border-neutral-700/80 shadow-[0_14px_36px_rgba(0,0,0,0.45)] ring-1 ring-white/5"
				>
					<button
						type="button"
						class="group w-full flex flex-col items-center justify-center space-y-3.5 p-6 rounded-xl bg-neutral-950/90 hover:bg-neutral-900/90 border-2 border-dashed border-neutral-700 hover:border-blue-500/70 transition-all cursor-pointer"
						style={`aspect-ratio: ${canvasSize.width} / ${canvasSize.height};`}
						on:click={chooseMedia}
						disabled={saving}
					>
						<div
							class="w-14 h-14 rounded-2xl bg-gradient-to-br from-blue-500/20 to-indigo-500/15 border border-blue-400/30 group-hover:scale-105 transition-transform flex items-center justify-center text-blue-300 shadow-lg"
						>
							<FileArrowUp size={28} />
						</div>
						<div class="text-center space-y-1.5">
							<p class="text-sm font-semibold text-neutral-100">{$t("profile_background.choose_media")}</p>
							<div class="flex items-center justify-center flex-wrap gap-1.5">
								{#each ["MP4", "WebM", "GIF", "PNG", "JPG"] as fmt}
									<span class="px-1.5 py-0.5 text-[10px] font-medium rounded bg-neutral-800/90 border border-neutral-700 text-neutral-400">
										{fmt}
									</span>
								{/each}
							</div>
							<p class="text-[11px] text-neutral-500 tabular-nums">{device.name} · {canvasSize.width}×{canvasSize.height}</p>
						</div>
					</button>
				</div>
			{/if}
		</div>

		<!-- Right column: Grouped Inspector Cards -->
		<div class="space-y-3.5 min-w-0">
			<!-- Scope Selector: All Profiles (Device Default) vs This Profile Override -->
			<div class="p-3 bg-neutral-900/75 border border-neutral-700/80 rounded-2xl shadow-sm space-y-2">
				<div class="grid grid-cols-2 p-1 bg-neutral-950 border border-neutral-800 rounded-xl text-xs gap-1">
					<button
						type="button"
						class={`flex items-center justify-center space-x-1.5 py-1.5 px-2 rounded-lg font-medium transition-all ${
							scope == "device" ? "bg-blue-600 text-white shadow-sm" : "text-neutral-400 hover:text-neutral-200 hover:bg-neutral-800/70"
						}`}
						on:click={() => switchScope("device")}
						disabled={saving || importingSource}
					>
						<span>{$t("profile_background.scope_device")}</span>
						{#if hasDeviceDefault}
							<span class={`w-1.5 h-1.5 rounded-full ${scope == "device" ? "bg-emerald-300" : "bg-emerald-400/80"}`}></span>
						{/if}
					</button>
					<button
						type="button"
						class={`flex items-center justify-center space-x-1.5 py-1.5 px-2 rounded-lg font-medium transition-all ${
							scope == "profile" ? "bg-blue-600 text-white shadow-sm" : "text-neutral-400 hover:text-neutral-200 hover:bg-neutral-800/70"
						}`}
						on:click={() => switchScope("profile")}
						disabled={saving || importingSource}
					>
						<span class="truncate">{$t("profile_background.scope_profile")}</span>
						{#if hasProfileOverride}
							<span class={`w-1.5 h-1.5 rounded-full shrink-0 ${scope == "profile" ? "bg-amber-300" : "bg-amber-400/80"}`}></span>
						{/if}
					</button>
				</div>
				<p class="text-[11px] text-neutral-400 px-1 leading-snug">
					{#if scope == "device"}
						{$t("profile_background.scope_device_hint")}
					{:else if isInheritingDeviceDefault}
						{$t("profile_background.scope_profile_inheriting")}
					{:else}
						{$t("profile_background.scope_profile_override", { profile: profile?.id ?? "" })}
					{/if}
				</p>
			</div>

			<!-- Card 1: Media Source (Local File + optional plugin BackgroundSources) -->
			<div class="p-3.5 bg-neutral-900/75 border border-neutral-700/80 rounded-2xl shadow-sm space-y-3">
				<div class="flex items-center justify-between gap-2 flex-wrap">
					<div class="flex items-center space-x-1.5 text-[11px] font-semibold uppercase tracking-wider text-neutral-400">
						<ImageIcon size={14} class="text-blue-400" />
						<span>{$t("profile_background.section_source")}</span>
					</div>

					{#if backgroundSources.length > 0}
						<div class="flex items-center flex-wrap p-0.5 bg-neutral-950 border border-neutral-800 rounded-lg text-[11px] gap-0.5">
							<button
								type="button"
								class={`flex items-center justify-center space-x-1 px-2.5 py-1 rounded-md font-medium transition-all ${
									activeSourceKey == "local" ? "bg-neutral-800 text-neutral-100 shadow-sm" : "text-neutral-400 hover:text-neutral-200"
								}`}
								on:click={() => (activeSourceKey = "local")}
								disabled={importingSource}
							>
								<FileArrowUp size={12} />
								<span>{$t("profile_background.source_local")}</span>
							</button>
							{#each backgroundSources as src (`${src.plugin}:${src.id}`)}
								{@const srcKey = `${src.plugin}:${src.id}`}
								{@const iconUrl = src.icon ? getBackgroundPreviewUrl(src.icon) : ""}
								<button
									type="button"
									class={`flex items-center justify-center space-x-1 px-2.5 py-1 rounded-md font-medium transition-all ${sourceTabClasses(src, activeSourceKey == srcKey)}`}
									on:click={() => {
										activeSourceKey = srcKey;
										errorMessage = "";
									}}
									disabled={saving || importingSource}
								>
									{#if iconUrl}
										<img src={iconUrl} alt="" class="w-3.5 h-3.5 object-contain shrink-0" />
									{:else}
										<CloudArrowDown size={12} />
									{/if}
									<span>{src.name}</span>
								</button>
							{/each}
						</div>
					{/if}
				</div>

				{#if !activeSource}
					<button
						type="button"
						class="w-full flex items-center justify-center space-x-2 px-3 py-2.5 text-xs font-medium bg-neutral-800 hover:bg-neutral-700 hover:border-blue-500/60 border border-neutral-600/80 rounded-xl text-neutral-100 transition-colors disabled:opacity-50"
						on:click={chooseMedia}
						disabled={saving || importingSource}
					>
						<FileArrowUp size={15} class="text-blue-300" />
						<span>{$t("profile_background.choose_media")}</span>
					</button>
				{:else}
					<div class="space-y-2.5">
						<div class="flex items-center space-x-1.5">
							<div class="relative grow min-w-0">
								<input
									type="text"
									bind:value={sourceInput}
									placeholder={activeSource.placeholder || $t("profile_background.source_placeholder")}
									class="w-full pl-3 pr-7 py-2 text-xs bg-neutral-950 border border-neutral-700 focus:border-blue-400/80 rounded-xl text-neutral-100 placeholder-neutral-500 focus:outline-none transition-colors"
									disabled={saving || importingSource}
									on:keydown={(event) => {
										if (event.key == "Enter") importFromActiveSource();
									}}
								/>
								{#if sourceInput && !importingSource}
									<button
										type="button"
										class="absolute right-2 top-1/2 -translate-y-1/2 p-0.5 rounded text-neutral-500 hover:text-neutral-200 transition-colors"
										on:click={() => (sourceInput = "")}
										aria-label="Clear"
									>
										<X size={12} />
									</button>
								{/if}
							</div>
							<button
								type="button"
								class={`flex items-center space-x-1.5 px-3 py-2 text-xs font-semibold rounded-xl shrink-0 transition-all disabled:opacity-45 disabled:shadow-none ${sourceButtonClasses(activeSource)}`}
								on:click={importFromActiveSource}
								disabled={saving || importingSource || !sourceInput.trim()}
							>
								{#if importingSource}
									<CircleNotch size={14} class="animate-spin" />
									<span>{$t("profile_background.source_importing")}</span>
								{:else}
									<CloudArrowDown size={14} />
									<span>{activeSource.actionLabel || $t("profile_background.source_import")}</span>
								{/if}
							</button>
						</div>

						{#if importingSource}
							<div class="space-y-1.5 px-2.5 py-2 rounded-xl bg-neutral-950/90 border border-neutral-700/80">
								<div class="flex items-center justify-between text-[11px] text-neutral-300">
									<span>{activeSource.loadingLabel || $t("profile_background.source_importing")}</span>
									<span class="text-[10px] text-neutral-500">{activeSource.name}</span>
								</div>
								<div class="h-1.5 w-full bg-neutral-800 rounded-full overflow-hidden">
									<div class={`studio-shimmer-bar h-full bg-gradient-to-r ${sourceShimmerClasses(activeSource)} rounded-full`}></div>
								</div>
							</div>
						{:else if activeSource.badges && activeSource.badges.length > 0}
							<div class="flex items-center flex-wrap gap-1.5 text-[10px] text-neutral-400">
								{#each activeSource.badges as badge}
									<span class="px-1.5 py-0.5 rounded bg-neutral-950 border border-neutral-800">{badge}</span>
								{/each}
							</div>
						{/if}

						{#if importedTitle}
							<div class="flex items-center space-x-1.5 px-2.5 py-1.5 rounded-xl bg-emerald-500/10 border border-emerald-500/25 text-[11px] text-emerald-300">
								<CheckCircle size={13} weight="fill" class="shrink-0 text-emerald-400" />
								<span class="truncate" title={importedTitle}>{importedTitle}</span>
							</div>
						{/if}
					</div>
				{/if}

				{#if sourceFileName}
					<div class="flex items-center justify-between gap-2 px-3 py-2 rounded-xl bg-neutral-950/80 border border-neutral-800 text-xs">
						<div class="flex items-center space-x-2 min-w-0">
							{#if isVideoPreview}
								<FilmStrip size={14} class="text-blue-400 shrink-0" />
							{:else}
								<ImageIcon size={14} class="text-emerald-400 shrink-0" />
							{/if}
							<span class="text-neutral-200 truncate" title={draft.source}>{sourceFileName}</span>
						</div>
						<div class="flex items-center space-x-1.5 text-[10px] text-neutral-500 tabular-nums shrink-0">
							{#if mediaWidth > 0 && mediaHeight > 0}
								<span>{mediaWidth}×{mediaHeight}</span>
							{/if}
							{#if isVideoPreview && videoDuration > 0}
								<span>· {formatDurationShort(videoDuration)}</span>
							{/if}
						</div>
					</div>
				{/if}
			</div>

			<!-- Card 2: Framing & Transform -->
			<div class="p-3.5 bg-neutral-900/75 border border-neutral-700/80 rounded-2xl shadow-sm space-y-3.5" class:opacity-50={!draft.source}>
				<div class="flex items-center justify-between">
					<div class="flex items-center space-x-1.5 text-[11px] font-semibold uppercase tracking-wider text-neutral-400">
						<Sliders size={14} class="text-blue-400" />
						<span>{$t("profile_background.section_framing")}</span>
					</div>
					<button
						type="button"
						class={`flex items-center space-x-1 px-2 py-0.5 rounded-md text-[11px] transition-colors ${
							hasTransformChanges ? "text-blue-300 bg-blue-500/15 hover:bg-blue-500/25 border border-blue-500/35" : "text-neutral-500 hover:text-neutral-300"
						}`}
						on:click={resetTransform}
						disabled={!draft.source}
					>
						<ArrowCounterClockwise size={11} />
						<span>{$t("profile_background.reset_transform")}</span>
					</button>
				</div>

				<!-- Fill (Cover) / Fit (Contain) segmented control -->
				<div class="grid grid-cols-2 p-1 bg-neutral-950 border border-neutral-800 rounded-xl text-xs gap-1">
					<button
						type="button"
						class={`flex items-center justify-center space-x-1.5 py-1.5 rounded-lg font-medium transition-all ${
							draft.fit != "contain" ? "bg-blue-600 text-white shadow-sm" : "text-neutral-400 hover:text-neutral-200 hover:bg-neutral-800/60"
						}`}
						on:click={() => (draft = { ...draft, fit: "cover" })}
						disabled={!draft.source}
					>
						<CornersOut size={13} />
						<span>{$t("profile_background.fit.cover")}</span>
					</button>
					<button
						type="button"
						class={`flex items-center justify-center space-x-1.5 py-1.5 rounded-lg font-medium transition-all ${
							draft.fit == "contain" ? "bg-blue-600 text-white shadow-sm" : "text-neutral-400 hover:text-neutral-200 hover:bg-neutral-800/60"
						}`}
						on:click={() => (draft = { ...draft, fit: "contain" })}
						disabled={!draft.source}
					>
						<FrameCorners size={13} />
						<span>{$t("profile_background.fit.contain")}</span>
					</button>
				</div>

				<div class="space-y-3">
					<label class="block space-y-1.5">
						<div class="flex items-center justify-between text-xs">
							<span class="text-neutral-300">{$t("profile_background.zoom")}</span>
							<button
								type="button"
								class="px-1.5 py-0.5 rounded bg-neutral-800/90 hover:bg-neutral-700 text-[11px] text-neutral-300 tabular-nums transition-colors"
								on:click={() => (draft = { ...draft, scale: 1 })}
								disabled={!draft.source}
								title="Reset zoom to 100%"
							>
								{Math.round((draft.scale ?? 1) * 100)}%
							</button>
						</div>
						<input
							type="range"
							class="studio-slider w-full"
							min="0.5"
							max="3"
							step="0.05"
							bind:value={draft.scale}
							on:dblclick={() => (draft = { ...draft, scale: 1 })}
							disabled={!draft.source}
						/>
					</label>

					<div class="grid grid-cols-2 gap-3">
						<label class="block space-y-1.5">
							<div class="flex items-center justify-between text-xs">
								<span class="text-neutral-300">{$t("profile_background.offset_x")}</span>
								<button
									type="button"
									class="px-1.5 py-0.5 rounded bg-neutral-800/90 hover:bg-neutral-700 text-[11px] text-neutral-300 tabular-nums transition-colors"
									on:click={() => (draft = { ...draft, offsetX: 0 })}
									disabled={!draft.source}
									title="Center X"
								>
									{Math.round((draft.offsetX ?? 0) * 100)}%
								</button>
							</div>
							<input
								type="range"
								class="studio-slider w-full"
								min="-1"
								max="1"
								step="0.01"
								bind:value={draft.offsetX}
								on:dblclick={() => (draft = { ...draft, offsetX: 0 })}
								disabled={!draft.source}
							/>
						</label>

						<label class="block space-y-1.5">
							<div class="flex items-center justify-between text-xs">
								<span class="text-neutral-300">{$t("profile_background.offset_y")}</span>
								<button
									type="button"
									class="px-1.5 py-0.5 rounded bg-neutral-800/90 hover:bg-neutral-700 text-[11px] text-neutral-300 tabular-nums transition-colors"
									on:click={() => (draft = { ...draft, offsetY: 0 })}
									disabled={!draft.source}
									title="Center Y"
								>
									{Math.round((draft.offsetY ?? 0) * 100)}%
								</button>
							</div>
							<input
								type="range"
								class="studio-slider w-full"
								min="-1"
								max="1"
								step="0.01"
								bind:value={draft.offsetY}
								on:dblclick={() => (draft = { ...draft, offsetY: 0 })}
								disabled={!draft.source}
							/>
						</label>
					</div>
				</div>
			</div>

			<!-- Card 3: Playback & Device Mapping -->
			<div class="p-3.5 bg-neutral-900/75 border border-neutral-700/80 rounded-2xl shadow-sm space-y-3.5">
				<div class="flex items-center space-x-1.5 text-[11px] font-semibold uppercase tracking-wider text-neutral-400">
					<GridFour size={14} class="text-blue-400" />
					<span>{$t("profile_background.section_playback")}</span>
				</div>

				{#if isVideoPreview || isGifPreview}
					<div class="space-y-2.5">
						<div class="flex items-center justify-between text-xs">
							<span class="text-neutral-300">{$t("profile_background.fps")}</span>
							<span class="px-2 py-0.5 rounded-md bg-blue-500/15 border border-blue-500/30 text-blue-300 font-medium tabular-nums">
								{clampedFps} fps {#if isVideoPreview}· max {maxLoopSeconds.toFixed(1)}s{/if}
							</span>
						</div>
						<input type="range" class="studio-slider w-full" min="1" max="30" step="1" value={draft.fps} on:input={handleFpsInput} />
						<div class="grid grid-cols-4 gap-1.5">
							{#each FPS_PRESETS as preset}
								<button
									type="button"
									class={`py-1.5 px-1 rounded-xl border transition-all tabular-nums flex flex-col items-center leading-tight ${
										clampedFps == preset
											? "bg-blue-600/25 border-blue-400/70 text-blue-100 shadow-sm"
											: "bg-neutral-950/70 hover:bg-neutral-800 border-neutral-800 hover:border-neutral-700 text-neutral-400"
									}`}
									on:click={() => applyFps(preset)}
								>
									<span class="text-xs font-semibold">{preset} fps</span>
									{#if isVideoPreview}
										<span class="text-[10px] opacity-75">{Math.round(MAX_EXTRACTED_FRAMES / preset)}s max</span>
									{/if}
								</button>
							{/each}
						</div>
						{#if isVideoPreview}
							<p class="text-[10px] text-neutral-500">{$t("profile_background.fps_budget_hint")}</p>
						{/if}
					</div>
				{/if}

				{#if device.encoders > 0}
					<label class="flex items-center justify-between text-xs cursor-pointer pt-1">
						<span class="text-neutral-300">{$t("profile_background.include_encoders")}</span>
						<button
							type="button"
							role="switch"
							aria-checked={draft.includeEncoders}
							on:click={() => (draft = { ...draft, includeEncoders: !draft.includeEncoders })}
							class="relative inline-flex h-5 w-9 items-center rounded-full transition-colors focus:outline-none shrink-0"
							class:bg-blue-500={draft.includeEncoders}
							class:bg-neutral-600={!draft.includeEncoders}
						>
							<span
								class={`inline-block h-3.5 w-3.5 transform rounded-full bg-white shadow transition-transform ${draft.includeEncoders ? "translate-x-4" : "translate-x-1"}`}
							></span>
						</button>
					</label>
				{/if}

				{#if hasExplicitLayout}
					<div class="flex items-center space-x-2 px-3 py-2 rounded-xl bg-emerald-500/10 border border-emerald-500/25 text-xs text-emerald-300">
						<CheckCircle size={15} weight="fill" class="shrink-0 text-emerald-400" />
						<span>{$t("profile_background.using_device_layout")} ({canvasSize.width}×{canvasSize.height})</span>
					</div>
				{:else}
					<label class="block space-y-1.5">
						<div class="flex items-center justify-between text-xs">
							<span class="text-neutral-300">{$t("profile_background.bezel_gap")}</span>
							<span class="text-neutral-400 tabular-nums">{Math.round(draft.bezelGapRatio * 100)}%</span>
						</div>
						<input type="range" class="studio-slider w-full" min="0" max="0.6" step="0.02" bind:value={draft.bezelGapRatio} />
					</label>
				{/if}

				<div class="pt-2 border-t border-neutral-800 space-y-2.5">
					<div class="flex items-center justify-between text-xs">
						<span class="text-neutral-300">{$t("profile_background.key_backdrop")}</span>
					</div>
					<div class="grid grid-cols-3 gap-1.5">
						{#each [["transparent", $t("profile_background.key_bg_transparent")], ["tinted", $t("profile_background.key_bg_tinted")], ["default", $t("profile_background.key_bg_default")]] as [modeId, modeLabel]}
							<button
								type="button"
								class={`py-1.5 px-2 rounded-xl border text-xs font-medium transition-all ${
									(draft.keyBgMode ?? "transparent") == modeId
										? "bg-blue-600/25 border-blue-400/70 text-blue-100 shadow-sm"
										: "bg-neutral-950/70 hover:bg-neutral-800 border-neutral-800 hover:border-neutral-700 text-neutral-400"
								}`}
								on:click={() =>
									(draft = {
										...draft,
										keyBgMode: modeId,
										keyBgOpacity: modeId == "tinted" && !(draft.keyBgOpacity && draft.keyBgOpacity > 0) ? 0.35 : draft.keyBgOpacity,
									})}
							>
								{modeLabel}
							</button>
						{/each}
					</div>

					{#if (draft.keyBgMode ?? "transparent") == "tinted"}
						<label class="block space-y-1.5">
							<div class="flex items-center justify-between text-xs">
								<span class="text-neutral-300">{$t("profile_background.key_bg_opacity")}</span>
								<span class="text-neutral-400 tabular-nums">{Math.round((draft.keyBgOpacity ?? 0.35) * 100)}%</span>
							</div>
							<input type="range" class="studio-slider w-full" min="0.05" max="0.85" step="0.05" bind:value={draft.keyBgOpacity} />
						</label>
					{/if}

					<label class="block space-y-1.5">
						<div class="flex items-center justify-between text-xs">
							<span class="text-neutral-300">{$t("profile_background.black_keying")}</span>
							<span class="text-neutral-400 tabular-nums">{draft.blackKeying ? draft.blackKeying : $t("profile_background.off")}</span>
						</div>
						<input type="range" class="studio-slider w-full" min="0" max="48" step="2" bind:value={draft.blackKeying} />
					</label>
				</div>
			</div>
		</div>
	</div>

	<!-- Sticky footer -->
	<div slot="footer" class="pt-3.5 mt-3 border-t border-neutral-700/80 space-y-2.5">
		{#if errorMessage}
			<div class="flex items-center space-x-2 px-3 py-2 rounded-xl bg-red-950/75 border border-red-800/80 text-xs text-red-200">
				<WarningCircle size={16} class="text-red-400 shrink-0" />
				<span>{errorMessage}</span>
			</div>
		{/if}

		<div class="flex items-center justify-between gap-2">
			<div class="flex items-center space-x-2.5">
				{#if scope == "profile" && hasProfileOverride}
					<button
						type="button"
						class="flex items-center space-x-1.5 px-3 py-1.5 text-xs font-medium text-amber-200 bg-amber-950/40 hover:bg-amber-950/75 border border-amber-700/55 rounded-xl transition-colors"
						on:click={clearBackground}
						disabled={saving}
					>
						<ArrowCounterClockwise size={14} />
						<span>{$t("profile_background.use_device_default")}</span>
					</button>
				{:else if scope == "device" && (draft.source || deviceBackground)}
					<button
						type="button"
						class="flex items-center space-x-1.5 px-3 py-1.5 text-xs font-medium text-red-300 bg-red-950/35 hover:bg-red-950/75 border border-red-800/55 rounded-xl transition-colors"
						on:click={clearBackground}
						disabled={saving || importingSource}
					>
						<Trash size={14} />
						<span>{$t("profile_background.clear")}</span>
					</button>
				{/if}
				{#if isDirty}
					<span class="flex items-center space-x-1.5 px-2.5 py-1 rounded-full bg-amber-500/12 border border-amber-500/30 text-[11px] text-amber-300">
						<span class="w-1.5 h-1.5 rounded-full bg-amber-400"></span>
						<span>{$t("profile_background.unsaved_changes")}</span>
					</span>
				{/if}
			</div>

			<div class="flex items-center space-x-2">
				<button
					type="button"
					class="px-4 py-1.5 text-xs font-medium text-neutral-300 bg-neutral-700/90 hover:bg-neutral-600 rounded-xl transition-colors"
					on:click={closeEditor}
					disabled={saving || importingSource}
				>
					{$t("settings.close")}
				</button>
				<button
					type="button"
					class="flex items-center space-x-1.5 px-4 py-1.5 text-xs font-semibold bg-blue-600 hover:bg-blue-500 text-white rounded-xl shadow-[0_4px_14px_rgba(37,99,235,0.4)] transition-all disabled:opacity-50"
					on:click={save}
					disabled={saving || importingSource}
				>
					{#if saving}
						<CircleNotch size={14} class="animate-spin" />
						<span>{$t("profile_background.saving")}</span>
					{:else}
						<FloppyDisk size={14} />
						<span>{$t("profile_manager.save")}</span>
					{/if}
				</button>
			</div>
		</div>
	</div>
</Popup>
