# Fake Anthropic API: first turn asks for a Bash tool call, then answers.
import json,re,http.server,socketserver,sys,time
# What git, ls, Python and Node must have printed. Anything else is told as it came.
WANT=re.compile(r"^[0-9a-f]{7} x\n-rw-r--r-- .* 3 .* a\.txt\n42\n2\s*$",re.M)
def verdict(messages):
    for m in messages:
        for c in m["content"] if isinstance(m["content"],list) else []:
            if c.get("type")=="tool_result":
                t=c.get("content"); t=t if isinstance(t,str) else "".join(x.get("text","") for x in t or [])
                return "done" if not c.get("is_error") and WANT.search(t) else "wrong tool output: "+repr(t)
    return "done"
# "please run: COMMAND" in the last thing the user said, and what came of it.
# "please call: TOOL {...} :done" is the same for one of fridolin's own tools.
def words(t):
    try: return json.loads(t)
    except ValueError: return json.loads(json.loads('"'+t+'"')) # fridolin quotes what people say
def asked(messages):
    for m in reversed(messages):
        for x in reversed(m["content"] if isinstance(m["content"],list) else [{"type":"text","text":m["content"]}]):
            if x.get("type")=="tool_result" and x["tool_use_id"].startswith("search"): continue
            if x.get("type")=="tool_result": t=x.get("content"); return None,"it said: "+(t if isinstance(t,str) else "".join(y.get("text","") for y in t or []))
            if x.get("type")=="text" and (r:=re.findall(r"please call: (\w+) (.*?) :done",x["text"],re.S)): return r[-1],None
            if x.get("type")=="text" and (r:=re.findall(r"please run: (.*?) :end",x["text"],re.S)): return r[-1],None
    return None,None
# FrIDE's orchestrator wants its answer in a shape of its own. "please decide: {...} :so" in
# the last thing it was told is that answer; without one there is nothing to say or to do.
# Claude Code may put a word of its own, as "system", after it.
def last(messages): return next((m["content"] for m in reversed(messages) if m["role"]=="user"),"")
def decided(messages):
    c=last(messages); t=c if isinstance(c,str) else "".join(x.get("text","") for x in c if x.get("type")=="text")
    r=re.findall(r"please decide: (.*?) :so",t,re.S); return words(r[-1]) if r else {"say":"","needsUser":False,"actions":[]}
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
        place=re.search(r"work in (/work/\w+)",s); place=place.group(1) if place else "/work"
        run,said=asked(d.get("messages",[]))
        if "StructuredOutput" in tools and not (isinstance(c:=last(d["messages"]),list) and c[-1].get("type")=="tool_result"): blocks=[("tool_use","t%d"%time.time_ns(),"StructuredOutput",decided(d["messages"]))]; stop="tool_use"
        elif "StructuredOutput" in tools: blocks=[("text","so be it")]; stop="end_turn"
        elif isinstance(run,tuple):
            name=next((t for t in tools if t.endswith("__"+run[0])),None)
            if name: blocks=[("tool_use","t%d"%time.time_ns(),name,words(run[1]))]; stop="tool_use"
            elif "ToolSearch" in tools and s.count('"search')<4: blocks=[("tool_use","search%d"%time.time_ns(),"ToolSearch",{"query":run[0],"max_results":3})]; stop="tool_use" # it brings the tool
            else: blocks=[("text","it said: there is no tool "+run[0]+" among "+", ".join(tools))]; stop="end_turn"
        elif "Bash" in tools and run: blocks=[("tool_use","t%d"%time.time_ns(),"Bash",{"command":run,"description":"try","timeout":100000})]; stop="tool_use"
        elif said and ("please run: " in s or "please call: " in s): blocks=[("text",said)]; stop="end_turn"
        elif "Bash" in tools and "tool_result" not in s:
            blocks=[("tool_use","t1","Bash",{"command":"cd "+place+" && git init -q . && echo hi > a.txt && git add a.txt && git -c user.name=t -c user.email=t@example.com commit -qm x && git log --oneline && ls -la | grep a.txt && python3 -c 'print(6*7)' && node -e 'console.log(1+1)'","description":"try"})]; stop="tool_use"
        else: blocks=[("text",verdict(d.get("messages",[])))]; stop="end_turn"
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
# usage: mock.py [PORT], 0 for any free one, whose number it then says
server=S(("127.0.0.1",int(sys.argv[1]) if len(sys.argv)>1 else 9999),H); print(server.server_port,flush=True); server.serve_forever()
