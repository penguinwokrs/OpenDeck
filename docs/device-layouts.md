# Device Layouts

Device plugins may optionally include explicit physical layout metadata when sending a `registerDevice` event. This metadata is additive to the existing device registration payload; plugins that only send `rows`, `columns`, `encoders`, `touchpoints`, and `infobars` continue to use the legacy grid renderer.

OpenDeck currently supports `layoutVersion: 1`. Payloads with an unsupported version or invalid canvas dimensions are ignored and fall back to the legacy renderer.

```json
{
  "event": "registerDevice",
  "payload": {
    "id": "n4-example-001",
    "name": "Mirabox Stream Dock N4 Pro E",
    "rows": 2,
    "columns": 5,
    "encoders": 4,
    "touchpoints": 0,
    "infobars": 0,
    "type": 7,
    "layoutVersion": 1,
    "layout": {
      "canvas": { "width": 800, "height": 480, "unit": "px" },
      "surfaces": [
        {
          "id": "keys",
          "kind": "display",
          "x": 0,
          "y": 0,
          "width": 800,
          "height": 320,
          "pixelWidth": 800,
          "pixelHeight": 320
        },
        {
          "id": "touchstrip",
          "kind": "touchstrip",
          "x": 0,
          "y": 344,
          "width": 800,
          "height": 130,
          "pixelWidth": 800,
          "pixelHeight": 130
        }
      ],
      "controls": [
        {
          "controller": "Keypad",
          "position": 0,
          "shape": "rect",
          "x": 32,
          "y": 24,
          "width": 112,
          "height": 112,
          "pixelWidth": 112,
          "pixelHeight": 112,
          "surface": "keys"
        },
        {
          "controller": "Encoder",
          "position": 0,
          "shape": "rect",
          "x": 0,
          "y": 344,
          "width": 200,
          "height": 130,
          "pixelWidth": 200,
          "pixelHeight": 100,
          "surface": "touchstrip"
        }
      ]
    }
  }
}
```

## Schema notes

- `canvas`: defines the logical coordinate system shared by `surfaces` and `controls`.
- `surfaces`: optional physical regions. `kind` accepts `"display"` or `"touchstrip"` (`"touchpanel"` is also accepted as a backwards-compatible alias).
- `controls`: droppable controls (`Keypad`, `Encoder`, `Infobar`) in either `"rect"` (`x`, `y`, `width`, `height`) or `"circle"` (`cx`, `cy`, `r`) shape. Optional `pixelWidth` / `pixelHeight` overrides allow non-square or mixed-resolution controls to declare their render resolution independently of layout size.

## Batch Frame Transport (`capabilities.batchImages`)

Device plugins may also include an optional `capabilities` object in `registerDevice`:

```json
"capabilities": {
  "batchImages": true
}
```

When `batchImages` is `true`, OpenDeck may deliver synchronized multi-slot updates (such as deck background frames) as a single `setImages` event:

```json
{
  "event": "setImages",
  "device": "n4-example-001",
  "images": [
    { "controller": "Keypad", "position": 0, "image": "data:image/jpeg;base64,..." },
    { "controller": "Encoder", "position": 0, "image": "data:image/jpeg;base64,..." }
  ]
}
```

Plugins that do not advertise `batchImages: true` automatically continue receiving individual `setImage` events.
