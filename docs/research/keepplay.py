import socket,uuid,time,threading,sys
H=('192.168.0.105',7000); sid=str(uuid.uuid4()); url=sys.argv[1]; dur=int(sys.argv[2])
ev=socket.create_connection(H,timeout=8)
ev.sendall((f"POST /reverse HTTP/1.1\r\nUpgrade: PTTH/1.0\r\nConnection: Upgrade\r\nX-Apple-Purpose: event\r\nContent-Length: 0\r\nUser-Agent: MediaControl/1.0\r\nX-Apple-Session-ID: {sid}\r\n\r\n").encode())
print('reverse',ev.recv(300)[:40])
def drain():
    ev.settimeout(1)
    while True:
        try:
            d=ev.recv(4096)
            if not d: print('event channel closed by projector'); return
            print('event:',d[:200])
        except socket.timeout: pass
        except Exception as e: print('event err',e); return
threading.Thread(target=drain,daemon=True).start()
c=socket.create_connection(H,timeout=8)
body=(f"Content-Location: {url}\r\nStart-Position: 0.0\r\n").encode()
c.sendall((f"POST /play HTTP/1.1\r\nUser-Agent: MediaControl/1.0\r\nX-Apple-Session-ID: {sid}\r\nContent-Type: text/parameters\r\nContent-Length: {len(body)}\r\n\r\n").encode()+body)
print('play',c.recv(300)[:60])
t0=time.time()
while time.time()-t0<dur:
    time.sleep(1)
    try:
        c.sendall(f"GET /playback-info HTTP/1.1\r\nUser-Agent: MediaControl/1.0\r\nX-Apple-Session-ID: {sid}\r\n\r\n".encode()); r=c.recv(2000)
        print(int(time.time()-t0),'playback-info bytes',len(r))
    except Exception as e: print('ctl err',e); break
c.sendall(f"POST /stop HTTP/1.1\r\nUser-Agent: MediaControl/1.0\r\nX-Apple-Session-ID: {sid}\r\nContent-Length: 0\r\n\r\n".encode()); print('stop',c.recv(200)[:40])
