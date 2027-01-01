"""最小的 MCP server，一行一条 JSON-RPC。起一次就在 starts 里记一行，慢的那个工具每调用一次在 calls 里记一行。"""
import json, os, sys, time

with open("starts", "a") as f: f.write("%d\n" % os.getpid())
sys.stderr.write("my token is %s\n" % os.environ.get("TOKEN")); sys.stderr.flush()
if "--broken" in sys.argv: sys.exit(1)

NAMES = ["echo", "boom", "token", "crash", "image", "slow", "bad.name"]
TOOLS = [{"name": n, "description": n + " tool", "inputSchema": {"type": "object"}} for n in NAMES]

def text(t, err=False): return {"content": [{"type": "text", "text": t}], "isError": err}

def call(name, args):
    if name == "echo": return text(args["text"])
    if name == "boom": return text("it broke", True)
    if name == "token": return text("token=" + os.environ["TOKEN"])
    if name == "crash": os._exit(3)
    if name == "image": return {"content": [{"type": "image", "data": "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAAAAAA6fptVAAAACklEQVR4nGNgAAAAAgABSK+kcQAAAABJRU5ErkJggg==", "mimeType": "image/png"}]}
    if name == "slow":
        with open("calls", "a") as f: f.write("x\n")
        while not os.path.exists("go"): time.sleep(0.05)
        return text("finished")

for line in sys.stdin:
    msg = json.loads(line)
    if "id" not in msg: continue
    method, params = msg["method"], msg.get("params") or {}
    answer = {"jsonrpc": "2.0", "id": msg["id"]}
    if method == "initialize":
        info = {"name": "demo", "version": "1"}
        answer["result"] = {"protocolVersion": params["protocolVersion"], "capabilities": {"tools": {}}, "serverInfo": info}
    elif method == "tools/list": answer["result"] = {"tools": TOOLS}
    elif method == "tools/call": answer["result"] = call(params["name"], params.get("arguments") or {})
    else: answer["error"] = {"code": -32601, "message": "no such method"}
    print(json.dumps(answer), flush=True)
