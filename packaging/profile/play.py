# plays board.rec to whoever calls, at its own times; then holds the line. port, rec, seconds
import socket,struct,sys,time
s=socket.socket(); s.setsockopt(socket.SOL_SOCKET,socket.SO_REUSEADDR,1); s.bind(('127.0.0.1',int(sys.argv[1]))); s.listen(1)
d=open(sys.argv[2],'rb').read(); c,_=s.accept(); c.setsockopt(socket.IPPROTO_TCP,socket.TCP_NODELAY,1); t0=time.time(); i=0
skip=int(sys.argv[3])*1000  # start the clock here: everything before goes at once
while i+8<=len(d):
    m,n=struct.unpack('<II',d[i:i+8]); w=(m-skip)/1000-(time.time()-t0)
    if w>0: time.sleep(w)
    c.sendall(d[i+8:i+8+n]); i+=8+n
print('played',flush=True); time.sleep(15)
