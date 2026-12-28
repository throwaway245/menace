# Controls

Menace runs in the browser at http://localhost:8080 (the gateway). Keyboard
and mouse work like a normal first-person client, plus a top-down
Minecraft Dungeons-style mode for click-to-act play.

## Top-down mode

| Input | Action |
|---|---|
| **V** | Toggle top-down view |
| Mouse wheel | Zoom (top-down only) |
| Left click on ground | Walk there (A* pathfinding around walls and up single-block steps) |
| Left click on a mob | Attack it (walks into reach first) |
| Left click on a chest, barrel, furnace, door, or similar | Walk over and use it (opens containers) |
| Keyboard movement (WASD) | Cancels the current order |

Notices appear in the status line: `arrived`, `opened chest`, `no path there`.
`cancel_order` on the gateway stops the current order.

## First-person and HUD

| Key | Action |
|---|---|
| WASD | Move |
| Space | Jump |
| Shift | Sneak |
| Ctrl | Sprint |
| Mouse | Look (click the canvas to capture the mouse) |
| Esc | Release the mouse |
| 1–9 | Select hotbar slot |
| T | Chat |
| Tab | Tab list |
| F | Toggle flight (needs creative) |
| F1 | Toggle HUD |
| F3 | Debug overlay |

## Gateway API

The browser talks to the gateway over `ws://localhost:8080/ws`. Commands are
JSON objects with a `t` field, for example `{"t":"chat","message":"/tp Menace 0 150 0"}`.
Item and GUI sprites are served from `/assets/*` (block atlas, item atlas, HUD
sheets, font). See `docs/protocol.md` for the packet side.
