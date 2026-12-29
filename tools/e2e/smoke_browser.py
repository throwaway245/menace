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
                   sprite: !!skySpriteProgram, cloud: !!cloudProgram },
            glError: gl.getError(),
        })""")
        print("diagnostics:", diag)

        # night: moon phase + stars + torch/glowstone glow
        page.evaluate("() => { player.time = 13000; }")
        page.wait_for_timeout(1500)
        night_shot = OUT.format(name="night")
        page.screenshot(path=night_shot)
        print(f"night screenshot -> {night_shot}")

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
                diag["sky"]["clouds"], diag["sky"]["sprite"], diag["sky"]["cloud"]]):
        print("FAIL: atlas or sky extras missing", diag)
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
