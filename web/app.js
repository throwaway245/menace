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
const smoothstepJs = (lo, hi, v) => {
  const t = clamp((v - lo) / (hi - lo), 0, 1);
  return t * t * (3 - 2 * t);
};

// ----------------------------------------------------------------- textures
//
// Procedurally generated 16x16 textures packed into a 512x512 atlas (32 slots
// per row, 16 texels each).  Nothing is shipped: every texture is painted here,
// so the client has no asset files at all.  Textures are deterministic per
// block name, so a given world looks identical on every machine.

const TEX_SIZE = 16;
const ATLAS_SIZE = 512;
const SLOTS_PER_ROW = ATLAS_SIZE / TEX_SIZE;           // 32
const SLOTS_PER_ATLAS = SLOTS_PER_ROW * SLOTS_PER_ROW;  // 1024

const atlasCanvas = document.createElement('canvas');
atlasCanvas.width = ATLAS_SIZE;
atlasCanvas.height = ATLAS_SIZE;
const atlasCtx = atlasCanvas.getContext('2d', { willReadFrequently: true });
atlasCtx.imageSmoothingEnabled = false;

const textureSlotCache = new Map(); // "<name>:<face>" -> slot index
let atlasSlots = 0;
let atlasDirty = false;

function mulberry32(seed) {
  let a = seed >>> 0;
  return () => {
    a |= 0; a = (a + 0x6D2B79F5) | 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

function hashString(s) {
  let h = 2166136261 >>> 0;
  for (let i = 0; i < s.length; i++) {
    h ^= s.charCodeAt(i);
    h = Math.imul(h, 16777619);
  }
  return h >>> 0;
}

function paintTex(data, x, y, c, a) {
  x = Math.round(x); y = Math.round(y);
  if (x < 0 || x >= TEX_SIZE || y < 0 || y >= TEX_SIZE) return;
  const o = (y * TEX_SIZE + x) * 4;
  data[o] = Math.max(0, Math.min(255, c[0]));
  data[o + 1] = Math.max(0, Math.min(255, c[1]));
  data[o + 2] = Math.max(0, Math.min(255, c[2]));
  data[o + 3] = a === undefined ? 255 : a;
}

function makeTexture(name, face) {
  const short = name.replace(/^minecraft:/, '');
  const rng = mulberry32(hashString(short) ^ (face === 'top' ? 0x61 : face === 'side' ? 0x62 : 0x63));
  const size = TEX_SIZE;
  const data = new Uint8ClampedArray(size * size * 4);

  const shade = (c, k) => [c[0] * k, c[1] * k, c[2] * k];

  const speck = (base, amp, darkChance, lightChance, alpha) => {
    // Chunky 2x2 noise patches, the way real 16x16 block textures look:
    // reads as a few tones rather than film grain.
    for (let cy = 0; cy < size; cy += 2) for (let cx = 0; cx < size; cx += 2) {
      const k = 1 + (rng() - 0.5) * 2 * amp;
      let c = shade(base, k);
      const r = rng();
      if (r < darkChance) c = shade(base, k * 0.6);
      else if (r > 1 - lightChance) c = shade(base, k * 1.22);
      for (let y = cy; y < Math.min(size, cy + 2); y++) {
        for (let x = cx; x < Math.min(size, cx + 2); x++) {
          paintTex(data, x, y, c, alpha);
        }
      }
    }
  };

  const planks = (base, bands, separator, verticalSeams) => {
    const bandH = Math.floor(size / bands);
    for (let r = 0; r < bands; r++) {
      const k = 0.88 + rng() * 0.22;
      const y0 = Math.floor(r * bandH);
      for (let y = y0; y < y0 + bandH - 1; y++) {
        for (let x = 0; x < size; x++) {
          const grain = 1 + Math.sin(x * 1.31 + r * 2.7) * 0.05 + (rng() - 0.5) * 0.07;
          paintTex(data, x, y, shade(base, k * grain));
        }
      }
      for (let x = 0; x < size; x++) paintTex(data, x, y0 + bandH - 1, separator);
      if (verticalSeams) {
        const seamX = Math.floor(rng() * size);
        for (let y = y0; y < y0 + bandH; y++) paintTex(data, seamX, y, separator);
      }
    }
  };

  const bricks = (base, grout, rows, perRow) => {
    const brickW = size / perRow;
    const brickH = size / rows;
    for (let r = 0; r < rows; r++) {
      const y0 = Math.floor(r * brickH);
      const offset = (r % 2) ? Math.floor(brickW / 2) : 0;
      for (let bx = 0; bx < perRow; bx++) {
        const x0 = Math.floor(bx * brickW);
        const k = 0.78 + rng() * 0.4;
        for (let y = y0; y < y0 + brickH - 1; y++) {
          for (let x = x0 + offset; x < Math.min(size, x0 + brickW + offset); x++) {
            paintTex(data, x % size, y, shade(base, k));
          }
        }
      }
      for (let x = 0; x < size; x++) paintTex(data, x, y0 + brickH - 1, grout);
    }
  };

  const cells = (base, gap, cell) => {
    for (let cy = 0; cy < size; cy += cell) {
      for (let cx = 0; cx < size; cx += cell) {
        const k = 0.74 + rng() * 0.5;
        for (let y = cy; y < Math.min(size, cy + cell - 1); y++) {
          for (let x = cx; x < Math.min(size, cx + cell - 1); x++) {
            paintTex(data, x, y, shade(base, k));
          }
        }
      }
    }
    for (let x = cell - 1; x < size; x += cell) paintTex(data, x, 0, gap), paintTex(data, x, 1, gap);
    for (let y = cell - 1; y < size; y += cell) for (let x = 0; x < size; x++) paintTex(data, x, y, gap);
  };

  const rings = (cBase, cDark, cLight) => {
    for (let y = 0; y < size; y++) for (let x = 0; x < size; x++) {
      const d = Math.hypot(x - 7.5, y - 7.5);
      const jitter = (rng() - 0.5) * 0.7;
      const t = Math.floor(d * 1.5 + jitter) % 2;
      paintTex(data, x, y, t ? cLight : cBase);
    }
    for (let x = 6; x < 10; x++) for (let y = 6; y < 10; y++) paintTex(data, x, y, cDark);
  };

  const cross = (stick, tip, leaf) => {
    for (let y = 0; y < size; y++) for (let x = 0; x < size; x++) paintTex(data, x, y, [0, 0, 0], 0);
    for (let y = 0; y < size; y++) for (let x = 6; x < 10; x++) {
      paintTex(data, x, y, y <= 4 ? tip : stick, 255);
    }
    for (let x = 2; x < 14; x++) {
      if (rng() < 0.55) paintTex(data, x, Math.floor(size / 2), leaf, 255);
      if (rng() < 0.45) paintTex(data, x, 13, leaf, 255);
    }
  };

  const dirFor = {
    planks: [130, 104, 66], planksSide: [126, 98, 62],
  };

  // ---- face-specific skins -------------------------------------------------
  if (short === 'grass_block') {
    if (face === 'top') {
      // MC-style patchy green: 2x2 chunky tones, occasional dark patch
      for (let cy = 0; cy < size; cy += 2) for (let cx = 0; cx < size; cx += 2) {
        const r = rng();
        let c = [104, 172, 58];
        if (r < 0.16) c = [90, 152, 44];
        else if (r > 0.86) c = [124, 196, 66];
        const k = 0.9 + rng() * 0.2;
        for (let y = cy; y < Math.min(size, cy + 2); y++) {
          for (let x = cx; x < Math.min(size, cx + 2); x++) paintTex(data, x, y, shade(c, k));
        }
      }
    } else if (face === 'side') {
      speck([110, 82, 54], 0.2, 0.08, 0.06);
      for (let x = 0; x < size; x++) {
        const edge = 3 + Math.floor(rng() * 3);
        for (let y = 0; y < edge; y++) {
          const g = rng() < 0.68 ? [92, 158, 56] : [104, 168, 60];
          paintTex(data, x, y, g);
        }
      }
    } else speck([110, 82, 54], 0.2, 0.08, 0.06);
    return data;
  }

  if (short === 'grass' || short === 'moss_block' || short === 'patchy_moss' || short === 'snow_grass') {
    speck([106, 172, 58], 0.16, 0.08, 0.08);
    if (short === 'moss_block') {
      for (let i = 0; i < 14; i++) {
        const x = Math.floor(rng() * size), y = Math.floor(rng() * size);
        paintTex(data, x, y, [86, 108, 52]);
      }
    }
    return data;
  }
  if (short === 'mycelium' || short === 'podzol') {
    if (short === 'podzol') speck([86, 60, 36], 0.2, 0.08, 0.06);
    else speck([96, 80, 90], 0.16, 0.08, 0.08);
    return data;
  }

  if (/_log$/.test(short) && !/_planks|_log_cross|stripped/.test(short)) {
    if (face !== 'side') {
      const ringsBase = short.startsWith('birch') ? [188, 186, 180] : short.startsWith('spruce') ? [64, 52, 42] : short.startsWith('jungle') ? [96, 74, 48] : [92, 70, 50];
      rings(shade(ringsBase, 0.82), [48, 36, 26], shade(ringsBase, 1.1));
      return data;
    }
    const sideBase = short.startsWith('birch') ? [186, 184, 180] : short.startsWith('spruce') ? [74, 58, 44] : short.startsWith('jungle') ? [96, 74, 48] : [104, 78, 52];
    for (let x = 0; x < size; x++) {
      const k = 0.76 + rng() * 0.36;
      const band = 0.72 + 0.5 * Math.abs(Math.sin(x * 1.1 + rng() * 0.3));
      for (let y = 0; y < size; y++) {
        paintTex(data, x, y, shade(sideBase, k * band));
      }
    }
    if (short.startsWith('birch')) {
      for (let i = 0; i < 9; i++) {
        const y = Math.floor(rng() * size);
        for (let x = 0; x < size; x++) paintTex(data, x, y, [24, 22, 20]);
      }
    }
    return data;
  }

  const NAMED = {
    stone: () => speck([128, 128, 130], 0.10, 0.05, 0.05),
    cobblestone: () => cells([110, 110, 114], [56, 56, 60], 4),
    stone_bricks: () => bricks([120, 118, 114], [62, 60, 58], 4, 2),
    bricks: () => bricks([152, 74, 58], [96, 88, 82], 4, 2),
    dirt: () => {
      speck([108, 76, 48], 0.16, 0.05, 0.05);
      for (let i = 0; i < 8; i++) {
        const x = Math.floor(rng() * (size - 2)), y = Math.floor(rng() * (size - 2));
        for (let dy = 0; dy < 2; dy++) for (let dx = 0; dx < 2; dx++) {
          paintTex(data, x + dx, y + dy, shade([86, 58, 36], 0.8 + rng() * 0.4));
        }
      }
    },
    gravel: () => {
      for (let y = 0; y < size; y++) for (let x = 0; x < size; x++) {
        const r = rng();
        const base = r < 0.3 ? [116, 112, 106] : r < 0.62 ? [138, 132, 118] : r < 0.82 ? [94, 90, 84] : [132, 120, 102];
        paintTex(data, x, y, shade(base, 0.7 + rng() * 0.6));
      }
    },
    sand: () => speck([222, 202, 152], 0.12, 0.03, 0.03),
    snow: () => speck([228, 236, 240], 0.06, 0, 0.04),
    snow_block: () => speck([228, 236, 240], 0.06, 0, 0.04),
    ice: () => {
      for (let y = 0; y < size; y++) for (let x = 0; x < size; x++) {
        paintTex(data, x, y, [186, 220, 236], 150 + Math.floor(rng() * 90));
      }
      paintTex(data, 3, 3, [255, 255, 255], 230);
      paintTex(data, 11, 9, [255, 255, 255], 205);
    },
    glass: () => {
      for (let y = 0; y < size; y++) for (let x = 0; x < size; x++) {
        const border = x === 0 || y === 0 || x === size - 1 || y === size - 1;
        paintTex(data, x, y, [226, 240, 248], border ? 185 : 96);
      }
      paintTex(data, 2, 2, [255, 255, 255], 230); paintTex(data, 3, 3, [255, 255, 255], 220);
      paintTex(data, 4, 4, [255, 255, 255], 200);
    },
    water: () => {
      for (let y = 0; y < size; y++) for (let x = 0; x < size; x++) {
        const wave = y % 5 === 2 ? 1.35 : 1;
        const k = (0.9 + 0.2 * rng()) * wave;
        paintTex(data, x, y, [48 * k, 112 * k, 190 * k], 215);
      }
    },
    lava: () => {
      for (let y = 0; y < size; y++) for (let x = 0; x < size; x++) {
        const k = 0.7 + rng() * 0.6;
        paintTex(data, x, y, [188 * k, 62 * k, 18 * k]);
      }
      for (let i = 0; i < 15; i++) {
        const x = Math.floor(rng() * size), y = Math.floor(rng() * size);
        paintTex(data, x, y, [255, 178, 60]);
        if (rng() < 0.5) paintTex(data, Math.min(size - 1, x + 1), y, [255, 208, 96]);
        if (rng() < 0.4) paintTex(data, x, Math.min(size - 1, y + 1), [255, 208, 96]);
      }
    },
    glowstone: () => {
      for (let y = 0; y < size; y++) for (let x = 0; x < size; x++) {
        paintTex(data, x, y, [178 * (0.82 + rng() * 0.3), 148 * (0.82 + rng() * 0.3), 70 * (0.82 + rng() * 0.3)]);
      }
      for (let i = 0; i < 16; i++) {
        const x = Math.floor(rng() * size), y = Math.floor(rng() * size);
        paintTex(data, x, y, [246, 226, 140]);
        if (rng() < 0.6) paintTex(data, Math.min(size - 1, x + 1), y, [246, 226, 140]);
        if (rng() < 0.4) paintTex(data, x, Math.min(size - 1, y + 1), [252, 236, 170]);
      }
    },
    torch: () => cross([86, 58, 36], [255, 196, 84], [120, 84, 40]),
    fern: () => cross([106, 142, 66], [120, 158, 72], [86, 124, 58]),
    tall_grass: () => cross([116, 156, 68], [136, 178, 80], [96, 146, 62]),
    vine: () => cross([92, 122, 56], [106, 138, 62], [88, 112, 52]),
    dead_bush: () => cross([70, 50, 34], [92, 70, 42], [66, 50, 36]),
    oak_fence: () => planks([130, 104, 66], 1, [72, 56, 40], false),
    spruce_fence: () => planks([92, 74, 54], 1, [56, 44, 32], false),
    birch_fence: () => planks([200, 198, 194], 1, [120, 118, 112], false),
    jungle_fence: () => planks([134, 106, 58], 1, [82, 62, 36], false),
    flower: () => cross([96, 124, 58], [230, 160, 180], [88, 118, 54]),
    pink_petals: () => cross([238, 152, 172], [250, 176, 190], [222, 132, 152]),
    tnt: () => {
      speck([190, 168, 118], 0.1, 0.02, 0.02);
      for (let y = 5; y < 9; y++) for (let x = 0; x < size; x++) paintTex(data, x, y, [40, 28, 26]);
      for (let x = 5; x < 9; x++) for (let y = 0; y < size; y++) paintTex(data, x, y, [40, 28, 26]);
      paintTex(data, 6, 6, [200, 40, 24]); paintTex(data, 9, 9, [200, 40, 24]);
    },
    chest: () => {
      planks([136, 106, 66], 4, [88, 66, 40], false);
      for (let y = 6; y < 10; y++) for (let x = 0; x < size; x++) paintTex(data, x, y, [56, 38, 24]);
      for (let y = 7; y < 9; y++) for (let x = 6; x < 10; x++) paintTex(data, x, y, [220, 186, 84]);
    },
    crafting_table: () => {
      planks([138, 104, 62], 4, [88, 66, 40], true);
      for (let y = 4; y < 12; y++) for (let x = 4; x < 12; x++) {
        if (x === 7 || x === 8 || y === 7 || y === 8) paintTex(data, x, y, [64, 46, 28]);
      }
    },
    ender_chest: () => speck([54, 50, 44], 0.12, 0.06, 0.06),
    nether_rack: () => speck([128, 58, 48], 0.18, 0.08, 0.08),
    purpur_block: () => speck([166, 126, 188], 0.14, 0.06, 0.06),
    amethyst_block: () => speck([152, 118, 196], 0.14, 0.06, 0.06),
  };

  if (NAMED[short]) { NAMED[short](); return data; }

  // planks (wood) family
  if (/_planks$/.test(short)) {
    const base = short.startsWith('birch') ? [200, 198, 194] : short.startsWith('spruce') ? [92, 74, 54] : short.startsWith('jungle') ? [134, 106, 58] : [150, 120, 82];
    planks(base, 4, shade(base, 0.48), true);
    return data;
  }

  // log stairs: wood planks
  if (/_stairs$/.test(short)) {
    const base = short.startsWith('birch') ? [200, 198, 194] : short.startsWith('spruce') ? [92, 74, 54] : short.startsWith('jungle') ? [134, 106, 58] : [150, 120, 82];
    planks(base, 4, shade(base, 0.48), true);
    return data;
  }

  // wool by colour
  if (/_wool$/.test(short)) {
    const palette = { white: [220, 220, 224], light_gray: [178, 178, 186], gray: [108, 108, 116], black: [38, 38, 44], red: [208, 58, 58], orange: [232, 128, 40], yellow: [238, 216, 62], green: [76, 158, 46], blue: [58, 86, 208], purple: [158, 64, 200], pink: [236, 140, 200], cyan: [62, 190, 170], lime: [120, 210, 54], brown: [122, 82, 54] };
    const base = palette[short.replace('_wool', '')] || [228, 228, 230];
    for (let y = 0; y < size; y++) for (let x = 0; x < size; x++) {
      const checker = ((x >> 1) + (y >> 1)) % 2 === 0;
      const k = (checker ? 1.06 : 0.94) * (0.92 + rng() * 0.16);
      paintTex(data, x, y, shade(base, k));
    }
    return data;
  }

  // leaves
  if (/_leaves$/.test(short) || /_roots$/.test(short)) {
    const base = short === 'spruce_leaves' ? [54, 82, 44] : short === 'jungle_leaves' ? [58, 104, 36] : short === 'birch_leaves' ? [104, 142, 66] : [70, 118, 44];
    speck(base, 0.22, 0.16, 0.1);
    for (let i = 0; i < 12; i++) {
      const x = Math.floor(rng() * (size - 3)), y = Math.floor(rng() * (size - 3));
      const w = Math.floor(1 + rng() * 3), h = Math.floor(1 + rng() * 3);
      for (let dy = 0; dy < h; dy++) for (let dx = 0; dx < w; dx++) {
        paintTex(data, x + dx, y + dy, shade(base, 0.55));
      }
    }
    return data;
  }

  // waterlogged/other cross-leaves
  if (short === 'waterlogged_oak_log') {
    NAMED.water();
    return data;
  }

  // default: stone-ish speckle using the block's tint colour
  let base = [128, 128, 128];
  try {
    const idx = blocks.names.indexOf(name);
    if (idx >= 0 && blocks.colors[idx]) base = [blocks.colors[idx][0], blocks.colors[idx][1], blocks.colors[idx][2]];
  } catch (e) { /* names not ready */ }
  speck(base, 0.18, 0.08, 0.08);
  return data;
}

/// Assign an atlas slot to a (name, face) pair, generating it on first use.
/// Returns 0 (a valid but empty slot) if the atlas is full — a non-fatal
/// degradation.
// ---- official atlas (tools/build_assets.py, served at /assets/)
// When it has loaded, block faces are copied from the game's own textures.
// Anything it does not cover falls back to the procedural painter below.
let officialAtlas = null;        // { img, blocks } once loaded
let officialReady = false;       // set once the attempt has finished
let pendingBlockTable = null;    // block table that arrived before the atlas
let lastBlockTableBuffer = null; // bytes of the last decoded table

/// True when `buffer` is byte-identical to the table this session
/// already decoded.  A reconnect re-sends the table with the full
/// sync; when it matches, the existing state tables stay valid and
/// the ~28k-state decode (name interning + table builds) is skipped.
function blockTableMatches(buffer) {
  if (!lastBlockTableBuffer || lastBlockTableBuffer.byteLength !== buffer.byteLength) {
    return false;
  }
  const a = new Uint8Array(lastBlockTableBuffer);
  const b = new Uint8Array(buffer);
  for (let i = 0; i < a.length; i++) {
    if (a[i] !== b[i]) return false;
  }
  return true;
}
const officialSlots = new Map(); // official tile index -> runtime slot

function loadOfficialAtlas() {
  const image = new Promise((resolve, reject) => {
    const img = new Image();
    img.onload = () => resolve(img);
    img.onerror = reject;
    img.src = '/assets/atlas.png';
  });
  const index = fetch('/assets/atlas.json').then((r) => {
    if (!r.ok) throw new Error('atlas.json ' + r.status);
    return r.json();
  });
  Promise.all([image, index])
    .then(([img, json]) => { officialAtlas = { img, blocks: json.blocks }; })
    .catch(() => { /* no official atlas: procedural textures only */ })
    .finally(() => {
      officialReady = true;
      if (pendingBlockTable) {
        const table = pendingBlockTable;
        pendingBlockTable = null;
        try {
          decodeBlockTable(table);
        } catch (e) {
          // A failed decode must not wedge the client: retry with the
          // procedural textures, and if that also fails leave
          // `blocks.ready` false so the frame loop waits instead of
          // meshing against null state tables.
          console.error('block table decode failed; retrying without the official atlas', e);
          officialAtlas = null;
          textureSlotCache.clear();
          officialSlots.clear();
          atlasSlots = 0;
          try {
            decodeBlockTable(table);
          } catch (e2) {
            console.error('block table decode failed', e2);
            blocks.ready = false;
          }
        }
      }
    });
}

/// Runtime slot holding official atlas tile `tile`, copied on first use.
function officialTileSlot(tile) {
  const cached = officialSlots.get(tile);
  if (cached !== undefined) return cached;
  if (atlasSlots >= SLOTS_PER_ATLAS) return 0;
  const slot = atlasSlots++;
  officialSlots.set(tile, slot);
  const dx = (slot % SLOTS_PER_ROW) * TEX_SIZE;
  const dy = Math.floor(slot / SLOTS_PER_ROW) * TEX_SIZE;
  const sx = (tile % SLOTS_PER_ROW) * TEX_SIZE;
  const sy = Math.floor(tile / SLOTS_PER_ROW) * TEX_SIZE;
  atlasCtx.drawImage(officialAtlas.img, sx, sy, TEX_SIZE, TEX_SIZE, dx, dy, TEX_SIZE, TEX_SIZE);
  atlasDirty = true;
  return slot;
}

function textureSlotFor(name, face) {
  if (officialAtlas) {
    const tiles = officialAtlas.blocks[name];
    if (tiles) {
      const tile = face === 'top' ? tiles[0] : face === 'side' ? tiles[1] : tiles[2];
      return officialTileSlot(tile);
    }
  }
  const key = name + ':' + face;
  const cached = textureSlotCache.get(key);
  if (cached !== undefined) return cached;
  const data = makeTexture(name, face);
  if (atlasSlots >= SLOTS_PER_ATLAS) return 0;
  const slot = atlasSlots++;
  textureSlotCache.set(key, slot);
  const sx = (slot % SLOTS_PER_ROW) * TEX_SIZE;
  const sy = Math.floor(slot / SLOTS_PER_ROW) * TEX_SIZE;
  atlasCtx.putImageData(new ImageData(data, TEX_SIZE, TEX_SIZE), sx, sy);
  return slot;
}

/// Generic slot allocator for procedurally generated skins (entities).
function textureSlotFromImage(key, data) {
  const cached = textureSlotCache.get(key);
  if (cached !== undefined) return cached;
  if (atlasSlots >= SLOTS_PER_ATLAS) return 0;
  const slot = atlasSlots++;
  textureSlotCache.set(key, slot);
  const sx = (slot % SLOTS_PER_ROW) * TEX_SIZE;
  const sy = Math.floor(slot / SLOTS_PER_ROW) * TEX_SIZE;
  atlasCtx.putImageData(new ImageData(data, TEX_SIZE, TEX_SIZE), sx, sy);
  atlasDirty = true;
  return slot;
}

/// How many textures have been drawn into the atlas.
function textureCount() { return atlasSlots; }

// ------------------------------------------------------------------ the tables
const SHAPE = {
  AIR: 0, CUBE: 1, SLAB: 2, STAIRS: 3, CROSS: 4, LIQUID: 5, FLAT: 6, FENCE: 7,
  PANE: 8, DOOR: 9, TRAPDOOR: 10, SMALLBOX: 11, SIGN: 12, LADDER: 13, RAIL: 14,
  INVISIBLE: 15,
};
const FLAG_OPAQUE = 1, FLAG_SOLID = 2, FLAG_CUTOUT = 4, FLAG_WATER = 8, FLAG_FULLBRIGHT = 16;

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
  transparent: null,// Uint8Array (1 = draw in the blended pass)
  cutout: null,     // Uint8Array (1 = draw in the cutout pass, no blending)
  texTop: null,     // Uint16Array — atlas slot of the top face
  texSide: null,    // Uint16Array — atlas slot of the side face
  texBot: null,     // Uint16Array — atlas slot of the bottom face
  axis: null,       // Uint8Array — 0 x, 1 y, 2 z (logs, pillars)
  glow: null,       // Uint8Array — light emitted (0 = none)
  extra: null,      // Uint8Array — extra light opacity (water, leaves, ice)
};

function buildStateTables() {
  const count = blocks.count;
  const shape = new Uint8Array(count);
  const opaque = new Uint8Array(count);
  const transparent = new Uint8Array(count);
  const cutout = new Uint8Array(count);
  const top = new Uint16Array(count);
  const side = new Uint16Array(count);
  const bottom = new Uint16Array(count);
  const axis = new Uint8Array(count);
  const glow = new Uint8Array(count);
  const extra = new Uint8Array(count);
  const boxes = new Array(count);

  for (let id = 0; id < count; id++) {
    const sh = blocks.shapeOfState[id];
    const flags = blocks.flagsOfState[id];
    const props = blocks.propsOfState[id];
    const name = blocks.names[blocks.nameOfState[id]];
    const short = name.replace(/^minecraft:/, '');

    shape[id] = sh;
    opaque[id] = sh === SHAPE.CUBE && (flags & FLAG_OPAQUE) !== 0 ? 1 : 0;
    const isCross = sh === SHAPE.CROSS;
    const isFoliage = sh === SHAPE.CROSS || /leaves/.test(name);
    cutout[id] = isFoliage ? 1 : 0;
    transparent[id] =
      (flags & FLAG_WATER) !== 0 ||
      sh === SHAPE.LIQUID ||
      (!(flags & FLAG_OPAQUE) && /glass|ice|slime|honey/.test(name))
        ? 1
        : 0;
    axis[id] = (props >> 4) & 3;
    glow[id] = EMISSIVE[short] ?? ((flags & FLAG_FULLBRIGHT) !== 0 ? 15 : 0);
    // extra light opacity: how much more than the usual 1 a beam loses
    // crossing this cell (vanilla: water 1, leaves 1, ice 2ish)
    extra[id] =
      sh === SHAPE.LIQUID ? 1
      : /_leaves$/.test(short) ? 1
      : short === 'ice' || short === 'frosted_ice' ? 2
      : short === 'cobweb' ? 3
      : 0;

    // 4th byte of the name colour is the "tint" flag: the texture already
    // carries the block's identity, so there is no per-vertex colour to
    // bake — just three atlas slots (top / side / bottom).
    top[id] = textureSlotFor(name, 'top');
    side[id] = textureSlotFor(name, 'side');
    bottom[id] = textureSlotFor(name, 'bottom');

    boxes[id] = boxOf(sh, props);
  }

  STATE.shape = shape;
  STATE.opaque = opaque;
  STATE.transparent = transparent;
  STATE.cutout = cutout;
  STATE.texTop = top;
  STATE.texSide = side;
  STATE.texBot = bottom;
  STATE.axis = axis;
  STATE.glow = glow;
  STATE.extra = extra;
  STATE.boxes = boxes;
  buildAtlasGL();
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
  lastBlockTableBuffer = buffer;
  blocks.ready = true;
  buildStateTables();
}

const stateName = (id) => (id >= 0 && id < blocks.count ? blocks.names[blocks.nameOfState[id]] : 'air');
const stateShape = (id) => (id >= 0 && id < blocks.count ? blocks.shapeOfState[id] : SHAPE.AIR);
const stateFlags = (id) => (id >= 0 && id < blocks.count ? blocks.flagsOfState[id] : 0);
const stateProps = (id) => (id >= 0 && id < blocks.count ? blocks.propsOfState[id] : 0);

// ------------------------------------------------------------ voxel lighting
// Client-side approximation of vanilla lighting, so caves go dark and torches
// pool warm light exactly like the game.  The gateway does not ship light data
// (a client that refuses a chunk freezes — see docs/protocol.md), so light is
// computed here from the blocks we already have:
//
//   skylight  15 straight down from the sky; free while 15 through air,
//             -1 per step afterwards; BFS spreads it into overhangs/caves
//   blocklight emitter blocks, -1 per step in every direction
//   brightness l / (4 - 3 l) — the vanilla curve — with a warm tint for
//             block light and the day factor scaling skylight
//
// A whole 3x3-chunk region is lit each time a chunk is meshed.  That keeps
// meshes seam-free: neighbouring chunks evaluate the same cells from the same
// block data, so the values agree across chunk borders.
const EMISSIVE = {
  torch: 14, wall_torch: 14, soul_torch: 10, soul_wall_torch: 10,
  redstone_torch: 7, redstone_wall_torch: 7, lantern: 15, soul_lantern: 10,
  glowstone: 15, sea_lantern: 15, shroomlight: 15, jack_o_lantern: 15,
  lava: 15, fire: 15, soul_fire: 10, campfire: 15, soul_campfire: 10,
  end_rod: 14, magma_block: 3, crying_obsidian: 10, glow_lichen: 7,
  amethyst_cluster: 5, large_amethyst_bud: 4, medium_amethyst_bud: 3,
  small_amethyst_bud: 2, respawn_anchor: 15, conduit: 15, beacon: 15,
  nether_portal: 11, end_gateway: 15, redstone_lamp: 15,
  ochre_froglight: 15, verdant_froglight: 15, pearlescent_froglight: 15,
  sea_pickle: 6, furnace: 13, smoker: 13, blast_furnace: 13,
  brown_mushroom: 1,
};

const AO_FACTORS = [1.0, 0.62, 0.44, 0.32];

const lightRegion = {
  x0: 0, y0: 0, z0: 0, w: 0, h: 0, d: 0,
  sky: null, blk: null, opq: null, ext: null,
  cap: 0,
};

// Computed light regions cached per chunk (sky/blk/opq), keyed by the
// signatures of the 3x3 chunk neighbourhood.  Re-meshing a chunk whose
// neighbourhood is unchanged (bulk loads, edit re-meshes, walking back and
// forth) restores the region with a memcpy instead of the full BFS.
const lightCache = new Map();
let lightCacheBytes = 0;
const LIGHT_CACHE_MAX_BYTES = 96 * 1024 * 1024;

/// Bump whenever a chunk's contents change, so region signatures go stale.
function touchChunkLight(cx, cz) {
  const chunk = world.chunks.get(chunkKey(cx, cz));
  if (chunk) chunk.lightSig = (chunk.lightSig || 0) + 1;
}

function computeLightStore(entry) {
  const bytes = entry.sky.length + entry.blk.length + entry.opq.length;
  while (lightCacheBytes + bytes > LIGHT_CACHE_MAX_BYTES && lightCache.size) {
    const oldest = lightCache.keys().next().value;
    const old = lightCache.get(oldest);
    lightCache.delete(oldest);
    lightCacheBytes -= old.sky.length + old.blk.length + old.opq.length;
  }
  lightCache.set(entry.key, entry);
  lightCacheBytes += bytes;
}
let lightQueue = new Int32Array(1 << 16);
let lightQueueLen = 0;
let lightEnabled = true;

function lightPush(idx) {
  if (lightQueueLen >= lightQueue.length) {
    const grown = new Int32Array(lightQueue.length * 2);
    grown.set(lightQueue);
    lightQueue = grown;
  }
  lightQueue[lightQueueLen++] = idx;
}

/// Light the 3x3-chunk region around chunk (cx, cz) into `lightRegion`.
function computeLight(cx, cz) {
  const w = 48, d = 48;
  // vertical range: the sections that exist anywhere in the region, padded by
  // one section each way so face sampling never leaves the grid
  let lo = null, hi = null;
  for (let ox = -1; ox <= 1; ox++) {
    for (let oz = -1; oz <= 1; oz++) {
      const chunk = world.chunks.get(chunkKey(cx + ox, cz + oz));
      if (!chunk) continue;
      for (const sy of chunk.secs.keys()) {
        if (lo === null || sy < lo) lo = sy;
        if (hi === null || sy > hi) hi = sy;
      }
    }
  }
  if (lo === null) { lo = world.minY >> 4; hi = lo; }
  const y0 = Math.max(world.minY, (lo - 1) * 16);
  const y1 = Math.min(world.minY + world.height, (hi + 2) * 16);
  const h = y1 - y0;
  const volume = w * d * h;

  // region signature over the 3x3 chunk neighbourhood — a cache hit
  // (unchanged neighbourhood, same vertical span) restores the region
  // with three memcpys instead of the full fill + BFS
  const key = chunkKey(cx, cz);
  let si = 0;
  const sigs = [0, 0, 0, 0, 0, 0, 0, 0, 0];
  for (let ox = -1; ox <= 1; ox++) {
    for (let oz = -1; oz <= 1; oz++) {
      const nb = world.chunks.get(chunkKey(cx + ox, cz + oz));
      sigs[si++] = nb ? (nb.lightSig || 0) : -1;
    }
  }
  const cached = lightCache.get(key);
  if (cached && cached.h === h && cached.sigs.every((v, i) => v === sigs[i])) {
    if (lightRegion.cap < volume) {
      lightRegion.cap = volume;
      lightRegion.sky = new Uint8Array(volume);
      lightRegion.blk = new Uint8Array(volume);
      lightRegion.opq = new Uint8Array(volume);
      lightRegion.ext = new Uint8Array(volume);
    }
    lightRegion.x0 = (cx - 1) * 16;
    lightRegion.z0 = (cz - 1) * 16;
    lightRegion.y0 = y0;
    lightRegion.w = w; lightRegion.d = d; lightRegion.h = h;
    lightRegion.sky.set(cached.sky);
    lightRegion.blk.set(cached.blk);
    lightRegion.opq.set(cached.opq);
    // move to the back so LRU eviction keeps recently used regions
    lightCache.delete(key);
    lightCache.set(key, cached);
    return;
  }

  if (lightRegion.cap < volume) {
    lightRegion.cap = volume;
    lightRegion.sky = new Uint8Array(volume);
    lightRegion.blk = new Uint8Array(volume);
    lightRegion.opq = new Uint8Array(volume);
    lightRegion.ext = new Uint8Array(volume);
  }
  lightRegion.x0 = (cx - 1) * 16;
  lightRegion.z0 = (cz - 1) * 16;
  lightRegion.y0 = y0;
  lightRegion.w = w; lightRegion.d = d; lightRegion.h = h;
  lightRegion.sky.fill(0, 0, volume);
  lightRegion.blk.fill(0, 0, volume);
  lightRegion.opq.fill(0, 0, volume);
  lightRegion.ext.fill(0, 0, volume);

  const yStride = w * d, zStride = w;
  const opqOf = STATE.opaque, extOf = STATE.extra, glowOf = STATE.glow;

  // pass 1: copy opacity / extra opacity / emitters out of the sections
  const emitters = [];
  for (let ox = -1; ox <= 1; ox++) {
    for (let oz = -1; oz <= 1; oz++) {
      const chunk = world.chunks.get(chunkKey(cx + ox, cz + oz));
      if (!chunk) continue;
      const bx = (cx + ox) * 16, bz = (cz + oz) * 16;
      for (const [sy, sec] of chunk.secs) {
        const baseY = sy * 16;
        if (baseY + 16 <= y0 || baseY >= y1) continue;
        // A section whose palette has no opaque / opacity / emitter states
        // contributes nothing to light — skip it without even decoding.
        // Most sections are pure air, so this cuts the dominant fill loop
        // by half or more on ordinary terrain.
        if (sectionLightInert(sec)) continue;
        const data = decodeSection(sec);
        for (let i = 0; i < SECTION_VOLUME; i++) {
          const state = data[i];
          const opq = opqOf[state], ext = extOf[state], glow = glowOf[state];
          if (!opq && !ext && !glow) continue;
          const ly = i >> 8;
          const y = baseY + ly;
          if (y < y0 || y >= y1) continue;
          // section layout is (y<<8)|(z<<4)|x with x,z local to the chunk
          const x = bx + (i & 15);
          const z = bz + ((i >> 4) & 15);
          const j = (y - y0) * yStride + (z - lightRegion.z0) * zStride + (x - lightRegion.x0);
          if (opq) lightRegion.opq[j] = 1;
          if (ext) lightRegion.ext[j] = ext;
          if (glow) emitters.push(j, glow);
        }
      }
    }
  }

  // pass 2: skylight columns — 15 straight down through air, attenuated below
  for (let z = 0; z < d; z++) {
    for (let x = 0; x < w; x++) {
      let cur = 15;
      let idx = (h - 1) * yStride + z * zStride + x;
      for (let y = y1 - 1; y >= y0; y--, idx -= yStride) {
        const opq = lightRegion.opq[idx];
        const ext = lightRegion.ext[idx];
        if (opq) cur = 0;
        else if (cur === 15 && ext === 0) { /* free while 15 */ }
        else cur = Math.max(0, cur - Math.max(1, ext));
        lightRegion.sky[idx] = cur;
      }
    }
  }

  // pass 3: BFS — skylight into overhangs and caves, block light from emitters
  const sky = lightRegion.sky, blk = lightRegion.blk, opq = lightRegion.opq, ext = lightRegion.ext;

  // seed with cells next to a dimmer transparent neighbour (open-sky cells
  // that are already uniform 15 would only waste queue work)
  lightQueueLen = 0;
  for (let y = 0; y < h; y++) {
    for (let z = 0; z < d; z++) {
      let idx = y * yStride + z * zStride;
      for (let x = 0; x < w; x++, idx++) {
        const l = sky[idx];
        if (l <= 1 || opq[idx]) continue;
        if (x > 0 && !opq[idx - 1] && sky[idx - 1] < l - 1) { lightPush(idx); continue; }
        if (x < w - 1 && !opq[idx + 1] && sky[idx + 1] < l - 1) { lightPush(idx); continue; }
        if (z > 0 && !opq[idx - zStride] && sky[idx - zStride] < l - 1) { lightPush(idx); continue; }
        if (z < d - 1 && !opq[idx + zStride] && sky[idx + zStride] < l - 1) { lightPush(idx); continue; }
      }
    }
  }
  while (lightQueueLen > 0) {
    const idx = lightQueue[--lightQueueLen];
    const l = sky[idx];
    if (l <= 1) continue;
    const x = idx % w, zRest = (idx / w) | 0, z = zRest % d;
    for (let dir = 0; dir < 6; dir++) {
      let t = idx;
      if (dir === 0) { if (x === 0) continue; t -= 1; }
      else if (dir === 1) { if (x === w - 1) continue; t += 1; }
      else if (dir === 2) { if (z === 0) continue; t -= zStride; }
      else if (dir === 3) { if (z === d - 1) continue; t += zStride; }
      else if (dir === 4) { if (zRest < d) continue; t -= yStride; }
      else { if (zRest >= (h - 1) * d) continue; t += yStride; }
      if (opq[t]) continue;
      let nl = l - 1 - ext[t];
      if (dir === 4 && l === 15 && ext[t] === 0) nl = 15; // straight down stays 15
      if (nl > sky[t]) {
        sky[t] = nl;
        if (nl > 1) lightPush(t);
      }
    }
  }

  // block light: seed emitters, then relax
  lightQueueLen = 0;
  for (let i = 0; i < emitters.length; i += 2) {
    const idx = emitters[i];
    if (emitters[i + 1] > blk[idx]) {
      blk[idx] = emitters[i + 1];
      lightPush(idx);
    }
  }
  while (lightQueueLen > 0) {
    const idx = lightQueue[--lightQueueLen];
    const l = blk[idx];
    if (l <= 1) continue;
    const x = idx % w, zRest = (idx / w) | 0, z = zRest % d;
    for (let dir = 0; dir < 6; dir++) {
      let t = idx;
      if (dir === 0) { if (x === 0) continue; t -= 1; }
      else if (dir === 1) { if (x === w - 1) continue; t += 1; }
      else if (dir === 2) { if (z === 0) continue; t -= zStride; }
      else if (dir === 3) { if (z === d - 1) continue; t += zStride; }
      else if (dir === 4) { if (zRest < d) continue; t -= yStride; }
      else { if (zRest >= (h - 1) * d) continue; t += yStride; }
      if (opq[t]) continue;
      const nl = l - 1 - ext[t];
      if (nl > blk[t]) {
        blk[t] = nl;
        if (nl > 1) lightPush(t);
      }
    }
  }

  computeLightStore({
    key, sigs, y0, h,
    sky: lightRegion.sky.slice(0, volume),
    blk: lightRegion.blk.slice(0, volume),
    opq: lightRegion.opq.slice(0, volume),
  });
}

/// Sky light of a cell (15 when the cell is outside the lit region — a good
/// default for the thin shell a mesh samples beyond its chunk).
function lightSkyAt(x, y, z) {
  const r = lightRegion;
  if (x < r.x0 || x >= r.x0 + r.w || z < r.z0 || z >= r.z0 + r.d || y < r.y0 || y >= r.y0 + r.h) {
    return y >= world.minY + 0 ? 15 : 0;
  }
  return r.sky[(y - r.y0) * r.w * r.d + (z - r.z0) * r.w + (x - r.x0)];
}

function lightBlkAt(x, y, z) {
  const r = lightRegion;
  if (x < r.x0 || x >= r.x0 + r.w || z < r.z0 || z >= r.z0 + r.d || y < r.y0 || y >= r.y0 + r.h) {
    return 0;
  }
  return r.blk[(y - r.y0) * r.w * r.d + (z - r.z0) * r.w + (x - r.x0)];
}

function lightOpaqueAt(x, y, z) {
  const r = lightRegion;
  if (x < r.x0 || x >= r.x0 + r.w || z < r.z0 || z >= r.z0 + r.d || y < r.y0 || y >= r.y0 + r.h) {
    const state = blockAt(x, y, z);
    return state >= 0 && isOpaqueCube(state) ? 1 : 0;
  }
  return r.opq[(y - r.y0) * r.w * r.d + (z - r.z0) * r.w + (x - r.x0)];
}

/// Light brightness multiplier at a cell, as [r, g, b] — used to shade
/// entities (and anything else without baked vertex light) like vanilla.
function lightColorAt(x, y, z, day) {
  const sky = (lightEnabled ? lightSkyAt(Math.floor(x), Math.floor(y), Math.floor(z)) : 15) / 15;
  const blk = (lightEnabled ? lightBlkAt(Math.floor(x), Math.floor(y), Math.floor(z)) : 0) / 15;
  return lightMix(sky * day, blk);
}

/// The vanilla-ish light curve: normalized sky/block in, [r,g,b] multiplier out.
function lightMix(sky, blk) {
  const l = Math.max(sky, blk);
  let b = l / (4 - 3 * l);
  b = 0.05 + 0.95 * b;
  const warm = clamp((blk - sky) * 1.6, 0, 1) * 0.82;
  return [b * (0.98 + 0.34 * warm), b * (1.0 + 0.07 * warm), b * (1.0 - 0.3 * warm)];
}

// ---------------------------------------------------------------- world access
/// True when no state in the section's palette blocks light or emits it.
/// Cached on the section; `setBlock` clears it because a placed block can
/// introduce a state id that the (server-built) palette does not contain.
function sectionLightInert(sec) {
  if (sec.lightInert !== undefined) return sec.lightInert;
  const pal = sec.palette;
  let inert = true;
  for (let i = 0; i < pal.length; i++) {
    const s = pal[i];
    if (STATE.opaque[s] || STATE.extra[s] || STATE.glow[s]) { inert = false; break; }
  }
  sec.lightInert = inert;
  return inert;
}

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
  touchChunkLight(cx, cz);
  queueMesh(cx, cz);
  // a fresh chunk changes what its neighbours should cull — deferred and
  // coalesced so a chunk burst doesn't re-mesh everything five times
  deferMesh(cx - 1, cz); deferMesh(cx + 1, cz);
  deferMesh(cx, cz - 1); deferMesh(cx, cz + 1);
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
  sec.lightInert = undefined;
  touchChunkLight(cx, cz);
  queueMesh(cx, cz);
  if ((x & 15) === 0) queueMesh(cx - 1, cz);
  if ((x & 15) === 15) queueMesh(cx + 1, cz);
  if ((z & 15) === 0) queueMesh(cx, cz - 1);
  if ((z & 15) === 15) queueMesh(cx, cz + 1);
}

function unloadChunk(cx, cz) {
  const key = chunkKey(cx, cz);
  const old = lightCache.get(key);
  if (old) {
    lightCacheBytes -= old.sky.length + old.blk.length + old.opq.length;
    lightCache.delete(key);
  }
  world.chunks.delete(key);
  const mesh = meshes.get(key);
  if (mesh) destroyMesh(mesh);
  meshes.delete(key);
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

// Neighbour re-meshes are deferred ~120 ms and coalesced: a bulk chunk
// burst would otherwise re-mesh the same chunk once per arriving neighbour
// (up to 5x the meshing work while loading or walking).
const deferredMeshes = new Map();
let deferredMeshTimer = null;
function deferMesh(cx, cz) {
  const k = chunkKey(cx, cz);
  if (deferredMeshes.has(k)) return;
  deferredMeshes.set(k, [cx, cz]);
  if (deferredMeshTimer === null) {
    deferredMeshTimer = setTimeout(() => {
      deferredMeshTimer = null;
      const batch = [...deferredMeshes.values()];
      deferredMeshes.clear();
      for (const [dcx, dcz] of batch) queueMesh(dcx, dcz);
    }, 120);
  }
}

// ------------------------------------------------------------------- geometry
// Face shading is exactly vanilla's: the game multiplies each face by a fixed
// factor — top 1.0, bottom 0.5, north/south 0.8, east/west 0.6 — and lets the
// light engine (plus smooth-lighting AO) do the rest.
const FACES = [
  { n: [0, 1, 0],  v: [[0, 1, 0], [0, 1, 1], [1, 1, 1], [1, 1, 0]], shade: 1.0, axis: 1, pos: 1 },
  { n: [0, -1, 0], v: [[0, 0, 1], [0, 0, 0], [1, 0, 0], [1, 0, 1]], shade: 0.5, axis: 1, pos: 0 },
  { n: [0, 0, 1],  v: [[0, 0, 1], [1, 0, 1], [1, 1, 1], [0, 1, 1]], shade: 0.8, axis: 2, pos: 1 },
  { n: [0, 0, -1], v: [[1, 0, 0], [0, 0, 0], [0, 1, 0], [1, 1, 0]], shade: 0.8, axis: 2, pos: 0 },
  { n: [1, 0, 0],  v: [[1, 0, 1], [1, 0, 0], [1, 1, 0], [1, 1, 1]], shade: 0.6, axis: 0, pos: 1 },
  { n: [-1, 0, 0], v: [[0, 0, 0], [0, 0, 1], [0, 1, 1], [0, 1, 0]], shade: 0.6, axis: 0, pos: 0 },
];

const QUAD_ORDER = [0, 1, 2, 0, 2, 3];
const QUAD_ORDER_FLIP = [1, 2, 3, 1, 3, 0];

class Geo {
  constructor() {
    // Meshing is the hottest path in the client, so quads are written
    // straight into three reused Float32Array scratch buffers (no plain
    // array pushes, no per-chunk copies).  buildMesh uploads
    // buf.a.subarray(0, buf.n) before the scratch is reused.
    this.solid = { a: new Float32Array(1 << 16), n: 0 };
    this.cutout = { a: new Float32Array(1 << 15), n: 0 };
    this.trans = { a: new Float32Array(1 << 15), n: 0 };
  }

  begin() {
    this.solid.n = 0;
    this.cutout.n = 0;
    this.trans.n = 0;
  }

  /// Emit one quad from CORNER_SCRATCH (4 corners × 8 floats: x,y,z,u,v,
  /// shade,sky,blk) in the face's ring order — or the flipped order when the
  /// AO diagonal wants it.  Each vertex is 9 floats with `slot` at offset 5.
  quad(target, corners, slot, flip) {
    const order = flip ? QUAD_ORDER_FLIP : QUAD_ORDER;
    let n = target.n;
    if (n + 54 > target.a.length) {
      let cap = target.a.length;
      while (cap < n + 54) cap *= 2;
      const grown = new Float32Array(cap);
      grown.set(target.a);
      target.a = grown;
    }
    const a = target.a;
    for (let k = 0; k < 6; k++) {
      const ci = order[k] * 8;
      a[n] = corners[ci];
      a[n + 1] = corners[ci + 1];
      a[n + 2] = corners[ci + 2];
      a[n + 3] = corners[ci + 3];
      a[n + 4] = corners[ci + 4];
      a[n + 5] = slot;
      a[n + 6] = corners[ci + 5];
      a[n + 7] = corners[ci + 6];
      a[n + 8] = corners[ci + 7];
      n += 9;
    }
    target.n = n;
  }
}

/// Shared corner output for faceCorners / the cross-shape emitter.
const CORNER_SCRATCH = new Float32Array(4 * 8);

/// Map a face-axis + local vertex corner to face UVs: top/bottom run across
/// x and z, x-faces run across z and y, z-faces run across x and y.
function faceUv(axis, c) {
  if (axis === 1) return [c[0], c[2]];
  if (axis === 0) return [c[2], c[1]];
  return [c[0], c[1]];
}

function boxOf(shape, props) {
  const half = (props >> 3) & 1;
  const level = (props >> 6) & 0xF;
  const facing = props & 7;
  switch (shape) {
    case SHAPE.CUBE: return [[0, 0, 0, 1, 1, 1]];
    case SHAPE.SLAB: return half ? [[0, 0.5, 0, 1, 1, 1]] : [[0, 0, 0, 1, 0.5, 1]];
    case SHAPE.STAIRS: {
      // the full slab sits at the bottom (or top) half; the step occupies the
      // back half of the block, rotated to the state's facing
      const rot = { 2: [0, 0], 3: [0, 1], 4: [1, 0], 5: [1, 1] };
      const r = rot[facing] || [0, 0]; // [which axis, which end]
      const lo = [[0, 0, 0, 1, 0.5, 1], [0, 0.5, 0, 1, 1, 0.5]];
      const hi = [[0, 0.5, 0, 1, 1, 1], [0, 0, 0, 1, 0.5, 0.5]];
      let boxes = half ? hi : lo;
      if (r[0] === 1) {
        // rotate 90°: swap x/z on the step box
        const step = boxes[1];
        boxes = [boxes[0], [r[1] ? 0.5 : 0, step[1], 0, r[1] ? 1 : 0.5, step[4], 1]];
      } else if (r[1] === 1) {
        const step = boxes[1];
        boxes = [boxes[0], [step[0], step[1], 0.5, step[3], step[4], 1]];
      }
      return boxes;
    }
    case SHAPE.LIQUID: return [[0, 0, 0, 1, 0.88, 1]];
    case SHAPE.FLAT: {
      const h = level > 0 ? level / 8 : 1;
      return [[0, 0, 0, 1, Math.min(h, 1), 1]];
    }
    case SHAPE.FENCE: return [[0.375, 0, 0.375, 0.625, 1, 0.625]];
    case SHAPE.PANE: return [[0.4375, 0, 0, 0.5625, 1, 1], [0, 0, 0.4375, 1, 1, 0.5625]];
    case SHAPE.TRAPDOOR: return half ? [[0, 0.8125, 0, 1, 1, 1]] : [[0, 0, 0, 1, 0.1875, 1]];
    case SHAPE.DOOR: {
      switch (facing) {
        case 3: return [[0, 0, 0.8125, 1, 1, 1]];
        case 4: return [[0, 0, 0, 0.1875, 1, 1]];
        case 5: return [[0.8125, 0, 0, 1, 1, 1]];
        default: return [[0, 0, 0, 1, 1, 0.1875]];
      }
    }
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

/// Per-corner smooth lighting + ambient occlusion for one face, vanilla
/// style: each corner averages the light of the (up to) four cells that touch
/// it on the face's outside, skipping solid ones, and dims by the AO table
/// for the solid ones.  Returns 4 corners of [x,y,z,u,v,shade,sky,blk].
/// Compute one face's four corners (position, uv, smooth light + AO) into
/// CORNER_SCRATCH — allocates nothing.  Read via geo.quad() immediately.
function faceCorners(f, x, y, z, box) {
  const x0 = box[0], y0 = box[1], z0 = box[2];
  const x1 = box[3], y1 = box[4], z1 = box[5];
  const nx = x + f.n[0], ny = y + f.n[1], nz = z + f.n[2];
  const shade = f.shade;
  for (let k = 0; k < 4; k++) {
    const c = f.v[k];
    const cx = c[0] ? x1 : x0;
    const cy = c[1] ? y1 : y0;
    const cz = c[2] ? z1 : z0;
    let u, v;
    if (f.axis === 1) { u = cx; v = cz; }
    else if (f.axis === 0) { u = cz; v = cy; }
    else { u = cx; v = cy; }
    const o = k * 8;
    CORNER_SCRATCH[o] = x + cx;
    CORNER_SCRATCH[o + 1] = y + cy;
    CORNER_SCRATCH[o + 2] = z + cz;
    CORNER_SCRATCH[o + 3] = u;
    CORNER_SCRATCH[o + 4] = v;
    if (!lightEnabled) {
      CORNER_SCRATCH[o + 5] = shade;
      CORNER_SCRATCH[o + 6] = 1;
      CORNER_SCRATCH[o + 7] = 0;
      continue;
    }
    // the two in-plane directions this corner reaches across
    let dx = 0, dy = 0, dz = 0, ex = 0, ey = 0, ez = 0;
    if (f.axis === 1) { dx = c[0] ? 1 : -1; ez = c[2] ? 1 : -1; }
    else if (f.axis === 0) { dz = c[2] ? 1 : -1; ey = c[1] ? 1 : -1; }
    else { dx = c[0] ? 1 : -1; ey = c[1] ? 1 : -1; }
    const s1 = lightOpaqueAt(nx + dx, ny + dy, nz + dz);
    const s2 = lightOpaqueAt(nx + ex, ny + ey, nz + ez);
    const co = lightOpaqueAt(nx + dx + ex, ny + dy + ey, nz + dz + ez);
    const ao = AO_FACTORS[(s1 && s2) ? 3 : s1 + s2 + co];
    let sky = lightSkyAt(nx, ny, nz);
    let blk = lightBlkAt(nx, ny, nz);
    let n = 1;
    if (!s1) {
      sky += lightSkyAt(nx + dx, ny + dy, nz + dz);
      blk += lightBlkAt(nx + dx, ny + dy, nz + dz);
      n++;
    }
    if (!s2) {
      sky += lightSkyAt(nx + ex, ny + ey, nz + ez);
      blk += lightBlkAt(nx + ex, ny + ey, nz + ez);
      n++;
    }
    if (!(s1 && s2) && !co) {
      sky += lightSkyAt(nx + dx + ex, ny + dy + ey, nz + dz + ez);
      blk += lightBlkAt(nx + dx + ex, ny + dy + ey, nz + dz + ez);
      n++;
    }
    CORNER_SCRATCH[o + 5] = shade * ao;
    CORNER_SCRATCH[o + 6] = sky / (n * 15);
    CORNER_SCRATCH[o + 7] = blk / (n * 15);
  }
}

/// Meshing is the hottest path in the client: it reads the precomputed state
/// tables, uses numeric chunk keys and allocates nothing per block.
function meshChunk(cx, cz) {
  // Chunks can arrive before the block table (the table waits for the
  // official atlas).  Meshing then would dereference the null state
  // tables; the caller keeps the chunk queued until the table is ready.
  if (!blocks.ready || !STATE.shape) return null;
  const chunk = world.chunks.get(chunkKey(cx, cz));
  if (!chunk) return null;
  if (lightEnabled) computeLight(cx, cz);
  const geo = meshChunk.geo || (meshChunk.geo = new Geo());
  geo.begin();
  const bx = cx * CHUNK, bz = cz * CHUNK;
  const air = blocks.airState;
  const shapeOf = STATE.shape, opaqueOf = STATE.opaque;
  const transparentOf = STATE.transparent, cutoutOf = STATE.cutout;
  const topTex = STATE.texTop, sideTex = STATE.texSide, botTex = STATE.texBot;
  const boxesOf = STATE.boxes, axisOf = STATE.axis;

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
      const isCutout = cutoutOf[state] === 1;
      const transparent = transparentOf[state] === 1;
      const target = isCutout ? geo.cutout : transparent ? geo.trans : geo.solid;

      if (shape === SHAPE.CROSS) {
        const slot = sideTex[state];
        const sky = lightEnabled ? lightSkyAt(x, y, z) / 15 : 1;
        const blk = lightEnabled ? lightBlkAt(x, y, z) / 15 : 0;
        const emitCross = (shape) => {
          for (let k = 0; k < 4; k++) {
            const p = shape[k];
            const o = k * 8;
            CORNER_SCRATCH[o] = x + p[0];
            CORNER_SCRATCH[o + 1] = y + p[1];
            CORNER_SCRATCH[o + 2] = z + p[2];
            CORNER_SCRATCH[o + 3] = p[0];
            CORNER_SCRATCH[o + 4] = p[1];
            CORNER_SCRATCH[o + 5] = 1.0;
            CORNER_SCRATCH[o + 6] = sky;
            CORNER_SCRATCH[o + 7] = blk;
          }
          geo.quad(target, CORNER_SCRATCH, slot, false);
        };
        emitCross(CROSS_A);
        emitCross(CROSS_B);
        emitCross(CROSS_A_BACK);
        emitCross(CROSS_B_BACK);
        continue;
      }

      const boxes = boxesOf[state];
      const axis = axisOf[state];
      for (let bi = 0; bi < boxes.length; bi++) {
        const box = boxes[bi];
        for (let fi = 0; fi < 6; fi++) {
          const face = FACES[fi];
          // cull only faces that sit on the block boundary
          const onBoundary =
            face.axis === 0 ? (face.pos === 1 ? box[3] === 1 : box[0] === 0)
            : face.axis === 1 ? (face.pos === 1 ? box[4] === 1 : box[1] === 0)
            : (face.pos === 1 ? box[5] === 1 : box[2] === 0);
          if (onBoundary) {
            let neighbour;
            // neighbours inside the same section need no lookup at all
            if (face.axis === 0 && lx > 0 && lx < 15) neighbour = data[i + face.n[0]];
            else if (face.axis === 1 && ly > 0 && ly < 15) neighbour = data[i + (face.n[1] << 8)];
            else if (face.axis === 2 && lz > 0 && lz < 15) neighbour = data[i + (face.n[2] << 4)];
            else neighbour = blockAt(x + face.n[0], y + face.n[1], z + face.n[2]);
            if (neighbour === -1 || opaqueOf[neighbour] === 1 || (neighbour === state && !isCutout)) continue;
          }
          // vanilla texture mapping: y+ uses the top tile, y- the bottom tile;
          // pillar blocks (logs and friends) show their end grain on the faces
          // their axis points to.  An axis of 0 is ambiguous with "no axis
          // property", so only treat x as a real axis when the block has
          // matching, distinct cap textures (true for every pillar block).
          const caps = topTex[state] === botTex[state] && topTex[state] !== sideTex[state];
          let slot;
          if (face.axis === 1) slot = face.pos === 1 ? topTex[state] : botTex[state];
          else if (axis === 0 && face.axis === 0 && caps) slot = topTex[state];
          else if (axis === 2 && face.axis === 2 && caps) slot = topTex[state];
          else slot = sideTex[state];
          faceCorners(face, x, y, z, box);
          // vanilla's anisotropy fix: triangulate along the brighter diagonal
          const b0 = CORNER_SCRATCH[5] + CORNER_SCRATCH[6] + CORNER_SCRATCH[7];
          const b1 = CORNER_SCRATCH[13] + CORNER_SCRATCH[14] + CORNER_SCRATCH[15];
          const b2 = CORNER_SCRATCH[21] + CORNER_SCRATCH[22] + CORNER_SCRATCH[23];
          const b3 = CORNER_SCRATCH[29] + CORNER_SCRATCH[30] + CORNER_SCRATCH[31];
          geo.quad(target, CORNER_SCRATCH, slot, b0 + b2 > b1 + b3);
        }
      }
    }
  }
  return {
    solid: geo.solid.a.subarray(0, geo.solid.n),
    cutout: geo.cutout.a.subarray(0, geo.cutout.n),
    trans: geo.trans.a.subarray(0, geo.trans.n),
  };
}

// ------------------------------------------------------------------- renderer
const canvas = document.getElementById('gl');
const gl = canvas.getContext('webgl2', { antialias: true, alpha: false });

const VERTEX_SHADER = `#version 300 es
in vec3 aPos;
in vec2 aUv;
in float aTex;
in float aShade;
in float aSky;
in float aBlk;
uniform mat4 uViewProj;
uniform vec3 uEye;
out float vDist;
out vec2 vUv;
flat out float vTex;
out float vShade;
out float vSky;
out float vBlk;
out vec3 vWorld;
void main() {
  vUv = aUv;
  vTex = aTex;
  vShade = aShade;
  vSky = aSky;
  vBlk = aBlk;
  vWorld = aPos;
  vDist = length(aPos - uEye);
  gl_Position = uViewProj * vec4(aPos, 1.0);
}`;

// Light is the vanilla model: skylight scales with the sun, block light does
// not; the brighter of the two sets the level, the level maps through the
// game's brightness curve, and block light tints warm while sky light stays
// cool.  Face shade + smooth-lighting AO are baked per vertex (vShade).
const LIGHT_GLSL = `
float lightCurve(float l) {
  float b = l / (4.0 - 3.0 * l);
  return 0.05 + 0.95 * b;
}
vec3 lightColor(float sky, float blk) {
  float l = max(sky, blk);
  float b = lightCurve(l);
  float warm = clamp((blk - sky) * 1.6, 0.0, 1.0) * 0.82;
  return vec3(b * (0.98 + 0.34 * warm), b * (1.0 + 0.07 * warm), b * (1.0 - 0.3 * warm));
}`;

const FRAGMENT_SHADER = `#version 300 es
precision highp float;
uniform sampler2D uAtlas;
uniform vec3 uFog;
uniform float uFogNear;
uniform float uFogFar;
uniform float uDay;
${LIGHT_GLSL}
in float vDist;
in vec2 vUv;
flat in float vTex;
in float vShade;
in float vSky;
in float vBlk;
in vec3 vWorld;
out vec4 outColor;
void main() {
  float slot = floor(vTex + 0.5);
  vec2 tile = vec2(slot - floor(slot / 32.0) * 32.0, floor(slot / 32.0)) * 16.0;
  vec2 uv = (tile + vec2(vUv.x * 15.0 + 0.5, (1.0 - vUv.y) * 15.0 + 0.5)) / 512.0;
  vec4 tex = texture(uAtlas, uv);
  float fog = clamp((vDist - uFogNear) / (uFogFar - uFogNear), 0.0, 1.0);
  vec3 base = tex.rgb * vShade * lightColor(vSky * uDay, vBlk);
  outColor = vec4(mix(base, uFog, fog * fog), 1.0);
}`;

const FRAGMENT_SHADER_CUTOUT = `#version 300 es
precision highp float;
uniform sampler2D uAtlas;
uniform vec3 uFog;
uniform float uFogNear;
uniform float uFogFar;
uniform float uDay;
${LIGHT_GLSL}
in float vDist;
in vec2 vUv;
flat in float vTex;
in float vShade;
in float vSky;
in float vBlk;
in vec3 vWorld;
out vec4 outColor;
void main() {
  float slot = floor(vTex + 0.5);
  vec2 tile = vec2(slot - floor(slot / 32.0) * 32.0, floor(slot / 32.0)) * 16.0;
  vec2 uv = (tile + vec2(vUv.x * 15.0 + 0.5, (1.0 - vUv.y) * 15.0 + 0.5)) / 512.0;
  vec4 tex = texture(uAtlas, uv);
  if (tex.a < 0.5) discard;
  float fog = clamp((vDist - uFogNear) / (uFogFar - uFogNear), 0.0, 1.0);
  vec3 base = tex.rgb * vShade * lightColor(vSky * uDay, vBlk);
  outColor = vec4(mix(base, uFog, fog * fog), 1.0);
}`;

const FRAGMENT_SHADER_ALPHA = `#version 300 es
precision highp float;
uniform sampler2D uAtlas;
uniform vec3 uFog;
uniform float uFogNear;
uniform float uFogFar;
uniform float uDay;
${LIGHT_GLSL}
uniform vec3 uEye;
uniform float uTime;
in float vDist;
in vec2 vUv;
flat in float vTex;
in float vShade;
in float vSky;
in float vBlk;
in vec3 vWorld;
out vec4 outColor;
void main() {
  // Sample cleanly inside the 16x16 atlas tile with no wrapping across tile
  // edges, and add a gentle blue tint shimmer so water never flickers.
  float slot = floor(vTex + 0.5);
  vec2 tile = vec2(slot - floor(slot / 32.0) * 32.0, floor(slot / 32.0)) * 16.0;
  vec2 uv = (tile + vec2(vUv.x * 14.0 + 1.0, (1.0 - vUv.y) * 14.0 + 1.0)) / 512.0;
  vec4 tex = texture(uAtlas, uv);
  float shimmer = 0.96 + 0.04 * sin(uTime * 1.8 + vWorld.x * 1.3 + vWorld.z * 1.1);
  // the normal comes from the screen-space derivatives of the flat surface
  vec3 nrm = normalize(cross(dFdx(vWorld), dFdy(vWorld)));
  vec3 viewDir = normalize(uEye - vWorld);
  float fresnel = pow(1.0 - max(dot(nrm, viewDir), 0.0), 3.0);
  float fog = clamp((vDist - uFogNear) / (uFogFar - uFogNear), 0.0, 1.0);
  vec3 base = tex.rgb * vShade * lightColor(vSky * uDay, vBlk) * shimmer;
  base = mix(base, uFog * 1.04, fresnel * 0.22);
  outColor = vec4(mix(base, uFog, fog * fog), clamp(tex.a * 0.78 + fresnel * 0.12, 0.0, 0.9));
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

function makeProgram(fragment, uniforms) {
  const program = gl.createProgram();
  gl.attachShader(program, compile(gl.VERTEX_SHADER, VERTEX_SHADER));
  gl.attachShader(program, compile(gl.FRAGMENT_SHADER, fragment));
  gl.bindAttribLocation(program, 0, 'aPos');
  gl.bindAttribLocation(program, 1, 'aUv');
  gl.bindAttribLocation(program, 2, 'aTex');
  gl.bindAttribLocation(program, 3, 'aShade');
  gl.bindAttribLocation(program, 4, 'aSky');
  gl.bindAttribLocation(program, 5, 'aBlk');
  gl.linkProgram(program);
  if (!gl.getProgramParameter(program, gl.LINK_STATUS)) {
    throw new Error(gl.getProgramInfoLog(program) || 'link failed');
  }
  const out = {
    program,
    aPos: gl.getAttribLocation(program, 'aPos'),
    aUv: gl.getAttribLocation(program, 'aUv'),
    aTex: gl.getAttribLocation(program, 'aTex'),
    aShade: gl.getAttribLocation(program, 'aShade'),
    aSky: gl.getAttribLocation(program, 'aSky'),
    aBlk: gl.getAttribLocation(program, 'aBlk'),
    uViewProj: gl.getUniformLocation(program, 'uViewProj'),
    uEye: gl.getUniformLocation(program, 'uEye'),
    uFog: gl.getUniformLocation(program, 'uFog'),
    uFogNear: gl.getUniformLocation(program, 'uFogNear'),
    uFogFar: gl.getUniformLocation(program, 'uFogFar'),
    uDay: gl.getUniformLocation(program, 'uDay'),
    uAtlas: gl.getUniformLocation(program, 'uAtlas'),
  };
  for (const name of uniforms || []) {
    out['u' + name[0].toUpperCase() + name.slice(1)] = gl.getUniformLocation(program, 'u' + name);
  }
  return out;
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
uniform vec3 uSun;
uniform vec3 uMoon;
uniform float uTanHalfFov;
uniform float uAspect;
uniform float uNight;
uniform float uTime;
uniform sampler2D uStars;
out vec4 outColor;

void main() {
  vec3 dir = normalize(uForward + uRight * (vNdc.x * uAspect * uTanHalfFov) + uUp * (vNdc.y * uTanHalfFov));
  float day = 1.0 - uNight;

  // Classic Minecraft sky gradient: bright #c0d8ff horizon to #78a7ff zenith.
  float t = clamp(pow(max(dir.y, 0.0), 0.55), 0.0, 1.0);
  vec3 dayHorizon = vec3(0.753, 0.847, 1.0);
  vec3 dayZenith  = vec3(0.471, 0.655, 1.0);
  vec3 nightHorizon = vec3(0.03, 0.04, 0.09);
  vec3 nightZenith  = vec3(0.005, 0.008, 0.025);
  vec3 horizon = mix(nightHorizon, dayHorizon, day);
  vec3 zenith  = mix(nightZenith, dayZenith, day);
  vec3 base = mix(horizon, zenith, t);

  // Subtle warm sunrise/sunset glow band near the horizon when the sun is low.
  float sunElev = abs(uSun.y);
  float twilight = (1.0 - smoothstep(0.0, 0.35, sunElev)) * clamp(1.0 - abs(dir.y) * 2.5, 0.0, 1.0);
  float sunSide = max(dot(normalize(vec3(dir.x, 0.0, dir.z)), normalize(vec3(uSun.x, 0.0, uSun.z))), 0.0);
  base = mix(base, vec3(0.95, 0.45, 0.22), twilight * pow(sunSide, 2.0) * 0.65);

  // Stars are drawn separately as quads on the celestial sphere (see the
  // star program below): sampling an equirectangular texture per pixel
  // smeared them into long streaks near the zenith and chunky squares
  // near the horizon.  The gradient only needs the night factor for the
  // twilight band.
  outColor = vec4(base, 1.0);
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
let cutoutProgram = null;
let alphaProgram = null;
let skyProgram = null;
let atlasTexture = null;
try {
  solidProgram = makeProgram(FRAGMENT_SHADER);
  cutoutProgram = makeProgram(FRAGMENT_SHADER_CUTOUT);
  alphaProgram = makeProgram(FRAGMENT_SHADER_ALPHA, ['time']);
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
    uSun: gl.getUniformLocation(program, 'uSun'),
    uMoon: gl.getUniformLocation(program, 'uMoon'),
    uTanHalfFov: gl.getUniformLocation(program, 'uTanHalfFov'),
    uAspect: gl.getUniformLocation(program, 'uAspect'),
    uNight: gl.getUniformLocation(program, 'uNight'),
    uTime: gl.getUniformLocation(program, 'uTime'),
    uStars: gl.getUniformLocation(program, 'uStars'),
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

// ---- sky sprites: the real sun.png / moon_phases.png on world-space quads,
//      and the vanilla cloud layer as a texture plane at y=192
const SKYSPRITE_VERTEX = `#version 300 es
in vec2 aCorner;
uniform mat4 uViewProj;
uniform vec3 uCenter;
uniform vec3 uRight;
uniform vec3 uUp;
uniform float uSize;
out vec2 vUv;
void main() {
  vec3 world = uCenter + (aCorner.x * uRight + aCorner.y * uUp) * uSize;
  vUv = aCorner * 0.5 + 0.5;
  gl_Position = uViewProj * vec4(world, 1.0);
}`;

const SKYSPRITE_FRAGMENT = `#version 300 es
precision highp float;
uniform sampler2D uTex;
uniform vec4 uTile;
uniform float uFade;
in vec2 vUv;
out vec4 outColor;
void main() {
  vec4 tex = texture(uTex, uTile.xy + vUv * uTile.zw);
  outColor = vec4(tex.rgb * uFade, tex.a);
}`;

const CLOUD_VERTEX = `#version 300 es
in vec2 aXZ;
uniform mat4 uViewProj;
uniform vec3 uEye;
uniform float uY;
out vec2 vUv;
out float vDist;
void main() {
  vec3 world = vec3(aXZ.x, uY, aXZ.y);
  vUv = aXZ / 3072.0;
  vDist = length(world - uEye);
  gl_Position = uViewProj * vec4(world, 1.0);
}`;

const CLOUD_FRAGMENT = `#version 300 es
precision highp float;
uniform sampler2D uTex;
uniform float uDay;
uniform float uScroll;
uniform vec3 uFog;
uniform float uFogNear;
uniform float uFogFar;
in vec2 vUv;
in float vDist;
out vec4 outColor;
void main() {
  vec4 tex = texture(uTex, vec2(vUv.x - uScroll, vUv.y));
  if (tex.a < 0.05) discard;
  float fog = clamp((vDist - uFogNear) / (uFogFar - uFogNear), 0.0, 1.0);
  vec3 col = mix(vec3(0.15, 0.17, 0.25), vec3(1.0), uDay);
  outColor = vec4(mix(col, uFog, fog * fog), tex.a * 0.8);
}`;

const skyTextures = { sun: null, moon: null, clouds: null };
let skySpriteProgram = null;
let cloudProgram = null;

/// Stars as small quads on the celestial sphere, like vanilla's star
/// buffer: ~1700 points distributed uniformly over the sphere, each a
/// sphere-tangent quad at radius 100, rotated about the Z axis with the
/// same angle that drives the sun/moon.  The old
/// approach sampled a 1024x512 equirectangular texture per pixel, which
/// stretched texels into long streaks near the zenith (all longitudes
/// converge there) and blocky squares near the horizon.
const STAR_VERTEX = `#version 300 es
in vec3 aPos;
in vec2 aInfo;
uniform mat4 uViewProj;
uniform vec3 uEye;
uniform float uCos;
uniform float uSin;
out vec2 vInfo;
out float vDirY;
void main() {
  vec3 p = aPos;
  vec3 r = vec3(p.x * uCos - p.y * uSin, p.x * uSin + p.y * uCos, p.z);
  vInfo = aInfo;
  vDirY = normalize(r).y;
  gl_Position = uViewProj * vec4(uEye + r, 1.0);
}`;
const STAR_FRAGMENT = `#version 300 es
precision highp float;
uniform float uTime;
uniform float uNight;
in vec2 vInfo;
in float vDirY;
out vec4 outColor;
void main() {
  float twinkle = 0.78 + 0.22 * sin(uTime * (1.2 + vInfo.y * 2.6) + vInfo.y * 43.0);
  float fade = uNight * smoothstep(-0.06, 0.16, vDirY);
  float a = vInfo.x * twinkle * fade;
  if (a < 0.004) discard;
  outColor = vec4(vec3(0.92, 0.96, 1.0) * a, 1.0);
}`;
let starProgram = null;
let starVertexCount = 0;

function buildStarBuffer() {
  const count = 1700;
  const radius = 100;
  const verts = new Float32Array(count * 6 * 5);
  let seed = 0x5f3759df;
  const rand = () => {
    seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
    return seed / 4294967296;
  };
  let o = 0;
  for (let i = 0; i < count; i++) {
    // uniform on the sphere: y uniform in [-1, 1], azimuth uniform
    const y = rand() * 2 - 1;
    const theta = rand() * Math.PI * 2;
    const rr = Math.sqrt(Math.max(0, 1 - y * y));
    const dir = [rr * Math.cos(theta), y, rr * Math.sin(theta)];
    // tangent basis at dir
    const arb = Math.abs(dir[1]) < 0.9 ? [0, 1, 0] : [1, 0, 0];
    let t1 = cross3(dir, arb);
    const tl = Math.hypot(...t1) || 1;
    t1 = t1.map((v) => v / tl);
    const t2 = cross3(dir, t1);
    const size = rand() > 0.97 ? 0.55 : rand() > 0.8 ? 0.3 : 0.18;
    const bright = 0.35 + 0.65 * rand() * rand();
    const phase = rand();
    const c = dir.map((v) => v * radius);
    const corner = (a, b) => [
      c[0] + (t1[0] * a + t2[0] * b) * size,
      c[1] + (t1[1] * a + t2[1] * b) * size,
      c[2] + (t1[2] * a + t2[2] * b) * size,
    ];
    const quad = [corner(-1, -1), corner(1, -1), corner(1, 1), corner(-1, -1), corner(1, 1), corner(-1, 1)];
    for (const p of quad) {
      verts[o++] = p[0]; verts[o++] = p[1]; verts[o++] = p[2];
      verts[o++] = bright; verts[o++] = phase;
    }
  }
  starVertexCount = count * 6;
  return verts;
}

let cloudVao = null;
let cloudVbo = null;

function loadSkyTexture(url, repeat) {
  const tex = gl.createTexture();
  gl.bindTexture(gl.TEXTURE_2D, tex);
  gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, 1, 1, 0, gl.RGBA, gl.UNSIGNED_BYTE, new Uint8Array([0, 0, 0, 0]));
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.NEAREST);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.NEAREST);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, repeat ? gl.REPEAT : gl.CLAMP_TO_EDGE);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, repeat ? gl.REPEAT : gl.CLAMP_TO_EDGE);
  const img = new Image();
  img.onload = () => {
    gl.bindTexture(gl.TEXTURE_2D, tex);
    gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA, gl.UNSIGNED_BYTE, img);
  };
  img.src = url;
  return tex;
}

function setupSkyExtras() {
  if (!gl) return;
  skyTextures.sun = loadSkyTexture('/assets/environment/sun.png', false);
  skyTextures.moon = loadSkyTexture('/assets/environment/moon_phases.png', false);
  skyTextures.clouds = loadSkyTexture('/assets/environment/clouds.png', true);

  skySpriteProgram = (() => {
    const program = gl.createProgram();
    gl.attachShader(program, compile(gl.VERTEX_SHADER, SKYSPRITE_VERTEX));
    gl.attachShader(program, compile(gl.FRAGMENT_SHADER, SKYSPRITE_FRAGMENT));
    gl.bindAttribLocation(program, 0, 'aCorner');
    gl.linkProgram(program);
    if (!gl.getProgramParameter(program, gl.LINK_STATUS)) {
      throw new Error(gl.getProgramInfoLog(program) || 'sky sprite link failed');
    }
    const vao = gl.createVertexArray();
    gl.bindVertexArray(vao);
    const buffer = gl.createBuffer();
    gl.bindBuffer(gl.ARRAY_BUFFER, buffer);
    gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1, -1, 1, -1, 1, 1, -1, -1, 1, 1, -1, 1]), gl.STATIC_DRAW);
    gl.enableVertexAttribArray(0);
    gl.vertexAttribPointer(0, 2, gl.FLOAT, false, 0, 0);
    gl.bindVertexArray(null);
    return {
      program, vao,
      uViewProj: gl.getUniformLocation(program, 'uViewProj'),
      uCenter: gl.getUniformLocation(program, 'uCenter'),
      uRight: gl.getUniformLocation(program, 'uRight'),
      uUp: gl.getUniformLocation(program, 'uUp'),
      uSize: gl.getUniformLocation(program, 'uSize'),
      uTex: gl.getUniformLocation(program, 'uTex'),
      uTile: gl.getUniformLocation(program, 'uTile'),
      uFade: gl.getUniformLocation(program, 'uFade'),
    };
  })();

  cloudProgram = (() => {
    const program = gl.createProgram();
    gl.attachShader(program, compile(gl.VERTEX_SHADER, CLOUD_VERTEX));
    gl.attachShader(program, compile(gl.FRAGMENT_SHADER, CLOUD_FRAGMENT));
    gl.bindAttribLocation(program, 0, 'aXZ');
    gl.linkProgram(program);
    if (!gl.getProgramParameter(program, gl.LINK_STATUS)) {
      throw new Error(gl.getProgramInfoLog(program) || 'cloud link failed');
    }
    const vao = gl.createVertexArray();
    gl.bindVertexArray(vao);
    const buffer = gl.createBuffer();
    gl.bindBuffer(gl.ARRAY_BUFFER, buffer);
    gl.enableVertexAttribArray(0);
    gl.vertexAttribPointer(0, 2, gl.FLOAT, false, 0, 0);
    gl.bindVertexArray(null);
    return {
      program, vao, vbo: buffer,
      uViewProj: gl.getUniformLocation(program, 'uViewProj'),
      uEye: gl.getUniformLocation(program, 'uEye'),
      uY: gl.getUniformLocation(program, 'uY'),
      uTex: gl.getUniformLocation(program, 'uTex'),
      uDay: gl.getUniformLocation(program, 'uDay'),
      uScroll: gl.getUniformLocation(program, 'uScroll'),
      uFog: gl.getUniformLocation(program, 'uFog'),
      uFogNear: gl.getUniformLocation(program, 'uFogNear'),
      uFogFar: gl.getUniformLocation(program, 'uFogFar'),
    };
  })();

  starProgram = (() => {
    const program = gl.createProgram();
    gl.attachShader(program, compile(gl.VERTEX_SHADER, STAR_VERTEX));
    gl.attachShader(program, compile(gl.FRAGMENT_SHADER, STAR_FRAGMENT));
    gl.bindAttribLocation(program, 0, 'aPos');
    gl.bindAttribLocation(program, 1, 'aInfo');
    gl.linkProgram(program);
    if (!gl.getProgramParameter(program, gl.LINK_STATUS)) {
      throw new Error(gl.getProgramInfoLog(program) || 'star link failed');
    }
    const vao = gl.createVertexArray();
    gl.bindVertexArray(vao);
    const buffer = gl.createBuffer();
    gl.bindBuffer(gl.ARRAY_BUFFER, buffer);
    gl.bufferData(gl.ARRAY_BUFFER, buildStarBuffer(), gl.STATIC_DRAW);
    const stride = 5 * 4;
    gl.enableVertexAttribArray(0);
    gl.vertexAttribPointer(0, 3, gl.FLOAT, false, stride, 0);
    gl.enableVertexAttribArray(1);
    gl.vertexAttribPointer(1, 2, gl.FLOAT, false, stride, 12);
    gl.bindVertexArray(null);
    return {
      program, vao,
      uViewProj: gl.getUniformLocation(program, 'uViewProj'),
      uEye: gl.getUniformLocation(program, 'uEye'),
      uCos: gl.getUniformLocation(program, 'uCos'),
      uSin: gl.getUniformLocation(program, 'uSin'),
      uTime: gl.getUniformLocation(program, 'uTime'),
      uNight: gl.getUniformLocation(program, 'uNight'),
    };
  })();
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
  gl.vertexAttribPointer(1, 2, gl.FLOAT, false, stride, 3 * 4);
  gl.enableVertexAttribArray(2);
  gl.vertexAttribPointer(2, 1, gl.FLOAT, false, stride, 5 * 4);
  gl.enableVertexAttribArray(3);
  gl.vertexAttribPointer(3, 1, gl.FLOAT, false, stride, 6 * 4);
  gl.enableVertexAttribArray(4);
  gl.vertexAttribPointer(4, 1, gl.FLOAT, false, stride, 7 * 4);
  gl.enableVertexAttribArray(5);
  gl.vertexAttribPointer(5, 1, gl.FLOAT, false, stride, 8 * 4);
  gl.bindVertexArray(null);
  return { vao, vbo, count: vertices.length / 9 };
}

function buildMesh(cx, cz) {
  const k = chunkKey(cx, cz);
  const data = meshChunk(cx, cz);
  if (!data) return;
  const old = meshes.get(k);
  if (old) destroyMesh(old);
  meshes.set(k, {
    solid: upload(data.solid),
    cutout: upload(data.cutout),
    trans: upload(data.trans),
    cx, cz,
  });
}

function destroyMesh(mesh) {
  for (const part of [mesh.solid, mesh.cutout, mesh.trans]) {
    if (!part) continue;
    gl.deleteBuffer(part.vbo);
    gl.deleteVertexArray(part.vao);
  }
}

// The atlas texture: built from atlasCanvas once per block-table decode and
// again when new skin textures appear (entities).  Re-uploaded in place.
function buildAtlasGL() {
  if (!gl) return;
  if (!atlasTexture) atlasTexture = gl.createTexture();
  gl.bindTexture(gl.TEXTURE_2D, atlasTexture);
  gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA, gl.UNSIGNED_BYTE, atlasCanvas);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.NEAREST);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.NEAREST);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
  gl.bindTexture(gl.TEXTURE_2D, null);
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

/// Top-down "Dungeons" view: a fixed angle above the player; left click orders.
const topDown = { on: false, distance: 24, elevation: 58 };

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
  reconnectTimer: null,
  reconnectDelay: 1000,
  unloading: false,
  send(message) {
    if (this.socket && this.socket.readyState === WebSocket.OPEN) {
      this.socket.send(JSON.stringify(message));
    }
  },
};

/// Retry the gateway connection with a short backoff instead of leaving a
/// dead page that only a manual reload can revive.  The gateway treats
/// every (re)connect as a full sync (hello + block table + world + chat
/// backlog), so reconnecting is safe at any time.
function scheduleReconnect() {
  if (net.unloading || net.reconnectTimer !== null) return;
  const delay = net.reconnectDelay;
  net.reconnectDelay = Math.min(net.reconnectDelay * 2, 5000);
  setStatus(`disconnected from the gateway — reconnecting in ${Math.max(1, Math.round(delay / 1000))}s…`);
  net.reconnectTimer = setTimeout(() => {
    net.reconnectTimer = null;
    connect();
  }, delay);
}

/// Drop everything that belongs to the previous connection.  Called on
/// `hello`, which the gateway sends first on every full sync: chunks the
/// bot no longer has, stale meshes and the old chat scrollback would
/// otherwise survive a reconnect and show a world that is not there.
function resetWorldForSync() {
  for (const mesh of meshes.values()) destroyMesh(mesh);
  meshes.clear();
  world.chunks.clear();
  world.meshQueue.length = 0;
  world.queued.clear();
  deferredMeshes.clear();
  if (deferredMeshTimer !== null) {
    clearTimeout(deferredMeshTimer);
    deferredMeshTimer = null;
  }
  lastSortChunk = null;
  lightCache.clear();
  lightCacheBytes = 0;
  entityAnim.clear();
  entityVertCache.clear();
  entityLightCache.clear();
  chatLog.innerHTML = '';
  chatLines = 0;
  player.received = false;
  view.smoothPlayer = null;
}

function connect() {
  const proto = location.protocol === 'https:' ? 'wss:' : 'ws:';
  const url = `${proto}//${location.host}/ws`;
  setStatus('connecting to ' + url);
  let socket;
  try {
    socket = new WebSocket(url);
  } catch (e) {
    console.error('cannot reach the gateway', e);
    scheduleReconnect();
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
    if (net.socket !== socket) return; // a stale socket from an older attempt
    net.socket = null;
    net.status = 'closed';
    const wasLive = !!net.hello;
    net.hello = null;
    if (wasLive) {
      addChat({ text: 'connection to the gateway lost — reconnecting…', overlay: true, server: true });
    }
    scheduleReconnect();
  };

  socket.onerror = () => {
    if (net.socket !== socket) return;
    setStatus('websocket error — will retry');
  };
}

function handleBinary(dv) {
  const kind = dv.getUint8(0);
  if (kind === 0x10) {
    // Reconnect fast path: keep meshing against the tables from the
    // previous session when the gateway re-sends the identical table.
    if (blocks.ready && blockTableMatches(dv.buffer)) return;
    // the faces come from the official atlas, so wait for it
    if (officialReady) decodeBlockTable(dv.buffer);
    else pendingBlockTable = dv.buffer;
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
      if (errorEl) errorEl.hidden = true;
      resetWorldForSync();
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
  time: 0,
  xpLevel: 0,
  entityId: null,
  hotbar: [],
  inventory: [],     // full window-0 inventory (46 slots, server numbering)
  cursorStack: { id: 0, count: 0 },
  container: null,
  entities: [],
  players: [],      // tab list: name, gamemode, latency, display
    breaking_block: null,
received: false,
};

function onState(message) {
  const p = message.player;
  const hadContainer = !!player.container;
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
  player.inventory = Array.isArray(p.inventory) ? p.inventory : [];
  player.cursorStack = p.cursor && p.cursor.id ? p.cursor : { id: 0, count: 0 };
  player.container = p.container || null;
  player.entities = message.entities || [];
  player.players = message.players || [];
  player.time = p.time ?? 0;
  player.worldAge = p.world_age ?? (player.worldAge || 0);
  player.digging = Array.isArray(p.digging) ? p.digging : null;
  player.breaking_block = Array.isArray(p.breaking_block) ? p.breaking_block : null;
  player.xpLevel = p.xp_level ?? 0;
  player.entityId = p.entity_id ?? null;
  player.received = true;
  net.lastState = message;
  // The connection is demonstrably healthy once snapshots flow; only
  // then reset the reconnect backoff (resetting on `hello` made a
  // sync-time failure retry every second in a tight loop).
  net.reconnectDelay = 1000;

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
    // When pointer lock is unavailable (fallback drag mode), extend the
    // "recently aimed" window so the camera does not snap back between drags.
    const recentlyAimed = performance.now() < view.localUntil;
    if (!pointer.locked && !recentlyAimed && !pointer.fallback) {
      view.yaw = player.yaw;
      view.pitch = player.pitch;
    }
  }
  updateOrderUi(p);
  if (typeof p.held_slot === 'number' && p.held_slot >= 0 && p.held_slot < 9) {
    heldSlot = p.held_slot;
  }
  updateHotbar();
  updateContainerPanel();
  updateInventoryPanel();
  // A server container just opened: like vanilla, drop movement input
  // and free the mouse so its slots can be clicked.
  if (player.container && !hadContainer) {
    if (inventoryOpen) setInventoryOpen(false);
    keys.clear();
    updateInput();
    if (pointer.locked && document.exitPointerLock) document.exitPointerLock();
  }
  updateStats();
  updateTablist();
  updateDebug();
}

// ---------------------------------------------------------------- container UI
// The gateway reports any open container (chest, crafting table, or a server
// GUI like Hypixel's game-menu compass).  Clicking a slot sends a real
// vanilla click through the bot, so games can be joined without leaving the
// browser.

const containerEl = document.getElementById('container');
const containerGridEl = document.getElementById('container-grid');
const containerTitleEl = document.getElementById('container-title');

function updateContainerPanel() {
  const container = player.container;
  if (!container || !Array.isArray(container.slots)) {
    containerEl.hidden = true;
    containerGridEl.innerHTML = '';
    return;
  }
  containerEl.hidden = false;
  containerTitleEl.textContent = container.title || 'container';
  if (containerGridEl.childElementCount !== container.slots.length) {
    containerGridEl.innerHTML = '';
    container.slots.forEach((stack, index) => {
      const slot = document.createElement('div');
      slot.className = 'cslot';
      slot.title = `slot ${index}`;
      slot.addEventListener('click', () => {
        net.send({
          t: 'click',
          window_id: container.window_id,
          slot: index,
          button: 0,
          mode: 'pickup',
        });
      });
      containerGridEl.appendChild(slot);
    });
  }
  container.slots.forEach((stack, index) => {
    const slot = containerGridEl.children[index];
    if (!slot) return;
    let canvas = slot.querySelector('canvas');
    if (!canvas) {
      canvas = document.createElement('canvas');
      canvas.width = 32;
      canvas.height = 32;
      slot.appendChild(canvas);
      const count = document.createElement('span');
      count.className = 'count';
      slot.appendChild(count);
    }
    const name = itemNameOf(stack ? stack.id : 0);
    drawItemIcon(canvas, name);
    const count = slot.querySelector('.count');
    if (count) count.textContent = name && stack && stack.count > 1 ? stack.count : '';
  });
}

// ------------------------------------------------------------ inventory UI
// The player inventory screen (E): the full window-0 inventory the bot
// tracks — armor, crafting grid + result, main inventory, hotbar and
// off-hand.  Clicks are real vanilla container clicks on window 0:
// left = pick up / place, right = pick up half / place one, shift =
// quick-move, 1-9 (hovering) = swap with hotbar, Q = throw out.
const inventoryEl = document.getElementById('inventory');
const cursorStackEl = document.getElementById('cursor-stack');
let inventoryOpen = false;
let hoveredInvSlot = null;
const invSlotEls = new Map(); // server slot index -> element
let mouseClient = { x: 0, y: 0 };

function sendInvClick(slot, button, mode) {
  net.send({ t: 'click', window_id: 0, slot, button, mode });
}

function makeInvSlot(serverSlot) {
  const el = document.createElement('div');
  el.className = 'inv-slot';
  el.dataset.slot = serverSlot;
  const canvas = document.createElement('canvas');
  canvas.width = 32; canvas.height = 32;
  const count = document.createElement('span');
  count.className = 'count';
  el.appendChild(canvas);
  el.appendChild(count);
  invSlotEls.set(serverSlot, el);
  return el;
}

function buildInventory() {
  if (!inventoryEl) return;
  const put = (containerId, slots) => {
    const box = document.getElementById(containerId);
    if (!box) return;
    for (const slot of slots) box.appendChild(makeInvSlot(slot));
  };
  put('inv-armor', [8, 7, 6, 5]);              // helmet, chest, legs, boots
  put('inv-craft-grid', [1, 2, 3, 4]);
  put('inv-result', [0]);
  put('inv-offhand', [45]);
  put('inv-main', Array.from({ length: 27 }, (_, i) => 9 + i));
  put('inv-hotbar', Array.from({ length: 9 }, (_, i) => 36 + i));

  inventoryEl.addEventListener('click', (event) => {
    const el = event.target.closest('.inv-slot');
    if (!el) return;
    sendInvClick(Number(el.dataset.slot), 0, event.shiftKey ? 'quick_move' : 'pickup');
  });
  inventoryEl.addEventListener('contextmenu', (event) => {
    const el = event.target.closest('.inv-slot');
    if (!el) return;
    event.preventDefault();
    sendInvClick(Number(el.dataset.slot), 1, 'pickup');
  });
  inventoryEl.addEventListener('mouseover', (event) => {
    const el = event.target.closest('.inv-slot');
    hoveredInvSlot = el ? Number(el.dataset.slot) : null;
  });
}

function updateInventoryPanel() {
  if (inventoryEl && !inventoryEl.hidden) {
    for (const [slot, el] of invSlotEls) {
      const stack = player.inventory[slot];
      const name = itemNameOf(stack ? stack.id : 0);
      const canvas = el.querySelector('canvas');
      if (canvas) drawItemIcon(canvas, name);
      const count = el.querySelector('.count');
      if (count) count.textContent = name && stack && stack.count > 1 ? stack.count : '';
      el.title = name ? formatItemName(name) : '';
      el.classList.toggle('selected', slot === 36 + heldSlot);
    }
  }
  updateCursorStack();
}

/// The stack carried on the mouse cursor, following the pointer while a
/// screen (inventory or server container) is open.
function updateCursorStack() {
  if (!cursorStackEl) return;
  const show = (inventoryOpen || !!player.container)
    && player.cursorStack && player.cursorStack.id > 0 && player.cursorStack.count > 0;
  cursorStackEl.hidden = !show;
  if (!show) return;
  const canvas = cursorStackEl.querySelector('canvas');
  if (canvas) drawItemIcon(canvas, itemNameOf(player.cursorStack.id));
  const count = cursorStackEl.querySelector('.count');
  if (count) count.textContent = player.cursorStack.count > 1 ? player.cursorStack.count : '';
  cursorStackEl.style.transform = `translate(${mouseClient.x - 20}px, ${mouseClient.y - 20}px)`;
}

window.addEventListener('mousemove', (event) => {
  mouseClient = { x: event.clientX, y: event.clientY };
  if (cursorStackEl && !cursorStackEl.hidden) {
    cursorStackEl.style.transform = `translate(${event.clientX - 20}px, ${event.clientY - 20}px)`;
  }
});

function setInventoryOpen(open) {
  if (!inventoryEl) return;
  if (open && player.container) return; // a server screen is already open
  inventoryOpen = open;
  inventoryEl.hidden = !open;
  if (open) {
    if (pointer.locked && document.exitPointerLock) document.exitPointerLock();
    keys.clear();
    updateInput();
    updateInventoryPanel();
  } else {
    hoveredInvSlot = null;
    updateCursorStack();
  }
}

function toggleInventory() {
  setInventoryOpen(!inventoryOpen);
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
  // Vanilla mouse look: moving the mouse right turns right (yaw grows
  // towards west when facing south — your right hand), moving it up
  // looks up (pitch shrinks).  Both signs were inverted here, so the
  // view turned opposite the mouse on both axes.
  view.yaw += dx * pointer.sensitivity;
  view.pitch = clamp(view.pitch + dy * pointer.sensitivity, -89.9, 89.9);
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
  // Inventory screen: movement keys are inert while it is open; E/Esc
  // close it, 1-9 swaps the hovered slot with that hotbar slot, Q throws.
  if (inventoryOpen) {
    if (event.code === 'KeyE' || event.code === 'Escape') {
      event.preventDefault();
      setInventoryOpen(false);
    } else if (event.code.startsWith('Digit')) {
      const digit = Number(event.code.slice(5)) - 1;
      if (digit >= 0 && digit < 9 && hoveredInvSlot !== null) {
        sendInvClick(hoveredInvSlot, digit, 'swap');
      }
      event.preventDefault();
    } else if (event.code === 'KeyQ') {
      if (hoveredInvSlot !== null) sendInvClick(hoveredInvSlot, event.ctrlKey || event.metaKey ? 1 : 0, 'throw');
      event.preventDefault();
    }
    return;
  }
  // Esc closes a server container (chest, game menu, ...) like vanilla.
  if (event.code === 'Escape' && player.container) {
    net.send({ t: 'close_container' });
    return;
  }
  if (event.code === 'KeyT') { event.preventDefault(); openChat(); return; }
  if (event.code === 'KeyE') { event.preventDefault(); toggleInventory(); return; }
  // Q drops the held item (Ctrl+Q the whole stack), like vanilla.
  if (event.code === 'KeyQ') {
    net.send({ t: 'drop', all: !!(event.ctrlKey || event.metaKey) });
    return;
  }
  if (event.code === 'KeyF') { net.send({ t: 'fly', enabled: !player.flying }); return; }
  if (event.code === 'KeyR') { net.send({ t: 'respawn' }); return; }
  // right-click in the air with the held item — opens server GUIs like
  // Hypixel's game-menu compass
  if (event.code === 'KeyH') { net.send({ t: 'use', hand: 0 }); return; }
  if (event.code === 'KeyV') { event.preventDefault(); toggleTopDown(); return; }
  if (event.code === 'F1') { event.preventDefault(); toggleHud(); return; }
  if (event.code === 'F3') { event.preventDefault(); toggleDebug(); return; }
  if (event.code === 'Grave' || event.code === 'Backquote') { event.preventDefault(); togglePalette(); return; }
  if (event.code === 'Tab') { event.preventDefault(); toggleTablist(); return; }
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
  if (!pointer.locked && !topDown.on && !inventoryOpen) requestLock();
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
  if (topDown.on || inventoryOpen || player.container) return;
  if (!pointer.locked && event.button === 0) pointer.dragging = true;
  if (!pointer.locked) requestLock();
});
window.addEventListener('pointerup', () => {
  pointer.dragging = false;
});

let mining = false;
let placeTimer = 0;

let placing = false;

canvas.addEventListener('mousedown', (event) => {
  // With a screen open (inventory or server container) clicks belong to
  // the screen, not the world.
  if (inventoryOpen || player.container) return;
  if (topDown.on) {
    if (event.button === 0) topDownClick(event);
    event.preventDefault();
    return;
  }
  // Attack/dig/use even when pointer lock is unavailable — otherwise the
  // client is unusable inside an iframe, which is exactly where people
  // try it first.
  if (event.button === 0) { mining = true; doLeft(); placeTimer = performance.now(); }
  if (event.button === 2) { placing = true; doRight(); placeTimer = performance.now(); }
  if (!pointer.locked) requestLock();
  event.preventDefault();
});
window.addEventListener('mouseup', (event) => {
  if (event.button === 0) mining = false;
  if (event.button === 2) placing = false;
});
canvas.addEventListener('contextmenu', (event) => event.preventDefault());
canvas.addEventListener('wheel', (event) => {
  if (!topDown.on) return;
  event.preventDefault();
  topDown.distance = clamp(topDown.distance + Math.sign(event.deltaY) * 2, 10, 48);
}, { passive: false });

// ------------------------------------------------------------- top-down view
// Click orders: the server paths to the spot and acts there. Keyboard input
// still works in this view and cancels the current order.

const orderStatusEl = document.getElementById('orderStatus');
const orderNoticeEl = document.getElementById('orderNotice');
let lastNoticeSeq = null;
let noticeTimer = 0;

function showNotice(text, ms = 1800) {
  orderNoticeEl.textContent = text;
  orderNoticeEl.classList.add('show');
  clearTimeout(noticeTimer);
  noticeTimer = setTimeout(() => orderNoticeEl.classList.remove('show'), ms);
}

const ORDER_NAMES = { move: 'moving', attack: 'attacking', use: 'using' };

function updateOrderUi(p) {
  if (typeof p.notice_seq === 'number' && p.notice_seq !== lastNoticeSeq) {
    if (lastNoticeSeq !== null && p.notice) showNotice(p.notice);
    lastNoticeSeq = p.notice_seq;
  }
  if (p.task) {
    orderStatusEl.textContent = `${ORDER_NAMES[p.task] || p.task} ${p.task_detail || ''}`.trim();
    orderStatusEl.hidden = false;
  } else {
    orderStatusEl.hidden = true;
  }
}

function toggleTopDown() {
  topDown.on = !topDown.on;
  if (topDown.on && pointer.locked && document.exitPointerLock) document.exitPointerLock();
  showNotice(topDown.on
    ? 'top-down: left click to move, attack or open · V for first person'
    : 'first person · V for top-down', 2600);
}

/// Camera basis and projection constants for the top-down view.
function topDownBasis() {
  const width = canvas.clientWidth, height = canvas.clientHeight;
  const e = view.eye, t = view.target;
  let f = [t[0] - e[0], t[1] - e[1], t[2] - e[2]];
  const fl = Math.hypot(...f) || 1;
  f = f.map((v) => v / fl);
  let r = [-f[2], 0, f[0]];
  const rl = Math.hypot(...r) || 1;
  r = r.map((v) => v / rl);
  const u = [r[1] * f[2] - r[2] * f[1], r[2] * f[0] - r[0] * f[2], r[0] * f[1] - r[1] * f[0]];
  return { e, f, r, u, width, height, tanHalf: Math.tan((view.fov * Math.PI) / 360), aspect: width / height };
}

/// Ray through a canvas pixel, as {origin, dir}.
function topDownRay(mx, my) {
  const b = topDownBasis();
  const nx = ((mx / b.width) * 2 - 1) * b.tanHalf * b.aspect;
  const ny = (1 - (my / b.height) * 2) * b.tanHalf;
  const d = [0, 1, 2].map((i) => b.f[i] + b.r[i] * nx + b.u[i] * ny);
  const dl = Math.hypot(...d) || 1;
  return { origin: b.e, dir: d.map((v) => v / dl) };
}

/// Project a world point to canvas pixels, or null when it is behind the camera.
function projectTopDown(b, p) {
  const v = [p[0] - b.e[0], p[1] - b.e[1], p[2] - b.e[2]];
  const depth = v[0] * b.f[0] + v[1] * b.f[1] + v[2] * b.f[2];
  if (depth <= 0.1) return null;
  const sx = (v[0] * b.r[0] + v[1] * b.r[1] + v[2] * b.r[2]) / (depth * b.tanHalf * b.aspect);
  const sy = (v[0] * b.u[0] + v[1] * b.u[1] + v[2] * b.u[2]) / (depth * b.tanHalf);
  return { x: ((sx + 1) / 2) * b.width, y: ((1 - sy) / 2) * b.height };
}

/// The entity under a canvas pixel, if any (nearest to the click within 30 px).
function pickEntity(mx, my) {
  const b = topDownBasis();
  let best = null, bestDist = 30;
  for (const entity of player.entities) {
    if (player.entityId != null && entity.id === player.entityId) continue;
    if (entity.kind === 'item' || entity.kind === 'experience_orb') continue;
    const [x, y, z] = entity.pos;
    const screen = projectTopDown(b, [x, y + 0.9, z]);
    if (!screen) continue;
    const dist = Math.hypot(screen.x - mx, screen.y - my);
    if (dist < bestDist) { best = entity; bestDist = dist; }
  }
  return best;
}

function isSolidState(id) {
  return id > 0 && (stateFlags(id) & FLAG_SOLID) !== 0;
}

const INTERACTABLE = /chest|barrel|furnace|crafting|lever|door|shulker|hopper|dispenser|dropper|smoker|anvil|enchanting|button|trapdoor|bed|fence_gate/;

/// Feet height of a standable cell in column x,z at or below startY, or null.
function findStandY(x, startY, z) {
  for (let y = startY; y >= startY - 10; y--) {
    const below = blockAt(x, y - 1, z);
    if (below < 0) return null;
    if (isSolidState(below) && !isSolidState(blockAt(x, y, z)) && !isSolidState(blockAt(x, y + 1, z))) return y;
  }
  return null;
}

function markClick(x, y) {
  const el = document.createElement('div');
  el.className = 'click-marker';
  el.style.left = `${x}px`;
  el.style.top = `${y}px`;
  document.body.appendChild(el);
  setTimeout(() => el.remove(), 700);
}

function topDownClick(event) {
  const rect = canvas.getBoundingClientRect();
  const mx = event.clientX - rect.left, my = event.clientY - rect.top;
  markClick(event.clientX, event.clientY);
  const ray = topDownRay(mx, my);

  const entity = pickEntity(mx, my);
  if (entity) {
    net.send({ t: 'order', kind: 'attack', id: entity.id });
    return;
  }

  const hit = castRay(ray.origin, ray.dir, 120);
  if (hit && INTERACTABLE.test(stateName(hit.state))) {
    net.send({ t: 'order', kind: 'use', x: hit.x, y: hit.y, z: hit.z });
    return;
  }

  // Walk to the column under the click: the block that was hit, or the
  // ground plane at the player's feet.
  let cx, cz, startY;
  if (hit) {
    cx = hit.x; cz = hit.z; startY = hit.y + 1;
  } else {
    const groundY = player.pos.y;
    if (ray.dir[1] > -1e-4) return;
    const t = (groundY - ray.origin[1]) / ray.dir[1];
    if (t < 0) return;
    const px = ray.origin[0] + ray.dir[0] * t, pz = ray.origin[2] + ray.dir[2] * t;
    cx = Math.floor(px); cz = Math.floor(pz); startY = Math.floor(groundY) + 2;
  }
  const feetY = findStandY(cx, startY, cz);
  if (feetY === null) {
    showNotice("can't stand there");
    return;
  }
  net.send({ t: 'order', kind: 'move', x: cx, y: feetY, z: cz });
}

// ------------------------------------------------------------------- raycast
function raycast(maxDistance = 6) {
  return castRay([view.eye[0], view.eye[1], view.eye[2]], forwardVector(view.yaw, view.pitch), maxDistance);
}

function castRay(origin, dir, maxDistance = 6) {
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

function blockHitDistance(hit) {
  // Distance along the view ray to the hit block's entry face.
  const origin = view.eye;
  const dir = forwardVector(view.yaw, view.pitch);
  const t = rayBoxEntry(origin, dir,
    [hit.x, hit.y, hit.z], [hit.x + 1, hit.y + 1, hit.z + 1]);
  return t === null ? Infinity : t;
}

/// Slab test: entry distance of a ray into an AABB, or null on a miss.
function rayBoxEntry(origin, dir, min, max) {
  let tmin = 0;
  let tmax = Infinity;
  for (let i = 0; i < 3; i++) {
    if (Math.abs(dir[i]) < 1e-9) {
      if (origin[i] < min[i] || origin[i] > max[i]) return null;
    } else {
      let t1 = (min[i] - origin[i]) / dir[i];
      let t2 = (max[i] - origin[i]) / dir[i];
      if (t1 > t2) { const tmp = t1; t1 = t2; t2 = tmp; }
      tmin = Math.max(tmin, t1);
      tmax = Math.min(tmax, t2);
      if (tmin > tmax) return null;
    }
  }
  return tmin;
}

const ENTITY_HEIGHTS = [
  [/spider|chicken|bat|bee|rabbit|turtle|silverfish|endermite/, 0.9],
  [/slime|magma_cube/, 1.2],
  [/enderman|warden/, 2.9],
  [/iron_golem/, 2.7],
  [/ghast/, 4.0],
  [/wither/, 3.5],
];
function entityBoxHeight(kind) {
  const k = String(kind || '').replace(/^minecraft:/, '').toLowerCase();
  for (const [re, h] of ENTITY_HEIGHTS) if (re.test(k)) return h;
  return 1.8;
}

/// The entity under the crosshair within `maxDist`, as {id, dist, kind},
/// or null.  Generic AABB (0.8 wide, height by kind) — good enough for
/// aiming at bodies; the server re-validates the hit.
function pickEntityCrosshair(maxDist) {
  const origin = [view.eye[0], view.eye[1], view.eye[2]];
  const dir = forwardVector(view.yaw, view.pitch);
  let best = null;
  for (const entity of player.entities) {
    if (player.entityId != null && entity.id === player.entityId) continue;
    const k = String(entity.kind || '').replace(/^minecraft:/, '');
    if (k === 'item' || k === 'experience_orb') continue;
    const [x, y, z] = entity.pos;
    const h = entityBoxHeight(k);
    const half = 0.45;
    const t = rayBoxEntry(origin, dir, [x - half, y, z - half], [x + half, y + h, z + half]);
    if (t !== null && t <= maxDist && (!best || t < best.dist)) {
      best = { id: entity.id, dist: t, kind: entity.kind };
    }
  }
  return best;
}

function attackReach() {
  return player.gamemode === 1 ? 5 : 3;
}

function doSwing(hand = 0) {
  handSwingAt = performance.now();
  net.send({ t: 'swing', hand });
}

function doDig() {
  const hit = targetBlock || raycast();
  if (!hit) return;
  handSwingAt = performance.now();
  net.send({ t: 'break', x: hit.x, y: hit.y, z: hit.z });
  // Only do an optimistic removal in creative mode, where the server confirms
  // the break instantly.  In survival the server needs time to complete the
  // dig, and removing the block locally before the server agrees desyncs the
  // world (the player sees air while the server still has the block).
  if (player.gamemode === 1) {
    setBlock(hit.x, hit.y, hit.z, blocks.airState);
  }
}

/// Left click, vanilla priority: attack an entity under the crosshair,
/// else dig the block aimed at, else just swing.
function doLeft() {
  const ent = pickEntityCrosshair(attackReach());
  if (ent) {
    handSwingAt = performance.now();
    net.send({ t: 'attack', id: ent.id });
    return;
  }
  if (targetBlock || raycast()) {
    doDig();
    return;
  }
  doSwing(0);
}

/// Hit position inside the aimed block, clamped to the face (0..1).
function cursorOnFace(hit) {
  const origin = view.eye;
  const dir = forwardVector(view.yaw, view.pitch);
  const off = FACE_OFFSET[hit.face];
  const axis = off[0] !== 0 ? 0 : off[1] !== 0 ? 1 : 2;
  const plane = hit[axis === 0 ? 'x' : axis === 1 ? 'y' : 'z'] + (off[axis] > 0 ? 1 : 0);
  if (Math.abs(dir[axis]) < 1e-9) return [0.5, 0.5, 0.5];
  const t = (plane - origin[axis]) / dir[axis];
  const p = [origin[0] + dir[0] * t, origin[1] + dir[1] * t, origin[2] + dir[2] * t];
  return [
    clamp(p[0] - hit.x, 0, 1),
    clamp(p[1] - hit.y, 0, 1),
    clamp(p[2] - hit.z, 0, 1),
  ];
}

const INTERACTABLE_BLOCK = /chest|barrel|furnace|crafting|lever|door|shulker|hopper|dispenser|dropper|smoker|anvil|enchanting|button|trapdoor|bed|fence_gate|bell|note_block|jukebox|cauldron|grindstone|loom|smithing|stonecutter|cartography|brewing_stand|lectern|composter|cake/;

/// Items whose right-click action works in mid-air (eat, drink, shoot,
/// throw, cast...).  Aiming one at a plain block uses it in the air
/// instead of placing, like vanilla's fallback.
const AIR_USE_ITEM = /(apple|bread|beef|porkchop|chicken|mutton|rabbit|venison|cod|salmon|tropical_fish|pufferfish|melon_slice|sweet_berries|glow_berries|carrot|potato|beetroot|cookie|pumpkin_pie|stew|soup|honey_bottle|potion|milk_bucket|bow|crossbow|fishing_rod|trident|shield|spyglass|compass|clock|snowball|egg|ender_pearl|firework_rocket|_boat$|minecart|chorus_fruit|dried_kelp|turtle_helmet|elytra|name_tag|lead|flint_and_steel|shears|bucket)/;

function mainHandEmpty() {
  const stack = player.hotbar[heldSlot];
  return !stack || !stack.id || !stack.count;
}
function offHandStack() {
  return Array.isArray(player.inventory) ? player.inventory[45] : null;
}

/// Right click, vanilla priority: interact with the entity under the
/// crosshair, else use the item on the aimed block (place / activate),
/// else use the item in the air.  Sneaking bypasses the entity interact
/// so blocks can be used from behind a mob.  The off hand is used
/// when the main hand is empty.
function doRight() {
  const hit = targetBlock || raycast();
  const sneaking = keys.has('ShiftLeft') || keys.has('ShiftRight');
  const hand = mainHandEmpty() && offHandStack() && offHandStack().id ? 1 : 0;

  if (!sneaking) {
    const ent = pickEntityCrosshair(attackReach());
    if (ent && (!hit || ent.dist <= blockHitDistance(hit))) {
      handSwingAt = performance.now();
      net.send({ t: 'use_entity', id: ent.id, hand });
      return;
    }
  }

  if (hit) {
    const heldName = currentHeldRawName();
    const stateNm = stateName(hit.state);
    const useInAirInstead = hand === 0
      && heldName && AIR_USE_ITEM.test(heldName)
      && !isBlockName(heldName)
      && !INTERACTABLE_BLOCK.test(stateNm);
    if (!useInAirInstead) {
      handSwingAt = performance.now();
      net.send({
        t: 'place', x: hit.x, y: hit.y, z: hit.z, face: hit.face,
        cursor: cursorOnFace(hit), hand: hand === 1 ? 1 : 0,
      });
      return;
    }
  }

  // use in air
  handSwingAt = performance.now();
  net.send({ t: 'use', hand });
}

function doPlace() {
  doRight();
}

// ----------------------------------------------------------------------- chat
const chatLog = document.getElementById('chatlog');
const chatInput = document.getElementById('chatinput');
let chatLines = 0;

function addChat(message) {
  const line = document.createElement('div');
  line.className = 'line' + (message.overlay ? ' server' : '');
  const who = message.sender || message.name;
  if (who && !message.overlay) {
    const name = document.createElement('span');
    name.className = 'name';
    name.textContent = `<${who}> `;
    line.appendChild(name);
  }
  line.appendChild(document.createTextNode(message.text || ''));
  chatLog.appendChild(line);
  chatLines += 1;
  while (chatLines > 14) {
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

// ------------------------------------------------------------- item icons
// items.png holds one 16px icon per item texture (from the game's own
// textures, built by tools/build_assets.py).  Items without a texture of
// their own (most block items) fall back to the block atlas, so every stack
// has a picture.
let itemAtlas = null;   // { img, tiles } once loaded
const itemIds = [];     // numeric item id -> item name

function loadItemAtlas() {
  const image = new Promise((resolve, reject) => {
    const img = new Image();
    img.onload = () => resolve(img);
    img.onerror = reject;
    img.src = '/assets/items.png';
  });
  const index = fetch('/assets/items.json').then((r) => {
    if (!r.ok) throw new Error('items.json ' + r.status);
    return r.json();
  });
  Promise.all([image, index])
    .then(([img, json]) => {
      json.ids.forEach((name, id) => { itemIds[id] = name; });
      itemAtlas = { img, tiles: json.tiles };
      refreshIcons();
    })
    .catch(() => { /* no item icons: stacks show no picture */ });
}

function itemNameOf(id) {
  return id > 0 ? (itemIds[id] || '') : '';
}

/// "diamond_sword" -> "Diamond Sword" for HUD labels and tooltips.
function formatItemName(name) {
  if (!name) return '';
  return name
    .replace(/^minecraft:/, '')
    .split('_')
    .map((w) => (w ? w[0].toUpperCase() + w.slice(1) : w))
    .join(' ');
}

function currentHeldRawName() {
  const stack = player.hotbar[heldSlot];
  return slotNames[heldSlot] || itemNameOf(stack ? stack.id : 0);
}

/// Paint the icon for item `name` into a square canvas, pixel-crisp.
function drawItemIcon(canvas, name) {
  const ctx = canvas.getContext('2d');
  const size = canvas.width;
  ctx.clearRect(0, 0, size, size);
  if (!name) return;
  ctx.imageSmoothingEnabled = false;
  const tile = itemAtlas ? itemAtlas.tiles[name] : undefined;
  if (tile !== undefined) {
    const sx = (tile % SLOTS_PER_ROW) * TEX_SIZE;
    const sy = Math.floor(tile / SLOTS_PER_ROW) * TEX_SIZE;
    ctx.drawImage(itemAtlas.img, sx, sy, TEX_SIZE, TEX_SIZE, 0, 0, size, size);
    return;
  }
  if (officialAtlas && officialAtlas.blocks[name]) {
    const slot = textureSlotFor(name, 'top');
    const sx = (slot % SLOTS_PER_ROW) * TEX_SIZE;
    const sy = Math.floor(slot / SLOTS_PER_ROW) * TEX_SIZE;
    ctx.drawImage(atlasCanvas, sx, sy, TEX_SIZE, TEX_SIZE, 0, 0, size, size);
  }
}

/// Repaint everything that shows icons (called when an atlas finishes loading).
function refreshIcons() {
  updateHotbar();
  updateContainerPanel();
  for (const icon of paletteEl.querySelectorAll('canvas')) {
    drawItemIcon(icon, icon.dataset.name);
  }
}

// ----------------------------------------------------------------- hotbar
// Layout follows the game's own hotbar sprite (widgets.png, 182x22, drawn at
// 2x): slots sit 40px apart, the selection frame is the 24x22 sprite at (0,22).
const HOTBAR_STEP = 40;
const HOTBAR_INSET = 6;

function buildPalette() {
  paletteEl.innerHTML = '';
  for (const name of PALETTE) {
    const button = document.createElement('button');
    button.className = 'swatchbtn';
    button.title = name;
    button.dataset.name = name;
    const icon = document.createElement('canvas');
    icon.width = 32; icon.height = 32;
    icon.dataset.name = name;
    button.appendChild(icon);
    button.addEventListener('click', () => {
      slotNames[heldSlot] = name;
      net.send({ t: 'give', item: name, slot: heldSlot });
      net.send({ t: 'slot', slot: heldSlot });
      updateHotbar();
    });
    paletteEl.appendChild(button);
    drawItemIcon(icon, name);
  }
}

function buildHotbar() {
  hotbarEl.innerHTML = '<div class="selector"></div>';
  for (let i = 0; i < 9; i++) {
    const slot = document.createElement('div');
    slot.className = 'slot';
    slot.dataset.slot = i;
    slot.style.left = (HOTBAR_INSET + i * HOTBAR_STEP) + 'px';
    const icon = document.createElement('canvas');
    icon.width = 32; icon.height = 32;
    icon.className = 'icon';
    const count = document.createElement('span');
    count.className = 'count';
    slot.appendChild(icon);
    slot.appendChild(count);
    slot.addEventListener('click', () => selectSlot(i));
    hotbarEl.appendChild(slot);
  }
}

// Held-item name above the hotbar, vanilla-style: shown when the held
// slot or its item changes, then faded out after a couple of seconds.
const heldNameEl = document.getElementById('held-name');
let lastHeldLabelKey = null;
let heldNameTimer = 0;
function checkHeldName() {
  if (!heldNameEl) return;
  const raw = currentHeldRawName();
  const label = raw && raw !== 'air' ? formatItemName(raw) : '';
  const key = heldSlot + ':' + label;
  if (key === lastHeldLabelKey) return;
  lastHeldLabelKey = key;
  if (!label) {
    heldNameEl.textContent = '';
    heldNameEl.classList.remove('show');
    clearTimeout(heldNameTimer);
    return;
  }
  heldNameEl.textContent = label;
  heldNameEl.classList.add('show');
  clearTimeout(heldNameTimer);
  heldNameTimer = setTimeout(() => heldNameEl.classList.remove('show'), 2200);
}

function updateHotbar() {
  const selector = hotbarEl.querySelector('.selector');
  if (selector) selector.style.transform = `translateX(${heldSlot * HOTBAR_STEP - 4}px)`;
  for (let i = 0; i < 9; i++) {
    const el = hotbarEl.children[i + 1];
    if (!el) continue;
    const icon = el.querySelector('.icon');
    const count = el.querySelector('.count');
    const stack = player.hotbar[i];
    const name = slotNames[i] || itemNameOf(stack ? stack.id : 0);
    drawItemIcon(icon, name);
    count.textContent = name && stack && stack.count > 1 ? stack.count : '';
  }
  checkHeldName();
}

function selectSlot(slot) {
  heldSlot = slot;
  net.send({ t: 'slot', slot });
  updateHotbar();
}

// ----------------------------------------------------------------- stats UI
const heartsEl = document.getElementById('hearts');
const hungerEl = document.getElementById('hunger');
const xpLevelEl = document.getElementById('xp-level');

// ----------------------------------------------------------------- stats UI
// Hearts and hunger are cut from the game's icons.png: 9x9 sprites drawn at 2x.
// Column x=16 is the empty container, 52 full, 61 half; the hunger row is y=27.
const HEART_ROW_Y = 0;
const FOOD_ROW_Y = 27;
const SPRITE_X = { empty: 16, half: 61, full: 52 };

function statHtml(row, level) {
  const kind = level >= 2 ? 'full' : level === 1 ? 'half' : 'empty';
  const x = SPRITE_X[kind];
  return `<span class="stat ${kind}" style="background-position:${-x * 2}px ${-row * 2}px"></span>`;
}

function updateStats() {
  const health = clamp(player.health ?? 20, 0, 20);
  const food = clamp(player.food ?? 20, 0, 20);
  if (heartsEl) {
    const hearts = [];
    for (let i = 0; i < 10; i++) {
      const level = health >= 2 * (i + 1) ? 2 : health >= 2 * i + 1 ? 1 : 0;
      hearts.push(statHtml(HEART_ROW_Y, level));
    }
    heartsEl.innerHTML = hearts.join('');
  }
  if (hungerEl) {
    const foods = [];
    for (let i = 0; i < 10; i++) {
      const level = food >= 2 * (i + 1) ? 2 : food >= 2 * i + 1 ? 1 : 0;
      foods.push(statHtml(FOOD_ROW_Y, level));
    }
    hungerEl.innerHTML = foods.join('');
  }
  if (xpLevelEl) xpLevelEl.textContent = String(Math.floor(player.xpLevel ?? 0));
}

// ------------------------------------------------------------------ tab list
const tablistRowsEl = document.getElementById('tablist-rows');
const tablistHeadEl = document.getElementById('tablist-head');

function updateTablist() {
  if (!tablistRowsEl || !tablistHeadEl) return;
  const players = player.players || [];
  const online = players.length;
  tablistHeadEl.textContent = online ? `Online · ${online}` : '';
  const rows = players
    .slice(0, 12)
    .map((p) => {
      const name = p.display || p.name || '?';
      const pending = p.latency == null ? '' : `<span class="ping">${p.latency}ms</span>`;
      return `<li><span class="name">${escapeHtml(name)}</span>${pending}</li>`;
    })
    .join('');
  tablistRowsEl.innerHTML = rows;
}

function escapeHtml(s) {
  return String(s).replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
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
const hudEl = document.getElementById('hud');
let frames = 0, fps = 0, lastFpsAt = performance.now();

function toggleDebug() {
  if (!debugEl) return;
  debugEl.classList.toggle('hidden');
}

function toggleTablist() {
  const el = document.getElementById('tablist');
  if (!el) return;
  el.hidden = !el.hidden;
}

function togglePalette() {
  if (!paletteEl) return;
  paletteEl.hidden = !paletteEl.hidden;
}

function toggleHud() {
  if (!hudEl) return;
  hudEl.classList.toggle('hidden');
}

function updateDebug() {
  const state = net.lastState;
  if (!state) return;
  const p = player.pos;
  const gmNames = ['survival', 'creative', 'adventure', 'spectator'];
  const gmName = gmNames[player.gamemode] || 'unknown';
  const timeOfDay = state.time % 24000;
  const hours = Math.floor((timeOfDay / 1000 + 6) % 24);
  const minutes = Math.floor((timeOfDay % 1000) * 60 / 1000);
  debugEl.textContent =
    `${fps} fps\n` +
    `xyz ${p.x.toFixed(2)} ${p.y.toFixed(2)} ${p.z.toFixed(2)}\n` +
    `block ${Math.floor(p.x)} ${Math.floor(p.y)} ${Math.floor(p.z)}\n` +
    `chunk ${Math.floor(p.x / 16)} ${Math.floor(p.z / 16)}  ` +
    `loaded ${world.chunks.size}\n` +
    `ping ${state.ping}ms  tick ${state.tick}\n` +
    `hp ${player.health.toFixed(1)}  food ${player.food}  xp ${player.xpLevel}\n` +
    `mode ${gmName}${player.flying ? ' (flying)' : ''}  ` +
    `${player.onGround ? 'ground' : 'air'}\n` +
    `time day ${Math.floor(state.world_age / 24000)} ${hours.toString().padStart(2, '0')}:${minutes.toString().padStart(2, '0')}\n` +
    `${player.raining ? (player.thundering ? '⛈ Thunderstorm' : '🌧 Raining') : '☀ Clear'}\n` +
    `entities ${player.entities.length}  ` +
    `online ${player.players.length}` +
    (player.players.length
      ? `: ${player.players
          .slice(0, 6)
          .map((p) => p.display || p.name)
          .join(', ')}${player.players.length > 6 ? '…' : ''}`
      : '') +
    `\n${fps} fps  ${frameAvgMs.toFixed(1)} ms  mesh ${meshMsWindow.toFixed(1)} ms  ` +
    `queue ${world.meshQueue.length}  meshes ${meshes.size}  scale ${view.renderScale || 1}` +
    (targetBlock
      ? `\nlooking at ${stateName(targetBlock.state)}${targetBlock.state}` +
        ` @ ${targetBlock.x} ${targetBlock.y} ${targetBlock.z}`
      : '\nlooking at —');
}


// ------------------------------------------------------------------ main loop
let lastFrame = performance.now();
let walkPhase = 0;
let bobAmt = 0;
let lastBobPos = null;
// dynamic resolution state (see draw())
let frameAvgMs = 16;
let frameAvgPrev = 0;
// rolling mesh cost per frame, for the stats overlay
let meshMsWindow = 0;
let resAdjustAt = 0;
let renderScalePinned = false;

function frame(now) {
  // Schedule the next frame first: an exception anywhere below (bad chunk,
  // table not decoded yet, GL hiccup) must never kill the render loop —
  // that was the reload bug where the page froze on a blank sky while the
  // socket stayed usable for sending chat.
  requestAnimationFrame(frame);
  const dt = Math.min(0.05, (now - lastFrame) / 1000);
  lastFrame = now;
  frames += 1;
  if (now - lastFpsAt > 500) {
    fps = Math.round((frames * 1000) / (now - lastFpsAt));
    frames = 0;
    lastFpsAt = now;
  }

  // --- dynamic resolution: drop the backing-store scale while frame times
  // are long, recover carefully when there is headroom
  frameAvgMs += ((now - (frameAvgPrev || now)) - frameAvgMs) * 0.1;
  frameAvgPrev = now;
  if (!renderScalePinned && now - resAdjustAt > 750) {
    resAdjustAt = now;
    const scale = view.renderScale || 1;
    if (frameAvgMs > 24 && scale > 0.5) {
      view.renderScale = Math.max(0.5, scale - 0.1);
    } else if (frameAvgMs < 15 && scale < 1) {
      view.renderScale = Math.min(1, scale + 0.05);
    }
  }

  // --- keep the mesh window centred on the player, then drain the queue for a
  // few milliseconds per frame
  sortMeshQueue();
  // Mesh budget scales with the *actual* frame time: a fixed 8 ms slice
  // assumes 60 fps, so on a slow machine (or software GL) the queue drained
  // at one mesh per frame and the world took a minute to appear.  While a
  // large backlog exists use a bigger slice — it is loading, not playing.
  const meshBudget = world.meshQueue.length > 24
    ? Math.min(50, Math.max(8, frameAvgMs * 0.6))
    : Math.min(12, Math.max(3, frameAvgMs * 0.35));
  const budgetEnd = performance.now() + meshBudget;
  const meshT0 = performance.now();
  while (!window.__noMesh && blocks.ready && world.meshQueue.length && performance.now() < budgetEnd) {
    const k = world.meshQueue.shift();
    world.queued.delete(k);
    const cx = Math.round(k / 33554432);
    const cz = k - cx * 33554432;
    buildMesh(cx, cz);
  }
  meshMsWindow += (performance.now() - meshT0 - meshMsWindow) * 0.1;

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

  // --- vanilla-style view bobbing while walking
  {
    const bp = player.pos;
    if (lastBobPos) {
      const speed = Math.min(Math.hypot(bp.x - lastBobPos.x, bp.z - lastBobPos.z) / Math.max(dt, 0.001), 8);
      walkPhase += dt * (2.0 + speed * 1.7);
      const targetAmt = speed > 0.4 ? Math.min(1, speed / 4.3) : 0;
      bobAmt += (targetAmt - bobAmt) * Math.min(1, dt * 7);
    }
    lastBobPos = { x: bp.x, z: bp.z };
    if (!topDown.on && bobAmt > 0.01) {
      const sway = Math.sin(walkPhase) * 0.032 * bobAmt;
      const dip = -Math.abs(Math.cos(walkPhase)) * 0.045 * bobAmt;
      const right = [-Math.cos((view.yaw * Math.PI) / 180), 0, -Math.sin((view.yaw * Math.PI) / 180)];
      view.eye[0] += right[0] * sway;
      view.eye[2] += right[2] * sway;
      view.eye[1] += dip;
      bobX = sway * 0.6;
      bobY = dip * 0.5;
    } else {
      bobX = 0;
      bobY = 0;
    }
  }

  if (topDown.on) {
    const sp = view.smoothPlayer;
    const el = (topDown.elevation * Math.PI) / 180;
    view.target = [sp.x, sp.y + 1, sp.z];
    view.eye = [sp.x, sp.y + 1 + topDown.distance * Math.sin(el), sp.z + topDown.distance * Math.cos(el)];
  }

  // --- what is under the crosshair (dig, place and the outline all use this)
  targetBlock = topDown.on ? null : raycast(6);

  // --- continuous mining / attacking / using while a button is held
  // (vanilla repeats the use action every 4 ticks = 200 ms)
  if ((mining || placing) && now - placeTimer > 220) {
    placeTimer = now;
    if (mining) doLeft();
    else doRight();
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
}

let lastInputAt = 0;

// ------------------------------------------------------------- sky + world time
// The world clock arrives via the server's UpdateTime; it maps to a
// day/night factor and to the sun/moon directions used by the sky shader.
// Vanilla's clock: 0 = 06:00 sunrise, 6000 noon, 12000 sunset, 18000 midnight.
function computeDayNight() {
  const t = ((player.time || 0) % 24000 + 24000) % 24000;
  const ang = (t / 24000) * Math.PI * 2;
  const elevation = Math.sin(ang);
  // Terrain/world lighting keeps a floor (moonlight) so nights are dark
  // but readable...
  const day = clamp(0.5 + elevation * 1.2, 0.18, 1);
  // ...while the *sky* goes properly dark: `night` reaches 1.0 at
  // midnight and 0.0 in daytime.  (It used to be 1-day, capped at 0.82,
  // so the night sky stayed washed-out grey-blue and the stars never
  // fully came out.)
  const night = 1 - smoothstepJs(-0.12, 0.3, elevation);
  // the sun rises in the east (+x) and sets in the west (−x)
  const uSun = norm3([Math.cos(ang), elevation, 0.12]);
  const uMoon = norm3([-Math.cos(ang), -elevation, -0.12]);
  const fog = [
    0.05 + (0.62 - 0.05) * day,
    0.06 + (0.75 - 0.06) * day,
    0.12 + (0.92 - 0.12) * day,
  ];
  const light = [
    0.38 + 0.62 * day,
    0.39 + 0.59 * day,
    0.55 + 0.42 * day,
  ];
  return { day, night, ang, elevation, uSun, uMoon, fog, light };
}

function norm3(v) {
  const len = Math.hypot(v[0], v[1], v[2]) || 1;
  return [v[0] / len, v[1] / len, v[2] / len];
}

function cross3(a, b) {
  return [
    a[1] * b[2] - a[2] * b[1],
    a[2] * b[0] - a[0] * b[2],
    a[0] * b[1] - a[1] * b[0],
  ];
}

// ---------------------------------------------------------------- mob lighting
// Entities have no baked vertex light, so we probe: sky exposure is a column
// scan, block light is the brightest emitter within reach (distance-faded).
// Cached per entity for 300 ms — entities move slowly, and this runs per frame.
const entityLightCache = new Map();

function skyExposure(x, y, z) {
  const bx = Math.floor(x), bz = Math.floor(z);
  const top = Math.min(world.minY + world.height, Math.floor(y) + 40);
  for (let yy = Math.floor(y); yy < top; yy++) {
    const s = blockAt(bx, yy, bz);
    if (s < 0) return 15;
    if (isOpaqueCube(s)) return 0;
  }
  return 15;
}

function entityLightAt(x, y, z) {
  if (!STATE.glow) return [15, 0];
  const sky = skyExposure(x, y, z);
  let blk = 0;
  const bx = Math.floor(x), by = Math.floor(y), bz = Math.floor(z);
  for (let dy = -3; dy <= 3 && blk < 14; dy++) {
    for (let dz = -5; dz <= 5 && blk < 14; dz++) {
      for (let dx = -5; dx <= 5 && blk < 14; dx++) {
        const s = blockAt(bx + dx, by + dy, bz + dz);
        if (s < 0) continue;
        const g = STATE.glow[s];
        if (g) blk = Math.max(blk, g - (Math.abs(dx) + Math.abs(dy) + Math.abs(dz)));
      }
    }
  }
  return [sky, Math.max(0, blk)];
}

function entityLightCached(entity, day) {
  const now = performance.now();
  const hit = entityLightCache.get(entity.id);
  if (hit && now - hit.at < 300) return hit.color;
  const [ex, ey, ez] = entity.pos;
  const [sky, blk] = lightEnabled ? entityLightAt(ex, ey, ez) : [15, 0];
  const color = lightMix((sky / 15) * day, blk / 15);
  entityLightCache.set(entity.id, { at: now, color });
  return color;
}


function draw() {
  // Backing store follows view.renderScale (dynamic resolution): when the
  // GPU can't keep up, fewer pixels means the fragment cost scales down
  // while the CSS-sized canvas keeps filling the window.
  const scale = view.renderScale || 1;
  const width = Math.max(1, Math.round(canvas.clientWidth * scale));
  const height = Math.max(1, Math.round(canvas.clientHeight * scale));
  if (canvas.width !== width || canvas.height !== height) {
    canvas.width = width;
    canvas.height = height;
  }
  gl.viewport(0, 0, width, height);

  // --- environment: day/night, and what the camera is sitting in
  const dn = computeDayNight();
  const eyeCell = blockAt(Math.floor(view.eye[0]), Math.floor(view.eye[1]), Math.floor(view.eye[2]));
  const inWater = eyeCell >= 0 && (stateFlags(eyeCell) & FLAG_WATER) !== 0;
  const inLava = eyeCell >= 0 && stateName(eyeCell) === 'lava';
  if (inLava) {
    view.fog = [0.5, 0.14, 0.02];
  } else if (inWater) {
    view.fog = [0.03, 0.09, 0.22 * (0.4 + 0.6 * dn.day)];
  } else {
    view.fog = dn.fog;
  }
  gl.clearColor(view.fog[0], view.fog[1], view.fog[2], 1);
  gl.clear(gl.COLOR_BUFFER_BIT | gl.DEPTH_BUFFER_BIT);
  gl.enable(gl.DEPTH_TEST);
  gl.enable(gl.CULL_FACE);
  gl.cullFace(gl.BACK);
  gl.disable(gl.BLEND);

  if (!solidProgram) return;

  const eye = view.eye;
  // clamp away from exactly straight down/up: lookAt degenerates when the
  // forward vector is antiparallel to the up vector (pitch ±90)
  const clampedPitch = clamp(view.pitch, -89.9, 89.9);
  const forward = forwardVector(view.yaw, clampedPitch);
  const eyeArr = [eye[0], eye[1], eye[2]];
  const viewMatrix = topDown.on
    ? lookAt(eyeArr, view.target, [0, 1, 0])
    : lookAt(eyeArr, [
      eye[0] + forward[0], eye[1] + forward[1], eye[2] + forward[2],
    ], [0, 1, 0]);
  const projMatrix = perspective((view.fov * Math.PI) / 180, width / height, 0.2, 320);
  const viewProj = multiply(projMatrix, viewMatrix);

  // vanilla fog: kicks in around 70% of the render distance, dense when the
  // camera is inside a liquid
  const fogFar = inLava ? 3.2 : inWater ? 22 : view.renderDistance * 16 * 0.98;
  const fogNear = inLava || inWater ? 0 : fogFar * 0.72;
  const cullFar = view.renderDistance * 16 + 24;
  const planes = frustumPlanes(viewProj);

  if (skyProgram) {
    const f = forwardVector(view.yaw, view.pitch);
    // Screen-right for yaw: forward is (-sin yaw, cos yaw) in (x, z), so
    // right is (-cos yaw, -sin yaw) — facing south (yaw 0) right is west
    // (-X).  This used to be the *left* vector, which mirrored the whole
    // sky horizontally: the twilight glow sat opposite the sun sprite.
    const right = [-Math.cos((view.yaw * Math.PI) / 180), 0, -Math.sin((view.yaw * Math.PI) / 180)];
    let up = cross3(right, f);
    const upLen = Math.hypot(...up) || 1;
    up = up.map((v) => v / upLen);
    gl.useProgram(skyProgram.program);
    gl.uniform3f(skyProgram.uRight, right[0], right[1], right[2]);
    gl.uniform3f(skyProgram.uUp, up[0], up[1], up[2]);
    gl.uniform3f(skyProgram.uForward, f[0], f[1], f[2]);
    gl.uniform3f(skyProgram.uSun, dn.uSun[0], dn.uSun[1], dn.uSun[2]);
    gl.uniform3f(skyProgram.uMoon, dn.uMoon[0], dn.uMoon[1], dn.uMoon[2]);
    gl.uniform1f(skyProgram.uTanHalfFov, Math.tan((view.fov * Math.PI) / 360));
    gl.uniform1f(skyProgram.uAspect, width / height);
    gl.uniform1f(skyProgram.uNight, dn.night);
    gl.uniform1f(skyProgram.uTime, performance.now() / 1000);
    gl.depthMask(false);
    gl.disable(gl.DEPTH_TEST);
    gl.bindVertexArray(skyProgram.vao);
    gl.drawArrays(gl.TRIANGLES, 0, 3);
    gl.bindVertexArray(null);
    gl.enable(gl.DEPTH_TEST);
    gl.depthMask(true);
  }

  // --- the game's own sun and moon quads, up in the sky
  if (skySpriteProgram && !inLava) {
    gl.useProgram(skySpriteProgram.program);
    gl.uniformMatrix4fv(skySpriteProgram.uViewProj, false, viewProj);
    gl.uniform1i(skySpriteProgram.uTex, 0);
    gl.activeTexture(gl.TEXTURE0);
    gl.depthMask(false);
    gl.disable(gl.DEPTH_TEST);
    // additive blend so the sprites' transparent texels disappear into the
    // sky instead of rendering black, and the discs glow like vanilla
    gl.enable(gl.BLEND);
    gl.blendFunc(gl.SRC_ALPHA, gl.ONE);
    gl.bindVertexArray(skySpriteProgram.vao);
    const drawSprite = (dir, tex, tile, size) => {
      if (!tex) return;
      const center = [eye[0] + dir[0] * 100, eye[1] + dir[1] * 100, eye[2] + dir[2] * 100];
      const up = norm3([-dir[1], dir[0], 0]);
      const right = norm3(cross3(dir, up));
      gl.uniform3f(skySpriteProgram.uCenter, center[0], center[1], center[2]);
      gl.uniform3f(skySpriteProgram.uRight, right[0], right[1], right[2]);
      gl.uniform3f(skySpriteProgram.uUp, up[0], up[1], up[2]);
      gl.uniform1f(skySpriteProgram.uSize, size);
      gl.uniform4f(skySpriteProgram.uTile, tile[0], tile[1], tile[2], tile[3]);
      gl.bindTexture(gl.TEXTURE_2D, tex);
      gl.drawArrays(gl.TRIANGLES, 0, 6);
    };
    // uSize is the quad *half*-extent, so these are 30 / 20 units across
    // at 100 out (the comment always said that; the old sizes drew discs
    // twice as wide).  Each disc fades out as it crosses the horizon
    // instead of glowing through the terrain on the far side.
    const sunFade = smoothstepJs(-0.18, 0.03, dn.elevation);
    const moonFade = smoothstepJs(-0.18, 0.03, -dn.elevation);
    if (sunFade > 0.01) {
      gl.uniform1f(skySpriteProgram.uFade, sunFade);
      drawSprite(dn.uSun, skyTextures.sun, [0, 0, 1, 1], 15);
    }
    if (moonFade > 0.01) {
      const dayIndex = Math.floor((player.worldAge ?? 0) / 24000);
      const phase = ((dayIndex % 8) + 8) % 8;
      gl.uniform1f(skySpriteProgram.uFade, moonFade);
      drawSprite(dn.uMoon, skyTextures.moon, [(phase % 4) * 0.25, Math.floor(phase / 4) * 0.5, 0.25, 0.5], 10);
    }
    gl.bindVertexArray(null);
    gl.disable(gl.BLEND);
    gl.enable(gl.DEPTH_TEST);
    gl.depthMask(true);
  }

  // --- stars: quads on the celestial sphere, rotating with the sun angle
  if (starProgram && dn.night > 0.02 && !inLava && !topDown.on) {
    gl.useProgram(starProgram.program);
    gl.uniformMatrix4fv(starProgram.uViewProj, false, viewProj);
    gl.uniform3f(starProgram.uEye, eye[0], eye[1], eye[2]);
    gl.uniform1f(starProgram.uCos, Math.cos(dn.ang));
    gl.uniform1f(starProgram.uSin, Math.sin(dn.ang));
    gl.uniform1f(starProgram.uTime, performance.now() / 1000);
    gl.uniform1f(starProgram.uNight, dn.night);
    gl.disable(gl.CULL_FACE);
    gl.enable(gl.BLEND);
    gl.blendFunc(gl.ONE, gl.ONE);
    gl.depthMask(false);
    gl.disable(gl.DEPTH_TEST);
    gl.bindVertexArray(starProgram.vao);
    gl.drawArrays(gl.TRIANGLES, 0, starVertexCount);
    gl.bindVertexArray(null);
    gl.disable(gl.BLEND);
    gl.enable(gl.CULL_FACE);
    gl.enable(gl.DEPTH_TEST);
    gl.depthMask(true);
  }

  if (atlasDirty) { buildAtlasGL(); atlasDirty = false; }

  const drawChunks = (program, part) => {
    gl.useProgram(program.program);
    gl.uniformMatrix4fv(program.uViewProj, false, viewProj);
    gl.uniform3f(program.uEye, eye[0], eye[1], eye[2]);
    gl.uniform3f(program.uFog, view.fog[0], view.fog[1], view.fog[2]);
    gl.uniform1f(program.uFogNear, fogNear);
    gl.uniform1f(program.uFogFar, fogFar);
    gl.uniform1f(program.uDay, dn.day);
    gl.activeTexture(gl.TEXTURE0);
    gl.bindTexture(gl.TEXTURE_2D, atlasTexture);
    gl.uniform1i(program.uAtlas, 0);
    if (program.uTime) gl.uniform1f(program.uTime, performance.now() / 1000);
    for (const mesh of meshes.values()) {
      const p = mesh[part];
      if (!p) continue;
      const minX = mesh.cx * 16, minZ = mesh.cz * 16;
      const dx = minX + 8 - eye[0], dz = minZ + 8 - eye[2];
      if (dx * dx + dz * dz > cullFar * cullFar) continue;
      if (!boxVisible(planes, minX, world.minY, minZ, minX + 16, world.minY + world.height, minZ + 16)) continue;
      gl.bindVertexArray(p.vao);
      gl.drawArrays(gl.TRIANGLES, 0, p.count);
    }
    gl.bindVertexArray(null);
  };

  drawChunks(solidProgram, 'solid');
  if (cutoutProgram) drawChunks(cutoutProgram, 'cutout');

  if (alphaProgram) {
    gl.enable(gl.BLEND);
    gl.blendFunc(gl.SRC_ALPHA, gl.ONE_MINUS_SRC_ALPHA);
    gl.depthMask(false);
    drawChunks(alphaProgram, 'trans');
    gl.depthMask(true);
    gl.disable(gl.BLEND);
  }

  // --- the vanilla cloud layer: the game's clouds.png drifting west
  if (cloudProgram && skyTextures.clouds && !inLava) {
    gl.useProgram(cloudProgram.program);
    gl.enable(gl.BLEND);
    gl.blendFunc(gl.SRC_ALPHA, gl.ONE_MINUS_SRC_ALPHA);
    gl.depthMask(false);
    gl.uniformMatrix4fv(cloudProgram.uViewProj, false, viewProj);
    gl.uniform3f(cloudProgram.uEye, eye[0], eye[1], eye[2]);
    gl.uniform1f(cloudProgram.uY, 192);
    gl.uniform1f(cloudProgram.uDay, dn.day);
    gl.uniform1f(cloudProgram.uScroll, (performance.now() / 1000) * 0.6 / 3072);
    gl.uniform3f(cloudProgram.uFog, view.fog[0], view.fog[1], view.fog[2]);
    gl.uniform1f(cloudProgram.uFogNear, fogNear);
    gl.uniform1f(cloudProgram.uFogFar, fogFar);
    gl.activeTexture(gl.TEXTURE0);
    gl.bindTexture(gl.TEXTURE_2D, skyTextures.clouds);
    gl.uniform1i(cloudProgram.uTex, 0);
    const half = fogFar + 512;
    const px = eye[0], pz = eye[2];
    gl.bindVertexArray(cloudProgram.vao);
    gl.bindBuffer(gl.ARRAY_BUFFER, cloudProgram.vbo);
    gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([
      px - half, pz - half, px + half, pz - half, px + half, pz + half,
      px - half, pz - half, px + half, pz + half, px - half, pz + half,
    ]), gl.DYNAMIC_DRAW);
    gl.drawArrays(gl.TRIANGLES, 0, 6);
    gl.bindVertexArray(null);
    gl.depthMask(true);
    gl.disable(gl.BLEND);
  }

    // --- block-break cracks on whatever the bot is digging
  if (alphaProgram && player.digging && !topDown.on) {
    drawCracks(viewProj, dn, eye, player.digging);
  }
  // --- block-break cracks from other entities
  if (alphaProgram && player.breaking_block && !topDown.on) {
    const [bx, by, bz, bstage] = player.breaking_block;
    // Convert stage (0-9) to progress (0.0-1.0)
    const bprogress = bstage / 10.0;
    drawCracks(viewProj, dn, eye, [bx, by, bz, bprogress]);
  }

  // --- entities: textured mobs and players, lit by their local light
  drawEntities(solidProgram, viewProj, eye, dn);

  drawBlockOutline(viewProj);

  // --- first-person held block (clears depth, so it must come last)
  if (!topDown.on) drawHand(dn);
}

/// The destroy-stage overlay on the block being dug.  The official atlas has
/// no destroy_stage tiles, so we generate a faithful 10-stage crack strip on
/// a canvas once (deterministic, progressive like the game's) and draw it
/// slightly inflated over the block with a tiny dedicated shader.
let crackTex = null;
let crackProgram = null;
let crackVao = null;
let crackVbo = null;

function makeCrackTexture() {
  const canvas = document.createElement('canvas');
  canvas.width = 160;
  canvas.height = 16;
  const ctx = canvas.getContext('2d');
  const img = ctx.createImageData(160, 16);
  // deterministic RNG so every run builds the same progressive cracks
  let seed = 987654321;
  const rand = () => {
    seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
    return seed / 4294967296;
  };
  const put = (px, py) => {
    const xi = Math.floor(px), yi = Math.floor(py);
    if (xi < 0 || xi > 15 || yi < 0 || yi > 15) return;
    const o = (yi * 160 + xi) * 4;
    img.data[o] = 12;
    img.data[o + 1] = 12;
    img.data[o + 2] = 12;
    img.data[o + 3] = 215;
  };
  const segments = [];
  for (let s = 0; s < 10; s++) {
    // three more crack arms per stage, accumulating like the game's overlay
    for (let c = 0; c < 3; c++) {
      let x = 3 + rand() * 10, y = 3 + rand() * 10;
      let angle = rand() * Math.PI * 2;
      const pts = [[x, y]];
      const len = 3 + rand() * 7;
      for (let i = 0; i < len; i++) {
        angle += (rand() - 0.5) * 1.5;
        x += Math.cos(angle);
        y += Math.sin(angle);
        if (x < 0 || x > 15 || y < 0 || y > 15) break;
        pts.push([x, y]);
      }
      segments.push(pts);
    }
    for (const pts of segments) {
      for (let i = 1; i < pts.length; i++) {
        const [x0, y0] = pts[i - 1], [x1, y1] = pts[i];
        const steps = Math.ceil(Math.max(Math.abs(x1 - x0), Math.abs(y1 - y0)) * 2);
        for (let t = 0; t <= steps; t++) {
          put(x0 + ((x1 - x0) * t) / steps, y0 + ((y1 - y0) * t) / steps);
        }
      }
    }
    ctx.putImageData(img, s * 16, 0, 0, 0, 16, 16);
  }
  crackTex = gl.createTexture();
  gl.bindTexture(gl.TEXTURE_2D, crackTex);
  gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA, gl.UNSIGNED_BYTE, canvas);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.NEAREST);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.NEAREST);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
}

function ensureCrackProgram() {
  const program = gl.createProgram();
  gl.attachShader(program, compile(gl.VERTEX_SHADER, `#version 300 es
in vec3 aPos;
in vec2 aUv;
in float aBright;
uniform mat4 uViewProj;
out vec2 vUv;
out float vBright;
void main() {
  vUv = aUv;
  vBright = aBright;
  gl_Position = uViewProj * vec4(aPos, 1.0);
}`));
  gl.attachShader(program, compile(gl.FRAGMENT_SHADER, `#version 300 es
precision highp float;
uniform sampler2D uTex;
in vec2 vUv;
in float vBright;
out vec4 outColor;
void main() {
  vec4 tex = texture(uTex, vUv);
  if (tex.a < 0.05) discard;
  outColor = vec4(vec3(vBright), tex.a);
}`));
  gl.bindAttribLocation(program, 0, 'aPos');
  gl.bindAttribLocation(program, 1, 'aUv');
  gl.bindAttribLocation(program, 2, 'aBright');
  gl.linkProgram(program);
  if (!gl.getProgramParameter(program, gl.LINK_STATUS)) {
    throw new Error(gl.getProgramInfoLog(program) || 'crack link failed');
  }
  crackVao = gl.createVertexArray();
  gl.bindVertexArray(crackVao);
  crackVbo = gl.createBuffer();
  gl.bindBuffer(gl.ARRAY_BUFFER, crackVbo);
  const stride = 6 * 4;
  gl.enableVertexAttribArray(0);
  gl.vertexAttribPointer(0, 3, gl.FLOAT, false, stride, 0);
  gl.enableVertexAttribArray(1);
  gl.vertexAttribPointer(1, 2, gl.FLOAT, false, stride, 12);
  gl.enableVertexAttribArray(2);
  gl.vertexAttribPointer(2, 1, gl.FLOAT, false, stride, 20);
  gl.bindVertexArray(null);
  crackProgram = {
    program, vao: crackVao,
    uViewProj: gl.getUniformLocation(program, 'uViewProj'),
    uTex: gl.getUniformLocation(program, 'uTex'),
  };
}

function drawCracks(viewProj, dn, eye, diggingData) {
  const [dx, dy, dz, progress] = diggingData;
  if (!(progress >= 0) || progress >= 1) return;
  const stage = Math.max(0, Math.min(9, Math.floor(progress * 10)));
  if (!crackTex) makeCrackTexture();
  if (!crackProgram) ensureCrackProgram();

  const [sky, blk] = lightEnabled
    ? entityLightAt(dx + 0.5, dy + 0.5, dz + 0.5)
    : [15, 0];
  const lc = lightMix((sky / 15) * dn.day, blk / 15);
  const bright = (lc[0] + lc[1] + lc[2]) / 3;

  const grow = 0.0016;
  const verts = [];
  for (let fi = 0; fi < 6; fi++) {
    const f = FACES[fi];
    for (let k = 0; k < 6; k++) {
      const c = f.v[QUAD_ORDER[k]];
      const u = faceUv(f.axis, c);
      verts.push(
        dx + (c[0] ? 1 + grow : -grow),
        dy + (c[1] ? 1 + grow : -grow),
        dz + (c[2] ? 1 + grow : -grow),
        (stage * 16 + 0.5 + u[0] * 15) / 160, (0.5 + u[1] * 15) / 16,
        bright,
      );
    }
  }

  gl.useProgram(crackProgram.program);
  gl.uniformMatrix4fv(crackProgram.uViewProj, false, viewProj);
  gl.activeTexture(gl.TEXTURE0);
  gl.bindTexture(gl.TEXTURE_2D, crackTex);
  gl.uniform1i(crackProgram.uTex, 0);
  gl.enable(gl.BLEND);
  gl.blendFunc(gl.SRC_ALPHA, gl.ONE_MINUS_SRC_ALPHA);
  gl.enable(gl.POLYGON_OFFSET_FILL);
  gl.polygonOffset(-2, -2);
  gl.bindVertexArray(crackProgram.vao);
  gl.bindBuffer(gl.ARRAY_BUFFER, crackProgram.vbo);
  gl.bufferData(gl.ARRAY_BUFFER, new Float32Array(verts), gl.DYNAMIC_DRAW);
  gl.drawArrays(gl.TRIANGLES, 0, verts.length / 6);
  gl.bindVertexArray(null);
  gl.disable(gl.POLYGON_OFFSET_FILL);
  gl.disable(gl.BLEND);
}

/// The first-person held block: a small rotated cube bottom-right of the
/// screen, drawn in NDC after a depth clear so it always sits over the world,
/// with the vanilla dig swing and the same walk bob as the camera.
const HAND_VERTEX = `#version 300 es
in vec3 aPos;
in vec2 aUv;
in float aTex;
in float aShade;
out vec2 vUv;
flat out float vTex;
out float vShade;
void main() {
  vUv = aUv;
  vTex = aTex;
  vShade = aShade;
  gl_Position = vec4(aPos, 1.0);
}`;

const HAND_FRAGMENT = `#version 300 es
precision highp float;
uniform sampler2D uAtlas;
uniform float uBright;
in vec2 vUv;
flat in float vTex;
in float vShade;
out vec4 outColor;
void main() {
  float slot = floor(vTex + 0.5);
  vec2 tile = vec2(slot - floor(slot / 32.0) * 32.0, floor(slot / 32.0)) * 16.0;
  vec2 uv = (tile + vec2(vUv.x * 15.0 + 0.5, (1.0 - vUv.y) * 15.0 + 0.5)) / 512.0;
  vec4 tex = texture(uAtlas, uv);
  // Item sprites are mostly transparent: discard instead of painting the
  // transparent texels black (the old shader always wrote alpha 1).
  if (tex.a < 0.08) discard;
  outColor = vec4(tex.rgb * vShade * uBright, tex.a);
}`;

let handProgram = null;
let handVao = null;
let handVbo = null;
let handSwingAt = -1e9;
let bobX = 0, bobY = 0;

/// Pseudo-entity for the camera's own light sample — goes through the same
/// 300 ms cache as mobs so the hand never runs the glow scan per frame.
const EYE_LIGHT = { id: '__eye__', pos: [0, 0, 0] };

function ensureHandProgram() {
  const program = gl.createProgram();
  gl.attachShader(program, compile(gl.VERTEX_SHADER, HAND_VERTEX));
  gl.attachShader(program, compile(gl.FRAGMENT_SHADER, HAND_FRAGMENT));
  gl.bindAttribLocation(program, 0, 'aPos');
  gl.bindAttribLocation(program, 1, 'aUv');
  gl.bindAttribLocation(program, 2, 'aTex');
  gl.bindAttribLocation(program, 3, 'aShade');
  gl.linkProgram(program);
  if (!gl.getProgramParameter(program, gl.LINK_STATUS)) {
    throw new Error(gl.getProgramInfoLog(program) || 'hand link failed');
  }
  handVao = gl.createVertexArray();
  gl.bindVertexArray(handVao);
  handVbo = gl.createBuffer();
  gl.bindBuffer(gl.ARRAY_BUFFER, handVbo);
  const stride = 7 * 4;
  gl.enableVertexAttribArray(0);
  gl.vertexAttribPointer(0, 3, gl.FLOAT, false, stride, 0);
  gl.enableVertexAttribArray(1);
  gl.vertexAttribPointer(1, 2, gl.FLOAT, false, stride, 12);
  gl.enableVertexAttribArray(2);
  gl.vertexAttribPointer(2, 1, gl.FLOAT, false, stride, 20);
  gl.enableVertexAttribArray(3);
  gl.vertexAttribPointer(3, 1, gl.FLOAT, false, stride, 24);
  gl.bindVertexArray(null);
  handProgram = {
    program, vao: handVao, vbo: handVbo,
    uAtlas: gl.getUniformLocation(program, 'uAtlas'),
    uBright: gl.getUniformLocation(program, 'uBright'),
  };
}

/// Check whether a name corresponds to an actual block in the world's block
/// table (i.e. has real block textures). Items like swords, food, etc. are
/// NOT blocks and should be drawn as 2D icons, not textured cubes.
/// Block items vanilla holds as flat generated sprites (cross plants,
/// torches, rails, vines...) rather than cubes.
const SPRITE_BLOCK_ITEM = /(sapling|torch|poppy|dandelion|orchid|allium|bluet|tulip|daisy|cornflower|lily_of_the_valley|sunflower|lilac|rose_bush|peony|tall_grass|large_fern|fern|mushroom|sugar_cane|vine|kelp|seagrass|lily_pad|dead_bush|ladder|rail|wheat|cocoa|bamboo|nether_wart|chorus_flower|spore_blossom|glow_lichen|hanging_roots|sculk_vein|dripleaf|azalea|coral_fan|sea_pickle|tripwire_hook|lightning_rod|end_rod|pitcher_plant|torchflower)/;

function isBlockName(name) {
  if (!name) return false;
  if (officialAtlas && officialAtlas.blocks[name]) return true;
  // Also check the procedural texture path — blocks.names is filled from the
  // server's block table message.
  try {
    if (blocks.names && blocks.names.indexOf(name) >= 0) return true;
  } catch (e) { /* not ready yet */ }
  return false;
}

/// Get the atlas slot for a 2D item icon, copying from items.png into the
/// block atlas so the hand shader can sample it. Returns 0 if no icon exists.
function itemIconSlot(name) {
  if (!name || !itemAtlas) return 0;
  const cacheKey = '__item_icon__:' + name;
  const cached = textureSlotCache.get(cacheKey);
  if (cached !== undefined) return cached;
  const tile = itemAtlas.tiles[name];
  if (tile === undefined) return 0;
  // Copy the 16x16 tile from items.png into a new atlas slot
  const slot = atlasSlots++;
  if (slot >= SLOTS_PER_ATLAS) return 0;
  textureSlotCache.set(cacheKey, slot);
  const dx = (slot % SLOTS_PER_ROW) * TEX_SIZE;
  const dy = Math.floor(slot / SLOTS_PER_ROW) * TEX_SIZE;
  const sx = (tile % SLOTS_PER_ROW) * TEX_SIZE;
  const sy = Math.floor(tile / SLOTS_PER_ROW) * TEX_SIZE;
  atlasCtx.drawImage(itemAtlas.img, sx, sy, TEX_SIZE, TEX_SIZE, dx, dy, TEX_SIZE, TEX_SIZE);
  atlasDirty = true;
  return slot;
}

/// Procedural arm texture: skin with a shirt-sleeve band at the far end
/// (low v = the end that runs off the bottom-right corner of the screen).
let armSlot = null;
function getArmSlot() {
  if (armSlot !== null) return armSlot;
  const data = new Uint8ClampedArray(TEX_SIZE * TEX_SIZE * 4);
  const skin = [198, 154, 102];
  const sleeve = [52, 95, 205];
  for (let y = 0; y < TEX_SIZE; y++) {
    for (let x = 0; x < TEX_SIZE; x++) {
      const o = (y * TEX_SIZE + x) * 4;
      // canvas top rows are sampled at v=1 (the wrist/hand end): skin
      // there, sleeve at the bottom rows (the shoulder end).
      let c = y < 11 ? skin : sleeve;
      const edge = (x < 1 || x > 14 || y < 1 || y > 14) ? 0.82 : 1.0;
      data[o] = c[0] * edge; data[o + 1] = c[1] * edge; data[o + 2] = c[2] * edge; data[o + 3] = 255;
    }
  }
  armSlot = textureSlotFromImage('__arm__', data);
  return armSlot;
}

// --- small 3x3 helpers for the hand pass (row-major matrices) -------------
function mat3Mul(a, b) {
  const o = new Array(9);
  for (let r = 0; r < 3; r++) {
    for (let c = 0; c < 3; c++) {
      o[r * 3 + c] = a[r * 3] * b[c] + a[r * 3 + 1] * b[3 + c] + a[r * 3 + 2] * b[6 + c];
    }
  }
  return o;
}
function matRotY(a) { const c = Math.cos(a), s = Math.sin(a); return [c, 0, s, 0, 1, 0, -s, 0, c]; }
function matRotX(a) { const c = Math.cos(a), s = Math.sin(a); return [1, 0, 0, 0, c, -s, 0, s, c]; }
function matRotZ(a) { const c = Math.cos(a), s = Math.sin(a); return [c, -s, 0, s, c, 0, 0, 0, 1]; }
/// Rotation used for held things: R = Ry(yaw) * Rx(pitch) * Rz(roll).  The
/// old hand transform dropped a component (x ignored pitch), shearing
/// every face — one reason the hand/item looked distorted.
function handRotation(yaw, pitch, roll) {
  return mat3Mul(matRotY(yaw), mat3Mul(matRotX(pitch), matRotZ(roll)));
}
function applyMat3(m, x, y, z) {
  return [
    m[0] * x + m[1] * y + m[2] * z,
    m[3] * x + m[4] * y + m[5] * z,
    m[6] * x + m[7] * y + m[8] * z,
  ];
}

/// Push one quad (4 local corners in ring order, matching uvs) through the
/// hand transform: rotate, scale, and place at (cx, cy) in NDC, x scaled
/// by `aspect` (h/w) so shapes stay square in pixels.  Local +z maps to
/// nearer NDC z so the depth test sorts the faces of a box.
function pushHandQuad(verts, pts, uvs, slot, shade, rot, cx, cy, unit, aspect) {
  const order = [0, 1, 2, 0, 2, 3];
  for (const i of order) {
    const r = applyMat3(rot, pts[i][0], pts[i][1], pts[i][2]);
    verts.push(
      cx + r[0] * unit * aspect,
      cy + r[1] * unit,
      clamp(0.5 - r[2] * unit * 0.6, -0.9, 0.9),
      uvs[i][0], uvs[i][1], slot, shade,
    );
  }
}

/// All six faces of a box centred on the origin (half-extents hx, hy, hz),
/// each face sampling the full `slotForFace(faceIndex)` texture.
function pushHandBox(verts, hx, hy, hz, slotForFace, rot, cx, cy, unit, aspect) {
  for (let fi = 0; fi < 6; fi++) {
    const f = FACES[fi];
    const pts = f.v.map((c) => [
      (c[0] * 2 - 1) * hx, (c[1] * 2 - 1) * hy, (c[2] * 2 - 1) * hz,
    ]);
    const uvs = f.v.map((c) => faceUv(f.axis, c));
    pushHandQuad(verts, pts, uvs, slotForFace(fi), f.shade, rot, cx, cy, unit, aspect);
  }
}

/// A generated item (sword, stick, food, ...) the way vanilla builds it:
/// the 2D sprite extruded into a thin slab — front face with the sprite,
/// back face mirrored, and four edge strips sampling the sprite's border
/// texels.  Thickness ~1px of 16, like the real generated models.
function pushHandSprite(verts, slot, rot, cx, cy, unit, aspect) {
  const h = 1, t = 0.0625; // half-width, half-thickness (1px across 16)
  // Only draw the face turned towards the viewer: the other one would
  // ghost through this face's transparent texels (mirrored).
  const facing = applyMat3(rot, 0, 0, 1)[2];
  if (facing >= 0) {
    // front (+z): ring CCW on screen, sprite upright
    pushHandQuad(verts,
      [[-h, -h, t], [h, -h, t], [h, h, t], [-h, h, t]],
      [[0, 0], [1, 0], [1, 1], [0, 1]],
      slot, 1.0, rot, cx, cy, unit, aspect);
  } else {
    // back (-z): reversed ring, u mirrored so it reads correctly from behind
    pushHandQuad(verts,
      [[h, -h, -t], [-h, -h, -t], [-h, h, -t], [h, h, -t]],
      [[0, 0], [1, 0], [1, 1], [0, 1]],
      slot, 0.75, rot, cx, cy, unit, aspect);
  }
  // edges: quads between front and back along each sprite border, sampling
  // the border texels (u or v pinned to the edge)
  const edges = [
    // top (v=1)
    [[[-h, h, t], [h, h, t], [h, h, -t], [-h, h, -t]], [[0, 1], [1, 1], [1, 1], [0, 1]]],
    // bottom (v=0)
    [[[h, -h, t], [-h, -h, t], [-h, -h, -t], [h, -h, -t]], [[1, 0], [0, 0], [0, 0], [1, 0]]],
    // left (u=0)
    [[[-h, -h, t], [-h, h, t], [-h, h, -t], [-h, -h, -t]], [[0, 0], [0, 1], [0, 1], [0, 0]]],
    // right (u=1)
    [[[h, h, t], [h, -h, t], [h, -h, -t], [h, h, -t]], [[1, 1], [1, 0], [1, 0], [1, 1]]],
  ];
  for (const [pts, uvs] of edges) {
    pushHandQuad(verts, pts, uvs, slot, 0.55, rot, cx, cy, unit, aspect);
  }
}

function drawHand(dn) {
  if (!handProgram) ensureHandProgram();

  const stack = player.hotbar[heldSlot];
  const name = slotNames[heldSlot] || itemNameOf(stack ? stack.id : 0);
  const hasItem = !!(name && name !== 'air' && stack && stack.count > 0);
  const isBlock = hasItem && isBlockName(name);
  const hasIcon = hasItem && !!itemAtlas && itemAtlas.tiles[name] !== undefined;
  // Cross/plant/torch blocks are held as generated sprites in vanilla
  // (their item model is just their block texture), not cubes.
  const spriteBlock = isBlock && SPRITE_BLOCK_ITEM.test(name);
  // Only an item we can actually draw replaces the hand (vanilla still
  // shows the arm behind a held item, but an empty-handed arm floating
  // *above* a held item is what looked broken).
  const showItem = (isBlock && !spriteBlock) || hasIcon || spriteBlock;

  const now = performance.now();
  const swing01 = clamp((now - handSwingAt) / 300, 0, 1);
  const swing = Math.sin(swing01 * Math.PI); // 0 when idle (swing01 clamps to 1 -> sin(pi)=0... idle handSwingAt=-1e9 also clamps to 1)
  const aspect = canvas.height / canvas.width;

  EYE_LIGHT.pos = [view.eye[0], view.eye[1], view.eye[2]];
  const lc = lightEnabled
    ? entityLightCached(EYE_LIGHT, dn.day)
    : lightMix(1, 0);
  const bright = (lc[0] + lc[1] + lc[2]) / 3;

  const verts = [];

  if (showItem) {
    // Held item, bottom-right, sized like vanilla's first-person item
    // (~1/6 of screen height, not half of it).
    const rot = handRotation(-0.55 - swing * 0.85, 0.45 - swing * 0.6, 0.1);
    const cx = 0.62 * aspect - swing * 0.1 * aspect + bobX;
    const cy = -0.64 - swing * 0.16 + bobY;
    if (isBlock && !spriteBlock) {
      pushHandBox(verts, 1, 1, 1,
        (fi) => fi === 0 ? textureSlotFor(name, 'top') : fi === 1 ? textureSlotFor(name, 'bottom') : textureSlotFor(name, 'side'),
        rot, cx, cy, 0.175, aspect);
    } else {
      const slot = hasIcon ? itemIconSlot(name) : textureSlotFor(name, 'side');
      pushHandSprite(verts, slot, rot, cx, cy, 0.19, aspect);
    }
  } else {
    // Empty hand: the forearm entering from the bottom-right corner,
    // wrist ending where a held item would sit.  Long axis is local Y,
    // rolled so it runs diagonally off-screen.
    const rot = handRotation(-0.5 - swing * 0.7, 0.35 - swing * 0.5, 0.6);
    const cx = 0.82 * aspect - swing * 0.12 * aspect + bobX;
    const cy = -0.82 - swing * 0.18 + bobY;
    const slot = getArmSlot();
    pushHandBox(verts, 0.3, 1, 0.3, () => slot, rot, cx, cy, 0.36, aspect);
    // scale the shades a touch down for the arm box faces
    for (let i = 6; i < verts.length; i += 7) verts[i] *= 0.95;
  }

  gl.clear(gl.DEPTH_BUFFER_BIT);
  gl.useProgram(handProgram.program);
  gl.activeTexture(gl.TEXTURE0);
  gl.bindTexture(gl.TEXTURE_2D, atlasTexture);
  gl.uniform1i(handProgram.uAtlas, 0);
  gl.uniform1f(handProgram.uBright, bright);
  gl.enable(gl.BLEND);
  gl.blendFunc(gl.SRC_ALPHA, gl.ONE_MINUS_SRC_ALPHA);
  gl.disable(gl.CULL_FACE);
  gl.bindVertexArray(handProgram.vao);
  gl.bindBuffer(gl.ARRAY_BUFFER, handProgram.vbo);
  gl.bufferData(gl.ARRAY_BUFFER, new Float32Array(verts), gl.DYNAMIC_DRAW);
  gl.drawArrays(gl.TRIANGLES, 0, verts.length / 7);
  gl.bindVertexArray(null);
  gl.enable(gl.CULL_FACE);
  gl.disable(gl.BLEND);
}

/// The block the crosshair is on, cached once per frame (dig/place reuse it).
let targetBlock = null;

function drawBlockOutline(viewProj) {
  if (!lineProgram || !targetBlock) return;
  const grow = 0.012;
  gl.useProgram(lineProgram.program);
  gl.uniformMatrix4fv(lineProgram.uViewProj, false, viewProj);
  gl.uniform3f(
    lineProgram.uOffset,
    targetBlock.x - grow,
    targetBlock.y - grow,
    targetBlock.z - grow,
  );
  gl.uniform3f(lineProgram.uScale, 1 + grow * 2, 1 + grow * 2, 1 + grow * 2);
  gl.uniform4f(lineProgram.uColor, 0.08, 0.08, 0.09, 0.95);
  gl.bindVertexArray(lineProgram.vao);
  gl.drawArrays(gl.LINES, 0, 24);
  gl.bindVertexArray(null);
}

// ----------------------------------------------------------------- entities
// Entities arrive as (id, kind, pos, yaw, player).  We draw them as small
// boxes with skin textures — players get a head + torso + two legs, mobs get
// a slightly tapered body + head + legs.  Textured and shaded exactly like
// blocks so they sit in the world.

const entitySkinCache = new Map(); // "player:<id>" / "mob:<id>:<kind>" -> slots
const entityPaletteCache = new Map();

const PLAYER_TONES = [[240,192,160],[224,172,105],[198,134,66],[141,85,36],[92,58,30],[234,195,160]];
const SHIRT_COLORS = [[217,62,62],[62,107,217],[62,177,79],[143,79,217],[224,139,62],[62,201,177],[217,201,62],[212,90,160]];
const PANTS_COLORS = [[58,63,110],[81,68,46],[46,81,58],[58,58,66]];
const MOB_SKINS = {
  creeper: { body: [76,158,58], head: [60,130,48], legs: [60,124,48] },
  pig: { body: [228,152,136], head: [222,138,124], legs: [210,126,114] },
  cow: { body: [138,90,60], head: [126,76,52], legs: [88,54,36] },
  sheep: { body: [232,232,230], head: [58,56,52], legs: [60,58,54] },
  chicken: { body: [230,226,216], head: [240,216,96], legs: [232,190,52] },
  zombie: { body: [92,140,58], head: [78,122,50], legs: [56,92,38] },
  skeleton: { body: [222,212,196], head: [228,222,206], legs: [200,192,172] },
  spider: { body: [52,48,44], head: [44,40,37], legs: [40,37,34] },
  wolf: { body: [110,96,84], head: [96,84,72], legs: [76,66,56] },
  turtle: { body: [104,138,64], head: [118,150,70], legs: [96,128,58] },
  bee: { body: [228,208,54], head: [70,58,42], legs: [60,50,36] },
  blaze: { body: [226,104,44], head: [190,72,32], legs: [120,52,26] },
  default: { body: [150,152,158], head: [138,140,148], legs: [110,112,120] },
};

function mobSkinFor(kindName) {
  const key = String(kindName || 'default').toLowerCase().replace(/[^a-z_]/g, '');
  return MOB_SKINS[key] || MOB_SKINS['default'];
}

function entitySkinFor(entity) {
  const key = (entity.player ? 'p' : 'm') + ':' + entity.id;
  if (entitySkinCache.has(key)) return entitySkinCache.get(key);

  const rng = mulberry32(hashString('entity' + entity.id + (entity.player ? ':p' : ':')));
  let head, torso, legs, body;
  if (entity.player) {
    const skin = PLAYER_TONES[Math.floor(rng() * PLAYER_TONES.length)];
    const shirt = SHIRT_COLORS[Math.floor(rng() * SHIRT_COLORS.length)];
    const pants = PANTS_COLORS[Math.floor(rng() * PANTS_COLORS.length)];
    head = skin; torso = shirt; legs = pants; body = skin;
  } else {
    const skin = mobSkinFor(entity.kind_name || entity.kind);
    head = skin.head; torso = skin.body; legs = skin.legs; body = skin.body;
  }

  // head texture: base + two dark eyes
  const headData = new Uint8ClampedArray(TEX_SIZE * TEX_SIZE * 4);
  for (let y = 0; y < TEX_SIZE; y++) for (let x = 0; x < TEX_SIZE; x++) {
    const o = (y * TEX_SIZE + x) * 4;
    const k = 0.9 + rng() * 0.2;
    headData[o] = head[0] * k; headData[o + 1] = head[1] * k; headData[o + 2] = head[2] * k; headData[o + 3] = 255;
  }
  for (const [ex, ey] of [[4, 6], [11, 6]]) {
    for (let y = ey; y < ey + 2; y++) for (let x = ex; x < ex + 2; x++) {
      const o = (y * TEX_SIZE + x) * 4;
      headData[o] = 24; headData[o + 1] = 24; headData[o + 2] = 28; headData[o + 3] = 255;
    }
  }

  // torso: base with a lighter collar row
  const torsoData = new Uint8ClampedArray(TEX_SIZE * TEX_SIZE * 4);
  for (let y = 0; y < TEX_SIZE; y++) for (let x = 0; x < TEX_SIZE; x++) {
    const o = (y * TEX_SIZE + x) * 4;
    const k = 0.88 + rng() * 0.24;
    let c = torso;
    if (y === 0) c = [torso[0] * 1.18, torso[1] * 1.18, torso[2] * 1.18];
    torsoData[o] = c[0] * k; torsoData[o + 1] = c[1] * k; torsoData[o + 2] = c[2] * k; torsoData[o + 3] = 255;
  }

  // legs: flat pants
  const legData = new Uint8ClampedArray(TEX_SIZE * TEX_SIZE * 4);
  for (let y = 0; y < TEX_SIZE; y++) for (let x = 0; x < TEX_SIZE; x++) {
    const o = (y * TEX_SIZE + x) * 4;
    const k = 0.86 + rng() * 0.22;
    legData[o] = legs[0] * k; legData[o + 1] = legs[1] * k; legData[o + 2] = legs[2] * k; legData[o + 3] = 255;
  }

  const headSlot = textureSlotFromImage('head' + key, headData);
  const torsoSlot = textureSlotFromImage('torso' + key, torsoData);
  const legSlot = textureSlotFromImage('leg' + key, legData);

  const out = { head: headSlot, torso: torsoSlot, legs: legSlot };
  entitySkinCache.set(key, out);
  return out;
}

const PLAYER_BOXES = [
  { x0: -0.25, y0: 0.72, z0: -0.125, x1: 0.25,  y1: 1.44, z1: 0.125, tex: 'torso', part: 'torso', pivot: [0, 0.72, 0] },
  { x0: -0.45, y0: 0.72, z0: -0.125, x1: -0.25, y1: 1.44, z1: 0.125, tex: 'torso', part: 'armL',  pivot: [-0.35, 1.38, 0] },
  { x0: 0.25,  y0: 0.72, z0: -0.125, x1: 0.45,  y1: 1.44, z1: 0.125, tex: 'torso', part: 'armR',  pivot: [0.35, 1.38, 0] },
  { x0: -0.25, y0: 1.44, z0: -0.25,  x1: 0.25,  y1: 1.94, z1: 0.25,  tex: 'head',  part: 'head',  pivot: [0, 1.44, 0] },
  { x0: -0.24, y0: 0.0,  z0: -0.125, x1: -0.01, y1: 0.72, z1: 0.125, tex: 'legs',  part: 'legL',  pivot: [-0.125, 0.72, 0] },
  { x0: 0.01,  y0: 0.0,  z0: -0.125, x1: 0.24,  y1: 0.72, z1: 0.125, tex: 'legs',  part: 'legR',  pivot: [0.125, 0.72, 0] },
];
const MOB_BOXES = [
  { x0: -0.25, y0: 0.52, z0: -0.20, x1: 0.25,  y1: 1.18, z1: 0.20, tex: 'torso', part: 'torso', pivot: [0, 0.52, 0] },
  { x0: -0.38, y0: 0.58, z0: -0.17, x1: -0.25, y1: 1.12, z1: 0.17, tex: 'torso', part: 'armL',  pivot: [-0.315, 1.08, 0] },
  { x0: 0.25,  y0: 0.58, z0: -0.17, x1: 0.38,  y1: 1.12, z1: 0.17, tex: 'torso', part: 'armR',  pivot: [0.315, 1.08, 0] },
  { x0: -0.19, y0: 1.18, z0: -0.19, x1: 0.19,  y1: 1.54, z1: 0.19, tex: 'head',  part: 'head',  pivot: [0, 1.18, 0] },
  { x0: -0.20, y0: 0.0,  z0: -0.14, x1: -0.04, y1: 0.52, z1: 0.14, tex: 'legs',  part: 'legL',  pivot: [-0.12, 0.52, 0] },
  { x0: 0.04,  y0: 0.0,  z0: -0.14, x1: 0.20,  y1: 0.52, z1: 0.14, tex: 'legs',  part: 'legR',  pivot: [0.12, 0.52, 0] },
];

const ARMOR_COLORS = {
  leather:   [160, 101, 64],
  chainmail: [152, 152, 152],
  iron:      [212, 212, 212],
  gold:      [240, 210, 72],
  diamond:   [74, 218, 224],
  netherite: [72, 65, 76],
  turtle:    [70, 168, 72],
};
const armorTexCache = new Map();
function armorTexSlot(mat) {
  const key = String(mat || 'iron').toLowerCase();
  if (armorTexCache.has(key)) return armorTexCache.get(key);
  const rgb = ARMOR_COLORS[key] || ARMOR_COLORS.iron;
  const data = new Uint8ClampedArray(TEX_SIZE * TEX_SIZE * 4);
  const rng = makeRng(hashKey('armor_' + key));
  for (let y = 0; y < TEX_SIZE; y++) for (let x = 0; x < TEX_SIZE; x++) {
    const o = (y * TEX_SIZE + x) * 4;
    const border = x === 0 || y === 0 || x === TEX_SIZE - 1 || y === TEX_SIZE - 1;
    const k = (border ? 0.78 : 0.94) + rng() * 0.12;
    data[o] = Math.min(255, rgb[0] * k);
    data[o + 1] = Math.min(255, rgb[1] * k);
    data[o + 2] = Math.min(255, rgb[2] * k);
    data[o + 3] = 255;
  }
  const slot = textureSlotFromImage('armor_' + key, data);
  armorTexCache.set(key, slot);
  return slot;
}

const entityAnim = new Map();
function updateEntityAnim(entity, now) {
  const [x, y, z] = entity.pos;
  let a = entityAnim.get(entity.id);
  if (!a) {
    a = { x, z, t: now, phase: 0, speed: 0, swing: 0, rx: x, ry: y, rz: z };
    entityAnim.set(entity.id, a);
    return a;
  }
  const dt = Math.min(Math.max((now - a.t) / 1000, 0.001), 0.25);
  const dist = Math.hypot(x - a.x, z - a.z);
  const instSpeed = Math.min(dist / dt, 10);
  a.speed += (instSpeed - a.speed) * Math.min(1, dt * 10);
  a.phase += a.speed * dt * 2.2;
  // Exponential position smoothing: state updates arrive at 12-25 Hz, so
  // rendering the in-between frames makes entities glide instead of stepping.
  // Teleports snap.
  if (dist > 8 || Math.abs(y - a.ry) > 8) {
    a.rx = x; a.ry = y; a.rz = z;
  } else {
    const k = 1 - Math.exp(-dt * 14);
    a.rx += (x - a.rx) * k;
    a.ry += (y - a.ry) * k;
    a.rz += (z - a.rz) * k;
  }
  a.x = x; a.z = z; a.t = now;
  if (entity.swing) a.swing = 1;
  else a.swing = Math.max(0, a.swing - dt * 4.5);
  return a;
}

function emitEntityBox(out, offset, ex, ey, ez, box, slotFor, sy, cy, rx, sneakY, sneakZ) {
  const [px, py, pz] = box.pivot;
  const srx = Math.sin(rx), crx = Math.cos(rx);
  for (let fi = 0; fi < 6; fi++) {
    const f = FACES[fi];
    // Rotate normal by limb pitch (around X), then entity yaw (around Y).
    const ny0 = f.n[1] * crx - f.n[2] * srx;
    const nz0 = f.n[1] * srx + f.n[2] * crx;
    const nx = f.n[0] * cy - nz0 * sy;
    const nz = f.n[0] * sy + nz0 * cy;
    const ny = ny0;
    const shade = f.shade;
    for (let k = 0; k < 6; k++) {
      const c = f.v[QUAD_ORDER[k]];
      const lx = c[0] ? box.x1 : box.x0;
      const ly = c[1] ? box.y1 : box.y0;
      const lz = c[2] ? box.z1 : box.z0;
      // Rotate vertex around limb pivot (X axis)
      const dy = ly - py, dz = lz - pz;
      const ry = py + dy * crx - dz * srx + sneakY;
      const rz = pz + dy * srx + dz * crx + sneakZ;
      // Rotate around entity yaw (Y axis) and translate to world space
      const wx = ex + lx * cy - rz * sy;
      const wz = ez + lx * sy + rz * cy;
      const uv = faceUv(f.axis, c);
      out[offset++] = wx;
      out[offset++] = ey + ry;
      out[offset++] = wz;
      out[offset++] = uv[0];
      out[offset++] = uv[1];
      out[offset++] = slotFor;
      out[offset++] = nx;
      out[offset++] = ny;
      out[offset++] = nz;
      out[offset++] = shade;
    }
  }
  return offset;
}

function inflateBox(box, pad) {
  return {
    x0: box.x0 - pad, y0: box.y0 - pad, z0: box.z0 - pad,
    x1: box.x1 + pad, y1: box.y1 + pad, z1: box.z1 + pad,
    pivot: box.pivot,
  };
}

let entityMesh = null;

function ensureEntityMesh(floatsNeeded) {
  if (!entityMesh) {
    const vao = gl.createVertexArray();
    const vbo = gl.createBuffer();
    gl.bindVertexArray(vao);
    gl.bindBuffer(gl.ARRAY_BUFFER, vbo);
    const stride = 10 * 4;
    gl.enableVertexAttribArray(0);
    gl.vertexAttribPointer(0, 3, gl.FLOAT, false, stride, 0);
    gl.enableVertexAttribArray(1);
    gl.vertexAttribPointer(1, 2, gl.FLOAT, false, stride, 12);
    gl.enableVertexAttribArray(2);
    gl.vertexAttribPointer(2, 1, gl.FLOAT, false, stride, 20);
    gl.enableVertexAttribArray(3);
    gl.vertexAttribPointer(3, 3, gl.FLOAT, false, stride, 24);
    gl.enableVertexAttribArray(4);
    gl.vertexAttribPointer(4, 1, gl.FLOAT, false, stride, 36);
    gl.bindVertexArray(null);
    entityMesh = { vao, vbo, data: new Float32Array(Math.max(floatsNeeded, 4096)) };
  } else if (floatsNeeded > entityMesh.data.length) {
    let cap = entityMesh.data.length;
    while (cap < floatsNeeded) cap *= 2;
    entityMesh.data = new Float32Array(cap);
  }
  return entityMesh;
}

const ENTITY_VERTEX = `#version 300 es
in vec3 aPos;
in vec2 aUv;
in vec3 aNormal;
in float aShade;
uniform mat4 uViewProj;
uniform vec3 uEye;
out vec2 vUv;
out vec3 vNormal;
out float vShade;
out float vDist;
void main() {
  vUv = aUv;
  vNormal = aNormal;
  vShade = aShade;
  vDist = length(aPos - uEye);
  gl_Position = uViewProj * vec4(aPos, 1.0);
}`;

const ENTITY_FRAGMENT = `#version 300 es
precision highp float;
uniform sampler2D uTex;
uniform vec3 uFog;
uniform float uFogNear;
uniform float uFogFar;
uniform vec3 uLight;
in vec2 vUv;
in vec3 vNormal;
in float vShade;
in float vDist;
out vec4 outColor;
void main() {
  vec4 tex = texture(uTex, vUv);
  if (tex.a < 0.5) discard;
  float dir = vNormal.y > 0.5 ? 1.0 : (vNormal.y < -0.5 ? 0.58 : (abs(vNormal.z) > 0.5 ? 0.85 : 0.72));
  float fog = clamp((vDist - uFogNear) / (uFogFar - uFogNear), 0.0, 1.0);
  vec3 base = tex.rgb * (vShade * mix(0.92, 1.04, dir)) * uLight;
  outColor = vec4(mix(base, uFog, fog * fog), tex.a);
}`;

let entityTexProgram = null;
const entityTexCache = new Map();
function getEntityTexture(url) {
  let entry = entityTexCache.get(url);
  if (entry) return entry;
  const tex = gl.createTexture();
  gl.bindTexture(gl.TEXTURE_2D, tex);
  gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, 1, 1, 0, gl.RGBA, gl.UNSIGNED_BYTE, new Uint8Array([0, 0, 0, 0]));
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.NEAREST);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.NEAREST);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
  entry = { tex, ready: false, w: 64, h: 64 };
  entityTexCache.set(url, entry);
  const img = new Image();
  img.onload = () => {
    entry.w = img.naturalWidth || 64;
    entry.h = img.naturalHeight || 64;
    gl.bindTexture(gl.TEXTURE_2D, tex);
    gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA, gl.UNSIGNED_BYTE, img);
    entry.ready = true;
  };
  img.src = url;
  return entry;
}

function entityTexUrl(entity) {
  const k = String(entity.kind || '').replace(/^minecraft:/, '').toLowerCase();
  if (entity.player) return '/assets/entity/steve.png';
  const known = [
    'zombie', 'husk', 'drowned', 'skeleton', 'stray', 'wither_skeleton',
    'creeper', 'enderman', 'spider', 'pig', 'cow', 'sheep', 'chicken',
    'villager', 'iron_golem', 'slime', 'wolf',
  ];
  if (known.includes(k)) return `/assets/entity/${k}.png`;
  return null;
}

function ensureEntityTexProgram() {
  if (entityTexProgram) return entityTexProgram;
  const program = gl.createProgram();
  gl.attachShader(program, compile(gl.VERTEX_SHADER, ENTITY_VERTEX));
  gl.attachShader(program, compile(gl.FRAGMENT_SHADER, ENTITY_FRAGMENT));
  gl.bindAttribLocation(program, 0, 'aPos');
  gl.bindAttribLocation(program, 1, 'aUv');
  gl.bindAttribLocation(program, 2, 'aNormal');
  gl.bindAttribLocation(program, 3, 'aShade');
  gl.linkProgram(program);
  if (!gl.getProgramParameter(program, gl.LINK_STATUS)) {
    throw new Error(gl.getProgramInfoLog(program) || 'entity shader link failed');
  }
  entityTexProgram = {
    program,
    uViewProj: gl.getUniformLocation(program, 'uViewProj'),
    uEye: gl.getUniformLocation(program, 'uEye'),
    uFog: gl.getUniformLocation(program, 'uFog'),
    uFogNear: gl.getUniformLocation(program, 'uFogNear'),
    uFogFar: gl.getUniformLocation(program, 'uFogFar'),
    uLight: gl.getUniformLocation(program, 'uLight'),
    uTex: gl.getUniformLocation(program, 'uTex'),
  };
  return entityTexProgram;
}

// Vanilla Minecraft box-UV emitter (16 px = 1 block).
// spec: { x0,y0,z0, dx,dy,dz, u,v, part, pivot:[px,py,pz], mirror? }
const P = 1 / 16;
const MC_MODELS = {
  biped: {
    texW: 64, texH: 64,
    parts: [
      { part: 'head',  x0: -4, y0: 24, z0: -4, dx: 8, dy: 8,  dz: 8, u: 0,  v: 0,  pivot: [0, 24, 0] },
      { part: 'torso', x0: -4, y0: 12, z0: -2, dx: 8, dy: 12, dz: 4, u: 16, v: 16, pivot: [0, 12, 0] },
      { part: 'armR',  x0: -8, y0: 12, z0: -2, dx: 4, dy: 12, dz: 4, u: 40, v: 16, pivot: [-5, 22, 0] },
      { part: 'armL',  x0: 4,  y0: 12, z0: -2, dx: 4, dy: 12, dz: 4, u: 32, v: 48, pivot: [5, 22, 0] },
      { part: 'legR',  x0: -4, y0: 0,  z0: -2, dx: 4, dy: 12, dz: 4, u: 0,  v: 16, pivot: [-2, 12, 0] },
      { part: 'legL',  x0: 0,  y0: 0,  z0: -2, dx: 4, dy: 12, dz: 4, u: 16, v: 48, pivot: [2, 12, 0] },
    ],
  },
  skeleton: {
    texW: 64, texH: 32,
    parts: [
      { part: 'head',  x0: -4, y0: 24, z0: -4, dx: 8, dy: 8,  dz: 8, u: 0,  v: 0,  pivot: [0, 24, 0] },
      { part: 'torso', x0: -4, y0: 12, z0: -2, dx: 8, dy: 12, dz: 4, u: 16, v: 16, pivot: [0, 12, 0] },
      { part: 'armR',  x0: -6, y0: 12, z0: -1, dx: 2, dy: 12, dz: 2, u: 40, v: 16, pivot: [-5, 22, 0] },
      { part: 'armL',  x0: 4,  y0: 12, z0: -1, dx: 2, dy: 12, dz: 2, u: 40, v: 16, pivot: [5, 22, 0], mirror: true },
      { part: 'legR',  x0: -3, y0: 0,  z0: -1, dx: 2, dy: 12, dz: 2, u: 0,  v: 16, pivot: [-2, 12, 0] },
      { part: 'legL',  x0: 1,  y0: 0,  z0: -1, dx: 2, dy: 12, dz: 2, u: 0,  v: 16, pivot: [2, 12, 0], mirror: true },
    ],
  },
  creeper: {
    texW: 64, texH: 32,
    parts: [
      { part: 'head',  x0: -4, y0: 18, z0: -4, dx: 8, dy: 8,  dz: 8, u: 0,  v: 0,  pivot: [0, 18, 0] },
      { part: 'torso', x0: -4, y0: 6,  z0: -2, dx: 8, dy: 12, dz: 4, u: 16, v: 16, pivot: [0, 6, 0] },
      { part: 'legR',  x0: -4, y0: 0,  z0: 2,  dx: 4, dy: 6,  dz: 4, u: 0,  v: 16, pivot: [-2, 6, 4] },
      { part: 'legL',  x0: 0,  y0: 0,  z0: 2,  dx: 4, dy: 6,  dz: 4, u: 0,  v: 16, pivot: [2, 6, 4] },
      { part: 'legL',  x0: -4, y0: 0,  z0: -6, dx: 4, dy: 6,  dz: 4, u: 0,  v: 16, pivot: [-2, 6, -4] },
      { part: 'legR',  x0: 0,  y0: 0,  z0: -6, dx: 4, dy: 6,  dz: 4, u: 0,  v: 16, pivot: [2, 6, -4] },
    ],
  },
  pig: {
    texW: 64, texH: 32,
    parts: [
      { part: 'head',  x0: -4, y0: 10, z0: -12, dx: 8, dy: 8, dz: 8,  u: 0,  v: 0,  pivot: [0, 12, -6] },
      { part: 'torso', x0: -5, y0: 6,  z0: -8,  dx: 10, dy: 8, dz: 16, u: 28, v: 8,  pivot: [0, 10, 0] },
      { part: 'legR',  x0: -5, y0: 0,  z0: 5,   dx: 4, dy: 6, dz: 4,  u: 0,  v: 16, pivot: [-3, 6, 7] },
      { part: 'legL',  x0: 1,  y0: 0,  z0: 5,   dx: 4, dy: 6, dz: 4,  u: 0,  v: 16, pivot: [3, 6, 7] },
      { part: 'legL',  x0: -5, y0: 0,  z0: -7,  dx: 4, dy: 6, dz: 4,  u: 0,  v: 16, pivot: [-3, 6, -5] },
      { part: 'legR',  x0: 1,  y0: 0,  z0: -7,  dx: 4, dy: 6, dz: 4,  u: 0,  v: 16, pivot: [3, 6, -5] },
    ],
  },
};

function mcModelFor(entity) {
  const k = String(entity.kind || '').replace(/^minecraft:/, '').toLowerCase();
  if (k === 'skeleton' || k === 'stray' || k === 'wither_skeleton') return MC_MODELS.skeleton;
  if (k === 'creeper') return MC_MODELS.creeper;
  if (k === 'pig' || k === 'cow' || k === 'sheep') return MC_MODELS.pig;
  return MC_MODELS.biped;
}

// 9 floats per vertex: pos(3), uv(2), normal(3), shade(1)
function emitMcBox(out, offset, ex, ey, ez, s, texW, texH, sy, cy, rx, pyOff) {
  const x0 = s.x0 * P, y0 = s.y0 * P, z0 = s.z0 * P;
  const x1 = (s.x0 + s.dx) * P, y1 = (s.y0 + s.dy) * P, z1 = (s.z0 + s.dz) * P;
  const px = s.pivot[0] * P, py = s.pivot[1] * P, pz = s.pivot[2] * P;
  const srx = Math.sin(rx), crx = Math.cos(rx);
  const { dx, dy, dz, u, v } = s;
  const fRects = [
    [u + dz, v, dx, dz],                 // 0: +Y top
    [u + dz + dx, v, dx, dz],            // 1: -Y bottom
    [u + dz, v + dz, dx, dy],            // 2: +Z front
    [u + 2 * dz + dx, v + dz, dx, dy],   // 3: -Z back
    [u + dz + dx, v + dz, dz, dy],       // 4: +X left
    [u, v + dz, dz, dy],                 // 5: -X right
  ];
  for (let fi = 0; fi < 6; fi++) {
    const f = FACES[fi];
    const [ru, rv, rw, rh] = fRects[fi];
    const ny0 = f.n[1] * crx - f.n[2] * srx;
    const nz0 = f.n[1] * srx + f.n[2] * crx;
    const nx = f.n[0] * cy - nz0 * sy;
    const nz = f.n[0] * sy + nz0 * cy;
    const ny = ny0;
    for (let k = 0; k < 6; k++) {
      const c = f.v[QUAD_ORDER[k]];
      const lx = c[0] ? x1 : x0;
      const ly = c[1] ? y1 : y0;
      const lz = c[2] ? z1 : z0;
      const ddy = ly - py, ddz = lz - pz;
      const ry = py + ddy * crx - ddz * srx + pyOff;
      const rz = pz + ddy * srx + ddz * crx;
      const wx = ex + lx * cy - rz * sy;
      const wz = ez + lx * sy + rz * cy;
      const uvn = faceUv(f.axis, c);
      let uu = s.mirror ? 1 - uvn[0] : uvn[0];
      out[offset++] = wx;
      out[offset++] = ey + ry;
      out[offset++] = wz;
      out[offset++] = (ru + uu * rw) / texW;
      out[offset++] = (rv + (1 - uvn[1]) * rh) / texH;
      out[offset++] = nx;
      out[offset++] = ny;
      out[offset++] = nz;
      out[offset++] = f.shade;
    }
  }
  return offset;
}

let entityTexMesh = null;
function ensureEntityTexMesh(floatsNeeded) {
  if (!entityTexMesh) {
    const vao = gl.createVertexArray();
    const vbo = gl.createBuffer();
    gl.bindVertexArray(vao);
    gl.bindBuffer(gl.ARRAY_BUFFER, vbo);
    const stride = 9 * 4;
    gl.enableVertexAttribArray(0);
    gl.vertexAttribPointer(0, 3, gl.FLOAT, false, stride, 0);
    gl.enableVertexAttribArray(1);
    gl.vertexAttribPointer(1, 2, gl.FLOAT, false, stride, 12);
    gl.enableVertexAttribArray(2);
    gl.vertexAttribPointer(2, 3, gl.FLOAT, false, stride, 20);
    gl.enableVertexAttribArray(3);
    gl.vertexAttribPointer(3, 1, gl.FLOAT, false, stride, 32);
    gl.bindVertexArray(null);
    entityTexMesh = { vao, vbo, data: new Float32Array(Math.max(floatsNeeded, 8192)) };
  } else if (floatsNeeded > entityTexMesh.data.length) {
    let cap = entityTexMesh.data.length;
    while (cap < floatsNeeded) cap *= 2;
    entityTexMesh.data = new Float32Array(cap);
  }
  return entityTexMesh;
}

// Per-entity vertex cache for drawEntities: pose-keyed, pruned against the
// live entity list every couple of seconds.
const entityVertCache = new Map();
let entityCachePruneAt = 0;

function drawEntities(program, viewProj, eye, dn) {
  if (!player.entities.length) return;
  const now = performance.now();
  const tp = ensureEntityTexProgram();
  // Scratch for pass A's per-entity rebuilds (one entity always fits the
  // initial capacity).  The real mesh (grown to the batch size) is fetched
  // and bound in pass B — growth reallocates the mesh object, so the VAO
  // must be bound only after that.
  let mesh = ensureEntityTexMesh(16 * 324);
  // two-pass batch: pass A (loop below) collects {tex, light, verts}, pass B
  // uploads everything with a single bufferData and issues per-entity draws
  const batch = [];
  let batchFloats = 0;
  gl.useProgram(tp.program);
  gl.uniformMatrix4fv(tp.uViewProj, false, viewProj);
  gl.uniform3f(tp.uEye, eye[0], eye[1], eye[2]);
  gl.uniform3f(tp.uFog, view.fog[0], view.fog[1], view.fog[2]);
  gl.uniform1f(tp.uFogNear, 1e9);
  gl.uniform1f(tp.uFogFar, 1e9 + 1);
  gl.activeTexture(gl.TEXTURE0);
  gl.uniform1i(tp.uTex, 0);

  if (now - entityCachePruneAt > 2000) {
    entityCachePruneAt = now;
    const live = new Set(player.entities.map((e) => e.id));
    for (const id of entityVertCache.keys()) {
      if (!live.has(id)) entityVertCache.delete(id);
    }
  }

  for (const entity of player.entities) {
    if (player.entityId != null && entity.id === player.entityId && !view.topDown) continue;
    const dx = entity.pos[0] - eye[0], dz = entity.pos[2] - eye[2];
    if (dx * dx + dz * dz > 1600) continue;

    const anim = updateEntityAnim(entity, now);
    const url = entityTexUrl(entity);
    if (!url) continue;
    const tex = getEntityTexture(url);
    if (!tex.ready) continue;

    // light each mob by its own cell, so cave mobs are dark and torch-lit
    // ones glow warm (cached per entity for a few hundred ms)
    const lc = entityLightCached(entity, dn ? dn.day : 1);

    const model = mcModelFor(entity);
    const yaw = ((entity.yaw || 0) * Math.PI) / 180;
    const headPitch = ((entity.pitch || 0) * Math.PI) / 180;
    const sy = Math.sin(yaw), cy = Math.cos(yaw);
    const moveAmp = Math.min(1, anim.speed / 4.2) * 0.78;
    const swingVal = Math.sin(anim.phase) * moveAmp;
    const idleSway = Math.sin(now * 0.002 + entity.id) * 0.04;
    const attackRx = anim.swing > 0 ? -Math.sin(anim.swing * Math.PI) * 1.15 : 0;
    const isZombie = String(entity.kind || '').includes('zombie');
    const sneaking = Boolean(entity.sneaking);
    const sneakTilt = sneaking ? 0.38 : 0;
    const sneakY = sneaking ? -0.18 : 0;

    // smoothed render position (see updateEntityAnim)
    const ex = anim.rx, ey = anim.ry, ez = anim.rz;

    // Rebuild an entity's vertices only when its pose actually changed
    // (position, rotation, animation quantised) — servers send entity state
    // at 5-20 Hz, so rebuilding every rAF frame is pure waste.  The light
    // uniform is applied per draw, not baked in.
    const sig = entity.kind + '|' + ex.toFixed(2) + ',' + ey.toFixed(2) + ',' + ez.toFixed(2)
      + '|' + yaw.toFixed(3) + '|' + headPitch.toFixed(3)
      + '|' + swingVal.toFixed(2) + '|' + idleSway.toFixed(2) + '|' + attackRx.toFixed(2)
      + '|' + (sneaking ? 1 : 0);
    let cachedEnt = entityVertCache.get(entity.id);
    if (!cachedEnt || cachedEnt.sig !== sig) {
      let offset = 0;
      const out = mesh.data;
      for (const s of model.parts) {
        let rx = 0, pyOff = 0;
        if (s.part === 'head') { rx = headPitch; pyOff = sneakY * 0.9; }
        else if (s.part === 'torso') { rx = sneakTilt; pyOff = sneakY * 0.5; }
        else if (s.part === 'armL') { rx = (isZombie ? -1.4 : 0) - swingVal * (isZombie ? 0.2 : 1) + idleSway + sneakTilt * 0.5; pyOff = sneakY * 0.5; }
        else if (s.part === 'armR') { rx = (isZombie ? -1.4 : 0) + swingVal * (isZombie ? 0.2 : 1) - idleSway + attackRx + sneakTilt * 0.5; pyOff = sneakY * 0.5; }
        else if (s.part === 'legL') { rx = swingVal; }
        else if (s.part === 'legR') { rx = -swingVal; }
        offset = emitMcBox(out, offset, ex, ey, ez, s, tex.w, tex.h, sy, cy, rx, pyOff);
      }
      cachedEnt = { sig, verts: offset > 0 ? out.slice(0, offset) : null };
      entityVertCache.set(entity.id, cachedEnt);
    }
    if (cachedEnt.verts) {
      batch.push({ tex, lc, verts: cachedEnt.verts });
      batchFloats += cachedEnt.verts.length;
    }
  }

  // One upload for the whole batch: the old path did bufferData + draw per
  // entity per frame — dozens of driver uploads every frame even when no
  // vertex had changed.
  mesh = ensureEntityTexMesh(Math.max(batchFloats, 16 * 324));
  gl.bindVertexArray(mesh.vao);
  let bo = 0;
  for (const item of batch) {
    mesh.data.set(item.verts, bo);
    bo += item.verts.length;
  }
  if (bo > 0) {
    gl.bindBuffer(gl.ARRAY_BUFFER, mesh.vbo);
    gl.bufferData(gl.ARRAY_BUFFER, mesh.data.subarray(0, bo), gl.DYNAMIC_DRAW);
  }
  let first = 0;
  for (const item of batch) {
    const count = item.verts.length / 9;
    gl.bindTexture(gl.TEXTURE_2D, item.tex.tex);
    gl.uniform3f(tp.uLight, item.lc[0], item.lc[1], item.lc[2]);
    gl.drawArrays(gl.TRIANGLES, first, count);
    first += count;
  }
  gl.bindVertexArray(null);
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
  // pin the backing-store scale (disables dynamic resolution)
  const scale = Number(params.get('scale'));
  if (scale >= 0.4 && scale <= 2) {
    view.renderScale = scale;
    renderScalePinned = true;
  }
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
buildInventory();
updateHotbar();
loadOfficialAtlas();
loadItemAtlas();
setupSkyExtras();
connect();
requestAnimationFrame(frame);
window.addEventListener('beforeunload', () => {
  net.unloading = true;
  if (net.reconnectTimer !== null) clearTimeout(net.reconnectTimer);
  if (net.socket) net.socket.close();
});
