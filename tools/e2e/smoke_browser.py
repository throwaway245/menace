#!/usr/bin/env python3
"""Browser smoke test for the web viewer against tools/e2e/fake_gateway.py.

Boots headless Chromium with software WebGL, loads the page, waits for the
synthetic world to mesh, then takes day / night / underwater screenshots and
reports console errors.

Usage:
  python3 tools/e2e/fake_gateway.py 8080 &        # the fake gateway
  python3 tools/e2e/smoke_browser.py 8080         # this script
"""

import sys
import time

from playwright.sync_api import sync_playwright

PORT = int(sys.argv[1]) if len(sys.argv) > 1 else 8080
URL = f"http://127.0.0.1:{PORT}/"
OUT = "/home/user/round3-smoke-{name}.png"


def main() -> int:
    problems = []
    with sync_playwright() as p:
        browser = p.chromium.launch(headless=True, args=[
            "--use-gl=angle", "--use-angle=swiftshader",
            "--enable-unsafe-swiftshader",
        ])
        page = browser.new_page(viewport={"width": 1280, "height": 720})
        page.on("pageerror", lambda e: problems.append(f"pageerror: {e}"))
        page.on("console", lambda m: problems.append(m.text)
                if m.type == "error" else None)
        page.goto(URL, wait_until="domcontentloaded")

        # dismiss the start screen so the world is visible
        page.click("#play")
        page.wait_for_timeout(300)

        # wait for the fake world to arrive and mesh
        page.wait_for_function("() => typeof meshes !== 'undefined' && meshes.size >= 9",
                               timeout=20000)
        page.wait_for_timeout(3500)  # atlas load, entity textures, a few frames
        # let the gateway's state stream finish so our mutations below stick
        page.wait_for_timeout(2500)

        day_shot = OUT.format(name="day")
        page.screenshot(path=day_shot)
        print(f"day screenshot -> {day_shot}")

        # WebGL sanity straight from the page's own context
        # held-item extruded sprite: select a slot holding the torch
        # (non-block in the fake world) and check the held label shows
        held = page.evaluate("""() => {
            selectSlot(1);
            updateHotbar();
            checkHeldName();
            return {
                heldLabel: document.getElementById('held-name').textContent,
                heldVisible: document.getElementById('held-name').classList.contains('show'),
                invLen: player.inventory.length,
            };
        }""")
        print("held/inventory:", held)
        page.wait_for_timeout(400)
        held_shot = OUT.format(name="held")
        page.screenshot(path=held_shot)
        print(f"held-item screenshot -> {held_shot}")

        # inventory screen (E): panel visible, slots painted
        page.keyboard.press("KeyE")
        page.wait_for_timeout(500)
        inv_state = page.evaluate("""() => {
            const slots = [...document.querySelectorAll('#inventory .inv-slot')];
            const painted = slots.filter((el) => {
                const c = el.querySelector('canvas');
                if (!c) return false;
                const d = c.getContext('2d').getImageData(0, 0, 32, 32).data;
                for (let i = 3; i < d.length; i += 4) if (d[i] > 20) return true;
                return false;
            });
            return {
                open: !document.getElementById('inventory').hidden,
                slots: slots.length,
                painted: painted.length,
                cursorHidden: document.getElementById('cursor-stack').hidden,
            };
        }""")
        print("inventory:", inv_state)
        inv_shot = OUT.format(name="inventory")
        page.screenshot(path=inv_shot)
        print(f"inventory screenshot -> {inv_shot}")
        page.keyboard.press("KeyE")
        page.wait_for_timeout(300)

        diag = page.evaluate("""() => ({
            meshes: meshes.size,
            tris: [...meshes.values()].reduce((n, m) => n
                + (m.solid ? m.solid.count / 3 : 0)
                + (m.cutout ? m.cutout.count / 3 : 0)
                + (m.trans ? m.trans.count / 3 : 0), 0),
            entities: player.entities.length,
            time: player.time,
            atlas: !!atlasTexture,
            sky: { sun: !!skyTextures.sun, moon: !!skyTextures.moon,
                   clouds: !!skyTextures.clouds,
                   sprite: !!skySpriteProgram, cloud: !!cloudProgram,
                   stars: !!starProgram },
            glError: gl.getError(),
        })""")
        print("diagnostics:", diag)

        # night: moon phase + stars + torch/glowstone glow
        page.evaluate("() => { player.time = 13000; }")
        page.wait_for_timeout(1500)
        night_shot = OUT.format(name="night")
        page.screenshot(path=night_shot)
        print(f"night screenshot -> {night_shot}")
        if held["heldLabel"].lower() != "torch":
            print("FAIL: held item name not shown in HUD:", held)
            return 1

        # underwater: dive into the pond and check the fog
        page.evaluate("""() => {
            player.pos = { x: 21.5, y: 61.0, z: 19.5 };
            player.eye = { x: 21.5, y: 62.3, z: 19.5 };
        }""")
        page.wait_for_timeout(1200)
        uw_shot = OUT.format(name="underwater")
        page.screenshot(path=uw_shot)
        print(f"underwater screenshot -> {uw_shot}")

        browser.close()

    real_problems = [x for x in problems
                     if "favicon" not in x and "websocket" not in x.lower()]
    if real_problems:
        print("CONSOLE PROBLEMS:")
        for x in real_problems:
            print("  -", x)
    if diag["glError"] != 0:
        print(f"FAIL: WebGL error {diag['glError']}")
        return 1
    if not all([diag["atlas"], diag["sky"]["sun"], diag["sky"]["moon"],
                diag["sky"]["clouds"], diag["sky"]["sprite"], diag["sky"]["cloud"],
                diag["sky"]["stars"]]):
        print("FAIL: atlas or sky extras missing", diag)
        return 1
    if not inv_state["open"] or inv_state["slots"] < 40 or inv_state["painted"] < 5:
        print("FAIL: inventory screen broken", inv_state)
        return 1
    if diag["tris"] < 100:
        print("FAIL: world did not mesh", diag)
        return 1
    if real_problems:
        return 1
    print("SMOKE OK")
    return 0


if __name__ == "__main__":
    sys.exit(main())
