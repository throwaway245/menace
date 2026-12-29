#!/usr/bin/env python3
"""Aerial look at the pond in daylight (water, sand ring, torches)."""
import sys
from playwright.sync_api import sync_playwright

PORT = int(sys.argv[1]) if len(sys.argv) > 1 else 8080

with sync_playwright() as p:
    browser = p.chromium.launch(headless=True, args=[
        "--use-gl=angle", "--use-angle=swiftshader", "--enable-unsafe-swiftshader",
    ])
    page = browser.new_page(viewport={"width": 1280, "height": 720})
    page.on("pageerror", lambda e: print("pageerror:", e))
    page.goto(f"http://127.0.0.1:{PORT}/", wait_until="domcontentloaded")
    page.click("#play")
    page.wait_for_function("() => typeof meshes !== 'undefined' && meshes.size >= 9",
                           timeout=20000)
    page.wait_for_timeout(6000)  # state stream done, atlas ready
    page.evaluate("""() => {
      player.pos = { x: 21.5, y: 74.0, z: 19.5 };
      player.eye = { x: 21.5, y: 75.6, z: 19.5 };
      view.yaw = 0;      // north
      view.pitch = 72;   // positive pitch looks down (Minecraft convention)
    }""")
    page.wait_for_timeout(1500)
    page.screenshot(path="/home/user/round3-smoke-pond.png")
    print("pond screenshot -> /home/user/round3-smoke-pond.png")
    browser.close()
