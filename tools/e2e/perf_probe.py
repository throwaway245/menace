#!/usr/bin/env python3
"""FPS + hotspot profiler for the web viewer (software WebGL).

Boots the fake gateway's world in headless Chromium and reports:
  - steady-state FPS over a few seconds of rAF
  - self-time of the hot functions (wrapped in the page)
  - the mesh/light hitch when teleporting into unmeshed terrain
  - JS heap growth (GC pressure proxy)

Usage:  python3 tools/e2e/perf_probe.py [port] [label]
"""
import sys
import time

from playwright.sync_api import sync_playwright

PORT = int(sys.argv[1]) if len(sys.argv) > 1 else 8080
LABEL = sys.argv[2] if len(sys.argv) > 2 else "baseline"

WRAP = """() => {
  window.__prof = {};
  const wrap = (name) => {
    const orig = self[name];
    if (typeof orig !== 'function') return;
    self[name] = function (...a) {
      const t0 = performance.now();
      const r = orig.apply(this, a);
      const d = performance.now() - t0;
      const e = window.__prof[name] || (window.__prof[name] = { n: 0, ms: 0, max: 0 });
      e.n++; e.ms += d; if (d > e.max) e.max = d;
      return r;
    };
  };
  ['computeLight', 'meshChunk', 'buildMesh', 'upload', 'decodeSection',
   'drawEntities', 'drawHand', 'drawCracks', 'blockAt', 'raycast',
   'updateDebug', 'drawBlockOutline'].forEach(wrap);
}"""


def run():
    with sync_playwright() as p:
        browser = p.chromium.launch(headless=True, args=[
            "--use-gl=angle", "--use-angle=swiftshader", "--enable-unsafe-swiftshader",
        ])
        page = browser.new_page(viewport={"width": 960, "height": 540})
        errs = []
        page.on("pageerror", lambda e: errs.append(str(e)))
        page.goto(f"http://127.0.0.1:{PORT}/", wait_until="domcontentloaded")
        page.click("#play")
        page.wait_for_function("() => typeof meshes !== 'undefined' && meshes.size >= 30",
                               timeout=30000)
        page.wait_for_timeout(6500)  # let the state stream stop, atlas settle

        page.evaluate(WRAP)

        # ---- steady-state FPS
        fps = page.evaluate("""() => new Promise((res) => {
          let frames = 0;
          const t0 = performance.now();
          const tick = () => {
            frames++;
            if (performance.now() - t0 < 3000) requestAnimationFrame(tick);
            else res(frames / ((performance.now() - t0) / 1000));
          };
          requestAnimationFrame(tick);
        })""")
        prof1 = page.evaluate("() => window.__prof")
        heap1 = page.evaluate("() => performance.memory ? performance.memory.usedJSHeapSize : 0")

        # ---- teleport into fresh terrain: the load-path hitch
        page.evaluate("""() => {
          window.__meshQueueStart = performance.now();
          player.pos = { x: 40.5, y: 68.0, z: 40.5 };
          player.eye = { x: 40.5, y: 69.6, z: 40.5 };
        }""")
        page.wait_for_function(
            "() => world.meshQueue.length === 0 && world.queued.size === 0",
            timeout=20000)
        drain_ms = page.evaluate(
            "() => performance.now() - window.__meshQueueStart")

        # ---- second steady window (post-load, walking-light state)
        fps2 = page.evaluate("""() => new Promise((res) => {
          let frames = 0;
          const t0 = performance.now();
          const tick = () => {
            frames++;
            if (performance.now() - t0 < 3000) requestAnimationFrame(tick);
            else res(frames / ((performance.now() - t0) / 1000));
          };
          requestAnimationFrame(tick);
        })""")
        prof2 = page.evaluate("() => window.__prof")
        heap2 = page.evaluate("() => performance.memory ? performance.memory.usedJSHeapSize : 0")

        browser.close()

    print(f"===== {LABEL} =====")
    print(f"steady FPS (idle):  {fps:.1f}")
    print(f"steady FPS (after teleport): {fps2:.1f}")
    print(f"mesh drain after teleport: {drain_ms:.0f} ms")
    print(f"heap: {heap1/1e6:.1f} MB -> {heap2/1e6:.1f} MB")
    print(f"pageerrors: {errs[:3] if errs else 'none'}")
    print("--- hot functions (whole session) ---")
    merged = {}
    for src_ in (prof1, prof2):
        for name, e in src_.items():
            m = merged.setdefault(name, {"n": 0, "ms": 0.0, "max": 0.0})
            m["n"] += e["n"]
            m["ms"] += e["ms"]
            m["max"] = max(m["max"], e["max"])
    for name, e in sorted(merged.items(), key=lambda kv: -kv[1]["ms"]):
        print(f"  {name:18s} n={e['n']:6d}  total={e['ms']:9.1f} ms  "
              f"avg={e['ms']/max(1,e['n']):7.3f} ms  max={e['max']:7.3f} ms")
    return fps


if __name__ == "__main__":
    run()
