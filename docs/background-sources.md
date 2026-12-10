# Background Source Plugins (`BackgroundSources`)

Plugins can extend OpenDeck's deck background editor with custom media importers (for example, external video platforms, stock media services, or local generators) without adding provider-specific code to OpenDeck itself.

## Manifest declaration

Add an optional `BackgroundSources` array to `manifest.json`:

```json
{
	"BackgroundSources": [
		{
			"Id": "example-media",
			"Name": "Example",
			"Icon": "assets/icon.svg",
			"AccentColor": "blue",
			"Placeholder": "Enter URL or query...",
			"ActionLabel": "Import",
			"LoadingLabel": "Importing media...",
			"Badges": ["MP4 / WebM", "≤ 200 MB"]
		}
	]
}
```

- `Id` (required): unique source identifier within the plugin.
- `Name` (required): tab label shown in the Media Source card.
- `Icon` (optional): relative path to an SVG/PNG icon inside the plugin directory.
- `AccentColor` (optional): `"blue"` (default), `"red"`, or `"emerald"`.
- `Placeholder`, `ActionLabel`, `LoadingLabel`, `Badges` (optional): declarative UI hints rendered natively by OpenDeck.

When no plugin declares `BackgroundSources`, OpenDeck renders only the local file picker.

## WebSocket protocol

### Request (`OpenDeck -> Plugin`)

```json
{
	"event": "importBackgroundSource",
	"payload": {
		"requestId": "bgsrc-1734000000000-1",
		"sourceId": "example-media",
		"input": "user input string",
		"outputDir": "/path/to/opendeck/images/<device>/<profile>/background"
	}
}
```

### Response (`Plugin -> OpenDeck`)

```json
{
	"event": "backgroundSourceResult",
	"payload": {
		"requestId": "bgsrc-1734000000000-1",
		"ok": true,
		"path": "/path/to/opendeck/images/<device>/<profile>/background/clip.mp4",
		"title": "Optional display title",
		"mediaType": "video",
		"duration": 120.5,
		"error": null
	}
}
```

## Security & isolation guarantees

- OpenDeck verifies that `backgroundSourceResult` arrives from the exact plugin UUID that was issued `requestId`.
- Plugins must write imported media directly inside the provided `outputDir`. OpenDeck canonicalizes the returned `path` and rejects paths outside `outputDir` as well as unsupported file extensions.
- Unused files left in `outputDir` are pruned automatically when the user saves, removes, or cancels the background editor.
