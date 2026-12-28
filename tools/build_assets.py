#!/usr/bin/env python3
"""Build the browser client's art from an official Minecraft client jar.

    python3 tools/build_assets.py path/to/client.jar web/assets

Produces, under the output directory:

  atlas.png        512x512 block texture atlas, 16px tiles, 32 per row
  atlas.json       { "blocks": { "<name>": [top, side, bottom], ... }, ... }
  items.png        512x512 item icon atlas (textures/item/*.png)
  items.json       { "ids": [name or "" per item id], "tiles": { name: tile } }
  gui/*.png        HUD / menu sprite sheets copied from the jar
  font/ascii.png   the bitmap font
  entity/*.png     player and mob skins copied from the jar
  NOTICE           where the art comes from

Block faces are resolved the way the game does it: blockstate -> model ->
parent chain -> element faces. Foliage, grass and water pick up plains-biome
tints, the same colours the game uses for a plains biome. Only the first frame
of animated textures (water, lava, fire...) is used.

The art belongs to Mojang AB. This script only reads it from a jar you supply.
"""

import io
import json
import os
import sys
import zipfile

from PIL import Image

TILE = 16
COLS = 32
ATLAS = TILE * COLS  # 512
MAX_TILES = COLS * COLS  # 1024, matches the renderer's slot count

GRASS = 0x91BD59
FOLIAGE = 0x77AB2F
WATER = 0x3F76E4

# textures copied verbatim into the output (path inside the jar -> output path)
COPIES = {
    'assets/minecraft/textures/gui/widgets.png': 'gui/widgets.png',
    'assets/minecraft/textures/gui/icons.png': 'gui/icons.png',
    'assets/minecraft/textures/gui/options_background.png': 'gui/options_background.png',
    'assets/minecraft/textures/gui/title/minecraft.png': 'gui/title.png',
    'assets/minecraft/textures/gui/container/generic_54.png': 'gui/chest.png',
    'assets/minecraft/textures/gui/container/inventory.png': 'gui/inventory.png',
    'assets/minecraft/textures/gui/container/gui.png': 'gui/gui.png',
    'assets/minecraft/textures/font/ascii.png': 'font/ascii.png',
    'assets/minecraft/textures/entity/player/wide/steve.png': 'entity/steve.png',
    'assets/minecraft/textures/entity/zombie/zombie.png': 'entity/zombie.png',
    'assets/minecraft/textures/entity/pig/pig.png': 'entity/pig.png',
    'assets/minecraft/textures/entity/cow/cow.png': 'entity/cow.png',
    'assets/minecraft/textures/entity/sheep/sheep.png': 'entity/sheep.png',
    'assets/minecraft/textures/entity/skeleton/skeleton.png': 'entity/skeleton.png',
    'assets/minecraft/textures/entity/creeper/creeper.png': 'entity/creeper.png',
    'assets/minecraft/textures/entity/chicken.png': 'entity/chicken.png',
    'assets/minecraft/textures/entity/spider/spider.png': 'entity/spider.png',
    'assets/minecraft/textures/entity/chest/normal.png': 'entity/chest.png',
    'assets/minecraft/textures/environment/sun.png': 'environment/sun.png',
    'assets/minecraft/textures/environment/moon_phases.png': 'environment/moon_phases.png',
    'assets/minecraft/textures/environment/clouds.png': 'environment/clouds.png',
}


def tint_for(name):
    """Plains-biome colour for a block whose model face carries a tintindex."""
    if 'spruce' in name:
        return 0x619961
    if 'birch' in name:
        return 0x80A755
    if 'lily' in name:
        return 0x208030
    if 'leaves' in name or 'vine' in name:
        return FOLIAGE
    if 'water' in name or 'bubble' in name:
        return WATER
    return GRASS


class Jar:
    def __init__(self, path):
        self.zip = zipfile.ZipFile(path)
        self.names = set(self.zip.namelist())

    def has(self, path):
        return path in self.names

    def json(self, path):
        return json.loads(self.zip.read(path))

    def png(self, path):
        return Image.open(io.BytesIO(self.zip.read(path))).convert('RGBA')


def norm(ref):
    return ref.replace('minecraft:', '') if ref else ref


def model_chain(jar, ref):
    """The model and its parents, child first."""
    chain, seen = [], set()
    ref = norm(ref)
    while ref and ref not in seen:
        seen.add(ref)
        path = f'assets/minecraft/models/{ref}.json'
        if not jar.has(path):
            break
        model = jar.json(path)
        chain.append(model)
        ref = norm(model.get('parent'))
    return chain


def resolve(textures, ref):
    hops = 0
    while ref and ref.startswith('#') and hops < 12:
        ref = textures.get(ref[1:])
        hops += 1
    if not ref or ref.startswith('#'):
        return None
    return norm(ref)


def model_faces(jar, ref):
    """Map direction -> (texture path, tinted?) for one model."""
    chain = model_chain(jar, ref)
    if not chain:
        return None, {}
    textures = {}
    for model in reversed(chain):
        textures.update(model.get('textures', {}))
    elements = next((m['elements'] for m in chain if 'elements' in m), None)
    faces = {}
    if elements:
        for element in elements:
            for direction, face in element.get('faces', {}).items():
                if direction in faces:
                    continue
                tex = resolve(textures, face.get('texture'))
                if tex:
                    faces[direction] = (tex, 'tintindex' in face)
    else:
        for key in ('all', 'texture', 'cross', 'plant', 'particle'):
            tex = resolve(textures, textures.get(key))
            if tex:
                for direction in ('up', 'down', 'north', 'south', 'east', 'west'):
                    faces[direction] = (tex, False)
                break
    return textures, faces


def block_model(jar, name):
    """The model a block uses in its default state, or None."""
    path = f'assets/minecraft/blockstates/{name}.json'
    if jar.has(path):
        state = jar.json(path)
        if 'variants' in state:
            variants = state['variants']
            key = '' if '' in variants else (sorted(variants)[0] if variants else None)
            if key is not None:
                entry = variants[key]
                entry = entry[0] if isinstance(entry, list) else entry
                return norm(entry.get('model'))
        if 'multipart' in state and state['multipart']:
            apply = state['multipart'][0].get('apply', {})
            apply = apply[0] if isinstance(apply, list) else apply
            return norm(apply.get('model'))
    candidate = f'block/{name}'
    if jar.has(f'assets/minecraft/models/{candidate}.json'):
        return candidate
    return None


class Atlas:
    def __init__(self, jar):
        self.jar = jar
        self.image = Image.new('RGBA', (ATLAS, ATLAS), (0, 0, 0, 0))
        self.index = {}
        self.count = 0
        self.source_cache = {}
        self.missing = self.put_missing()

    def put_missing(self):
        # the game's "missing texture": magenta and black checker
        tile = Image.new('RGBA', (TILE, TILE))
        for y in range(TILE):
            for x in range(TILE):
                on = ((x // 8) + (y // 8)) % 2 == 0
                tile.putpixel((x, y), (248, 0, 248, 255) if on else (0, 0, 0, 255))
        return self.store(tile)

    def store(self, tile):
        index = self.count
        if index >= MAX_TILES:
            raise SystemExit('atlas is full; raise COLS')
        self.count += 1
        self.image.paste(tile, ((index % COLS) * TILE, (index // COLS) * TILE))
        return index

    def source(self, path):
        if path not in self.source_cache:
            img = self.jar.png(f'assets/minecraft/textures/{path}.png')
            if img.height > img.width:  # animation strip: first frame only
                img = img.crop((0, 0, img.width, img.width))
            if img.size != (TILE, TILE):
                img = img.resize((TILE, TILE), Image.NEAREST)
            self.source_cache[path] = img
        return self.source_cache[path]

    def tile(self, base, overlay, tint):
        """Index of the tile for a texture, with optional overlay and tint."""
        key = (base, overlay, tint)
        if key in self.index:
            return self.index[key]
        img = self.source(base).copy()
        if tint is not None:
            img = tint_image(img, tint)
        if overlay and self.jar.has(f'assets/minecraft/textures/{overlay}.png'):
            over = self.source(overlay)
            if tint is not None:
                over = tint_image(over, tint)
            img = Image.alpha_composite(img, over)
        index = self.store(img)
        self.index[key] = index
        return index


def tint_image(img, colour):
    r, g, b = (colour >> 16) & 255, (colour >> 8) & 255, colour & 255
    out = img.copy()
    px = out.load()
    for y in range(out.height):
        for x in range(out.width):
            pr, pg, pb, pa = px[x, y]
            px[x, y] = (pr * r // 255, pg * g // 255, pb * b // 255, pa)
    return out


def face_textures(jar, name):
    """(top, side, bottom) texture paths and tint flags for a block name."""
    model = block_model(jar, name)
    if model is None:
        for fallback in (f'{name}_still', name):
            if jar.has(f'assets/minecraft/textures/block/{fallback}.png'):
                tex = f'block/{fallback}'
                return (tex, False), (tex, False), (tex, False), None
        return None
    textures, faces = model_faces(jar, model)
    if not faces:
        return None

    def pick(*dirs):
        for d in dirs:
            if d in faces:
                return faces[d]
        return next(iter(faces.values()))

    top = pick('up', 'north', 'south', 'east', 'west', 'down')
    bottom = pick('down', 'north', 'south', 'east', 'west', 'up')
    side = pick('north', 'south', 'east', 'west', 'up', 'down')
    overlay = textures.get('overlay')
    return top, side, bottom, norm(overlay) if overlay else None


def block_names(jar):
    names = set()
    prefix = 'assets/minecraft/blockstates/'
    for path in jar.names:
        if path.startswith(prefix) and path.endswith('.json'):
            names.add(path[len(prefix):-5])
    names.update({'water', 'lava'})
    return sorted(names)


REGISTRIES = os.path.join(os.path.dirname(os.path.abspath(__file__)), '..', 'assets', 'registries.json')


def build_items(jar, out_dir):
    """Pack item icons, and write the item id -> name table the client needs."""
    prefix = 'assets/minecraft/textures/item/'
    names = sorted(p[len(prefix):-4] for p in jar.names
                   if p.startswith(prefix) and p.endswith('.png') and '/' not in p[len(prefix):])
    atlas = Image.new('RGBA', (ATLAS, ATLAS), (0, 0, 0, 0))
    tiles = {}
    for name in names:
        if len(tiles) >= MAX_TILES:
            break
        img = jar.png(f'{prefix}{name}.png')
        if img.height > img.width:  # animation strip: first frame only
            img = img.crop((0, 0, img.width, img.width))
        if img.size != (TILE, TILE):
            img = img.resize((TILE, TILE), Image.NEAREST)
        index = len(tiles)
        atlas.paste(img, ((index % COLS) * TILE, (index // COLS) * TILE))
        tiles[name] = index
    atlas.save(os.path.join(out_dir, 'items.png'), optimize=True)

    with open(REGISTRIES) as f:
        registry = json.load(f)['minecraft:item']
    ids = [''] * (max(registry.values()) + 1)
    for name, item_id in registry.items():
        ids[item_id] = name
    with open(os.path.join(out_dir, 'items.json'), 'w') as f:
        json.dump({'size': ATLAS, 'tile': TILE, 'cols': COLS, 'ids': ids, 'tiles': tiles},
                  f, separators=(',', ':'))
    print(f'{len(tiles)} item icons, {len(ids)} item ids')


def build(jar_path, out_dir):
    jar = Jar(jar_path)
    atlas = Atlas(jar)
    blocks = {}
    skipped = []

    for name in block_names(jar):
        resolved = face_textures(jar, name)
        if resolved is None:
            skipped.append(name)
            continue
        (top_tex, top_tint), (side_tex, side_tint), (bot_tex, bot_tint), overlay = resolved

        def slot(tex, tinted, is_side=False):
            if tex is None:
                return atlas.missing
            tint = tint_for(name) if (tinted or name in ('water', 'lava')) else None
            return atlas.tile(tex, overlay if is_side else None, tint)

        blocks[name] = [slot(top_tex, top_tint), slot(side_tex, side_tint, True), slot(bot_tex, bot_tint)]

    os.makedirs(os.path.join(out_dir, 'gui'), exist_ok=True)
    os.makedirs(os.path.join(out_dir, 'font'), exist_ok=True)
    os.makedirs(os.path.join(out_dir, 'entity'), exist_ok=True)
    os.makedirs(os.path.join(out_dir, 'environment'), exist_ok=True)
    atlas.image.save(os.path.join(out_dir, 'atlas.png'), optimize=True)
    with open(os.path.join(out_dir, 'atlas.json'), 'w') as f:
        json.dump({'size': ATLAS, 'tile': TILE, 'cols': COLS, 'missing': atlas.missing,
                   'tiles': atlas.count, 'blocks': blocks}, f, separators=(',', ':'))

    build_items(jar, out_dir)

    copied = 0
    for src, dst in COPIES.items():
        if jar.has(src):
            with open(os.path.join(out_dir, dst), 'wb') as f:
                f.write(jar.zip.read(src))
            copied += 1

    with open(os.path.join(out_dir, 'NOTICE'), 'w') as f:
        f.write('Textures and GUI graphics in this directory are extracted from the\n'
                'Minecraft 1.20.1 client by tools/build_assets.py. They belong to Mojang AB.\n')

    print(f'{len(blocks)} block names -> {atlas.count} tiles, {copied} sprite sheets copied')
    if skipped:
        print('no model for:', ', '.join(skipped[:40]), '...' if len(skipped) > 40 else '')


if __name__ == '__main__':
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    build(sys.argv[1], sys.argv[2])
