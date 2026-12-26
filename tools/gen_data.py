#!/usr/bin/env python3
"""menace data generator.

Turns *official* Mojang data into the small binary tables that the Rust crates
embed with `include_bytes!`.  Nothing here is third-party: the inputs are
produced by Minecraft's own data generator.

Usage:
  # 1. generate the official reports (blocks.json, registries.json)
  java -DbundlerMainClass=net.minecraft.data.Main -jar server.jar --reports
  # 2. run this script
  python3 tools/gen_data.py --reports generated/reports \
                            --client-jar client.jar \
                            --out assets

It writes:
  assets/blocks.bin     - one record per block *state* (24k of them):
                            u16 block name id, u8 shape, u8 flags, u16 props
  assets/block_names.bin- length prefixed UTF-8 block names, index == name id
  assets/block_color.bin- 4 bytes per block name (R,G,B, tint flag) averaged
                          from the vanilla textures
  assets/registries.json- trimmed registry dump (entity types, items, ...)

The colour table is derived from the textures inside *your* client jar; the
script never copies Minecraft assets, only their mean colour.
"""
import argparse
import json
import os
import struct
import sys
import zipfile
import zlib

# ---------------------------------------------------------------------------
# shape / flag classification
# ---------------------------------------------------------------------------

AIR = 0
CUBE = 1
SLAB = 2
STAIRS = 3
CROSS = 4
LIQUID = 5
FLAT = 6          # carpet, snow layer, farmland, dirt path
FENCE = 7
PANE = 8
DOOR = 9
TRAPDOOR = 10
SMALLBOX = 11     # torch, button, lever
SIGN = 12
LADDER = 13
RAIL = 14
INVISIBLE = 15    # barrier, light, structure_void

SHAPE_NAMES = {
    "air": AIR, "cube": CUBE, "slab": SLAB, "stairs": STAIRS, "cross": CROSS,
    "liquid": LIQUID, "flat": FLAT, "fence": FENCE, "pane": PANE, "door": DOOR,
    "trapdoor": TRAPDOOR, "smallbox": SMALLBOX, "sign": SIGN, "ladder": LADDER,
    "rail": RAIL, "invisible": INVISIBLE,
}

F_OPAQUE = 1 << 0     # culls neighbouring faces
F_SOLID = 1 << 1      # has a collision box
F_CUTOUT = 1 << 2     # alpha-tested texture
F_WATER = 1 << 3      # swimmable
F_FULLBRIGHT = 1 << 4

AIR_BLOCKS = {"air", "cave_air", "void_air"}
INVISIBLE_BLOCKS = {
    "barrier", "light", "structure_void", "moving_piston", "piston_head",
    "bubble_column",
}

CUTOUT_SUFFIXES = ("_leaves", "_sapling", "_glass", "_pane", "_bars")
CUTOUT_NAMES = {
    "glass", "glass_pane", "ice", "frosted_ice", "slime_block", "honey_block",
    "spawner", "trial_spawner", "cobweb", "ladder", "iron_bars",
}

CROSS_SUFFIXES = (
    "_sapling", "_flower", "_tulip", "_bush", "_fern", "_grass", "_wheat",
    "_carrots", "_potatoes", "_beetroots", "_seeds", "_coral_fan", "_roots",
    "_sprouts", "_vine", "_lily_pad", "_mushroom", "_fungus", "_kelp",
    "_seagrass", "_torchflower", "_pitcher_crop", "_dripleaf",
)
CROSS_NAMES = {
    "short_grass", "tall_grass", "dead_bush", "sugar_cane", "dandelion",
    "poppy", "blue_orchid", "allium", "azure_bluet", "red_tulip",
    "orange_tulip", "white_tulip", "pink_tulip", "oxeye_daisy", "cornflower",
    "lily_of_the_valley", "wither_rose", "sunflower", "lilac", "rose_bush",
    "peony", "vine", "glow_lichen", "hanging_roots", "big_dripleaf_stem",
    "small_dripleaf", "nether_sprouts", "warped_roots", "crimson_roots",
    "sweet_berry_bush", "cobweb", "torchflower", "pitcher_plant",
    "brown_mushroom", "red_mushroom", "crimson_fungus", "warped_fungus",
}


def classify(short, props):
    """Return (shape, flags) for a block name (no namespace) + its properties."""
    flags = 0
    if short in AIR_BLOCKS:
        return AIR, 0
    if short in INVISIBLE_BLOCKS:
        # barrier is invisible but still a full solid cube
        return INVISIBLE, (F_SOLID | F_OPAQUE) if short == "barrier" else 0
    if short in ("water", "lava"):
        return LIQUID, F_WATER if short == "water" else 0
    if short.endswith("_stairs"):
        return STAIRS, F_SOLID
    if short.endswith("_slab") or short in ("slab", "smooth_stone_slab"):
        shape = SLAB
        if props.get("type") == "double":
            shape = CUBE
        return shape, F_SOLID
    if short in CROSS_NAMES or short.endswith(CROSS_SUFFIXES):
        return CROSS, 0
    if short in ("torch", "wall_torch", "soul_torch", "soul_wall_torch",
                 "redstone_torch", "redstone_wall_torch", "end_rod",
                 "lightning_rod", "chain"):
        return SMALLBOX, 0
    if short.endswith("_button") or short.endswith("_lever") or short == "lever":
        return SMALLBOX, 0
    if short.endswith("_fence_gate"):
        return FENCE, F_SOLID
    if short.endswith("_fence") or short in ("nether_brick_fence",):
        return FENCE, F_SOLID
    if short.endswith("_pane") or short in ("iron_bars",):
        return PANE, F_SOLID | F_CUTOUT
    if short.endswith("_trapdoor"):
        return TRAPDOOR, F_SOLID
    if short.endswith("_door") and short not in ("iron_door",) or short.endswith("_door"):
        return DOOR, F_SOLID
    if short.endswith("_sign") or short.endswith("_wall_sign") or short.endswith("_hanging_sign"):
        return SIGN, 0
    if short in ("ladder",) or short.endswith("_ladder"):
        return LADDER, 0
    if short.endswith("_rail") or short == "rail":
        return RAIL, 0
    if short in ("carpet", "moss_carpet", "snow", "dirt_path", "farmland",
                 "soul_sand", "mud", "sculk_vein", "glow_lichen",
                 "hanging_moss", "pale_moss_carpet"):
        return FLAT, F_SOLID
    if short.endswith("_carpet"):
        return FLAT, F_SOLID
    if short in ("glass", "glass_pane", "ice", "frosted_ice", "slime_block",
                 "honey_block", "spawner", "water", "cobweb",
                 "bee_nest", "scaffolding", "composter", "cauldron",
                 "hopper", "brewing_stand", "chest", "ender_chest", "anvil",
                 "stonecutter", "grindstone", "lectern", "lantern", "campfire",
                 "soul_campfire", "bell", "conduit", "beacon", "beacon_beam"):
        flags |= F_CUTOUT
        if short in ("glass", "ice", "frosted_ice", "slime_block", "honey_block"):
            return CUBE, F_SOLID | F_CUTOUT
        return CUBE, F_SOLID | flags

    # everything else is a plain, solid, face-culling cube
    if short.endswith("_leaves"):
        return CUBE, F_SOLID | F_CUTOUT
    return CUBE, F_SOLID | F_OPAQUE


# ---------------------------------------------------------------------------
# tiny PNG reader (enough for the vanilla block textures)
# ---------------------------------------------------------------------------

def png_average_rgba(data):
    assert data[:8] == b"\x89PNG\r\n\x1a\n", "not a png"
    pos, idat, palette, trns = 8, b"", None, None
    w = h = depth = ctype = 0
    while pos < len(data):
        ln, typ = struct.unpack(">I4s", data[pos:pos + 8])
        body = data[pos + 8:pos + 8 + ln]
        pos += 12 + ln
        if typ == b"IHDR":
            w, h, depth, ctype, _, _, interlace = struct.unpack(">IIBBBBB", body)
            assert interlace == 0 and depth == 8, "unsupported png"
        elif typ == b"PLTE":
            palette = [body[i:i + 3] for i in range(0, len(body), 3)]
        elif typ == b"tRNS":
            trns = body
        elif typ == b"IDAT":
            idat += body
        elif typ == b"IEND":
            break
    raw = zlib.decompress(idat)
    channels = {0: 1, 2: 3, 3: 1, 4: 2, 6: 4}[ctype]
    stride = w * channels
    out = bytearray(h * stride)
    prev = bytearray(stride)
    p = 0
    for y in range(h):
        f = raw[p]
        p += 1
        line = bytearray(raw[p:p + stride])
        p += stride
        if f == 1:
            for i in range(channels, stride):
                line[i] = (line[i] + line[i - channels]) & 0xFF
        elif f == 2:
            for i in range(stride):
                line[i] = (line[i] + prev[i]) & 0xFF
        elif f == 3:
            for i in range(stride):
                a = line[i - channels] if i >= channels else 0
                line[i] = (line[i] + ((a + prev[i]) >> 1)) & 0xFF
        elif f == 4:
            for i in range(stride):
                a = line[i - channels] if i >= channels else 0
                b = prev[i]
                c = prev[i - channels] if i >= channels else 0
                pa, pb, pc = abs(b - c), abs(a - c), abs(a + b - 2 * c)
                pr = a if (pa <= pb and pa <= pc) else (b if pb <= pc else c)
                line[i] = (line[i] + pr) & 0xFF
        out[y * stride:(y + 1) * stride] = line
        prev = line

    r = g = b = a = n = 0
    for i in range(w * h):
        px = out[i * channels:(i + 1) * channels]
        if ctype == 3:
            idx = px[0]
            rgb = palette[idx] if palette and idx < len(palette) else b"\0\0\0"
            pr, pg, pb = rgb
            pa = 255 if (trns is None or idx >= len(trns)) else trns[idx]
        elif ctype == 6:
            pr, pg, pb, pa = px
        elif ctype == 2:
            pr, pg, pb = px
            pa = 255
        elif ctype == 0:
            pr = pg = pb = px[0]
            pa = 255
        else:  # grey + alpha
            pr = pg = pb = px[0]
            pa = px[1]
        if pa < 32:
            continue
        r += pr
        g += pg
        b += pb
        a += pa
        n += 1
    if n == 0:
        return None
    return (r // n, g // n, b // n, a // n)


TEXTURE_CANDIDATES = [
    "{n}.png", "{n}_top.png", "{n}_side.png", "{n}_front.png", "{n}_still.png",
    "{n}_bottom.png", "{n}_end.png", "{n}_0.png",
]

# many blocks reuse another block's texture (stairs -> planks, wool -> ...)
STRIP_SUFFIXES = [
    "_stairs", "_slab", "_fence_gate", "_fence", "_wall_sign", "_wall",
    "_trapdoor", "_door", "_button", "_pressure_plate", "_sign", "_carpet",
    "_bed", "_head", "_stem", "_bush", "_top", "_inner", "_outer",
]
KB_ALIASES = {
    "grass": "short_grass", "bricks": "bricks", "snow": "snow",
    "farmland": "farmland", "dirt_path": "dirt_path", "carpet": "white_wool",
    "moss_carpet": "moss_block", "vine": "vine", "cobweb": "cobweb",
    "torch": "torch", "wall_torch": "torch", "ladder": "ladder",
    "rail": "rail", "fire": "fire_0", "bubble_column": "water_still",
    "water": "water_still", "lava": "lava_still", "ice": "ice",
    "spawner": "spawner", "light": "light", "barrier": "barrier",
}


WOODS = ["oak", "spruce", "birch", "jungle", "acacia", "dark_oak", "mangrove",
         "cherry", "bamboo", "crimson", "warped", "pale_oak"]
DYES = ["white", "orange", "magenta", "light_blue", "yellow", "lime", "pink",
        "gray", "light_gray", "cyan", "purple", "blue", "brown", "green", "red",
        "black"]


def extra_variants(short):
    out = []
    base = short
    for suf in STRIP_SUFFIXES:
        if base.endswith(suf) and len(base) > len(suf):
            base = base[: -len(suf)]
            break
    if base in WOODS:
        out += [base + "_planks", base + "_log", base + "_log_top"]
    for d in DYES:
        if base.startswith(d + "_"):
            out += [d + "_wool", d + "_concrete", d + "_terracotta",
                    base + "_planks"]
    if base == "moss":
        out += ["moss_block"]
    if base.endswith("_coral"):
        out += [base + "_block"]
    if base.endswith("_coral_wall_fan") or base.endswith("_coral_fan"):
        out += [base.replace("_wall_fan", "").replace("_fan", "_block")]
    if base.endswith("_bed") or base.endswith("_banner"):
        out += [base.replace("_bed", "_wool") + "_wool"]
    return out


# last resort: pick a colour from the block name
KEYWORD_COLORS = [
    ("water", (60, 100, 220)), ("lava", (220, 110, 20)), ("air", (0, 0, 0)),
    ("grass", (110, 170, 80)), ("leaves", (90, 150, 60)), ("log", (110, 85, 55)),
    ("planks", (175, 140, 90)), ("wood", (110, 85, 55)), ("stone", (135, 135, 135)),
    ("dirt", (135, 100, 70)), ("sand", (225, 210, 160)), ("snow", (240, 245, 250)),
    ("ice", (170, 200, 240)), ("glass", (200, 220, 230)), ("wool", (200, 200, 200)),
    ("concrete", (180, 180, 180)), ("banner", (200, 200, 200)),
    ("bed", (200, 60, 60)), ("candle", (230, 220, 190)), ("leaves", (90, 150, 60)),
    ("iron", (200, 200, 200)), ("gold", (240, 200, 60)), ("copper", (200, 120, 80)),
    ("netherrack", (110, 50, 50)), ("obsidian", (40, 30, 60)),
    ("quartz", (235, 230, 220)), ("coral", (200, 80, 120)), ("bamboo", (150, 180, 70)),
    ("kelp", (60, 130, 60)), ("berry", (150, 40, 60)), ("copper", (200, 120, 90)),
]


def fallback_color(short):
    for key, col in KEYWORD_COLORS:
        if key in short:
            return col
    h = 0
    for ch in short:
        h = (h * 31 + ord(ch)) & 0xFFFF
    v = 90 + h % 90
    return (v, v, v)


def texture_variants(short):
    seen = []
    cands = [short] + [KB_ALIASES.get(short, short)]
    for n in list(cands):
        if n.endswith("_planks") or n.endswith("_block"):
            pass
        for suf in STRIP_SUFFIXES:
            if n.endswith(suf) and len(n) > len(suf):
                cands.append(n[: -len(suf)])
    cands += extra_variants(short)
    for n in cands:
        for cand in TEXTURE_CANDIDATES:
            v = cand.format(n=n)
            if v not in seen:
                seen.append(v)
    return seen

TINTED = {
    "grass_block": (1,), "oak_leaves": (1,), "spruce_leaves": (1,),
    "birch_leaves": (1,), "jungle_leaves": (1,), "acacia_leaves": (1,),
    "dark_oak_leaves": (1,), "mangrove_leaves": (1,), "vine": (1,),
    "water": (1,), "lily_pad": (1,), "grass": (1,), "fern": (1,),
    "sugar_cane": (1,), "attached_melon_stem": (1,), "melon_stem": (1,),
}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--reports", required=True, help="generated/reports dir")
    ap.add_argument("--client-jar", default=None)
    ap.add_argument("--out", default="assets")
    args = ap.parse_args()

    blocks = json.load(open(os.path.join(args.reports, "blocks.json")))
    registries = json.load(open(os.path.join(args.reports, "registries.json")))

    # ---- block names, in registry order (== the numeric order of the block
    # registry that the server uses internally; state ids come from blocks.json)
    names = sorted(blocks.keys())
    # one dense id per block, matching the order written to block_names.bin
    name_id = {raw: i for i, raw in enumerate(names)}

    # ---- per state records, indexed by global state id
    max_state = 0
    for v in blocks.values():
        for st in v["states"]:
            max_state = max(max_state, st["id"])
    recs = [None] * (max_state + 1)

    def pack_props(props):
        facing = {"down": 0, "up": 1, "north": 2, "south": 3, "west": 4,
                  "east": 5}.get(props.get("facing", ""), 0)
        half = 1 if props.get("half") == "top" or props.get("type") == "top" else 0
        axis = {"x": 0, "y": 1, "z": 2}.get(props.get("axis", "y"), 1)
        level = 0
        if "layers" in props:
            level = int(props["layers"])
        elif "level" in props:
            level = int(props["level"])
        elif props.get("type") == "double":
            level = 15
        elif props.get("open") == "true":
            level = 1
        return (facing & 7) | (half << 3) | (axis << 4) | ((level & 15) << 6)

    for raw, v in blocks.items():
        short = raw.split(":", 1)[1]
        for st in v["states"]:
            props = st.get("properties", {})
            shape, flags = classify(short, props)
            recs[st["id"]] = (name_id[raw], shape, flags, pack_props(props))

    for i, r in enumerate(recs):
        if r is None:
            recs[i] = (0, INVISIBLE, 0, 0)

    # ---- colours from the vanilla textures
    colors = [(0, 0, 0, 0)] * len(names)
    if args.client_jar:
        jar = zipfile.ZipFile(args.client_jar)
        have = set(jar.namelist())
        missing = 0
        for idx, raw in enumerate(names):
            short = raw.split(":", 1)[1]
            tex = None
            for v in texture_variants(short):
                p = "assets/minecraft/textures/block/" + v
                if p in have:
                    tex = p
                    break
            if tex is None:
                missing += 1
                c = fallback_color(short)
                colors[idx] = (c[0], c[1], c[2], 1 if short in TINTED else 0)
                continue
            try:
                avg = png_average_rgba(jar.read(tex))
            except Exception as exc:  # pragma: no cover
                print(f"  ! {short}: {exc}", file=sys.stderr)
                continue
            if avg:
                tint = 1 if short in TINTED else 0
                colors[idx] = (avg[0], avg[1], avg[2], tint)
        print(f"  textures: {len(names) - missing}/{len(names)} resolved "
              f"({missing} without a block texture)")

    os.makedirs(args.out, exist_ok=True)

    with open(os.path.join(args.out, "blocks.bin"), "wb") as f:
        f.write(b"MNB1")
        f.write(struct.pack("<I", len(recs)))
        for name, shape, flags, props in recs:
            f.write(struct.pack("<HBBH", name, shape, flags, props))

    with open(os.path.join(args.out, "block_names.bin"), "wb") as f:
        f.write(b"MNN1")
        f.write(struct.pack("<H", len(names)))
        for raw in names:
            b = raw.split(":", 1)[1].encode()
            f.write(struct.pack("<H", len(b)))
            f.write(b)

    with open(os.path.join(args.out, "block_color.bin"), "wb") as f:
        for c in colors:
            f.write(bytes(c))

    # ---- trimmed registry dump (parsed at runtime by menace-json)
    keep = ["minecraft:entity_type", "minecraft:item", "minecraft:block",
            "minecraft:fluid", "minecraft:menu", "minecraft:mob_effect"]
    trimmed = {}
    for reg in keep:
        if reg not in registries:
            continue
        entries = registries[reg]["entries"]
        trimmed[reg] = {k.split(":", 1)[1]: v["protocol_id"]
                        for k, v in entries.items()}
    json.dump(trimmed, open(os.path.join(args.out, "registries.json"), "w"),
              separators=(",", ":"), sort_keys=True)

    print(f"  states: {len(recs)}  blocks: {len(names)}")
    for fn in ["blocks.bin", "block_names.bin", "block_color.bin",
               "registries.json"]:
        print(f"  {fn}: {os.path.getsize(os.path.join(args.out, fn))} bytes")


if __name__ == "__main__":
    main()
