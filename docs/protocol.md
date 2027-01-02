# Protocol notes — Minecraft Java 1.20.1 (protocol 763)

Everything here was derived by reading the wire with `cargo run -p menace-protocol --example dump`
/ `chunkscan` against a vanilla server, cross-checked against the archived wiki.vg pages for
1.20.1. It is the reference this client is written from, not a copy of anyone's source.

## Framing

```
frame  := varint length, body
body   := varint packet_id, payload
```

* VarInt: 7 bits per byte, little-endian groups, high bit = "more"; max 5 bytes for i32, 10 for i64.
  Values are two's complement, so `-1` encodes as `ff ff ff ff 0f`.
* A frame is at most 2^21 bytes on the vanilla server; we reject anything larger as corrupt.
* `length` counts the *body* only (id included), never itself.

### Compression (after `Set Compression` in login)

```
frame := varint length, [varint uncompressed_length, zlib(payload)]
                                    ^ 0 means "this one is not compressed"
```

The server compresses payloads ≥ the negotiated threshold (vanilla uses 256) and leaves smaller
ones alone, but with the `0` prefix still present. Getting this wrong desynchronises the stream
immediately — the first symptom is a packet id that makes no sense.

### Encryption

After the client sends `Encryption Response`, **every** byte on the socket is AES-128-CFB8 with
key = IV = the shared secret, in both directions, including the length prefix. CFB8 is a stream
cipher (one byte of keystream per byte of ciphertext), so it can be applied to whatever each
`read()` returns; there is no block alignment to care about. `crates/protocol/src/crypt.rs` is a
hand-rolled CFB8 over the `aes` crate.

## Login

Clientbound: `0x00` Disconnect, `0x01` Encryption Request, `0x02` Login Success,
`0x03` Set Compression, `0x04` Login Plugin Request.
Serverbound: `0x00` Login Start, `0x01` Encryption Response, `0x02` Login Acknowledged.

Flow (offline mode, no auth):

```
C → Handshake(next_state=2), Login Start(name)
S → Set Compression(256)          → all further frames are compressed
S → Login Success(uuid, name, props)
C → Login Acknowledged             → state becomes Play
S → Join Game (0x28), registry data, chunks…
```

Online mode inserts `Encryption Request`/`Response` between Login Start and compression:
the server sends its RSA public key (DER, X.509 `SubjectPublicKeyInfo`) plus a verify token;
the client generates a 16-byte shared secret, RSA-PKCS#1-v1.5-encrypts both the secret and the
token, POSTs `sha1(server_id + secret + public_key)` to `sessionserver.mojang.com` (signed form
`-`) along with its Minecraft access token and selected profile UUID — this is the client-side
part of online mode — and sends both ciphertexts back. Then everything is CFB8.

> Online mode (`--online`) resolves the account with the MS device-code flow
> (`menace-auth`): device code → Xbox Live → XSTS → Minecraft access token → profile, and sends
> the real profile UUID in the Login Start packet. The session join POST happens inside the
> Encryption Request handler, before encryption starts; see `docs/architecture.md`.

## Play — the packets this client cares about

Clientbound (id, name, why we read it):

| id | packet | use |
| --- | --- | --- |
| 0x1A | Disconnect | stop the loop, surface the reason |
| 0x23 | Keep Alive | reply, or get kicked after 30 s |
| 0x24 | Chunk Data and Update Light | the world |
| 0x28 | Login (play) | entity id, gamemode, dimension, view distance, registry NBT |
| 0x32 | Ping | pong (latency) |
| 0x3A | Player Info Update | tab list: names, gamemode, latency |
| 0x3C | Synchronize Player Position | authoritative teleport / correction |
| 0x43 | Update Section Blocks | single-block changes |
| 0x4E | Set Center Chunk | tracking centre |
| 0x4F | Set Render Distance | — |
| 0x57 | Set Health | health/food, death |
| 0x64 | System Chat Message | chat, command feedback |

Serverbound: `0x00` Confirm Teleportation, `0x04` Chat Command, `0x05` Chat Message,
`0x07` Client Command, `0x08` Client Information, `0x10` Interact, `0x12` Keep Alive,
`0x13`–`0x16` movement, `0x1D` Player Action, `0x1E` Player Command, `0x1F` Player Input,
`0x20` Pong, `0x28` Set Held Item, `0x2F` Swing Arm, `0x31` Use Item On, `0x32` Use Item.

> **Knight/Grim movement notes (live-verified):** there is no Player Input
> packet in 1.20.1 (it arrived in 1.21.2) — sending anything at `0x1F`
> makes ViaVersion kick with a DecoderException. Grim on the 1.21.11
> backend only movement-checks rotation-bearing packets (POSROT whose yaw
> changed, and POSROT streams right after teleport confirms); POS-only
> claims are trusted. Our sender therefore emits POS-only while moving,
> ROT for yaw changes while stationary, and no post-teleport announce
> packet. See `crates/bot/src/bot.rs` tick path.

### Player Info Update (0x3A)

This is the one packet whose layout is easy to get *nearly* right. It opens with a bitmask of
actions, and each entry then carries only the fields for the bits that are set:

| bit | action | fields |
| --- | --- | --- |
| 0x01 | add player | name (String), properties (name/value/optional signature — skin data) |
| 0x02 | initialize chat | optional session: UUID, expiry, key, signature |
| 0x04 | game mode | VarInt |
| 0x08 | listed | bool |
| 0x10 | latency | VarInt |
| 0x20 | display name | optional chat component |
| 0x40 | list order | VarInt |

Since 1.19.3 `add player` is **only** the profile. Reading a gamemode and a latency inside it — the
1.18 layout — runs the reader out of bytes a few fields later, the packet is dropped, and the tab
list stays empty with no error anyone notices. `crates/protocol/src/packets.rs` has a regression
test built from a byte string a real 1.20.1 server sent us.

### Client Information

The server uses our reported view distance to decide how many chunks to send, and our locale/main
hand for chat. Menace sends `view_distance` from `--view-distance` (default 8, server clamps it).

## Chunk Data and Update Light (0x24)

```
i32 chunk_x, i32 chunk_z
NBT heightmaps                 // compound, empty root name, MOTION_BLOCKING / WORLD_SURFACE
VarInt size, byte[size] data    // all sections, concatenated
VarInt block_entity_count
  u8 packed_xz (x<<4|z), i16 y, VarInt type, NBT data
bool trust_edges
BitSet sky_light_mask, block_light_mask, empty_sky, empty_block
VarInt sky_count,   per array: VarInt 2048, byte[2048]
VarInt block_count, per array: VarInt 2048, byte[2048]
```

Field order for the sections (1.18+ — the "chunk column" is gone, everything is sections):

```
per section (24 of them for height 384, min_y -64):
  i16 block_count                      // non-air blocks, our sanity check
  Paletted Container block_states      // 4096 entries
  Paletted Container biomes            // 64 entries
```

`Paletted Container`:

```
u8 bits_per_entry
if bits == 0:  VarInt value                      // single valued, whole section is this
else:
   if bits <= 8: VarInt palette_len, VarInt entry[p]
   VarInt long_count, u64 long_count            // packed data, *no* straddling
```

Packing: `values_per_long = 64 / bits`, entries packed from the low bits up, and an entry never
spans two longs — the leftover bits are padding. For 4096 entries that is
`ceil(4096 / (64/bits))` longs: 256 at 4 bits, 342 at 5, 1024 at 15. `bits > 8` means "global
palette": the values *are* block state ids and there is no palette list.

Three things that are easy to get wrong, all of which bit us:

1. **`size` may be larger than the sections need.** Vanilla occasionally writes a padded blob
   (MC-131684); the extra bytes must be skipped, not parsed. Trust the length, not the content.
2. **Block entities are *after* the blob**, despite living in the same field conceptually.
3. **Light and block-entity payloads are optional for us.** Menace decodes sections and then
   parses block entities best-effort, stopping at the first entry it does not understand
   (spawner data, unknown mod tags). Light is skipped entirely — the renderer bakes per-face
   shading and the physics never reads it. Previously an unparsable block entity failed the
   whole packet, which silently dropped the chunk *under the player*, and a client that is
   missing that chunk refuses to move. That was a real "the bot is frozen" bug.

## Heightmaps

A compound with one or two `TAG_Long_Array`s (`MOTION_BLOCKING`, `WORLD_SURFACE`), 256 entries at
`ceil(log2(height+1))` bits — 9 bits / 37 longs for height 384. We only use the arrays to sanity
check the section count; the server's block data is authoritative.

## Positions, angles, and movement

* Block position: `i64` `((x & 0x3FFFFFF) << 38) | ((z & 0x3FFFFFF) << 12) | (y & 0xFFF)`,
  all fields sign-extended on read.
* Rotation: `f32` degrees. Yaw 0 = +Z (south), increasing clockwise seen from above.
  Pitch positive = down, -90 = straight up.
* `Synchronize Player Position` (0x3C) is authoritative and must be confirmed with
  `Confirm Teleportation` (0x00) carrying its teleport id, or the server re-sends it forever.
* The client has to run the same physics the server does, otherwise it gets `moved wrongly`
  corrections: gravity 0.08/tick, drag 0.98 vertical, terminal speeds walk 0.2158,
  sprint 0.2806, sneak 0.0655 blocks/tick, fly 0.22, jump 0.42, step-up 0.6 (a full
  block takes a jump — auto-stepping it is what the server rubber-bands),
  hitbox 0.6×1.8, eye 1.62 (1.27 sneaking), 20 ticks per second, and a movement
  packet every tick like vanilla's `sendPosition` (smallest sufficient variant).
* **Flight is a server-side permission, not a client choice.** Being in creative does not mean
  flying: the server sends `Player Abilities` (clientbound `0x34`) with the flying/allow-flying
  bits, and the client toggles flight by sending `Player Abilities` back (serverbound `0x1C`,
  `u8 flags, f32 flying speed, f32 fov`) — `Player Command` has no flying action in 1.20.1.
  A client that decides on its own that it can fly moves at 4.4 m/s while the server still has it
  walking, so every single tick is corrected and the player appears frozen in place. That is
  exactly the bug this client had, and it is why `state.flying` now only ever comes from the
  server.

## Digging and placing

* Survival: `Player Action` `0` (start) → wait the computed break time, `2` (finish).
  Every action carries a monotonically increasing sequence number. Vanilla ignores `Finish`
  that arrives too early, and if it ignores it the block never breaks — the classic symptom is
  "my bot keeps digging the same block".
* Creative: `Player Action 0` then `1`… actually just `0` immediately followed by `2`
  (instant break) is what the vanilla server accepts; Menace sends start+finish in the same tick.
* Placing: `Use Item On` (0x31) with hand, block position, face, cursor position inside the block
  (0.5, 0.5, 0.5 is fine), and the "inside block" flag false. The item must be in the selected
  hotbar slot server-side, so creative mode needs `Set Creative Mode Slot` +
  `Set Held Item` before placing.

## Chat

`Chat Message` (serverbound 0x05) is a plain string plus a timestamp, salt, signature and
"message count" (all zero in offline mode). Replies arrive as `System Chat Message` (0x64), whose
payload is a JSON chat component — `crates/json` parses it and `plain()` flattens it to text.

## Serverbound packet ids actually used

| id | packet | notes |
| --- | --- | --- |
| 0x00 | Confirm Teleportation | required after every clientbound teleport, or it repeats |
| 0x04 | Chat Command | server commands, without the leading `/` |
| 0x05 | Chat Message | timestamp/salt/signature/count all zero in offline mode |
| 0x07 | Client Command | respawn / stats |
| 0x08 | Client Information | locale, view distance, hand, cape, chat colours |
| 0x10 | Interact | attack / interact / interact-at |
| 0x12 | Keep Alive | echo the id |
| 0x13–0x16 | movement | position, position+rotation, rotation, on-ground |
| 0x1C | Player Abilities | creative flight on/off |
| 0x1D | Player Action | dig start/finish/cancel, drop item |
| 0x1E | Player Command | sneak/sprint/leave bed |
| 0x20 | Pong | |
| 0x28 | Set Held Item | hotbar slot |
| 0x2F | Swing Arm | |
| 0x31 | Use Item On | placing |
| 0x32 | Use Item | |
| 0x05+ | Set Creative Mode Slot | creative inventory (0x30) |

## Things that are *not* in this client

* Protocol versions other than 763. The play packet ids are version specific; 1.20.2+ also moved
  configuration into its own state, which this client does not implement.
* Light, block entities beyond best effort, entities' metadata/models, sounds, scoreboards,
  teams, maps, and everything else that only affects pixels. (Inventories *are* tracked since
  0.2.0: the player inventory, open containers and container clicks — see `docs/library.md`;
  what is missing is rendering container screens in the browser and item NBT.)
