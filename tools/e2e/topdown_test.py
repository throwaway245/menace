import time
from playwright.sync_api import sync_playwright

OUT = '/home/user/e2e'


def log(*a):
    print(*a, flush=True)


def chat(pg, msg):
    pg.evaluate("m => net.send({t:'chat', message:m})", msg)


def state(pg):
    return pg.evaluate("""() => {
        const s = net.lastState;
        if (!s) return null;
        return {
            pos: s.player.pos, task: s.player.task, detail: s.player.task_detail,
            notice: s.player.notice, seq: s.player.notice_seq,
            entities: (s.entities || []).map(e => ({id: e.id, kind: e.kind, pos: e.pos})),
        };
    }""")


def screen_of(pg, p):
    return pg.evaluate("""(p) => {
        const c = document.getElementById('gl');
        const r = c.getBoundingClientRect();
        const s = projectTopDown(topDownBasis(), p);
        if (!s) return null;
        return [r.left + s.x, r.top + s.y];
    }""", p)


def element_at(pg, xy):
    return pg.evaluate("""(xy) => {
        const e = document.elementFromPoint(xy[0], xy[1]);
        return e ? (e.id || e.tagName) : null;
    }""", xy)


def wait_task_done(pg, limit=40):
    t0 = time.time()
    while time.time() - t0 < limit:
        st = state(pg)
        if st and not st['task']:
            return st
        pg.wait_for_timeout(500)
    return state(pg)


with sync_playwright() as p:
    b = p.chromium.launch(args=['--use-gl=swiftshader', '--enable-webgl', '--ignore-gpu-blocklist', '--enable-unsafe-swiftshader'])
    pg = b.new_page(viewport={'width': 1100, 'height': 700})
    pg.goto('http://localhost:8080/?nolock=1&auto=1&rd=3', wait_until='load')
    pg.wait_for_function("typeof net !== 'undefined' && net.lastState", timeout=60000)
    pg.wait_for_timeout(2000)
    log('connected', state(pg)['pos'])

    # arena: grass floor at y=149, a stone wall, a chest, and a zombie with no AI
    for cmd in [
        '/difficulty easy',
        '/tp Menace 70 150 -10',
        '/fill 55 149 -25 85 149 5 minecraft:grass_block',
        '/fill 55 150 -25 85 160 5 minecraft:air',
        '/setblock 75 150 -10 minecraft:chest',
        '/fill 70 150 -6 70 151 -4 minecraft:stone',
        '/summon minecraft:zombie 64 150 -5 {NoAI:1b,Invulnerable:1b}',
    ]:
        chat(pg, cmd)
        pg.wait_for_timeout(1500)
    pg.wait_for_timeout(5000)
    log('arena ready', state(pg)['pos'])

    pg.keyboard.press('v')
    pg.wait_for_timeout(2500)
    pg.screenshot(path=f'{OUT}/shot0_topdown.png')
    log('top-down on:', pg.evaluate('topDown.on'))

    # 1) ground click just past the wall
    target = [62.5, 150.5, -14.5]
    xy = screen_of(pg, target)
    log('ground target', xy, element_at(pg, xy))
    pg.mouse.click(xy[0], xy[1])
    pg.wait_for_timeout(600)
    pg.screenshot(path=f'{OUT}/shot1_moving.png')
    log('after ground click:', wait_task_done(pg))

    # 2) the chest
    chest = [75.5, 150.5, -9.5]
    xy = screen_of(pg, chest)
    log('chest', xy, element_at(pg, xy))
    pg.mouse.click(xy[0], xy[1])
    pg.wait_for_timeout(800)
    log('after chest click (task):', wait_task_done(pg))
    pg.wait_for_timeout(1500)
    pg.screenshot(path=f'{OUT}/shot2_chest.png')
    log('after chest state:', state(pg))

    # 3) the zombie
    st = state(pg)
    zombie = next((e for e in st['entities'] if e['kind'] == 'zombie'), None)
    log('zombie', zombie)
    if zombie:
        zp = [zombie['pos'][0], zombie['pos'][1] + 0.9, zombie['pos'][2]]
        xy = screen_of(pg, zp)
        log('zombie screen', xy, element_at(pg, xy))
        pg.mouse.click(xy[0], xy[1])
        pg.wait_for_timeout(8000)
        pg.screenshot(path=f'{OUT}/shot3_attack.png')
        log('during attack:', state(pg))
        pg.evaluate("net.send({t:'cancel_order'})")
    b.close()
    log('DONE')
