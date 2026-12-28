import json
import math
import time

import websocket

URL = 'ws://localhost:8080/ws'
ws = websocket.create_connection(URL, timeout=2)
last = {'state': None, 'events': []}


def log(*a):
    print(*a, flush=True)


def pump(seconds):
    """Read messages for a while, keeping the latest state."""
    end = time.time() + seconds
    while time.time() < end:
        try:
            msg = ws.recv()
        except websocket.WebSocketTimeoutException:
            continue
        except Exception as e:  # noqa
            log('recv error', e)
            break
        if isinstance(msg, str):
            try:
                data = json.loads(msg)
            except ValueError:
                continue
            if data.get('t') == 'state':
                last['state'] = data
            elif data.get('t') == 'event':
                last['events'].append(data)


def send(obj):
    ws.send(json.dumps(obj))


def player():
    return last['state']['player']


def pos():
    return player()['pos']


def dist2(a, b):
    return math.hypot(a[0] - b[0], a[2] - b[2])


def wait_idle(limit):
    t0 = time.time()
    while time.time() - t0 < limit:
        pump(0.5)
        if not player().get('task'):
            return True
    return False


def chat(cmd):
    send({'t': 'chat', 'message': cmd})
    pump(1.2)


pump(3)
log('connected at', pos() if last['state'] else 'no state yet')

# arena: grass floor at y=149, stone wall at x=70, chest at (75,150,-10), a zombie that stays put
for cmd in [
    '/difficulty easy',
    '/fill 55 149 -25 85 149 5 minecraft:grass_block',
    '/fill 55 150 -25 85 160 5 minecraft:air',
    '/tp Menace 70 150 -10',
    '/setblock 75 150 -10 minecraft:chest',
    '/fill 70 150 -6 70 151 -4 minecraft:stone',
    '/kill @e[type=zombie]',
    '/summon minecraft:zombie 64 150 -5 {NoAI:1b,Invulnerable:1b}',
]:
    chat(cmd)
pump(8)
log('arena ready at', pos())

# A) move: a spot just past the wall
send({'t': 'order', 'kind': 'move', 'x': 62, 'y': 150, 'z': -14})
pump(0.5)
log('A) task:', player().get('task'), player().get('task_detail'))
ok = wait_idle(40)
log('A) done=%s pos=%s notice=%r' % (ok, pos(), player().get('notice')))

# B) move around the wall to the far side (path must detour)
send({'t': 'order', 'kind': 'move', 'x': 72, 'y': 150, 'z': -5})
ok = wait_idle(40)
log('B) done=%s pos=%s notice=%r' % (ok, pos(), player().get('notice')))

# C) use the chest
send({'t': 'order', 'kind': 'use', 'x': 75, 'y': 150, 'z': -10})
ok = wait_idle(40)
pump(1)
log('C) done=%s pos=%s notice=%r seq=%s' % (ok, pos(), player().get('notice'), player().get('notice_seq')))

# D) move into the wall: should report no path
send({'t': 'order', 'kind': 'move', 'x': 70, 'y': 150, 'z': -5})
ok = wait_idle(20)
pump(0.5)
log('D) done=%s notice=%r' % (ok, player().get('notice')))

# E) attack the zombie
def near_zombie():
    zs = [e for e in last['state'].get('entities', []) if e.get('kind') == 'zombie']
    return min(zs, key=lambda e: (e['pos'][0]-64)**2 + (e['pos'][2]+5)**2, default=None)
for _ in range(20):
    pump(0.5)
    if near_zombie() is not None and abs(near_zombie()['pos'][0]-64) < 4:
        break
zombies = [e for e in last['state'].get('entities', []) if e.get('kind') == 'zombie']
log('DBG count', len(last['state'].get('entities', [])), 'kinds', sorted(set(e['kind'] for e in last['state'].get('entities', []))))
zombie = min(zombies, key=lambda e: (e['pos'][0]-64)**2 + (e['pos'][2]+5)**2, default=None)
log('zombie:', zombie and (zombie['id'], zombie['pos']))
if zombie:
    send({'t': 'order', 'kind': 'attack', 'id': zombie['id']})
    pump(1)
    log('E) task:', player().get('task'), player().get('task_detail'))
    pump(8)
    zp = zombie['pos']
    log('E) after 8s pos=%s dist_to_zombie=%.2f task=%s notice=%r' % (
        pos(), dist2(pos(), zp), player().get('task'), player().get('notice')))
    send({'t': 'cancel_order'})
    pump(1)
    log('E) after cancel task=%r' % player().get('task'))

log('notices seen:', [e for e in last['events']][:3])
ws.close()
log('DONE')
