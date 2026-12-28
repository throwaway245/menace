import json, os, time, websocket
ws = websocket.create_connection('ws://localhost:8080/ws', timeout=2)
def send(o): ws.send(json.dumps(o))
def pump(sec):
    end = time.time() + sec; st = None
    while time.time() < end:
        try: m = ws.recv()
        except websocket.WebSocketTimeoutException: continue
        if isinstance(m, str):
            d = json.loads(m)
            if d.get('t') == 'state': st = d
    return st
def paper(cmd):
    with open(os.environ.get('PAPER_CMD', '/home/user/paper/cmd.txt'), 'a') as f: f.write(cmd + '\n')
paper('tp Menace 70 150 -10')
paper('kill @e[type=zombie]')
paper('summon minecraft:zombie 64 150 -5 {NoAI:1b,Health:20f}')
st = pump(6)
z = next((e for e in st['entities'] if e['kind'] == 'zombie'), None)
print('zombie', z, flush=True)
send({'t': 'order', 'kind': 'attack', 'id': z['id']})
st = pump(10)
print('task', st['player']['task'], st['player']['task_detail'], 'pos', st['player']['pos'], flush=True)
paper('data get entity @e[type=zombie,limit=1] Health')
pump(3)
