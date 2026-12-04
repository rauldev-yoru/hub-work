
import http.server, json, sys, os
PORT=int(sys.argv[1]); LOG=sys.argv[2]; LAYOUT=open(sys.argv[3]).read()
st={"active":None}
TAB="rh/fix/sales-module-code-replacement"
class H(http.server.BaseHTTPRequestHandler):
    def log_message(self,*a): pass
    def send(self,code,body,ct="application/json"):
        b=body.encode() if isinstance(body,str) else json.dumps(body).encode()
        self.send_response(code); self.send_header("content-type",ct); self.send_header("content-length",str(len(b))); self.end_headers(); self.wfile.write(b)
    def do_GET(self):
        if self.path=="/api/zellij/status":
            self.send(200,{"project":"yape","active":st["active"],"heavy_running":0,"max_heavy_jobs":2,"tabs":[{"tab":TAB,"project":"yape","worktree_id":19,"side":"server","branch":TAB,"validation":"ok"}]})
        elif self.path=="/api/zellij/picker":
            self.send(200,[{"project":"yape","worktree_id":19,"side":"server","branch":TAB,"tab":TAB,"health":"clean","validation":"ok","active":st["active"]==19,"dev_running":False},
                           {"project":"yomeru","worktree_id":21,"side":"server","branch":"feat/x","tab":"feat/x","health":"dirty","validation":None,"active":False,"dev_running":False}])
        elif self.path=="/api/projects":
            self.send(200,[{"name":"yomeru","active":False},{"name":"yape","active":True}])
        elif self.path=="/api/projects/yape/worktrees":
            self.send(200,{"worktrees":[
              {"id":4,"project":"yape","managed":True,"branch":None,"side":"wsl","health":"dirty","active":False,"report":None,"dev_running":False},
              {"id":8,"project":"yape","managed":False,"branch":"rh/fix/csp-theme-script-hash","side":"wsl","health":"dirty","active":False,"report":None,"dev_running":False},
              {"id":19,"project":"yape","managed":True,"branch":TAB,"side":"server","health":"clean","active":st["active"]==19,"report":{"status":"ok"},"dev_running":False}]})
        elif self.path=="/api/projects/yomeru/worktrees":
            self.send(200,{"worktrees":[{"id":21,"project":"yomeru","managed":True,"branch":"feat/x","side":"server","health":"dirty","active":False,"report":None,"dev_running":False}]})
        elif self.path.startswith("/__set_active/"):
            # test hook (not a hub API): simulate `hw use` / web changing the active worktree
            v=self.path.rsplit("/",1)[1]; st["active"]=None if v=="none" else int(v); self.send(200,st)
        elif self.path.startswith("/api/projects/yape/worktrees/19/layout"):
            self.send(200,LAYOUT,"text/plain")
        else: self.send(404,{"error":"nope"})
    def do_POST(self):
        n=int(self.headers.get("content-length") or 0); body=self.rfile.read(n).decode()
        open(LOG,"a").write(f"POST {self.path} {body}\n")
        if self.path.endswith("/use"):
            st["active"]=int(json.loads(body)["sel"])
        self.send(200,{})
http.server.ThreadingHTTPServer(("127.0.0.1",PORT),H).serve_forever()
