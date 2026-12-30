"""Drive the menace web viewer over headless Chromium and take screenshots.

Captured the live third-party screenshots in docs/screenshot-knight-*.png.
Run menace with the viewer first, e.g.

    cargo run -p menace -- --server play.knightnw.com --username NAME \
        --join "login PASS" --view-distance 8

then `python3 tools/capture.py` (playwright + chromium required).  Edit the
SHOTS table to reposition; every value is world coordinates + degrees.

Overrides that make captures work (all verified against web/app.js):
  - view.yaw / view.pitch are DEGREES and the render loop re-assigns view.eye
    every frame, so the drone camera is an accessor with a no-op setter;
  - forwardVector = [-sin(yaw)*cos(p), -sin(p), cos(yaw)*cos(p)]
    => POSITIVE pitch looks DOWN; yaw 0 = +z (south), 90 = -x (west);
  - drawHand() renders the held hotbar item as a screen-space cube lit by the
    light at the eye — under a roof that is ~0 and the "hand" shows up as the
    famous black monolith.  Disabled here; enable entities' full-bright for
    the same reason (menace does not track light packets).
"""
import math
import os
import time
from playwright.sync_api import sync_playwright

VIEWER_URL = "http://127.0.0.1:8080"
OUT_DIR = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "docs")
OVR = """
() => {
  Object.defineProperty(view,'eye',{get:()=>window.__cam||[0,-100,0],set:()=>{},configurable:true});
  window.__pose=(cx,cy,cz,yawDeg,pitchDeg,fovDeg)=>{  // DEGREES, +pitch = down
    window.__cam=[cx,cy,cz];
    view.localUntil=performance.now()+120000;
    view.yaw=yawDeg; view.pitch=pitchDeg; view.fov=fovDeg;
  };
  drawHand = function() {};               // hide held-item view model
  entityLightCached = (entity, day) => [1, 1, 1];  // full-bright entities
  window.computeDayNight=()=>({day:1,night:0,uSun:[0.75,0.62,0.1],
    uMoon:[0,1,0],fog:[0.62,0.75,0.92],light:[1,0.98,0.97]});
}
"""

def aim(ex, ey, ez, tx, ty, tz):
    dx, dy, dz = tx - ex, ty - ey, tz - ez
    yaw = math.degrees(math.atan2(-dx, dz))
    pitch = math.degrees(math.atan2(-dy, math.hypot(dx, dz)))  # +down
    return yaw, pitch

SHOTS = [
    # name            eye                     target                  fov
    ("final_wide",    (0.5, 85.0, 14.0),  (0.5, 81.0, -18.0),   55),
    ("final_portrait",(7.5, 83.2, -8.0),  (9.5, 81.3, -17.0),   30),
    ("final_hero",    (-9.0, 82.6, 9.5),  (-2.0, 81.0, 2.0),    60),
]

with sync_playwright() as p:
    b = p.chromium.launch(args=["--use-gl=angle","--use-angle=swiftshader","--enable-unsafe-swiftshader"])
    pg = b.new_page(viewport={"width":1600,"height":900})
    pg.goto(VIEWER_URL, wait_until="networkidle")
    pg.click("#play")
    for _ in range(60):
        time.sleep(1)
        if pg.evaluate("view ? meshes.size : 0") >= 60: break
    print("meshes:", pg.evaluate("meshes.size"))
    pg.evaluate(OVR)
    for name, eye, tgt, fov in SHOTS:
        yaw, pitch = aim(*eye, *tgt)
        pg.evaluate(f"__pose({eye[0]},{eye[1]},{eye[2]},{yaw:.2f},{pitch:.2f},{fov})")
        time.sleep(2.2)
        pg.screenshot(path=os.path.join(OUT_DIR, f"capture-{name}.png"), timeout=15000)
        print("shot", name, f"yaw={yaw:.1f} pitch={pitch:.1f}")
    b.close()
print("done")
