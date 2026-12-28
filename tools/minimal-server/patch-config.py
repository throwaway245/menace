"""Patch Paper's generated config for the minimal world. Run once after the first start.

Sets per-world spawn limits to 0 (no natural mob spawning) and stops keeping
spawn chunks loaded. Mobs summoned with /summon are still tracked.
"""
import re
import sys
from pathlib import Path

path = Path(sys.argv[1] if len(sys.argv) > 1 else "config/paper-world-defaults.yml")
text = path.read_text()
text, n = re.subn(
    r"(spawn-limits:\n)((?:      \w+: -?\d+\n)+)",
    lambda m: m.group(1)
    + "".join(f"      {k}: 0\n" for k in
              ["ambient", "axolotls", "creature", "monster",
               "underground_water_creature", "water_ambient", "water_creature"]),
    text,
)
text = text.replace("  keep-spawn-loaded: true\n  keep-spawn-loaded-range: 4",
                    "  keep-spawn-loaded: false\n  keep-spawn-loaded-range: 0")
path.write_text(text)
print(f"patched {path}: spawn-limits blocks={n}")
