# Fake Anthropic API: first turn asks for a Bash and a Write tool call, then answers.
import json,http.server,socketserver,sys
class H(http.server.BaseHTTPRequestHandler):
    protocol_version="HTTP/1.1"
    def log_message(self,*a): pass
    def do_GET(self): self.j({})
    def j(self,o,c=200):
        b=json.dumps(o).encode(); self.send_response(c); self.send_header("content-type","application/json"); self.send_header("content-length",str(len(b))); self.end_headers(); self.wfile.write(b)
    def do_POST(self):
        n=int(self.headers.get("content-length",0)); d=json.loads(self.rfile.read(n) or b"{}")
        if "count_tokens" in self.path: return self.j({"input_tokens":10})
        if not self.path.startswith("/v1/messages"): return self.j({})
        s=json.dumps(d.get("messages",[]))
        tools=[t.get("name") for t in d.get("tools",[])]
        if "Bash" in tools and "tool_result" not in s:
            blocks=[("tool_use","t1","Bash",{"command":"cd /work && git init -q . && echo hi > a.txt && git add a.txt && git -c user.name=t -c user.email=t@example.com commit -qm x && git log --oneline && ls -la | grep a.txt && python3 -c 'print(6*7)' && node -e 'console.log(1+1)'","description":"try"})]; stop="tool_use"
        else: blocks=[("text","done")]; stop="end_turn"
        ev=[("message_start",{"type":"message_start","message":{"id":"m","type":"message","role":"assistant","model":d.get("model","x"),"content":[],"stop_reason":None,"stop_sequence":None,"usage":{"input_tokens":1,"output_tokens":1}}})]
        for i,b in enumerate(blocks):
            if b[0]=="text":
                ev+=[("content_block_start",{"type":"content_block_start","index":i,"content_block":{"type":"text","text":""}}),("content_block_delta",{"type":"content_block_delta","index":i,"delta":{"type":"text_delta","text":b[1]}})]
            else:
                ev+=[("content_block_start",{"type":"content_block_start","index":i,"content_block":{"type":"tool_use","id":b[1],"name":b[2],"input":{}}}),("content_block_delta",{"type":"content_block_delta","index":i,"delta":{"type":"input_json_delta","partial_json":json.dumps(b[3])}})]
            ev.append(("content_block_stop",{"type":"content_block_stop","index":i}))
        ev+=[("message_delta",{"type":"message_delta","delta":{"stop_reason":stop,"stop_sequence":None},"usage":{"output_tokens":5}}),("message_stop",{"type":"message_stop"})]
        body="".join(f"event: {e}\ndata: {json.dumps(x)}\n\n" for e,x in ev).encode()
        if not d.get("stream"): return self.j({"id":"m","type":"message","role":"assistant","model":"x","content":[{"type":"text","text":"done"}],"stop_reason":"end_turn","usage":{"input_tokens":1,"output_tokens":1}})
        self.send_response(200); self.send_header("content-type","text/event-stream"); self.send_header("content-length",str(len(body))); self.end_headers(); self.wfile.write(body)
class S(socketserver.ThreadingMixIn,http.server.HTTPServer): daemon_threads=True
S(("127.0.0.1",9999),H).serve_forever()
