# Raw-protocol research tools (Knight Network / ViaVersion case study)

Two dependency-free Python 3 clients that speak Minecraft **1.20.1 (protocol 763)**
directly from a socket. They were used to debug Menace against **Knight Network**
(`play.knightnw.com`), a cracked BungeeCord network that runs ViaVersion to accept
1.20.1 clients on 1.21.11 backends, and to isolate which disconnects are *our* bug
versus server-side translation bugs. They double as an executable reference for the
1.20.1 play-phase wire format.

> The scripts read credentials from `/home/user/knight/auth.txt`
> (`username=<name>` / `password=<pass>` lines) and hard-code
> `play.knightnw.com:25565`. Edit the constants at the top for other targets.
> Offline-mode only (no encryption handshake is implemented).

## Empirical findings (all verified against the live server)

1. **Confirm Teleportation (0x00) is a bare VarInt on 1.21.11 backends.**
   The 1.20.1-era habit of appending the on-ground bool gets you kicked with
   `accept_teleportation was larger than I expected, found N bytes`.
2. **Client Information (0x08) has 8 fields in 1.20.1**: locale, view distance (u8),
   chat mode (varint), chat colors (bool), displayed skin parts (u8), main hand
   (varint), **enable text filtering (bool)**, allow server listings (bool).
   Omitting field 7 produces `An internal error occurred in your connection`.
3. **Slash commands must use Chat Command (0x04)**, not Chat Message (0x05):
   `string command (no leading /), i64 timestamp, i64 salt, varint count + argument
   signatures, varint messageCount, 3-byte acknowledgments bitmap`. Knight's auth
   plugin silently ignores `/login` sent as a chat message.
4. **Click Container (0x0B, 1.20.1)**: `u8 windowId, varint stateId, i16 slot,
   i8 button, varint mode, changedSlots (varint count; each = i16 position + full
   item slot), cursor item slot`. Menace's `click_container` now matches this
   (leading container id included). **Caveat:** ViaVersion's CONTAINER_CLICK rewrite
   for 1.20.x clients on 1.21.2+ servers crashes (`Index: 7, ItemType1_13_2`) on
   *every* well-formed encoding we tried (empty/populated predictions, cursor
   variants, stateId 0) — a server-side bug; on such stacks prefer chat commands
   over GUI clicks.
5. **Tab-Complete (0x09) in 1.20.1 is just `varint transactionId + string text`.**
   The response enumerates the server's live subcommands — an excellent discovery
   tool (it revealed the full `/is ...` command set).
6. **Chunk heightmaps** pack 7×9-bit entries per 64-bit long (leftover bits are
   skipped, entries do not straddle longs); the value is the feet-level Y of the
   highest motion-blocking block. Enough to walk blind without parsing block data.
7. **Some hub backends never spawn player entities** — across 4 areas and 900+
   spawned entities (armor stands, item frames, text displays, animals, dropped
   items) not a single type-122 player spawn was observed, while tab/chat still
   listed players. "Nobody around" is not proof of an empty server.

## Scripts

- `knight_click_probe.py` — join → (optional auth) → scripted action sequence.
  Env-driven: `CONFIRM_MODE=vbool|vonly` (teleport confirm encoding), `KIT`
  (post-join packets), `SEQ` DSL: `chat:<msg>`, `cmd:<command>`, `tab:<text>`,
  `click:<window>:<slot>:<V1..V9>`, `wait:<sec>` (comma-separated). Decodes and
  prints chat, action bar, titles, tab responses, positions, container contents.
  `V1..V9` cover the plausible 1.20.1 Click Container encodings.
- `knight_lobby_walk.py` — end-to-end demo: join, `/login`, walk a ground-glued
  ring in the lobby (heightmap navigation), hop servers via `/server`, warp to a
  player shop, snapshot visible players, then disconnect. Writes the captured
  heightmaps, path and player list as JSON for offline map rendering.

Run them with `python3 -u` (they print a live packet/event transcript).

## Skyblock / Survival investigation (Knight Network, 1.20.1 client)

Symptom: `/skyblock` and `/survival` teleport the player (confirm + position
accepted, keys granted on Skyblock), but the backend never sends chunk data
(`0x24`) for the destination. After the join the backend goes silent for
~60–90 s (no KeepAlive `0x23`, no Ping `0x32`), then emits a large burst of
tab-list entries (`|slot_N`) and the proxy kicks with
"An internal server connection error occurred" (Velocity's backend-timeout
message).

What was ruled out on the client side:
- Missing Set Player Position after the teleport confirm → added in `43d0b4e`
  (vanilla behaviour); symptom unchanged.
- KeepAlive / Ping handling → both answered; the backend stops sending them
  itself, which points at a stalled backend main thread rather than our replies.
- Independent raw client (`knight_click_probe.py`, `SEQ=cmd:login …,cmd:skyblock,wait:60`)
  shows the same kick, so this is not specific to Menace's client code.

Conclusion so far: the stall is on the Skyblock/Survival backends (chunk
generation/loading for the destination). Client-side changes cannot make the
island load. Next steps would need Knight staff, or a 1.21.x client path.
