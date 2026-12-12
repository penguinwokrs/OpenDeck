<script lang="ts">
	import type { ActionInstance } from "$lib/ActionInstance";
	import type { ActionState } from "$lib/ActionState";
	import type { Context } from "$lib/Context";
	import type { CopiedItem } from "$lib/propertyInspector";

	import Clipboard from "phosphor-svelte/lib/Clipboard";
	import Copy from "phosphor-svelte/lib/Copy";
	import Pencil from "phosphor-svelte/lib/Pencil";
	import Trash from "phosphor-svelte/lib/Trash";
	import InstanceEditor from "./InstanceEditor.svelte";

	import { type AnimationFrame, getAnimationFrames } from "$lib/animation";
	import { t } from "$lib/i18n";
	import { copiedItem, inspectedInstance, inspectedParentAction, openContextMenu } from "$lib/propertyInspector";
	import { CanvasLock, renderImage } from "$lib/rendererHelper";
	import { settings } from "$lib/settings";

	import { invoke } from "@tauri-apps/api/core";
	import { listen } from "@tauri-apps/api/event";
	import { onDestroy, tick } from "svelte";

	export let context: Context | null;
	export let label: string = "";
	export let tabindex: number = 0;
	export let role: string = "gridcell";

	// One-way binding for slot data.
	export let inslot: ActionInstance | null;
	let slot: ActionInstance | null;
	let lastInslot: ActionInstance | null | undefined;
	const update = (inslot: ActionInstance | null) => {
		if (inslot === lastInslot) return;
		if (inslot && context && inslot.context.split(".")[0] != context.device) return;
		lastInslot = inslot;
		slot = inslot;
	};
	$: update(inslot);

	export let active: boolean = true;
	export let scale: number = 1;
	export let isTouchPoint: boolean = false;
	export let isTouchPanelZone: boolean = false;
	export let showButtonIndicator: boolean = false;
	export let isCircle: boolean | undefined = undefined;
	export let displayWidth: number | undefined = undefined;
	export let displayHeight: number | undefined = undefined;
	export let directSize: boolean = false;
	export let backgroundActive: boolean = false;
	export let keyBgMode: string = "transparent";
	export let keyBgOpacity: number = 0;
	let pressed: boolean = false;

	let state: ActionState | undefined;
	$: {
		if (!slot) {
			state = undefined;
		} else {
			state = slot.states[slot.current_state];
		}
	}

	listen("update_state", ({ payload }: { payload: { context: string; contents: ActionInstance | null } }) => {
		if (payload.context == slot?.context) slot = payload.contents;
	});

	listen("key_moved", ({ payload }: { payload: { context: Context; pressed: boolean } }) => {
		if (JSON.stringify(context) == JSON.stringify(payload.context)) pressed = payload.pressed;
	});

	function select(event: MouseEvent | KeyboardEvent) {
		if (event instanceof MouseEvent && event.ctrlKey) return;
		$openContextMenu = null;
		if (!slot) {
			$inspectedInstance = context;
			return;
		}
		if (slot.action.uuid == "opendeck.multiaction" || slot.action.uuid == "opendeck.toggleaction") {
			$inspectedParentAction = context;
		} else {
			$inspectedInstance = slot.context;
		}
	}

	function onfocus() {
		$openContextMenu = null;
		if (!slot) {
			$inspectedInstance = context;
			return;
		}
		if (slot.action.uuid != "opendeck.multiaction" && slot.action.uuid != "opendeck.toggleaction") {
			$inspectedInstance = slot.context;
		} else {
			$inspectedInstance = context;
		}
	}

	let contextMenuEl: HTMLDivElement;
	function portal(node: HTMLElement) {
		document.body.appendChild(node);
		return {
			destroy() {
				node.remove();
			},
		};
	}

	async function contextMenu(event: MouseEvent | KeyboardEvent) {
		event.preventDefault();
		if (!active || !context) return;
		const rect = canvas.getBoundingClientRect();
		let x = event instanceof MouseEvent && event.x ? event.x : rect.left;
		let y = event instanceof MouseEvent && event.y ? event.y : rect.bottom;
		$openContextMenu = { context, x, y };
		await tick();
		contextMenuEl?.querySelector("button")?.focus();
	}

	let showEditor = false;
	function edit() {
		$openContextMenu = null;
		showEditor = true;
	}

	function copy() {
		$openContextMenu = null;
		if (!context || !slot) return;
		copiedItem.set({ type: "instance", source: context });
	}

	export let handlePaste: ((item: CopiedItem, destination: Context) => Promise<void>) | undefined = undefined;
	async function paste() {
		$openContextMenu = null;
		if (!$copiedItem || !context || !handlePaste) return;
		await handlePaste($copiedItem, context);
		await tick();
		$inspectedInstance = `${context.device}.${context.profile}.${context.controller}.${context.position}.0`;
	}

	async function clear() {
		$openContextMenu = null;
		if (!slot) return;
		await invoke("remove_instance", { context: slot.context });
		showEditor = false;
		slot = null;
		inslot = slot;
		await tick();
		$inspectedInstance = context;
	}

	let showAlert: boolean = false;
	let showOk: boolean = false;
	let timeouts: number[] = [];
	listen("show_alert", ({ payload }: { payload: string }) => {
		if (!slot || payload != slot.context) return;
		timeouts.forEach(clearTimeout);
		showOk = false;
		showAlert = true;
		timeouts.push(setTimeout(() => (showAlert = false), 1.5e3));
	});
	listen("show_ok", ({ payload }: { payload: string }) => {
		if (!slot || payload != slot.context) return;
		timeouts.forEach(clearTimeout);
		showAlert = false;
		showOk = true;
		timeouts.push(setTimeout(() => (showOk = false), 1.5e3));
	});

	let canvas: HTMLCanvasElement;
	let lock = new CanvasLock();
	export let size = 144;
	// Canvas resolution defaults to a square `size`, but rectangular controllers (e.g. the Neo's infobar) can override this.
	export let width: number = size;
	export let height: number = size;
	type RenderedFrame = { canvas: HTMLCanvasElement; image: string; delay: number };
	type RenderedAnimation = { frames: AnimationFrame[]; options: string; rendered: RenderedFrame[] };
	let renderGeneration = 0;
	let previewTimer: ReturnType<typeof setTimeout> | undefined;
	let previewIndex = 0;
	let renderedAnimations: RenderedAnimation[] = [];

	function stopPreview() {
		clearTimeout(previewTimer);
		previewTimer = undefined;
	}

	onDestroy(() => {
		renderGeneration++;
		stopPreview();
	});

	async function renderAnimation(
		frames: AnimationFrame[],
		canvas: HTMLCanvasElement,
		state: ActionState,
		fallback: string | undefined,
		showOk: boolean,
		showAlert: boolean,
		pressed: boolean,
		rotation: number | undefined,
	): Promise<RenderedFrame[]> {
		const options = JSON.stringify([{ ...state, image: null, image_override: null }, showOk, showAlert, pressed, rotation, canvas.width, canvas.height]);
		const cached = renderedAnimations.find((animation) => animation.frames == frames && animation.options == options);
		if (cached) {
			renderedAnimations = [cached, ...renderedAnimations.filter((animation) => animation != cached)];
			return cached.rendered;
		}

		const rendered: RenderedFrame[] = [];
		for (const frame of frames) {
			const frameCanvas = document.createElement("canvas");
			frameCanvas.width = canvas.width;
			frameCanvas.height = canvas.height;
			await renderImage(frameCanvas, null, { ...state, image_override: frame.image }, fallback, showOk, showAlert, false, false, pressed, rotation);
			rendered.push({ canvas: frameCanvas, image: frameCanvas.toDataURL("image/jpeg"), delay: frame.delay });
		}
		renderedAnimations = [{ frames, options, rendered }, ...renderedAnimations].slice(0, 2);
		return rendered;
	}

	async function draw(
		slot: ActionInstance | null,
		state: ActionState | undefined,
		canvas: HTMLCanvasElement,
		context: Context | null,
		active: boolean,
		pressed: boolean,
		showOk: boolean,
		showAlert: boolean,
		rotation: number | undefined,
		backgroundActive: boolean,
	) {
		const generation = ++renderGeneration;
		stopPreview();

		const sl = structuredClone(slot);
		if (!sl) {
			renderedAnimations = [];
			const unlock = await lock.lock();
			try {
				const ctx = canvas?.getContext("2d");
				if (ctx) ctx.clearRect(0, 0, canvas.width, canvas.height);
				if (active && context) {
					if (backgroundActive) await invoke("update_slot_foreground", { context, image: null });
					else await invoke("update_image", { context, image: null });
				}
			} finally {
				unlock();
			}
			return;
		}

		const fallback = sl.action.states[sl.current_state]?.image ?? sl.action.icon;
		const frames = !backgroundActive && state ? await getAnimationFrames((state.image_override ?? state.image) || fallback) : null;
		if (generation != renderGeneration) return;

		if (!state || !frames || !canvas) {
			renderedAnimations = [];
			previewIndex = 0;
			const unlock = await lock.lock();
			try {
				if (state && canvas) await renderImage(canvas, context, state, fallback, showOk, showAlert, true, active, pressed, rotation, backgroundActive);
			} finally {
				unlock();
			}
			return;
		}

		if (!renderedAnimations.some((animation) => animation.frames == frames)) previewIndex = 0;
		const rendered = await renderAnimation(frames, canvas, state, fallback, showOk, showAlert, pressed, rotation);
		if (generation != renderGeneration) return;

		if (active && context) {
			const outboundFrames = (context.controller == "Encoder" ? rendered.slice(0, 1) : rendered).map(({ image, delay }) => ({ image, delay }));
			setTimeout(async () => await invoke("update_animated_image", { context, frames: outboundFrames }), 10);
		}

		const ctx = canvas.getContext("2d");
		const showFrame = () => {
			if (generation != renderGeneration || !ctx) return;
			const frame = rendered[previewIndex % rendered.length];
			if (!document.hidden) {
				ctx.clearRect(0, 0, canvas.width, canvas.height);
				ctx.drawImage(frame.canvas, 0, 0);
			}
			previewIndex = (previewIndex + 1) % rendered.length;
			previewTimer = setTimeout(showFrame, frame.delay);
		};
		showFrame();
	}
	$: draw(slot, state, canvas, context, active, pressed, showOk, showAlert, $settings?.rotation, backgroundActive);

	function clearAndRedraw() {
		canvas?.getContext("2d")?.clearRect(0, 0, canvas.width, canvas.height);
		slot = slot;
	}
	$: if ($settings?.rotation != undefined) {
		clearAndRedraw();
	}

	async function triggerVirtualPress() {
		if (!active || !context || !slot) return;
		await invoke("trigger_virtual_press", { context });
	}

	$: accessibleLabel =
		label + (slot ? ": " + slot.action.name + (state?.show && (state?.text_override || state?.text) ? " - " + (state.text_override || state.text) : "") : "");
	$: resolvedDisplayWidth = displayWidth ?? width;
	$: resolvedDisplayHeight = displayHeight ?? height;
	$: wrapperStyle = directSize
		? `width: ${resolvedDisplayWidth}px; height: ${resolvedDisplayHeight}px;`
		: `transform: scale(${(112 /* desired inner size */ / size) * scale});`;
	$: backdropStyle =
		slot != null && backgroundActive && keyBgMode == "tinted" && keyBgOpacity > 0
			? ` background-color: rgba(0, 0, 0, ${Math.max(0, Math.min(1, keyBgOpacity)).toFixed(2)});`
			: "";
	$: canvasStyle =
		(directSize ? "width: 100%; height: 100%;" : `margin: ${-((size + 3 * 2 /* border */ - 132) /* desired outer size */ / 2)}px;`) + backdropStyle;
	$: isSelected = active && ((slot && $inspectedInstance == slot.context) || (context && $inspectedInstance == context));
	$: showCanvasOutline = isSelected && (!isTouchPanelZone || slot != null);
	$: roundedFull = isCircle ?? context?.controller == "Encoder";
</script>

<div class="relative" style={wrapperStyle}>
	<canvas
		bind:this={canvas}
		class="relative rounded-3xl outline-none outline-offset-2 outline-blue-500"
		class:border-3={!isTouchPanelZone || slot != null}
		class:border-neutral-700={!isTouchPanelZone || slot != null}
		style={canvasStyle}
		class:outline-solid={showCanvasOutline}
		class:rounded-full!={roundedFull}
		class:rounded-lg!={context?.controller == "Infobar"}
		class:bg-black={slot != null && (!backgroundActive || keyBgMode == "default")}
		{width}
		{height}
		draggable={slot != null}
		{tabindex}
		{role}
		aria-label={accessibleLabel}
		on:dragstart
		on:dragover
		on:drop
		on:click|stopPropagation={select}
		on:dblclick|stopPropagation={triggerVirtualPress}
		on:keydown={(e) => {
			if (!active || !context) return;
			if (e.key == "Enter") select(e);
			else if (e.key == "F2") edit();
			else if ((e.ctrlKey || e.metaKey) && e.key == "c") copy();
			else if ((e.ctrlKey || e.metaKey) && e.key == "v") paste();
			else if (e.key == "Delete") clear();
			else if (e.key == "ContextMenu" || (e.shiftKey && e.key == "F10")) contextMenu(e);
		}}
		on:keyup|stopPropagation={(e) => {
			if (!active || !context) return;
			if (e.key == " ") select(e);
		}}
		on:focus={onfocus}
		on:contextmenu={contextMenu}
	/>
	{#if (isTouchPoint || showButtonIndicator) && !slot && !isTouchPanelZone}
		<div class="absolute left-1/4 top-1/2 w-1/2 border-t-4 border-neutral-700 pointer-events-none"></div>
	{/if}
</div>

{#if $openContextMenu && $openContextMenu?.context == context}
	<div
		bind:this={contextMenuEl}
		use:portal
		class="fixed w-32 font-semibold text-sm text-neutral-300 bg-neutral-700 border border-neutral-600 rounded-lg divide-y divide-neutral-600! z-50"
		style={`left: ${$openContextMenu.x}px; top: ${$openContextMenu.y}px;`}
	>
		{#if !slot}
			<button class="flex flex-row items-center w-full p-2 hover:bg-neutral-600 transition-colors rounded-lg cursor-pointer" on:click|stopPropagation={paste}>
				<Clipboard size="18" class="text-neutral-300" />
				<span class="ml-2">{$t("key.paste")}</span>
			</button>
		{:else}
			<button class="flex flex-row items-center w-full p-2 hover:bg-neutral-600 transition-colors rounded-t-lg cursor-pointer" on:click|stopPropagation={edit}>
				<Pencil size="18" class="text-neutral-300" />
				<span class="ml-2">{$t("key.edit")}</span>
			</button>
			<button class="flex flex-row items-center w-full p-2 hover:bg-neutral-600 transition-colors cursor-pointer" on:click|stopPropagation={copy}>
				<Copy size="18" class="text-neutral-300" />
				<span class="ml-2">{$t("key.copy")}</span>
			</button>
			<button class="flex flex-row items-center w-full p-2 hover:bg-neutral-600 transition-colors rounded-b-lg cursor-pointer" on:click|stopPropagation={clear}>
				<Trash size="18" class="text-red-400" />
				<span class="ml-2">{$t("key.delete")}</span>
			</button>
		{/if}
	</div>
{/if}

{#if slot && showEditor}
	<div use:portal class="fixed inset-0 pointer-events-none z-20">
		<div class="pointer-events-auto">
			<InstanceEditor bind:instance={slot} bind:showEditor />
		</div>
	</div>
{/if}
