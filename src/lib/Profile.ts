import type { ActionInstance } from "./ActionInstance.ts";

export type ProfileBackground = {
	enabled: boolean;
	source: string;
	mediaType: "video" | "gif" | "image" | string;
	fps: number;
	fit: "cover" | "contain" | string;
	bezelGapRatio: number;
	includeEncoders: boolean;
	scale?: number;
	offsetX?: number;
	offsetY?: number;
	startSec?: number | null;
	endSec?: number | null;
	keyBgMode?: "transparent" | "tinted" | "default" | string;
	keyBgOpacity?: number;
	blackKeying?: number;
};

export type Profile = {
	device: string;
	id: string;
	keys: (ActionInstance | null)[];
	sliders: (ActionInstance | null)[];
	infobars: (ActionInstance | null)[];
	background?: ProfileBackground | null;
};
