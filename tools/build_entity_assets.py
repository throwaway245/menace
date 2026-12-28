#!/usr/bin/env python3
"""Extract entity and armor textures from an official Minecraft 1.20.1 client jar.

Usage:
    python3 tools/build_entity_assets.py /path/to/1.20.1.jar [output_dir]

Writes extracted PNGs into `web/assets/entity/` and `web/assets/armor/` by default.
These extracted assets are intended for local use only and should not be committed.
"""
import os
import sys
import zipfile

ENTITY_PREFIX = "assets/minecraft/textures/entity/"
ARMOR_PREFIX = "assets/minecraft/textures/models/armor/"

# Core entities we extract (path relative to ENTITY_PREFIX -> output name)
ENTITIES = {
    "player/wide/steve.png": "steve.png",
    "player/slim/alex.png": "alex.png",
    "zombie/zombie.png": "zombie.png",
    "zombie/husk.png": "husk.png",
    "zombie/drowned.png": "drowned.png",
    "skeleton/skeleton.png": "skeleton.png",
    "skeleton/stray.png": "stray.png",
    "skeleton/wither_skeleton.png": "wither_skeleton.png",
    "creeper/creeper.png": "creeper.png",
    "enderman/enderman.png": "enderman.png",
    "spider/spider.png": "spider.png",
    "pig/pig.png": "pig.png",
    "cow/cow.png": "cow.png",
    "sheep/sheep.png": "sheep.png",
    "chicken.png": "chicken.png",
    "villager/villager.png": "villager.png",
    "iron_golem/iron_golem.png": "iron_golem.png",
    "slime/slime.png": "slime.png",
    "wolf/wolf.png": "wolf.png",
}

def main():
    if len(sys.argv) < 2:
        print("usage: build_entity_assets.py <client.jar> [out_dir]", file=sys.stderr)
        sys.exit(2)
    jar_path = sys.argv[1]
    out_root = sys.argv[2] if len(sys.argv) >= 3 else os.path.join(
        os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "web", "assets"
    )
    ent_dir = os.path.join(out_root, "entity")
    arm_dir = os.path.join(out_root, "armor")
    os.makedirs(ent_dir, exist_ok=True)
    os.makedirs(arm_dir, exist_ok=True)

    ent_count = 0
    arm_count = 0
    with zipfile.ZipFile(jar_path, "r") as zf:
        names = set(zf.namelist())
        for rel, out_name in ENTITIES.items():
            full = ENTITY_PREFIX + rel
            if full in names:
                with open(os.path.join(ent_dir, out_name), "wb") as f:
                    f.write(zf.read(full))
                ent_count += 1
        for name in sorted(names):
            if name.startswith(ARMOR_PREFIX) and name.endswith(".png"):
                out_name = os.path.basename(name)
                with open(os.path.join(arm_dir, out_name), "wb") as f:
                    f.write(zf.read(name))
                arm_count += 1

    print(f"Extracted {ent_count} entity textures -> {ent_dir}")
    print(f"Extracted {arm_count} armor textures  -> {arm_dir}")

if __name__ == "__main__":
    main()
