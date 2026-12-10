<script lang="ts">
	import ArrowCounterClockwise from "phosphor-svelte/lib/ArrowCounterClockwise";
	import Pause from "phosphor-svelte/lib/Pause";
	import Play from "phosphor-svelte/lib/Play";

	import { t } from "$lib/i18n";

	export let duration: number = 0;
	export let startSec: number = 0;
	export let endSec: number = 0;
	export let maxSpan: number = 12;
	export let fps: number = 10;
	export let currentTime: number = 0;
	export let paused: boolean = false;
	export let onTogglePlay: (() => void) | undefined = undefined;
	export let onChange: (start: number, end: number, seekTo: number) => void;

	let overviewEl: HTMLDivElement | null = null;
	let trackEl: HTMLDivElement | null = null;
	let dragMode: "overview" | "move" | "left" | "right" | null = null;
	let activePointerId: number | null = null;
	let dragStartX = 0;
	let originStart = 0;
	let originEnd = 0;
	let originViewStart = 0;
	let viewStart = 0;
	let lastDuration = 0;

	$: safeDuration = Number.isFinite(duration) && duration > 0 ? duration : 0;
	$: effectiveMaxSpan = safeDuration > 0 ? Math.min(safeDuration, Math.max(0.2, maxSpan)) : 0;
	$: minSpan = safeDuration > 0 ? Math.min(safeDuration, Math.min(0.5, effectiveMaxSpan)) : 0;
	$: clampedStart = safeDuration > 0 ? Math.max(0, Math.min(safeDuration - minSpan, startSec)) : 0;
	$: clampedEnd =
		safeDuration > 0 ? Math.max(clampedStart + minSpan, Math.min(safeDuration, Math.min(clampedStart + effectiveMaxSpan, endSec))) : 0;
	$: selectedSpan = Math.max(0, clampedEnd - clampedStart);
	$: isAtMaxSpan = effectiveMaxSpan > 0 && selectedSpan >= effectiveMaxSpan - 0.05;
	$: estimatedFrames = Math.max(1, Math.min(120, Math.round(selectedSpan * Math.max(1, fps))));
	$: dragBadgePct =
		dragMode == "left"
			? zoomedLeftPct
			: dragMode == "right"
				? zoomedRightPct
				: dragMode == "move"
					? (zoomedLeftPct + zoomedRightPct) / 2
					: null;
	$: dragBadgeText =
		dragMode == "left"
			? `${formatTime(clampedStart)} (${selectedSpan.toFixed(1)}s)`
			: dragMode == "right"
				? `${formatTime(clampedEnd)} (${selectedSpan.toFixed(1)}s)`
				: dragMode == "move"
					? `${formatTime(clampedStart)} → ${formatTime(clampedEnd)}`
					: "";

	// Zoomed editing viewport (~2.5x max clip span) so handles always have smooth, proportional pixel travel.
	$: viewSpan = safeDuration > 0 ? Math.min(safeDuration, Math.max(effectiveMaxSpan * 2.5, 10)) : 0;
	$: needsOverview = safeDuration > viewSpan + 0.5;
	$: maxViewStart = Math.max(0, safeDuration - viewSpan);

	$: if (safeDuration != lastDuration) {
		lastDuration = safeDuration;
		viewStart = clampViewStart((clampedStart + clampedEnd) / 2 - viewSpan / 2);
	}
	$: if (safeDuration > 0 && dragMode != "left" && dragMode != "right") {
		if (clampedStart < viewStart || clampedEnd > viewStart + viewSpan) {
			viewStart = clampViewStart((clampedStart + clampedEnd) / 2 - viewSpan / 2);
		} else if (viewStart > maxViewStart) {
			viewStart = maxViewStart;
		}
	}

	$: viewEnd = Math.min(safeDuration, viewStart + viewSpan);

	$: zoomedLeftPct = viewSpan > 0 ? Math.max(0, Math.min(100, ((clampedStart - viewStart) / viewSpan) * 100)) : 0;
	$: zoomedRightPct = viewSpan > 0 ? Math.max(zoomedLeftPct, Math.min(100, ((clampedEnd - viewStart) / viewSpan) * 100)) : 0;
	$: zoomedWidthPct = Math.max(0, zoomedRightPct - zoomedLeftPct);
	$: zoomedPlayheadPct = viewSpan > 0 ? Math.max(0, Math.min(100, ((currentTime - viewStart) / viewSpan) * 100)) : 0;

	$: overviewLeftPct = safeDuration > 0 ? (clampedStart / safeDuration) * 100 : 0;
	$: overviewWidthPct = safeDuration > 0 ? Math.max(1.5, ((clampedEnd - clampedStart) / safeDuration) * 100) : 0;
	$: overviewViewLeftPct = safeDuration > 0 ? (viewStart / safeDuration) * 100 : 0;
	$: overviewViewWidthPct = safeDuration > 0 ? (viewSpan / safeDuration) * 100 : 100;

	function clampViewStart(v: number): number {
		const maxStart = Math.max(0, safeDuration - viewSpan);
		return Math.max(0, Math.min(maxStart, Number.isFinite(v) ? v : 0));
	}

	function formatTime(seconds: number): string {
		const clamped = Math.max(0, Number.isFinite(seconds) ? seconds : 0);
		const hrs = Math.floor(clamped / 3600);
		const mins = Math.floor((clamped % 3600) / 60);
		const secs = clamped % 60;
		const secStr = secs.toFixed(1).padStart(4, "0");
		if (hrs > 0) return `${hrs}:${String(mins).padStart(2, "0")}:${secStr}`;
		return `${mins}:${secStr}`;
	}

	function roundTenth(v: number): number {
		return Number(v.toFixed(1));
	}

	function emit(nextStart: number, nextEnd: number, seekTo: number) {
		if (safeDuration <= 0) return;
		const s = roundTenth(Math.max(0, Math.min(safeDuration - minSpan, nextStart)));
		const e = roundTenth(Math.max(s + minSpan, Math.min(safeDuration, Math.min(s + effectiveMaxSpan, nextEnd))));
		onChange(s, e, Math.max(s, Math.min(e, seekTo)));
	}

	function handleOverviewPointerDown(event: PointerEvent) {
		if (!overviewEl || safeDuration <= 0 || event.button != 0) return;
		dragMode = "overview";
		activePointerId = event.pointerId;
		overviewEl.setPointerCapture(event.pointerId);
		moveClipFromOverview(event);
	}

	function moveClipFromOverview(event: PointerEvent) {
		if (!overviewEl || safeDuration <= 0) return;
		const rect = overviewEl.getBoundingClientRect();
		if (rect.width <= 0) return;
		const clickedTime = Math.max(0, Math.min(safeDuration, ((event.clientX - rect.left) / rect.width) * safeDuration));
		const span = Math.max(minSpan, Math.min(effectiveMaxSpan, selectedSpan || effectiveMaxSpan));
		const nextStart = Math.max(0, Math.min(safeDuration - span, clickedTime - span / 2));
		const nextEnd = Math.min(safeDuration, nextStart + span);
		viewStart = clampViewStart(nextStart + span / 2 - viewSpan / 2);
		emit(nextStart, nextEnd, nextStart);
	}

	function handleOverviewPointerMove(event: PointerEvent) {
		if (dragMode != "overview" || activePointerId != event.pointerId) return;
		moveClipFromOverview(event);
	}

	function handleOverviewPointerUp(event: PointerEvent) {
		if (dragMode != "overview" || activePointerId != event.pointerId) return;
		dragMode = null;
		activePointerId = null;
		if (overviewEl?.hasPointerCapture(event.pointerId)) {
			overviewEl.releasePointerCapture(event.pointerId);
		}
	}

	function startZoomedDrag(mode: "move" | "left" | "right", event: PointerEvent) {
		if (!trackEl || safeDuration <= 0 || event.button != 0) return;
		event.stopPropagation();
		dragMode = mode;
		activePointerId = event.pointerId;
		dragStartX = event.clientX;
		originStart = clampedStart;
		originEnd = clampedEnd;
		originViewStart = viewStart;
		trackEl.setPointerCapture(event.pointerId);
	}

	function handleTrackPointerDown(event: PointerEvent) {
		if (!trackEl || viewSpan <= 0 || event.button != 0) return;
		const rect = trackEl.getBoundingClientRect();
		if (rect.width <= 0) return;
		const clickedTime = viewStart + ((event.clientX - rect.left) / rect.width) * viewSpan;
		const span = Math.max(minSpan, Math.min(effectiveMaxSpan, selectedSpan || effectiveMaxSpan));
		const nextStart = Math.max(0, Math.min(safeDuration - span, clickedTime - span / 2));
		const nextEnd = Math.min(safeDuration, nextStart + span);
		emit(nextStart, nextEnd, nextStart);

		dragMode = "move";
		activePointerId = event.pointerId;
		dragStartX = event.clientX;
		originStart = nextStart;
		originEnd = nextEnd;
		originViewStart = viewStart;
		trackEl.setPointerCapture(event.pointerId);
	}

	function handleTrackPointerMove(event: PointerEvent) {
		if (!dragMode || dragMode == "overview" || activePointerId != event.pointerId || !trackEl || viewSpan <= 0) return;
		const rect = trackEl.getBoundingClientRect();
		if (rect.width <= 0) return;
		const deltaSec = ((event.clientX - dragStartX) / rect.width) * viewSpan;

		if (dragMode == "move") {
			const span = originEnd - originStart;
			const nextStart = Math.max(0, Math.min(safeDuration - span, originStart + deltaSec));
			const nextEnd = nextStart + span;
			if (nextStart < viewStart) {
				viewStart = clampViewStart(nextStart);
			} else if (nextEnd > viewStart + viewSpan) {
				viewStart = clampViewStart(nextEnd - viewSpan);
			}
			emit(nextStart, nextEnd, nextStart);
		} else if (dragMode == "left") {
			const minAllowedStart = Math.max(0, originEnd - effectiveMaxSpan);
			const maxAllowedStart = Math.max(0, originEnd - minSpan);
			const nextStart = Math.max(minAllowedStart, Math.min(maxAllowedStart, originStart + deltaSec));
			if (nextStart < originViewStart) {
				viewStart = clampViewStart(nextStart);
			}
			emit(nextStart, originEnd, nextStart);
		} else if (dragMode == "right") {
			const minAllowedEnd = Math.min(safeDuration, originStart + minSpan);
			const maxAllowedEnd = Math.min(safeDuration, originStart + effectiveMaxSpan);
			const nextEnd = Math.max(minAllowedEnd, Math.min(maxAllowedEnd, originEnd + deltaSec));
			if (nextEnd > originViewStart + viewSpan) {
				viewStart = clampViewStart(nextEnd - viewSpan);
			}
			emit(originStart, nextEnd, Math.max(originStart, nextEnd - 0.1));
		}
	}

	function handleTrackPointerUp(event: PointerEvent) {
		if (activePointerId != event.pointerId) return;
		dragMode = null;
		activePointerId = null;
		if (trackEl?.hasPointerCapture(event.pointerId)) {
			trackEl.releasePointerCapture(event.pointerId);
		}
	}

	function handleTrackWheel(event: WheelEvent) {
		if (!needsOverview || viewSpan <= 0) return;
		const step = (event.deltaY > 0 ? 1 : -1) * Math.max(1, viewSpan * 0.15);
		viewStart = clampViewStart(viewStart + step);
	}

	function handleStartNumberChange(event: Event) {
		const raw = Number((event.currentTarget as HTMLInputElement).value);
		if (!Number.isFinite(raw) || safeDuration <= 0) return;
		const nextStart = Math.max(0, Math.min(safeDuration - minSpan, raw));
		const nextEnd = Math.max(nextStart + minSpan, Math.min(safeDuration, Math.min(nextStart + effectiveMaxSpan, clampedEnd)));
		emit(nextStart, nextEnd, nextStart);
	}

	function handleEndNumberChange(event: Event) {
		const raw = Number((event.currentTarget as HTMLInputElement).value);
		if (!Number.isFinite(raw) || safeDuration <= 0) return;
		const nextEnd = Math.max(minSpan, Math.min(safeDuration, raw));
		let nextStart = clampedStart;
		if (nextEnd - nextStart > effectiveMaxSpan) {
			nextStart = Math.max(0, nextEnd - effectiveMaxSpan);
		} else if (nextEnd < nextStart + minSpan) {
			nextStart = Math.max(0, nextEnd - minSpan);
		}
		emit(nextStart, nextEnd, nextStart);
	}

	function resetRange() {
		if (safeDuration <= 0) return;
		viewStart = 0;
		emit(0, Math.min(safeDuration, effectiveMaxSpan), 0);
	}
</script>

<div class="p-3.5 bg-neutral-900/85 border border-neutral-700/80 rounded-2xl shadow-lg space-y-3 select-none">
	<!-- Timeline top bar: playback control + timecode pill + frame count + reset -->
	<div class="flex items-center justify-between gap-2">
		<div class="flex items-center space-x-2 min-w-0 flex-wrap gap-y-1">
			{#if onTogglePlay}
				<button
					type="button"
					class="w-7 h-7 flex items-center justify-center rounded-full bg-blue-600/20 hover:bg-blue-600/35 border border-blue-500/45 text-blue-200 transition-colors shrink-0"
					on:click={onTogglePlay}
					title={paused ? $t("profile_background.play") : $t("profile_background.pause")}
					aria-label={paused ? $t("profile_background.play") : $t("profile_background.pause")}
				>
					{#if paused}
						<Play size={13} weight="fill" class="ml-0.5" />
					{:else}
						<Pause size={13} weight="fill" />
					{/if}
				</button>
			{/if}
			<div class="flex items-center space-x-1.5 text-xs tabular-nums">
				<span class="px-2 py-0.5 rounded-md bg-neutral-950 border border-neutral-700/90 text-neutral-100 font-medium">{formatTime(clampedStart)}</span>
				<span class="text-neutral-500">→</span>
				<span class="px-2 py-0.5 rounded-md bg-neutral-950 border border-neutral-700/90 text-neutral-100 font-medium">{formatTime(clampedEnd)}</span>
				<span
					class={`px-2 py-0.5 rounded-md border font-medium ${
						isAtMaxSpan
							? "bg-amber-500/15 border-amber-500/40 text-amber-300"
							: "bg-blue-500/15 border-blue-500/35 text-blue-300"
					}`}
				>
					{selectedSpan.toFixed(1)}s / {effectiveMaxSpan.toFixed(1)}s
				</span>
				<span class="hidden sm:inline text-[11px] text-neutral-500">
					· {$t("profile_background.frames_count", { count: estimatedFrames })}
				</span>
			</div>
		</div>
		<button
			type="button"
			class="flex items-center space-x-1 px-2.5 py-1 text-xs text-neutral-300 bg-neutral-800 hover:bg-neutral-700 border border-neutral-700 hover:border-neutral-600 rounded-lg transition-colors shrink-0"
			on:click={resetRange}
			title={$t("profile_background.reset_transform")}
		>
			<ArrowCounterClockwise size={12} />
			<span>{$t("profile_background.reset_transform")}</span>
		</button>
	</div>

	{#if needsOverview}
		<!-- Full-video coarse overview bar -->
		<div class="space-y-1">
			<div
				bind:this={overviewEl}
				class="relative h-4 w-full rounded-md bg-neutral-950 border border-neutral-700/80 overflow-hidden cursor-pointer touch-none shadow-inner"
				on:pointerdown={handleOverviewPointerDown}
				on:pointermove={handleOverviewPointerMove}
				on:pointerup={handleOverviewPointerUp}
				on:pointercancel={handleOverviewPointerUp}
			>
				<div
					class="absolute inset-y-0 bg-neutral-500/30 border-x border-neutral-300/60 pointer-events-none"
					style={`left: ${overviewViewLeftPct}%; width: ${overviewViewWidthPct}%;`}
				></div>
				<div
					class="absolute inset-y-0.5 bg-gradient-to-r from-blue-500 to-cyan-400 rounded-sm shadow-[0_0_8px_rgba(59,130,246,0.65)] pointer-events-none"
					style={`left: ${overviewLeftPct}%; width: ${overviewWidthPct}%;`}
				></div>
			</div>
			<div class="flex items-center justify-between text-[10px] text-neutral-500 tabular-nums">
				<span>0:00.0</span>
				<span>{$t("profile_background.full_video_bar", { duration: formatTime(safeDuration) })}</span>
				<span>{formatTime(safeDuration)}</span>
			</div>
		</div>
	{/if}

	<!-- Main zoomed Twitch-style clip timeline -->
	<div
		bind:this={trackEl}
		class="relative h-12 w-full rounded-xl bg-neutral-950 border border-neutral-700/90 cursor-pointer touch-none shadow-inner"
		on:pointerdown={handleTrackPointerDown}
		on:pointermove={handleTrackPointerMove}
		on:pointerup={handleTrackPointerUp}
		on:pointercancel={handleTrackPointerUp}
		on:wheel|preventDefault={handleTrackWheel}
	>
		<!-- Floating timecode tooltip while dragging -->
		{#if dragBadgePct != null && dragBadgeText}
			<div
				class="absolute -top-8 -translate-x-1/2 px-2 py-0.5 rounded-md bg-neutral-900 border border-blue-400/60 text-[11px] font-medium text-blue-100 tabular-nums whitespace-nowrap shadow-lg pointer-events-none z-20"
				style={`left: ${Math.max(12, Math.min(88, dragBadgePct))}%;`}
			>
				{dragBadgeText}
			</div>
		{/if}

		<!-- Clipped ruler ticks, dimmed out-of-range areas, and live playhead -->
		<div class="absolute inset-0 rounded-xl overflow-hidden pointer-events-none">
			<div class="absolute inset-0 flex justify-between px-2.5 opacity-25">
				{#each Array(17) as _, i}
					<div class={`w-px bg-neutral-400 ${i % 4 == 0 ? "h-full opacity-80" : i % 2 == 0 ? "h-1/2" : "h-1/4"}`}></div>
				{/each}
			</div>
			<div class="absolute inset-y-0 left-0 bg-black/65" style={`width: ${zoomedLeftPct}%;`}></div>
			<div class="absolute inset-y-0 right-0 bg-black/65" style={`width: ${Math.max(0, 100 - zoomedRightPct)}%;`}></div>
			<div class="absolute inset-y-0 w-0.5 bg-white shadow-[0_0_8px_rgba(255,255,255,0.8)]" style={`left: ${zoomedPlayheadPct}%;`}>
				<div class="w-2.5 h-1.5 -ml-[4px] bg-white rounded-b-sm shadow"></div>
			</div>
		</div>

		<!-- True-width draggable center clip body -->
		<div
			class={`absolute inset-y-0 border-y-2 flex items-center justify-center transition-colors ${
				dragMode == "move"
					? "bg-blue-500/30 border-blue-300"
					: "bg-blue-500/20 hover:bg-blue-500/28 border-blue-400/90"
			}`}
			class:cursor-grab={dragMode != "move"}
			class:cursor-grabbing={dragMode == "move"}
			style={`left: ${zoomedLeftPct}%; width: ${zoomedWidthPct}%;`}
			on:pointerdown={(event) => startZoomedDrag("move", event)}
		>
			<div class="flex space-x-1 opacity-70 pointer-events-none">
				<div class="w-0.5 h-4 bg-blue-200 rounded-full"></div>
				<div class="w-0.5 h-4 bg-blue-200 rounded-full"></div>
				<div class="w-0.5 h-4 bg-blue-200 rounded-full"></div>
			</div>
		</div>

		<!-- Left resize handle straddling exact start edge -->
		<div
			class={`absolute -inset-y-1 w-3.5 -ml-[7px] rounded-md cursor-ew-resize flex items-center justify-center z-10 shadow-md transition-all ${
				dragMode == "left"
					? "bg-blue-300 ring-2 ring-blue-300/60 scale-y-105"
					: "bg-blue-400 hover:bg-blue-300"
			}`}
			style={`left: ${zoomedLeftPct}%;`}
			on:pointerdown={(event) => startZoomedDrag("left", event)}
		>
			<div class="w-0.5 h-4 bg-neutral-950/90 rounded-full"></div>
		</div>

		<!-- Right resize handle straddling exact end edge -->
		<div
			class={`absolute -inset-y-1 w-3.5 -ml-[7px] rounded-md cursor-ew-resize flex items-center justify-center z-10 shadow-md transition-all ${
				dragMode == "right"
					? "bg-blue-300 ring-2 ring-blue-300/60 scale-y-105"
					: "bg-blue-400 hover:bg-blue-300"
			}`}
			style={`left: ${zoomedRightPct}%;`}
			on:pointerdown={(event) => startZoomedDrag("right", event)}
		>
			<div class="w-0.5 h-4 bg-neutral-950/90 rounded-full"></div>
		</div>
	</div>

	<div class="flex items-center justify-between text-[11px] text-neutral-400 tabular-nums">
		<span>{formatTime(viewStart)}</span>
		<span class="truncate px-2 text-neutral-500">{$t("profile_background.timeline_hint")}</span>
		<span>{formatTime(viewEnd)}</span>
	</div>

	<!-- Compact 0.1s precision numeric fine-tune -->
	<div class="grid grid-cols-2 gap-3 pt-2 border-t border-neutral-800/90">
		<label class="flex items-center justify-between text-xs text-neutral-400">
			<span>{$t("profile_background.trim_start")}</span>
			<div class="flex items-center bg-neutral-950 border border-neutral-700 focus-within:border-blue-500 rounded-lg overflow-hidden transition-colors">
				<input
					type="number"
					class="w-20 px-2.5 py-1 bg-transparent text-neutral-100 text-right tabular-nums focus:outline-none"
					min="0"
					max={roundTenth(Math.max(0, safeDuration - minSpan))}
					step="0.1"
					value={roundTenth(clampedStart)}
					on:change={handleStartNumberChange}
				/>
				<span class="pr-2.5 text-[10px] text-neutral-500">s</span>
			</div>
		</label>
		<label class="flex items-center justify-between text-xs text-neutral-400">
			<span>{$t("profile_background.trim_end")}</span>
			<div class="flex items-center bg-neutral-950 border border-neutral-700 focus-within:border-blue-500 rounded-lg overflow-hidden transition-colors">
				<input
					type="number"
					class="w-20 px-2.5 py-1 bg-transparent text-neutral-100 text-right tabular-nums focus:outline-none"
					min={roundTenth(minSpan)}
					max={roundTenth(safeDuration)}
					step="0.1"
					value={roundTenth(clampedEnd)}
					on:change={handleEndNumberChange}
				/>
				<span class="pr-2.5 text-[10px] text-neutral-500">s</span>
			</div>
		</label>
	</div>
</div>
