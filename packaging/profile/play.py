# plays board.rec to whoever calls, at its own times; then holds the line. port, rec, seconds[, speed[, hold]]
# A runner's service may have its timers coalesced, so a sleep can wake 10 to 30 ms late and the board's 120 frames a second
# would come in bursts: a wait shorter than 50 ms is spun instead. Every 5 s it says how late the packets went.
import random,socket,struct,sys,time
s=socket.socket(); s.setsockopt(socket.SOL_SOCKET,socket.SO_REUSEADDR,1); s.bind(('127.0.0.1',int(sys.argv[1]))); s.listen(1)
d=open(sys.argv[2],'rb').read(); c,_=s.accept(); c.setsockopt(socket.IPPROTO_TCP,socket.TCP_NODELAY,1)
t0=time.perf_counter(); i=0
skip=int(sys.argv[3])*1000  # start the clock here: everything before goes at once
speed=float(sys.argv[4]) if len(sys.argv)>4 else 1.0  # 0.5: the board's 120 frames a second as 60
hold=float(sys.argv[5]) if len(sys.argv)>5 else 15
# the line's jitter, "low-high" in ms: each packet is so much later than it was sent (seeded), and none passes another
jit=[float(x) for x in sys.argv[6].split('-')] if len(sys.argv)>6 and sys.argv[6] else None
rng=random.Random(1221); before=0
late=[]; told=t0
while i+8<=len(d):
    m,n=struct.unpack('<II',d[i:i+8]); due=t0+max(m-skip,0)/1000/speed
    if jit and m>=skip: due=before=max(before,due+rng.uniform(*jit)/1000)
    while True:
        w=due-time.perf_counter()
        if w<=0: break
        if w>0.05: time.sleep(w-0.05)
    c.sendall(d[i+8:i+8+n]); i+=8+n
    now=time.perf_counter()
    if m>=skip: late.append((now-due)*1000)
    if now-told>=5 and late:
        l=sorted(late); print(f'play: {len(l)} packets in {now-told:.1f} s, late mean {sum(l)/len(l):.2f} ms, 95% {l[int(len(l)*.95)]:.2f}, max {l[-1]:.2f}',flush=True)
        late=[]; told=now
print('played',flush=True); time.sleep(hold)
