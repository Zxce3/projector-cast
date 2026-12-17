import os,re,sys
from http.server import ThreadingHTTPServer,SimpleHTTPRequestHandler
class H(SimpleHTTPRequestHandler):
    def send_head(self):
        p=self.translate_path(self.path)
        if not os.path.isfile(p): return super().send_head()
        size=os.path.getsize(p); rng=self.headers.get('Range'); start,end=0,size-1; code=200
        if rng:
            m=re.match(r'bytes=(\d*)-(\d*)',rng)
            if m:
                if m.group(1)!='': start=int(m.group(1))
                if m.group(2)!='': end=min(int(m.group(2)),size-1)
                if m.group(1)=='' and m.group(2)!='': start=max(0,size-int(m.group(2))); end=size-1
                code=206
        f=open(p,'rb'); f.seek(start); self.range=(start,end)
        self.send_response(code); self.send_header('Content-Type',{'.m3u8':'application/vnd.apple.mpegurl','.ts':'video/mp2t','.mp4':'video/mp4','.m4s':'video/iso.segment'}.get(os.path.splitext(p)[1],'application/octet-stream')); self.send_header('Accept-Ranges','bytes')
        self.send_header('Content-Length',str(end-start+1))
        if code==206: self.send_header('Content-Range',f'bytes {start}-{end}/{size}')
        self.end_headers(); return f
    def copyfile(self,src,out):
        try:
            n=self.range[1]-self.range[0]+1
            while n>0:
                b=src.read(min(65536,n))
                if not b: break
                out.write(b); n-=len(b)
        except (BrokenPipeError,ConnectionResetError): pass
    def log_message(self,fmt,*a): sys.stderr.write((fmt%a)+' range=%s\n'%self.headers.get('Range'))
ThreadingHTTPServer(('192.168.0.112',8765),H).serve_forever()
