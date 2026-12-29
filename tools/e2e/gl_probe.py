#!/usr/bin/env python3
"""One-off probe: wrap GL calls in the page, catch which one raises GL errors."""
import sys
import time

from playwright.sync_api import sync_playwright

PORT = int(sys.argv[1]) if len(sys.argv) > 1 else 8080
URL = f"http://127.0.0.1:{PORT}/"

messages = []

with sync_playwright() as p:
    browser = p.chromium.launch(headless=True, args=[
        "--use-gl=angle", "--use-angle=swiftshader", "--enable-unsafe-swiftshader",
    ])
    page = browser.new_page(viewport={"width": 1280, "height": 720})
    page.on("console", lambda m: messages.append(f"{m.type}: {m.text}"))
    page.on("pageerror", lambda e: messages.append(f"pageerror: {e}"))
    page.goto(URL, wait_until="domcontentloaded")
    page.click("#play")
    page.wait_for_function("() => typeof meshes !== 'undefined' && meshes.size >= 9",
                           timeout=20000)
    page.evaluate("""() => {
      const origGet = gl.getError.bind(gl);
      window.__glerrs = [];
      const seen = new Set();
      for (const name of Object.getOwnPropertyNames(Object.getPrototypeOf(gl))) {
        if (typeof gl[name] !== 'function') continue;
        const orig = gl[name].bind(gl);
        gl[name] = function (...a) {
          const r = orig(...a);
          const e = origGet();
          if (e !== 0 && !seen.has(name)) {
            seen.add(name);
            window.__glerrs.push({ f: name, e, args: JSON.stringify(a).slice(0, 160) });
          }
          return r;
        };
      }
    }""")
    page.wait_for_timeout(2500)
    errs = page.evaluate("() => window.__glerrs.slice(0, 40)")
    for e in errs:
        print(e["f"], hex(e["e"]), e["args"])
    print("total errors:", page.evaluate("() => window.__glerrs.length"))
    browser.close()
