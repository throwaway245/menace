'use strict';
/*
 * Menace — the browser client.
 *
 * The Rust gateway owns the connection and the authoritative world; this file
 * is a WebGL2 view of that world plus an input device.  Everything arrives over
 * one WebSocket:
 *
 *   0x10 block table   names, per-state shape/flags/props, per-name colours
 *   0x01 chunk         cx, cz, non-empty sections with a packed palette
 *   0x02 block edits   (x, y, z, state)
 *   0x03 unload chunk  cx, cz
 *   JSON               hello / state / chat / event
 */

// ----------------------------------------------------------------- utilities
const CHUNK = 16;
const SECTION_VOLUME = 4096;
const clamp = (v, lo, hi) => (v < lo ? lo : v > hi ? hi : v);
const lerp = (a, b, t) => a + (b - a) * t;

function hash3(x, y, z) {
  let h = Math.imul(x | 0, 374761393) + Math.imul(y | 0, 668265263) + Math.imul(z | 0, 1442695041);
  h = Math.imul(h ^ (h >>> 13), 1274126177);
  return ((h ^ (h >>> 16)) >>> 0) / 4294967295;
}

// ------------------------------------------------------------------ the tables
const SHAPE = {
  AIR: 0, CUBE: 1, SLAB: 2, STAIRS: 3, CROSS: 4, LIQUID: 5, FLAT: 6, FENCE: 7,
  PANE: 8, DOOR: 9, TRAPDOOR: 10, SMALLBOX: 11, SIGN: 12, LADDER: 13, RAIL: 14,
  INVISIBLE: 15,
};
const FLAG_OPAQUE = 1, FLAG_SOLID = 2, FLAG_CUTOUT = 4, FLAG_WATER = 8;

const blocks = {
  ready: false,
  names: [],
  colors: [],       // [r,g,b,tintFlag] per name
  nameOfState: null,
  shapeOfState: null,
  flagsOfState: null,
  propsOfState: null,
  count: 0,
  airState: 0,
};

const world = {
  minY: -64,
  height: 384,
  chunks: new Map(),     // chunkKey(cx, cz) -> {cx, cz, secs: Map(sectionIndex -> section)}
  meshQueue: [],
  queued: new Set(),
};

// Chunk keys are numbers: string concatenation in `blockAt` (called tens of
// millions of times while meshing) was by far the hottest thing in the client.
const chunkKey = (cx, cz) => cx * 33554432 + cz;

// Everything the mesher needs, laid out as flat arrays indexed by block state,
// so the inner loop does nothing but array lookups.
const STATE = {
  shape: null,      // Uint8Array
  boxes: null,      // Array<Array<[x0,y0,z0,x1,y1,z1]>>
  opaque: null,     // Uint8Array (1 = full opaque cube)
  transparent: null,// Uint8Array (1 = draw in the translucent pass)
  rgbTop: null,     // Float32Array *3
  rgbSide: null,
  rgbBottom: null,
};

function buildStateTables() {
  const count = blocks.count;
  const shape = new Uint8Array(count);
  const opaque = new Uint8Array(count);
  const transparent = new Uint8Array(count);
  const top = new Float32Array(count * 3);
  const side = new Float32Array(count * 3);
  const bottom = new Float32Array(count * 3);
  const boxes = new Array(count);

  for (let id = 0; id < count; id++) {
    const sh = blocks.shapeOfState[id];
    const flags = blocks.flagsOfState[id];
    const props = blocks.propsOfState[id];
    const name = blocks.names[blocks.nameOfState[id]];
    const color = blocks.colors[blocks.nameOfState[id]] || [128, 128, 128, 0];

    shape[id] = sh;
    opaque[id] = sh === SHAPE.CUBE && (flags & FLAG_OPAQUE) !== 0 ? 1 : 0;
    transparent[id] =
      (flags & FLAG_WATER) !== 0 ||
      sh === SHAPE.LIQUID ||
      (!(flags & FLAG_OPAQUE) && /glass|ice|leaves|water|slime|honey/.test(name))
        ? 1
        : 0;

    let r = color[0] / 255, g = color[1] / 255, b = color[2] / 255;
    if (color[3]) {
      const kind = tintKind(name);
      if (kind === 'foliage') { r *= 1.05; g *= 1.28; b *= 0.62; }
      else if (kind === 'water') { r *= 0.55; g *= 0.85; b *= 1.55; }
    }
    const tint = tintOf(name);
    const pick = (key) => {
      if (tint && tint[key]) return tint[key];
      if (tint && tint.top && key !== 'top') return tint.top;
      return [r, g, b];
    };
    const t = pick('top'), s2 = pick('side'), bo = tint && tint.bottom ? tint.bottom : s2;
    top[id * 3] = t[0]; top[id * 3 + 1] = t[1]; top[id * 3 + 2] = t[2];
    side[id * 3] = s2[0]; side[id * 3 + 1] = s2[1]; side[id * 3 + 2] = s2[2];
    bottom[id * 3] = bo[0]; bottom[id * 3 + 1] = bo[1]; bottom[id * 3 + 2] = bo[2];

    boxes[id] = boxOf(sh, props);
  }

  STATE.shape = shape;
  STATE.opaque = opaque;
  STATE.transparent = transparent;
  STATE.rgbTop = top;
  STATE.rgbSide = side;
  STATE.rgbBottom = bottom;
  STATE.boxes = boxes;
}

function decodeBlockTable(buffer) {
  const dv = new DataView(buffer);
  let o = 1; // message id
  const nameCount = dv.getUint16(o, true); o += 2;
  const decoder = new TextDecoder();
  const names = [];
  for (let i = 0; i < nameCount; i++) {
    const len = dv.getUint16(o, true); o += 2;
    names.push(decoder.decode(new Uint8Array(buffer, o, len)));
    o += len;
  }
  const stateCount = dv.getUint32(o, true); o += 4;
  const nameOfState = new Uint16Array(stateCount);
  const shapeOfState = new Uint8Array(stateCount);
  const flagsOfState = new Uint8Array(stateCount);
  const propsOfState = new Uint16Array(stateCount);
  for (let i = 0; i < stateCount; i++) {
    nameOfState[i] = dv.getUint16(o, true);
    shapeOfState[i] = dv.getUint8(o + 2);
    flagsOfState[i] = dv.getUint8(o + 3);
    propsOfState[i] = dv.getUint16(o + 4, true);
    o += 6;
  }
  const colors = [];
  for (let i = 0; i < nameCount; i++) {
    colors.push([dv.getUint8(o), dv.getUint8(o + 1), dv.getUint8(o + 2), dv.getUint8(o + 3)]);
    o += 4;
  }
  blocks.names = names;
  blocks.colors = colors;
  blocks.nameOfState = nameOfState;
  blocks.shapeOfState = shapeOfState;
  blocks.flagsOfState = flagsOfState;
  blocks.propsOfState = propsOfState;
  blocks.count = stateCount;
  blocks.airState = 0;
  for (let i = 0; i < stateCount; i++) {
    if (shapeOfState[i] === SHAPE.AIR) { blocks.airState = i; break; }
  }
  blocks.ready = true;
  buildStateTables();
}

const stateName = (id) => (id >= 0 && id < blocks.count ? blocks.names[blocks.nameOfState[id]] : 'air');
const stateShape = (id) => (id >= 0 && id < blocks.count ? blocks.shapeOfState[id] : SHAPE.AIR);
const stateFlags = (id) => (id >= 0 && id < blocks.count ? blocks.flagsOfState[id] : 0);
const stateProps = (id) => (id >= 0 && id < blocks.count ? blocks.propsOfState[id] : 0);
// A few blocks read badly as their texture average (grass looks like mud), so
// give them hand-picked per-face colours, in sRGB 0..1.
const FACE_TINTS = {
  grass_block: { top: [0.47, 0.73, 0.34], side: [0.51, 0.41, 0.27] },
  grass: { top: [0.44, 0.70, 0.32] },
  fern: { top: [0.40, 0.66, 0.30] },
  tall_grass: { top: [0.44, 0.70, 0.32] },
  oak_leaves: { top: [0.35, 0.54, 0.22] },
  jungle_leaves: { top: [0.30, 0.53, 0.18] },
  birch_leaves: { top: [0.47, 0.62, 0.30] },
  spruce_leaves: { top: [0.27, 0.42, 0.24] },
  water: { top: [0.25, 0.42, 0.83], side: [0.20, 0.35, 0.75] },
  lava: { top: [0.92, 0.53, 0.13], side: [0.86, 0.44, 0.10] },
  mycelium: { top: [0.55, 0.46, 0.54] },
  podzol: { top: [0.42, 0.29, 0.15] },
  sugar_cane: { top: [0.55, 0.75, 0.42] },
  vine: { top: [0.30, 0.48, 0.20] },
  lily_pad: { top: [0.30, 0.52, 0.22] },
  redstone_wire: { top: [0.70, 0.10, 0.08] },
  netherrack: { top: [0.53, 0.26, 0.26] },
};

// Vanilla stores grass/leaves/water as greyscale textures plus a tint flag; the
// biome colour is applied at runtime.  Approximate it with fixed tints.
const TINT_COLORS = {
  foliage: [0.62, 0.86, 0.44],
  water: [0.32, 0.50, 0.92],
};

function tintKind(name) {
  const short = name.replace(/^minecraft:/, '');
  if (/water|bubble/.test(short)) return 'water';
  if (/leaves|vine|grass|fern|lily_pad|sugar_cane|moss|azalea|pink_petals/.test(short)) return 'foliage';
  return null;
}

function tintOf(name) {
  return FACE_TINTS[name] || FACE_TINTS[name.replace(/^minecraft:/, '')] || null;
}

const stateColor = (id) => {
  const name = blocks.nameOfState[Math.max(0, Math.min(id, blocks.count - 1))];
  return blocks.colors[name] || [128, 128, 128, 0];
};

// ---------------------------------------------------------------- world access
function decodeSection(sec) {
  if (sec.decoded) return sec.decoded;
  const out = new Uint16Array(SECTION_VOLUME);
  if (sec.bits === 0) {
    out.fill(sec.palette[0] ?? 0);
  } else {
    const perWord = (32 / sec.bits) | 0;
    const mask = (1 << sec.bits) - 1;
    const words = sec.words;
    for (let i = 0; i < SECTION_VOLUME; i++) {
      const w = (i / perWord) | 0;
      const shift = (i % perWord) * sec.bits;
      out[i] = sec.palette[(words[w] >>> shift) & mask] ?? 0;
    }
  }
  sec.decoded = out;
  return out;
}

function decodeChunk(buffer) {
  const dv = new DataView(buffer);
  const cx = dv.getInt32(1, true);
  const cz = dv.getInt32(5, true);
  const count = dv.getUint8(9);
  let o = 10;
  const secs = new Map();
  for (let i = 0; i < count; i++) {
    const sy = dv.getInt8(o); o += 1;
    const paletteLen = dv.getUint16(o, true); o += 2;
    const palette = new Uint16Array(paletteLen);
    for (let p = 0; p < paletteLen; p++) { palette[p] = dv.getUint16(o, true); o += 2; }
    const bits = dv.getUint8(o); o += 1;
    let words = null;
    if (bits > 0) {
      const wordCount = dv.getUint16(o, true); o += 2;
      words = new Uint32Array(wordCount);
      for (let w = 0; w < wordCount; w++) { words[w] = dv.getUint32(o, true); o += 4; }
    }
    // `sy` is the absolute section Y (e.g. -4 for y -64..-49), so a section's
    // base block Y is `sy * 16`.
    secs.set(sy, { palette, bits, words, decoded: null });
  }
  world.chunks.set(chunkKey(cx, cz), { cx, cz, secs });
  queueMesh(cx, cz);
  // a fresh chunk changes what its neighbours should cull
  queueMesh(cx - 1, cz); queueMesh(cx + 1, cz);
  queueMesh(cx, cz - 1); queueMesh(cx, cz + 1);
}

function sectionAt(cx, cz, si) {
  const chunk = world.chunks.get(chunkKey(cx, cz));
  if (!chunk) return null;
  return chunk.secs.get(si) || null;
}

/** Block state id at world coordinates, or -1 when the chunk isn't loaded. */
function blockAt(x, y, z) {
  if (y < world.minY || y >= world.minY + world.height) return blocks.airState;
  const cx = x >> 4, cz = z >> 4;
  const chunk = world.chunks.get(chunkKey(cx, cz));
  if (!chunk) return -1;
  const sec = chunk.secs.get(y >> 4);
  if (!sec) return blocks.airState;
  const data = decodeSection(sec);
  return data[((y & 15) * 16 + (z & 15)) * 16 + (x & 15)];
}

function setBlock(x, y, z, state) {
  const cx = x >> 4, cz = z >> 4;
  const chunk = world.chunks.get(chunkKey(cx, cz));
  if (!chunk) return;
  const sy = y >> 4;
  let sec = chunk.secs.get(sy);
  if (!sec) {
    sec = { palette: new Uint16Array([blocks.airState]), bits: 0, words: null, decoded: null };
    chunk.secs.set(sy, sec);
  }
  const data = decodeSection(sec);
  const index = ((y & 15) * 16 + (z & 15)) * 16 + (x & 15);
  if (data[index] === state) return;
  data[index] = state;
  queueMesh(cx, cz);
  if ((x & 15) === 0) queueMesh(cx - 1, cz);
  if ((x & 15) === 15) queueMesh(cx + 1, cz);
  if ((z & 15) === 0) queueMesh(cx, cz - 1);
  if ((z & 15) === 15) queueMesh(cx, cz + 1);
}

function unloadChunk(cx, cz) {
  world.chunks.delete(chunkKey(cx, cz));
  const mesh = meshes.get(chunkKey(cx, cz));
  if (mesh) destroyMesh(mesh);
  meshes.delete(chunkKey(cx, cz));
}

let lastSortChunk = null;

/// Chunks the player is standing in, which is what the mesh window is centred on.
function playerChunk() {
  return [Math.floor(view.eye[0] / 16), Math.floor(view.eye[2] / 16)];
}

/// Is this chunk close enough to be worth meshing?  The server keeps sending
/// chunks it thinks we might want; meshing all of them costs both time and GPU
/// memory, and on a software renderer that is the whole frame budget.  One
/// chunk beyond the fog distance is meshed too, so the far edge is not a hole.
function inMeshWindow(cx, cz) {
  const [pcx, pcz] = playerChunk();
  const r = view.renderDistance + 1;
  return Math.abs(cx - pcx) <= r && Math.abs(cz - pcz) <= r;
}

/// Mesh the nearest missing chunk first: with a long queue that is the
/// difference between seeing the world immediately and seeing it in a minute.
/// Also called when the player crosses a chunk border, to pick up the chunks
/// that just came into range and drop the meshes that left it.
function sortMeshQueue() {
  const [pcx, pcz] = playerChunk();
  const key = `${pcx},${pcz}`;
  if (lastSortChunk === key) return;
  lastSortChunk = key;

  const r = view.renderDistance + 1;
  for (let cx = pcx - r; cx <= pcx + r; cx++) {
    for (let cz = pcz - r; cz <= pcz + r; cz++) {
      const k = chunkKey(cx, cz);
      if (world.chunks.has(k) && !meshes.has(k)) queueMesh(cx, cz);
    }
  }

  // forget meshes well outside the window: the GPU buffers are the biggest
  // thing this client holds, and they are cheap to rebuild
  const evict = r + 3;
  for (const [k, mesh] of meshes) {
    if (Math.abs(mesh.cx - pcx) > evict || Math.abs(mesh.cz - pcz) > evict) {
      destroyMesh(mesh);
      meshes.delete(k);
    }
  }

  world.meshQueue.sort((a, b) => {
    const acx = Math.round(a / 33554432), acz = a - acx * 33554432;
    const bcx = Math.round(b / 33554432), bcz = b - bcx * 33554432;
    const da = (acx - pcx) ** 2 + (acz - pcz) ** 2;
    const db = (bcx - pcx) ** 2 + (bcz - pcz) ** 2;
    return da - db;
  });
}

function queueMesh(cx, cz) {
  const k = chunkKey(cx, cz);
  if (world.queued.has(k)) return;
  if (!world.chunks.has(k)) return;
  if (!inMeshWindow(cx, cz)) return;
  world.queued.add(k);
  world.meshQueue.push(k);
}

// ------------------------------------------------------------------- geometry
const FACES = [
  { n: [0, 1, 0], v: [[0, 1, 0], [0, 1, 1], [1, 1, 1], [1, 1, 0]], shade: 1.0, axis: 1, pos: 1 },
  { n: [0, -1, 0], v: [[0, 0, 1], [0, 0, 0], [1, 0, 0], [1, 0, 1]], shade: 0.52, axis: 1, pos: 0 },
  { n: [0, 0, 1], v: [[1, 0, 1], [0, 0, 1], [0, 1, 1], [1, 1, 1]], shade: 0.82, axis: 2, pos: 1 },
  { n: [0, 0, -1], v: [[0, 0, 0], [1, 0, 0], [1, 1, 0], [0, 1, 0]], shade: 0.74, axis: 2, pos: 0 },
  { n: [1, 0, 0], v: [[1, 0, 0], [1, 0, 1], [1, 1, 1], [1, 1, 0]], shade: 0.92, axis: 0, pos: 1 },
  { n: [-1, 0, 0], v: [[0, 0, 1], [0, 0, 0], [0, 1, 0], [0, 1, 1]], shade: 0.68, axis: 0, pos: 0 },
];

const QUAD_ORDER = [0, 1, 2, 0, 2, 3];

class Geo {
  constructor() { this.solid = []; this.trans = []; }

  /// Emit one axis-aligned face of a box.  Vertex layout: position (3),
  /// colour (3), normal (3) — 9 floats, matching the shader attributes.
  face(target, x, y, z, box, f, r, g, b, shade) {
    const x0 = box[0], y0 = box[1], z0 = box[2];
    const x1 = box[3], y1 = box[4], z1 = box[5];
    const n = f.n, v = f.v;
    const rr = r * shade, gg = g * shade, bb = b * shade;
    for (let k = 0; k < 6; k++) {
      const c = v[QUAD_ORDER[k]];
      target.push(
        x + (c[0] ? x1 : x0),
        y + (c[1] ? y1 : y0),
        z + (c[2] ? z1 : z0),
        rr, gg, bb, n[0], n[1], n[2],
      );
    }
  }

  /// Emit an arbitrary quad (used by crossed plant sprites).
  quad(target, x, y, z, v, r, g, b, shade, n) {
    const rr = r * shade, gg = g * shade, bb = b * shade;
    for (let k = 0; k < 6; k++) {
      const c = v[QUAD_ORDER[k]];
      target.push(x + c[0], y + c[1], z + c[2], rr, gg, bb, n[0], n[1], n[2]);
    }
  }
}

function boxOf(shape, props) {
  const half = (props >> 3) & 1;
  const level = (props >> 6) & 0xF;
  switch (shape) {
    case SHAPE.CUBE: return [[0, 0, 0, 1, 1, 1]];
    case SHAPE.SLAB: return half ? [[0, 0.5, 0, 1, 1, 1]] : [[0, 0, 0, 1, 0.5, 1]];
    case SHAPE.STAIRS: return half
      ? [[0, 0.5, 0, 1, 1, 1], [0, 0, 0, 1, 0.5, 0.5]]
      : [[0, 0, 0, 1, 0.5, 1], [0, 0.5, 0, 1, 1, 0.5]];
    case SHAPE.LIQUID: return [[0, 0, 0, 1, 0.88, 1]];
    case SHAPE.FLAT: {
      const h = level > 0 ? level / 8 : 1;
      return [[0, 0, 0, 1, Math.min(h, 1), 1]];
    }
    case SHAPE.FENCE: return [[0.375, 0, 0.375, 0.625, 1, 0.625]];
    case SHAPE.PANE: return [[0.4375, 0, 0, 0.5625, 1, 1], [0, 0, 0.4375, 1, 1, 0.5625]];
    case SHAPE.TRAPDOOR: return half ? [[0, 0.8125, 0, 1, 1, 1]] : [[0, 0, 0, 1, 0.1875, 1]];
    case SHAPE.DOOR: return [[0, 0, 0, 1, 1, 0.1875]];
    case SHAPE.SIGN: return [[0.4375, 0, 0.4375, 0.5625, 1, 0.5625]];
    case SHAPE.LADDER: return [[0, 0, 0, 1, 1, 0.125]];
    case SHAPE.RAIL: return [[0, 0, 0, 1, 0.0625, 1]];
    case SHAPE.SMALLBOX: return [[0.25, 0, 0.25, 0.75, 0.75, 0.75]];
    default: return [[0, 0, 0, 1, 1, 1]];
  }
}

function isOpaqueCube(state) {
  return state >= 0 && stateShape(state) === SHAPE.CUBE && (stateFlags(state) & FLAG_OPAQUE) !== 0;
}

/// Meshing is the hot path of the whole client, so it reads precomputed state
/// tables and never allocates inside the block loop.
const CROSS_A = [[0.15, 0, 0.15], [0.85, 0, 0.85], [0.85, 1, 0.85], [0.15, 1, 0.15]];
const CROSS_B = [[0.85, 0, 0.15], [0.15, 0, 0.85], [0.15, 1, 0.85], [0.85, 1, 0.15]];
const CROSS_A_BACK = [CROSS_A[1], CROSS_A[0], CROSS_A[3], CROSS_A[2]];
const CROSS_B_BACK = [CROSS_B[1], CROSS_B[0], CROSS_B[3], CROSS_B[2]];
const NORMAL_Z = [0, 0, 1];
const NORMAL_Z_BACK = [0, 0, -1];

/// Meshing is the hottest path in the client: it reads the precomputed state
/// tables, uses numeric chunk keys and allocates nothing per block.
function meshChunk(cx, cz) {
  const chunk = world.chunks.get(chunkKey(cx, cz));
  if (!chunk) return null;
  const geo = new Geo();
  const bx = cx * CHUNK, bz = cz * CHUNK;
  const air = blocks.airState;
  const shapeOf = STATE.shape, opaqueOf = STATE.opaque, transOf = STATE.transparent;
  const rgbTop = STATE.rgbTop, rgbSide = STATE.rgbSide, rgbBottom = STATE.rgbBottom;
  const boxesOf = STATE.boxes;

  for (const [sy, sec] of chunk.secs) {
    const data = decodeSection(sec);
    const baseY = sy * CHUNK;
    for (let i = 0; i < SECTION_VOLUME; i++) {
      const state = data[i];
      if (state === air) continue;
      const shape = shapeOf[state];
      if (shape === SHAPE.AIR || shape === SHAPE.INVISIBLE) continue;

      // section index layout: (y << 8) | (z << 4) | x
      const lx = i & 15, lz = (i >> 4) & 15, ly = i >> 8;
      const x = bx + lx, y = baseY + ly, z = bz + lz;
      const jitter = 0.94 + 0.12 * hash3(x, y, z);
      const transparent = transOf[state] === 1;
      const target = transparent ? geo.trans : geo.solid;
      const s3 = state * 3;
      const topR = rgbTop[s3], topG = rgbTop[s3 + 1], topB = rgbTop[s3 + 2];
      const sideR = rgbSide[s3], sideG = rgbSide[s3 + 1], sideB = rgbSide[s3 + 2];
      const botR = rgbBottom[s3], botG = rgbBottom[s3 + 1], botB = rgbBottom[s3 + 2];

      if (shape === SHAPE.CROSS) {
        const rr = topR * jitter, gg = topG * jitter, bb = topB * jitter;
        geo.quad(target, x, y, z, CROSS_A, rr, gg, bb, 0.95, NORMAL_Z);
        geo.quad(target, x, y, z, CROSS_B, rr, gg, bb, 0.95, NORMAL_Z);
        geo.quad(target, x, y, z, CROSS_A_BACK, rr, gg, bb, 0.88, NORMAL_Z_BACK);
        geo.quad(target, x, y, z, CROSS_B_BACK, rr, gg, bb, 0.88, NORMAL_Z_BACK);
        continue;
      }

      const boxes = boxesOf[state];
      for (let bi = 0; bi < boxes.length; bi++) {
        const box = boxes[bi];
        const x0 = box[0], y0 = box[1], z0 = box[2];
        const x1 = box[3], y1 = box[4], z1 = box[5];
        for (let fi = 0; fi < 6; fi++) {
          const face = FACES[fi];
          // cull only faces that sit on the block boundary
          const onBoundary =
            face.axis === 0 ? (face.pos === 1 ? x1 === 1 : x0 === 0)
            : face.axis === 1 ? (face.pos === 1 ? y1 === 1 : y0 === 0)
            : (face.pos === 1 ? z1 === 1 : z0 === 0);
          if (onBoundary) {
            let neighbour;
            // neighbours inside the same section need no lookup at all
            if (face.axis === 0 && lx > 0 && lx < 15) neighbour = data[i + face.n[0]];
            else if (face.axis === 1 && ly > 0 && ly < 15) neighbour = data[i + (face.n[1] << 8)];
            else if (face.axis === 2 && lz > 0 && lz < 15) neighbour = data[i + (face.n[2] << 4)];
            else neighbour = blockAt(x + face.n[0], y + face.n[1], z + face.n[2]);
            if (opaqueOf[neighbour] === 1 || (neighbour === state && !transparent)) continue;
          }
          const shade = face.shade * jitter;
          if (fi === 0) geo.face(target, x, y, z, box, face, topR, topG, topB, shade);
          else if (fi === 1) geo.face(target, x, y, z, box, face, botR, botG, botB, shade);
          else geo.face(target, x, y, z, box, face, sideR, sideG, sideB, shade);
        }
      }
    }
  }
  return {
    solid: new Float32Array(geo.solid),
    trans: new Float32Array(geo.trans),
  };
}

// ------------------------------------------------------------------- renderer
const canvas = document.getElementById('gl');
const gl = canvas.getContext('webgl2', { antialias: true, alpha: false });

const VERTEX_SHADER = `#version 300 es
in vec3 aPos;
in vec3 aColor;
in vec3 aNormal;
uniform mat4 uViewProj;
uniform vec3 uEye;
out vec3 vColor;
out vec3 vWorld;
out vec3 vNormal;
out float vDist;
void main() {
  vColor = aColor;
  vWorld = aPos;
  vNormal = aNormal;
  vDist = length(aPos - uEye);
  gl_Position = uViewProj * vec4(aPos, 1.0);
}`;

// 16 "texels" per block, hashed per texel: a stand-in for the vanilla texture
// atlas, cheap enough to run without any texture uploads.
const GRAIN = `
float grain(vec3 world, vec3 normal) {
  vec3 n = abs(normal);
  vec2 face = n.x > 0.5 ? world.zy : (n.y > 0.5 ? world.xz : world.xy);
  vec2 texel = floor(face * 16.0);
  float h = fract(sin(dot(texel, vec2(12.9898, 78.233))) * 43758.5453);
  return 0.92 + 0.16 * h;
}`;

const FRAGMENT_SHADER = `#version 300 es
precision highp float;
in vec3 vColor;
in vec3 vWorld;
in vec3 vNormal;
in float vDist;
uniform vec3 uFog;
uniform float uFogNear;
uniform float uFogFar;
out vec4 outColor;
${GRAIN}
void main() {
  vec3 base = vColor * grain(vWorld, vNormal);
  float fog = clamp((vDist - uFogNear) / (uFogFar - uFogNear), 0.0, 1.0);
  outColor = vec4(mix(base, uFog, fog * fog), 1.0);
}`;

const FRAGMENT_SHADER_ALPHA = `#version 300 es
precision highp float;
in vec3 vColor;
in vec3 vWorld;
in vec3 vNormal;
in float vDist;
uniform vec3 uFog;
uniform float uFogNear;
uniform float uFogFar;
out vec4 outColor;
${GRAIN}
void main() {
  vec3 base = vColor * grain(vWorld, vNormal);
  float fog = clamp((vDist - uFogNear) / (uFogFar - uFogNear), 0.0, 1.0);
  outColor = vec4(mix(base, uFog, fog * fog), 0.72);
}`;

function compile(type, source) {
  const shader = gl.createShader(type);
  gl.shaderSource(shader, source);
  gl.compileShader(shader);
  if (!gl.getShaderParameter(shader, gl.COMPILE_STATUS)) {
    throw new Error(gl.getShaderInfoLog(shader) || 'shader compile failed');
  }
  return shader;
}

function makeProgram(fragment) {
  const program = gl.createProgram();
  gl.attachShader(program, compile(gl.VERTEX_SHADER, VERTEX_SHADER));
  gl.attachShader(program, compile(gl.FRAGMENT_SHADER, fragment));
  gl.bindAttribLocation(program, 0, 'aPos');
  gl.bindAttribLocation(program, 1, 'aColor');
  gl.bindAttribLocation(program, 2, 'aNormal');
  gl.linkProgram(program);
  if (!gl.getProgramParameter(program, gl.LINK_STATUS)) {
    throw new Error(gl.getProgramInfoLog(program) || 'link failed');
  }
  return {
    program,
    aPos: gl.getAttribLocation(program, 'aPos'),
    aColor: gl.getAttribLocation(program, 'aColor'),
    aNormal: gl.getAttribLocation(program, 'aNormal'),
    uViewProj: gl.getUniformLocation(program, 'uViewProj'),
    uEye: gl.getUniformLocation(program, 'uEye'),
    uFog: gl.getUniformLocation(program, 'uFog'),
    uFogNear: gl.getUniformLocation(program, 'uFogNear'),
    uFogFar: gl.getUniformLocation(program, 'uFogFar'),
  };
}

const SKY_VERTEX = `#version 300 es
in vec2 aPos;
out vec2 vNdc;
void main() {
  vNdc = aPos;
  gl_Position = vec4(aPos, 0.999, 1.0);
}`;

const SKY_FRAGMENT = `#version 300 es
precision highp float;
in vec2 vNdc;
uniform vec3 uRight;
uniform vec3 uUp;
uniform vec3 uForward;
uniform float uTanHalfFov;
uniform float uAspect;
uniform vec3 uHorizon;
uniform vec3 uZenith;
out vec4 outColor;
void main() {
  vec3 dir = normalize(uForward + uRight * (vNdc.x * uAspect * uTanHalfFov) + uUp * (vNdc.y * uTanHalfFov));
  float t = clamp(dir.y * 1.6 + 0.12, 0.0, 1.0);
  outColor = vec4(mix(uHorizon, uZenith, t), 1.0);
}`;


// ---- wireframe program: the outline of the block under the crosshair
const LINE_VERTEX = `#version 300 es
in vec3 aPos;
uniform mat4 uViewProj;
uniform vec3 uOffset;
uniform vec3 uScale;
void main() {
  gl_Position = uViewProj * vec4(aPos * uScale + uOffset, 1.0);
}`;

const LINE_FRAGMENT = `#version 300 es
precision highp float;
uniform vec4 uColor;
out vec4 outColor;
void main() { outColor = uColor; }`;

/// The 12 edges of a unit cube, as 24 line vertices.
const CUBE_EDGES = (() => {
  const c = [
    [0, 0, 0], [1, 0, 0], [1, 0, 1], [0, 0, 1],
    [0, 1, 0], [1, 1, 0], [1, 1, 1], [0, 1, 1],
  ];
  const pairs = [
    [0, 1], [1, 2], [2, 3], [3, 0],   // bottom
    [4, 5], [5, 6], [6, 7], [7, 4],   // top
    [0, 4], [1, 5], [2, 6], [3, 7],   // pillars
  ];
  const out = [];
  for (const [a, b] of pairs) out.push(...c[a], ...c[b]);
  return new Float32Array(out);
})();

let lineProgram = null;

let solidProgram = null;
let alphaProgram = null;
let skyProgram = null;
try {
  solidProgram = makeProgram(FRAGMENT_SHADER);
  alphaProgram = makeProgram(FRAGMENT_SHADER_ALPHA);
  const program = gl.createProgram();
  gl.attachShader(program, compile(gl.VERTEX_SHADER, SKY_VERTEX));
  gl.attachShader(program, compile(gl.FRAGMENT_SHADER, SKY_FRAGMENT));
  gl.bindAttribLocation(program, 0, 'aPos');
  gl.linkProgram(program);
  if (!gl.getProgramParameter(program, gl.LINK_STATUS)) {
    throw new Error(gl.getProgramInfoLog(program) || 'sky link failed');
  }
  const skyVao = gl.createVertexArray();
  gl.bindVertexArray(skyVao);
  const skyBuffer = gl.createBuffer();
  gl.bindBuffer(gl.ARRAY_BUFFER, skyBuffer);
  gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1, -1, 3, -1, -1, 3]), gl.STATIC_DRAW);
  gl.enableVertexAttribArray(0);
  gl.vertexAttribPointer(0, 2, gl.FLOAT, false, 0, 0);
  gl.bindVertexArray(null);
  skyProgram = {
    program,
    vao: skyVao,
    uRight: gl.getUniformLocation(program, 'uRight'),
    uUp: gl.getUniformLocation(program, 'uUp'),
    uForward: gl.getUniformLocation(program, 'uForward'),
    uTanHalfFov: gl.getUniformLocation(program, 'uTanHalfFov'),
    uAspect: gl.getUniformLocation(program, 'uAspect'),
    uHorizon: gl.getUniformLocation(program, 'uHorizon'),
    uZenith: gl.getUniformLocation(program, 'uZenith'),
  };

  lineProgram = (() => {
    const program = gl.createProgram();
    gl.attachShader(program, compile(gl.VERTEX_SHADER, LINE_VERTEX));
    gl.attachShader(program, compile(gl.FRAGMENT_SHADER, LINE_FRAGMENT));
    gl.bindAttribLocation(program, 0, 'aPos');
    gl.linkProgram(program);
    if (!gl.getProgramParameter(program, gl.LINK_STATUS)) {
      throw new Error(gl.getProgramInfoLog(program) || 'line link failed');
    }
    const vao = gl.createVertexArray();
    gl.bindVertexArray(vao);
    const buffer = gl.createBuffer();
    gl.bindBuffer(gl.ARRAY_BUFFER, buffer);
    gl.bufferData(gl.ARRAY_BUFFER, CUBE_EDGES, gl.STATIC_DRAW);
    gl.enableVertexAttribArray(0);
    gl.vertexAttribPointer(0, 3, gl.FLOAT, false, 0, 0);
    gl.bindVertexArray(null);
    return {
      program,
      vao,
      uViewProj: gl.getUniformLocation(program, 'uViewProj'),
      uOffset: gl.getUniformLocation(program, 'uOffset'),
      uScale: gl.getUniformLocation(program, 'uScale'),
      uColor: gl.getUniformLocation(program, 'uColor'),
    };
  })();
} catch (e) {
  showError('WebGL2 is required: ' + e.message);
}

const meshes = new Map();

function upload(vertices) {
  if (!vertices.length) return null;
  const vao = gl.createVertexArray();
  const vbo = gl.createBuffer();
  gl.bindVertexArray(vao);
  gl.bindBuffer(gl.ARRAY_BUFFER, vbo);
  gl.bufferData(gl.ARRAY_BUFFER, vertices, gl.STATIC_DRAW);
  const stride = 9 * 4;
  gl.enableVertexAttribArray(0);
  gl.vertexAttribPointer(0, 3, gl.FLOAT, false, stride, 0);
  gl.enableVertexAttribArray(1);
  gl.vertexAttribPointer(1, 3, gl.FLOAT, false, stride, 3 * 4);
  gl.enableVertexAttribArray(2);
  gl.vertexAttribPointer(2, 3, gl.FLOAT, false, stride, 6 * 4);
  gl.bindVertexArray(null);
  return { vao, vbo, count: vertices.length / 9 };
}

function buildMesh(cx, cz) {
  const k = chunkKey(cx, cz);
  const data = meshChunk(cx, cz);
  if (!data) return;
  const old = meshes.get(k);
  if (old) destroyMesh(old);
  meshes.set(k, { solid: upload(data.solid), trans: upload(data.trans), cx, cz });
}

function destroyMesh(mesh) {
  for (const part of [mesh.solid, mesh.trans]) {
    if (!part) continue;
    gl.deleteBuffer(part.vbo);
    gl.deleteVertexArray(part.vao);
  }
}

// ------------------------------------------------------------------- matrices
function perspective(fovy, aspect, near, far) {
  const f = 1 / Math.tan(fovy / 2);
  const nf = 1 / (near - far);
  return new Float32Array([
    f / aspect, 0, 0, 0,
    0, f, 0, 0,
    0, 0, (far + near) * nf, -1,
    0, 0, 2 * far * near * nf, 0,
  ]);
}

function multiply(a, b) {
  const out = new Float32Array(16);
  for (let c = 0; c < 4; c++) {
    for (let r = 0; r < 4; r++) {
      out[c * 4 + r] =
        a[r] * b[c * 4] + a[4 + r] * b[c * 4 + 1] + a[8 + r] * b[c * 4 + 2] + a[12 + r] * b[c * 4 + 3];
    }
  }
  return out;
}

function lookAt(eye, target, up) {
  let zx = eye[0] - target[0], zy = eye[1] - target[1], zz = eye[2] - target[2];
  let len = Math.hypot(zx, zy, zz) || 1;
  zx /= len; zy /= len; zz /= len;
  let xx = up[1] * zz - up[2] * zy, xy = up[2] * zx - up[0] * zz, xz = up[0] * zy - up[1] * zx;
  len = Math.hypot(xx, xy, xz) || 1;
  xx /= len; xy /= len; xz /= len;
  const yx = zy * xz - zz * xy, yy = zz * xx - zx * xz, yz = zx * xy - zy * xx;
  return new Float32Array([
    xx, yx, zx, 0,
    xy, yy, zy, 0,
    xz, yz, zz, 0,
    -(xx * eye[0] + xy * eye[1] + xz * eye[2]),
    -(yx * eye[0] + yy * eye[1] + yz * eye[2]),
    -(zx * eye[0] + zy * eye[1] + zz * eye[2]),
    1,
  ]);
}

/// Six clip-space planes (left, right, bottom, top, near, far) from a
/// column-major view-projection matrix, for Gribb-Hartmann AABB culling.
function frustumPlanes(m) {
  const row = (j) => [m[j], m[4 + j], m[8 + j], m[12 + j]];
  const r0 = row(0), r1 = row(1), r2 = row(2), r3 = row(3);
  const add = (a, b) => [a[0] + b[0], a[1] + b[1], a[2] + b[2], a[3] + b[3]];
  const sub = (a, b) => [a[0] - b[0], a[1] - b[1], a[2] - b[2], a[3] - b[3]];
  return [add(r3, r0), sub(r3, r0), add(r3, r1), sub(r3, r1), add(r3, r2), sub(r3, r2)];
}

function boxVisible(planes, minX, minY, minZ, maxX, maxY, maxZ) {
  for (const p of planes) {
    const px = p[0] > 0 ? maxX : minX;
    const py = p[1] > 0 ? maxY : minY;
    const pz = p[2] > 0 ? maxZ : minZ;
    if (p[0] * px + p[1] * py + p[2] * pz + p[3] < 0) return false;
  }
  return true;
}

// ---------------------------------------------------------------------- view
const view = {
  yaw: 0,
  pitch: 0,
  eye: [0, 0, 0],
  target: [0, 0, 0],
  smoothPlayer: null,
  /// Until when the local view wins over the server's yaw (see applyLook).
  localUntil: 0,
  fog: [0.62, 0.75, 0.92],
  renderDistance: 6,
  fov: 70,
};

function forwardVector(yaw, pitch) {
  const y = (yaw * Math.PI) / 180, p = (pitch * Math.PI) / 180;
  return [-Math.sin(y) * Math.cos(p), -Math.sin(p), Math.cos(y) * Math.cos(p)];
}

// ----------------------------------------------------------------- net client
const net = {
  socket: null,
  status: 'idle',
  hello: null,
  lastState: null,
  send(message) {
    if (this.socket && this.socket.readyState === WebSocket.OPEN) {
      this.socket.send(JSON.stringify(message));
    }
  },
};

function connect() {
  const proto = location.protocol === 'https:' ? 'wss:' : 'ws:';
  const url = `${proto}//${location.host}/ws`;
  setStatus('connecting to ' + url);
  let socket;
  try {
    socket = new WebSocket(url);
  } catch (e) {
    showError('cannot reach the gateway: ' + e.message);
    return;
  }
  socket.binaryType = 'arraybuffer';
  net.socket = socket;

  socket.onopen = () => {
    net.status = 'open';
    setStatus('connected — waiting for the world…');
  };

  socket.onmessage = (event) => {
    try {
      if (typeof event.data === 'string') {
        handleJson(JSON.parse(event.data));
      } else {
        handleBinary(new DataView(event.data));
      }
    } catch (e) {
      console.error('bad message', e);
    }
  };

  socket.onclose = () => {
    net.status = 'closed';
    setStatus('disconnected from the gateway');
    if (net.hello) showError('the gateway closed the connection (is the bot still logged in?)');
  };

  socket.onerror = () => {
    setStatus('websocket error');
    if (!net.hello) {
      showError(
        'Could not open a WebSocket to ' + url + '.\n' +
        'Start the client with:  cargo run -p menace -- --server <host:port>\n' +
        'and open the printed URL.'
      );
    }
  };
}

function handleBinary(dv) {
  const kind = dv.getUint8(0);
  if (kind === 0x10) {
    decodeBlockTable(dv.buffer);
  } else if (kind === 0x01) {
    decodeChunk(dv.buffer);
  } else if (kind === 0x02) {
    const count = dv.getUint32(1, true);
    let o = 5;
    for (let i = 0; i < count; i++) {
      const x = dv.getInt32(o, true);
      const y = dv.getInt16(o + 4, true);
      const z = dv.getInt32(o + 6, true);
      const state = dv.getUint16(o + 10, true);
      o += 12;
      setBlock(x, y, z, state);
    }
  } else if (kind === 0x03) {
    unloadChunk(dv.getInt32(1, true), dv.getInt32(5, true));
  }
}

function handleJson(message) {
  switch (message.t) {
    case 'hello':
      net.hello = message;
      world.minY = message.min_y;
      world.height = message.height;
      setStatus(`in ${message.server} as ${message.username}`);
      document.getElementById('serverinfo').textContent =
        `${message.username} @ ${message.server}`;
      break;
    case 'state':
      onState(message);
      break;
    case 'chat':
      addChat(message);
      break;
    case 'event':
      addChat({ text: message.detail, overlay: true, server: true });
      break;
  }
}

// --------------------------------------------------------------- player state
const player = {
  pos: { x: 0, y: 0, z: 0 },
  eye: { x: 0, y: 0, z: 0 },
  yaw: 0,
  pitch: 0,
  health: 20,
  food: 20,
  gamemode: 0,
  flying: false,
  onGround: false,
  hotbar: [],
  entities: [],
  players: [],      // tab list: name, gamemode, latency, display
  received: false,
};

function onState(message) {
  const p = message.player;
  player.pos = { x: p.pos[0], y: p.pos[1], z: p.pos[2] };
  player.eye = { x: p.eye[0], y: p.eye[1], z: p.eye[2] };
  player.yaw = p.yaw;
  player.pitch = p.pitch;
  player.health = p.health;
  player.food = p.food;
  player.gamemode = p.gamemode;
  player.flying = p.flying;
  player.onGround = p.on_ground;
  player.hotbar = p.hotbar;
  player.entities = message.entities || [];
  player.players = message.players || [];
  player.received = true;
  net.lastState = message;

  // the first time we know where we are, snap the camera
  if (view.smoothPlayer === null) {
    view.smoothPlayer = { ...player.pos };
    view.yaw = player.yaw;
    view.pitch = player.pitch;
    hideOverlay();
  }
  if (document.activeElement !== chatInput) {
    // Follow the server, unless we are looking around ourselves right now —
    // without pointer lock the mouse is the only thing aiming, so snapping the
    // camera back would fight the player.
    const recentlyAimed = performance.now() < view.localUntil;
    if (!pointer.locked && !recentlyAimed) {
      view.yaw = player.yaw;
      view.pitch = player.pitch;
    }
  }
  updateHotbar();
  updateDebug();
}

// --------------------------------------------------------------------- input
const keys = new Set();
const pointer = {
  locked: false,
  sensitivity: 0.14,
  /// Set when pointer lock is refused (sandboxed iframes, some embedded
  /// browsers): the mouse then looks around while a button is held down.
  dragging: false,
  fallback: false,
};

/// Ask for pointer lock, but never let a refusal break the client: in a
/// sandboxed iframe `requestPointerLock()` throws or rejects, and the player
/// should still be able to look around and dig.
function requestLock() {
  // ?nolock=1 is for automated tests: headless Chromium hangs the renderer on a
  // pointer-lock request, which makes the page look frozen to the test driver.
  if (window.__noLock) return;
  if (document.pointerLockElement === canvas) return;
  try {
    const request = canvas.requestPointerLock();
    if (request && typeof request.catch === 'function') {
      request.catch(() => { pointer.fallback = true; showLockHint(); });
    }
  } catch (e) {
    pointer.fallback = true;
    showLockHint();
  }
  // Chromium silently ignores the request in some embeddings — check later.
  setTimeout(() => {
    if (document.pointerLockElement !== canvas) {
      pointer.fallback = true;
      showLockHint();
    }
  }, 600);
}

let lockHintShown = false;
function showLockHint() {
  if (lockHintShown || pointer.locked) return;
  lockHintShown = true;
  addChat({ text: 'pointer lock unavailable — hold a mouse button and drag to look', overlay: true, server: true });
}

function applyLook(dx, dy) {
  view.localUntil = performance.now() + 400;
  view.yaw -= dx * pointer.sensitivity;
  view.pitch = clamp(view.pitch - dy * pointer.sensitivity, -89.9, 89.9);
  view.yaw = ((view.yaw % 360) + 360) % 360;
  updateInput();
}

function updateInput() {
  const forward = (keys.has('KeyW') ? 1 : 0) - (keys.has('KeyS') ? 1 : 0);
  const strafe = (keys.has('KeyD') ? 1 : 0) - (keys.has('KeyA') ? 1 : 0);
  net.send({
    t: 'input',
    forward,
    strafe,
    jump: keys.has('Space'),
    sneak: keys.has('ShiftLeft') || keys.has('ShiftRight'),
    sprint: keys.has('ControlLeft') || keys.has('ControlRight'),
    yaw: view.yaw,
    pitch: view.pitch,
  });
}

window.addEventListener('keydown', (event) => {
  if (document.activeElement === chatInput) {
    if (event.code === 'Escape') closeChat();
    return;
  }
  if (event.code === 'KeyT') { event.preventDefault(); openChat(); return; }
  if (event.code === 'KeyF') { net.send({ t: 'fly', enabled: !player.flying }); return; }
  if (event.code === 'KeyR') { net.send({ t: 'respawn' }); return; }
  if (event.code.startsWith('Digit')) {
    const slot = Number(event.code.slice(5)) - 1;
    if (slot >= 0 && slot < 9) selectSlot(slot);
    return;
  }
  keys.add(event.code);
  if (['Space', 'KeyW', 'KeyA', 'KeyS', 'KeyD'].includes(event.code)) event.preventDefault();
  updateInput();
});

window.addEventListener('keyup', (event) => {
  keys.delete(event.code);
  updateInput();
});

canvas.addEventListener('click', () => {
  if (!pointer.locked) requestLock();
});
document.getElementById('play').addEventListener('click', () => {
  requestLock();
  hideOverlay();
});

document.addEventListener('pointerlockchange', () => {
  pointer.locked = document.pointerLockElement === canvas;
  if (pointer.locked) pointer.fallback = false;
});

window.addEventListener('mousemove', (event) => {
  if (pointer.locked || (pointer.dragging && pointer.fallback)) {
    applyLook(event.movementX, event.movementY);
  }
});

// Without pointer lock the left button both digs and drags the view.
canvas.addEventListener('pointerdown', (event) => {
  if (!pointer.locked && event.button === 0) pointer.dragging = true;
  if (!pointer.locked) requestLock();
});
window.addEventListener('pointerup', () => {
  pointer.dragging = false;
});

let mining = false;
let placeTimer = 0;

canvas.addEventListener('mousedown', (event) => {
  // Dig/place even when pointer lock is unavailable — otherwise the client is
  // unusable inside an iframe, which is exactly where people try it first.
  if (event.button === 0) { mining = true; doDig(); }
  if (event.button === 2) { doPlace(); placeTimer = performance.now(); }
  if (!pointer.locked) requestLock();
  event.preventDefault();
});
window.addEventListener('mouseup', (event) => {
  if (event.button === 0) mining = false;
});
canvas.addEventListener('contextmenu', (event) => event.preventDefault());

// ------------------------------------------------------------------- raycast
function raycast(maxDistance = 6) {
  const origin = [view.eye[0], view.eye[1], view.eye[2]];
  const dir = forwardVector(view.yaw, view.pitch);
  let x = Math.floor(origin[0]), y = Math.floor(origin[1]), z = Math.floor(origin[2]);
  const stepX = Math.sign(dir[0]), stepY = Math.sign(dir[1]), stepZ = Math.sign(dir[2]);
  const tDeltaX = stepX ? Math.abs(1 / dir[0]) : Infinity;
  const tDeltaY = stepY ? Math.abs(1 / dir[1]) : Infinity;
  const tDeltaZ = stepZ ? Math.abs(1 / dir[2]) : Infinity;
  let tMaxX = stepX > 0 ? (x + 1 - origin[0]) * tDeltaX : stepX < 0 ? (origin[0] - x) * tDeltaX : Infinity;
  let tMaxY = stepY > 0 ? (y + 1 - origin[1]) * tDeltaY : stepY < 0 ? (origin[1] - y) * tDeltaY : Infinity;
  let tMaxZ = stepZ > 0 ? (z + 1 - origin[2]) * tDeltaZ : stepZ < 0 ? (origin[2] - z) * tDeltaZ : Infinity;
  let face = 1;

  for (let i = 0; i < 200; i++) {
    const state = blockAt(x, y, z);
    if (state > 0 && (stateFlags(state) & FLAG_SOLID)) {
      return { x, y, z, state, face };
    }
    if (tMaxX < tMaxY && tMaxX < tMaxZ) {
      if (tMaxX > maxDistance) break;
      x += stepX; tMaxX += tDeltaX; face = stepX > 0 ? 4 : 5;
    } else if (tMaxY < tMaxZ) {
      if (tMaxY > maxDistance) break;
      y += stepY; tMaxY += tDeltaY; face = stepY > 0 ? 0 : 1;
    } else {
      if (tMaxZ > maxDistance) break;
      z += stepZ; tMaxZ += tDeltaZ; face = stepZ > 0 ? 2 : 3;
    }
  }
  return null;
}

// Face ids match the Rust `Face` enum: 0 bottom, 1 top, 2 north, 3 south, 4 west, 5 east
const FACE_OFFSET = [[0, -1, 0], [0, 1, 0], [0, 0, -1], [0, 0, 1], [-1, 0, 0], [1, 0, 0]];

function doDig() {
  const hit = targetBlock || raycast();
  if (!hit) return;
  net.send({ t: 'break', x: hit.x, y: hit.y, z: hit.z });
  // optimistic update so the world feels instant; the server echo confirms it
  setBlock(hit.x, hit.y, hit.z, blocks.airState);
}

function doPlace() {
  const hit = targetBlock || raycast();
  if (!hit) return;
  net.send({ t: 'place', x: hit.x, y: hit.y, z: hit.z, face: hit.face });
}

// ----------------------------------------------------------------------- chat
const chatLog = document.getElementById('chatlog');
const chatInput = document.getElementById('chatinput');
let chatLines = 0;

function addChat(message) {
  const line = document.createElement('div');
  line.className = 'line' + (message.overlay ? ' server' : '');
  line.textContent = message.text;
  chatLog.appendChild(line);
  chatLines += 1;
  while (chatLines > 12) {
    chatLog.removeChild(chatLog.firstChild);
    chatLines -= 1;
  }
}

function openChat() {
  chatInput.hidden = false;
  chatInput.value = '';
  chatInput.focus();
  if (pointer.locked) document.exitPointerLock();
}

function closeChat() {
  chatInput.hidden = true;
  chatInput.blur();
  keys.clear();
  updateInput();
}

chatInput.addEventListener('keydown', (event) => {
  if (event.key === 'Enter') {
    const text = chatInput.value.trim();
    if (text) net.send({ t: 'chat', message: text });
    closeChat();
    event.preventDefault();
  } else if (event.key === 'Escape') {
    closeChat();
    event.preventDefault();
  }
  event.stopPropagation();
});

// ------------------------------------------------------------------- hotbar UI
const hotbarEl = document.getElementById('hotbar');
const paletteEl = document.getElementById('palette');
let heldSlot = 0;
const slotNames = new Array(9).fill(null);

const PALETTE = [
  'stone', 'dirt', 'grass_block', 'cobblestone', 'oak_planks', 'oak_log',
  'sand', 'gravel', 'glass', 'oak_leaves', 'bricks', 'stone_bricks',
  'white_wool', 'red_wool', 'blue_wool', 'oak_stairs', 'oak_slab', 'torch',
  'glowstone', 'water', 'lava', 'tnt', 'crafting_table', 'chest',
];

function colorOfName(name) {
  const index = blocks.names.indexOf(name);
  const color = index >= 0 ? blocks.colors[index] : null;
  if (!color) return '#666';
  const toHex = (v) => v.toString(16).padStart(2, '0');
  return `#${toHex(color[0])}${toHex(color[1])}${toHex(color[2])}`;
}

function buildPalette() {
  paletteEl.innerHTML = '';
  for (const name of PALETTE) {
    const button = document.createElement('button');
    button.className = 'swatchbtn';
    button.title = name;
    button.dataset.name = name;
    button.style.background = colorOfName(name);
    button.addEventListener('click', () => {
      slotNames[heldSlot] = name;
      net.send({ t: 'give', item: name, slot: heldSlot });
      net.send({ t: 'slot', slot: heldSlot });
      updateHotbar();
    });
    paletteEl.appendChild(button);
  }
}

function buildHotbar() {
  hotbarEl.innerHTML = '';
  for (let i = 0; i < 9; i++) {
    const slot = document.createElement('div');
    slot.className = 'slot' + (i === heldSlot ? ' active' : '');
    slot.dataset.slot = i;
    slot.innerHTML = '<div class="swatch"></div><span class="count"></span>';
    slot.addEventListener('click', () => selectSlot(i));
    hotbarEl.appendChild(slot);
  }
}

function updateHotbar() {
  for (let i = 0; i < 9; i++) {
    const el = hotbarEl.children[i];
    if (!el) continue;
    el.classList.toggle('active', i === heldSlot);
    const swatch = el.querySelector('.swatch');
    const count = el.querySelector('.count');
    const name = slotNames[i];
    const stack = player.hotbar[i];
    if (name) {
      swatch.style.background = colorOfName(name);
      count.textContent = stack && stack.count > 0 ? stack.count : '';
    } else if (stack && stack.id > 0) {
      swatch.style.background = '#556';
      count.textContent = stack.count > 0 ? stack.count : '';
    } else {
      swatch.style.background = 'rgba(255,255,255,.05)';
      count.textContent = '';
    }
  }
}

function selectSlot(slot) {
  heldSlot = slot;
  net.send({ t: 'slot', slot });
  updateHotbar();
}

// -------------------------------------------------------------------- overlays
const overlay = document.getElementById('overlay');
const statusEl = document.getElementById('status');
const errorEl = document.getElementById('error');
const playButton = document.getElementById('play');

function setStatus(text) { statusEl.textContent = text; }
function showError(text) { errorEl.hidden = false; errorEl.textContent = text; }
function hideOverlay() { overlay.classList.add('hidden'); }
function showOverlay() { overlay.classList.remove('hidden'); }

// ------------------------------------------------------------------ debug text
const debugEl = document.getElementById('debug');
let frames = 0, fps = 0, lastFpsAt = performance.now();

function updateDebug() {
  const state = net.lastState;
  if (!state) return;
  const p = player.pos;
  debugEl.textContent =
    `${fps} fps\n` +
    `xyz ${p.x.toFixed(2)} ${p.y.toFixed(2)} ${p.z.toFixed(2)}\n` +
    `chunk ${Math.floor(p.x / 16)} ${Math.floor(p.z / 16)}  ` +
    `loaded ${world.chunks.size}\n` +
    `ping ${state.ping}ms  tick ${state.tick}\n` +
    `hp ${player.health}  food ${player.food}  gm ${player.gamemode}\n` +
    `mode ${player.flying ? 'flying' : player.onGround ? 'ground' : 'air'}  ` +
    `entities ${player.entities.length}\n` +
    `online ${player.players.length}` +
    (player.players.length
      ? `: ${player.players
          .slice(0, 6)
          .map((p) => p.display || p.name)
          .join(', ')}${player.players.length > 6 ? '…' : ''}`
      : '') +
    (targetBlock
      ? `\nlooking at ${stateName(targetBlock.state)}${targetBlock.state}` +
        ` @ ${targetBlock.x} ${targetBlock.y} ${targetBlock.z}`
      : '\nlooking at —');
}

// ------------------------------------------------------------------ main loop
let lastFrame = performance.now();

function frame(now) {
  const dt = Math.min(0.05, (now - lastFrame) / 1000);
  lastFrame = now;
  frames += 1;
  if (now - lastFpsAt > 500) {
    fps = Math.round((frames * 1000) / (now - lastFpsAt));
    frames = 0;
    lastFpsAt = now;
  }

  // --- keep the mesh window centred on the player, then drain the queue for a
  // few milliseconds per frame
  sortMeshQueue();
  const budgetEnd = performance.now() + 8;
  while (!window.__noMesh && world.meshQueue.length && performance.now() < budgetEnd) {
    const k = world.meshQueue.shift();
    world.queued.delete(k);
    const cx = Math.round(k / 33554432);
    const cz = k - cx * 33554432;
    buildMesh(cx, cz);
  }

  // --- smooth the camera towards the authoritative position
  const target = player.pos;
  if (!view.smoothPlayer) view.smoothPlayer = { ...target };
  if (view.smoothPlayer) {
    const t = 1 - Math.pow(0.001, dt);
    view.smoothPlayer.x = lerp(view.smoothPlayer.x, target.x, t);
    view.smoothPlayer.y = lerp(view.smoothPlayer.y, target.y, t);
    view.smoothPlayer.z = lerp(view.smoothPlayer.z, target.z, t);
  }
  const eyeHeight = player.pos.y - player.eye.y > 0 ? player.pos.y - player.eye.y : 1.62;
  view.eye = [view.smoothPlayer.x, view.smoothPlayer.y + eyeHeight, view.smoothPlayer.z];

  // --- what is under the crosshair (dig, place and the outline all use this)
  targetBlock = raycast(6);

  // --- continuous mining / placing while the button is held
  if (mining && now - placeTimer > 220) {
    placeTimer = now;
    doDig();
  }

  try {
    if (!window.__noDraw) draw();
  } catch (e) {
    if (!window.__drawError) {
      window.__drawError = e;
      console.error('render error', e);
    }
  }

  // --- push input at ~20 Hz so the bot follows the camera
  if (now - lastInputAt > 50) {
    lastInputAt = now;
    if (pointer.locked || keys.size) updateInput();
  }

  requestAnimationFrame(frame);
}

let lastInputAt = 0;

function draw() {
  const width = canvas.clientWidth, height = canvas.clientHeight;
  if (canvas.width !== width || canvas.height !== height) {
    canvas.width = width;
    canvas.height = height;
  }
  gl.viewport(0, 0, width, height);
  gl.clearColor(view.fog[0], view.fog[1], view.fog[2], 1);
  gl.clear(gl.COLOR_BUFFER_BIT | gl.DEPTH_BUFFER_BIT);
  gl.enable(gl.DEPTH_TEST);
  gl.enable(gl.CULL_FACE);
  gl.cullFace(gl.BACK);
  gl.disable(gl.BLEND);

  if (!solidProgram) return;

  const eye = view.eye;
  const forward = forwardVector(view.yaw, view.pitch);
  const eyeArr = [eye[0], eye[1], eye[2]];
  const viewMatrix = lookAt(eyeArr, [
    eye[0] + forward[0], eye[1] + forward[1], eye[2] + forward[2],
  ], [0, 1, 0]);
  const projMatrix = perspective((view.fov * Math.PI) / 180, width / height, 0.08, 400);
  const viewProj = multiply(projMatrix, viewMatrix);

  const fogFar = view.renderDistance * 16;
  const planes = frustumPlanes(viewProj);

  // --- sky gradient (drawn first, depth writes off)
  if (skyProgram) {
    const f = forwardVector(view.yaw, view.pitch);
    const right = [Math.cos((view.yaw * Math.PI) / 180), 0, -Math.sin((view.yaw * Math.PI) / 180)];
    let up = [
      right[1] * f[2] - right[2] * f[1],
      right[2] * f[0] - right[0] * f[2],
      right[0] * f[1] - right[1] * f[0],
    ];
    const upLen = Math.hypot(...up) || 1;
    up = up.map((v) => -v / upLen);
    gl.useProgram(skyProgram.program);
    gl.uniform3f(skyProgram.uRight, right[0], right[1], right[2]);
    gl.uniform3f(skyProgram.uUp, up[0], up[1], up[2]);
    gl.uniform3f(skyProgram.uForward, f[0], f[1], f[2]);
    gl.uniform1f(skyProgram.uTanHalfFov, Math.tan((view.fov * Math.PI) / 360));
    gl.uniform1f(skyProgram.uAspect, width / height);
    gl.uniform3f(skyProgram.uHorizon, 0.74, 0.85, 0.97);
    gl.uniform3f(skyProgram.uZenith, 0.36, 0.58, 0.92);
    gl.depthMask(false);
    gl.disable(gl.DEPTH_TEST);
    gl.bindVertexArray(skyProgram.vao);
    gl.drawArrays(gl.TRIANGLES, 0, 3);
    gl.bindVertexArray(null);
    gl.enable(gl.DEPTH_TEST);
    gl.depthMask(true);
  }

  const drawChunks = (program, transparent) => {
    gl.useProgram(program.program);
    gl.uniformMatrix4fv(program.uViewProj, false, viewProj);
    gl.uniform3f(program.uEye, eye[0], eye[1], eye[2]);
    gl.uniform3f(program.uFog, view.fog[0], view.fog[1], view.fog[2]);
    gl.uniform1f(program.uFogNear, fogFar * 0.45);
    gl.uniform1f(program.uFogFar, fogFar);
    for (const mesh of meshes.values()) {
      const part = transparent ? mesh.trans : mesh.solid;
      if (!part) continue;
      const minX = mesh.cx * 16, minZ = mesh.cz * 16;
      const dx = minX + 8 - eye[0], dz = minZ + 8 - eye[2];
      if (dx * dx + dz * dz > (fogFar + 24) * (fogFar + 24)) continue;
      if (!boxVisible(planes, minX, world.minY, minZ, minX + 16, world.minY + world.height, minZ + 16)) continue;
      gl.bindVertexArray(part.vao);
      gl.drawArrays(gl.TRIANGLES, 0, part.count);
    }
    gl.bindVertexArray(null);
  };

  drawChunks(solidProgram, false);

  if (alphaProgram) {
    gl.enable(gl.BLEND);
    gl.blendFunc(gl.SRC_ALPHA, gl.ONE_MINUS_SRC_ALPHA);
    gl.depthMask(false);
    drawChunks(alphaProgram, true);
    gl.depthMask(true);
    gl.disable(gl.BLEND);
  }

  // --- entities as little boxes, drawn with the same solid program
  drawEntities(solidProgram, viewProj, eye);

  drawBlockOutline(viewProj);
}

/// The block the crosshair is on, cached once per frame (dig/place reuse it).
let targetBlock = null;

function drawBlockOutline(viewProj) {
  if (!lineProgram || !targetBlock) return;
  const grow = 0.003;
  gl.useProgram(lineProgram.program);
  gl.uniformMatrix4fv(lineProgram.uViewProj, false, viewProj);
  gl.uniform3f(
    lineProgram.uOffset,
    targetBlock.x - grow,
    targetBlock.y - grow,
    targetBlock.z - grow,
  );
  gl.uniform3f(lineProgram.uScale, 1 + grow * 2, 1 + grow * 2, 1 + grow * 2);
  gl.uniform4f(lineProgram.uColor, 0.05, 0.05, 0.06, 0.85);
  gl.bindVertexArray(lineProgram.vao);
  gl.drawArrays(gl.LINES, 0, 24);
  gl.bindVertexArray(null);
}

function drawEntities(program, viewProj, eye) {
  if (!player.entities.length) return;
  const verts = [];
  for (const entity of player.entities) {
    const [ex, ey, ez] = entity.pos;
    const w = 0.35, h = entity.player ? 1.8 : 0.9;
    const rgb = entity.player ? [0.95, 0.55, 0.2] : [0.6, 0.9, 0.4];
    pushBox(verts, ex - w, ey, ez - w, ex + w, ey + h, ez + w, rgb);
  }
  const data = new Float32Array(verts);
  const part = upload(data);
  if (!part) return;
  gl.useProgram(program.program);
  gl.uniformMatrix4fv(program.uViewProj, false, viewProj);
  gl.uniform3f(program.uEye, eye[0], eye[1], eye[2]);
  gl.uniform3f(program.uFog, view.fog[0], view.fog[1], view.fog[2]);
  gl.uniform1f(program.uFogNear, 1e9);
  gl.uniform1f(program.uFogFar, 1e9 + 1);
  gl.bindVertexArray(part.vao);
  gl.drawArrays(gl.TRIANGLES, 0, part.count);
  gl.bindVertexArray(null);
  gl.deleteBuffer(part.vbo);
  gl.deleteVertexArray(part.vao);
}

function pushBox(out, x0, y0, z0, x1, y1, z1, rgb) {
  const corners = [[x0, y0, z0], [x1, y0, z0], [x1, y0, z1], [x0, y0, z1],
                   [x0, y1, z0], [x1, y1, z0], [x1, y1, z1], [x0, y1, z1]];
  const faces = [[0, 1, 2, 3], [4, 7, 6, 5], [0, 4, 5, 1], [1, 5, 6, 2], [2, 6, 7, 3], [3, 7, 4, 0]];
  const normals = [[0, -1, 0], [0, 1, 0], [0, 0, 1], [0, 0, -1], [1, 0, 0], [-1, 0, 0]];
  const shades = [0.5, 1.0, 0.8, 0.8, 0.7, 0.7];
  faces.forEach((face, index) => {
    const n = normals[index];
    for (const i of [0, 1, 2, 0, 2, 3]) {
      const c = corners[face[i]];
      out.push(c[0], c[1], c[2],
        rgb[0] * shades[index], rgb[1] * shades[index], rgb[2] * shades[index],
        n[0], n[1], n[2]);
    }
  });
}

// ------------------------------------------------------------------- start-up
// Optional URL parameters, handy for slow GPUs and for automated tests:
//   ?rd=4      render distance in chunks
//   ?auto=1    skip the overlay (assume the mouse will be captured)
//   ?fov=80    field of view in degrees
//   ?nolock=1  never ask for pointer lock (drag to look) — used by tests
//   ?mesh=0    skip meshing (input tests do not need geometry)
{
  const params = new URLSearchParams(location.search);
  const rd = Number(params.get('rd'));
  if (rd >= 2 && rd <= 32) view.renderDistance = rd;
  const fov = Number(params.get('fov'));
  if (fov >= 40 && fov <= 110) view.fov = fov;
  if (params.get('auto') === '1') hideOverlay();
  // diagnostics: ?draw=0 / ?mesh=0 isolate the two halves of the frame
  if (params.get('draw') === '0') window.__noDraw = true;
  if (params.get('mesh') === '0') window.__noMesh = true;
  if (params.get('nolock') === '1') {
    window.__noLock = true;
    pointer.fallback = true; // tests use the drag path exclusively
  }
}

buildPalette();
buildHotbar();
updateHotbar();
connect();
requestAnimationFrame(frame);
window.addEventListener('beforeunload', () => {
  if (net.socket) net.socket.close();
});
