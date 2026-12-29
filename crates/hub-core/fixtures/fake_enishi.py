#!/usr/bin/env python3
# Fake enishi for hub-core's pizarra tests (never the real PC). Written to a
# temp dir with __TINY__ replaced by a 1x1 PNG. Behaviour by device name prefix:
# ok* normal, offline* exit 255, denied* exit 254, slow* hangs, busy* clipboard
# busy, badsha* wrong sha, collide* -2 suffix, garbage* non-JSON output,
# trunc* transfer cut short, noperm* create denied, diskfull* partial file.
import base64, hashlib, json, os, sys, time
HERE = os.path.dirname(os.path.abspath(__file__))
TINY = base64.b64decode("__TINY__")
args = sys.argv[1:]
if args == ["--probe"]:
    sys.exit(0)

def logdir(dev):
    d = os.path.join(HERE, "logs", dev)
    os.makedirs(d, exist_ok=True)
    return d

def out(o):
    sys.stdout.write(json.dumps(o) + "\n")
    sys.stdout.flush()

def ok(data, png=None):
    sc = {"status": "succeeded", "error": None, "data": data}
    content = [{"type": "text", "text": json.dumps(sc)}]
    if png is not None:
        sc["capture_sha256"] = hashlib.sha256(png).hexdigest()
        content.append({"type": "image", "data": base64.b64encode(png).decode(), "mimeType": "image/png"})
    return {"content": content, "structuredContent": sc, "isError": False}

def fail(kind, msg):
    sc = {"status": "failed", "error": {"kind": kind, "message": msg}, "error_kind": kind}
    return {"content": [{"type": "text", "text": json.dumps(sc)}], "structuredContent": sc, "isError": True}

def tool(name, a):
    if name == "windows_list_windows":
        return ok({"monitors": [
            {"index": 0, "device": "\\\\.\\DISPLAY2", "x": -2560, "y": 0, "width": 2560, "height": 1440, "primary": False},
            {"index": 1, "device": "\\\\.\\DISPLAY1", "x": 0, "y": 0, "width": 2560, "height": 1440, "primary": True},
            {"index": 2, "device": "\\\\.\\DISPLAY3", "x": 2560, "y": 0, "width": 2560, "height": 1440, "primary": False}],
          "windows": [
            {"hwnd": 101, "process": "chrome", "title": "Docs", "monitor": 1, "state": "maximized", "excluded": None},
            {"hwnd": 102, "process": "notepad", "title": "x.txt", "monitor": 0, "state": "minimized", "excluded": None},
            {"hwnd": 103, "process": "KeePassXC", "title": None, "monitor": 2, "state": "normal", "excluded": "process"}]})
    if name == "windows_capture_monitor":
        if a.get("monitor") == "7":
            return fail("invalid_arguments", "monitor index 7 out of range (0..2)")
        return ok({"monitor": {"x": 0}, "capture": {"width": 1, "height": 1}}, TINY)
    if name == "windows_capture_window":
        h = a["window"]["hwnd"]
        if h == 666:
            return fail("window_excluded", "window excluded by policy (process)")
        if h == 777:
            return fail("window_minimized", "PrintWindow cannot render a minimized window")
        r = ok({"window": {"hwnd": h, "process": "WindowsTerminal"}, "capture": {}}, TINY)
        if h == 888:
            r["structuredContent"]["capture_sha256"] = "00" * 32
        return r
    return fail("unknown_tool", name)

if args and args[0] == "mcp":
    dev = args[1].split("/")[0]
    d = logdir(dev)
    with open(os.path.join(d, "mcp_argv.json"), "w") as f:
        json.dump(args, f)
    if dev.startswith("offline"):
        sys.stderr.write("enishi: peer offline: " + dev + "\n")
        sys.exit(255)
    if dev.startswith("slow"):
        time.sleep(20)
        sys.exit(0)
    inited = False
    for line in sys.stdin:
        m = json.loads(line)
        meth = m.get("method")
        if meth == "initialize":
            out({"jsonrpc": "2.0", "id": m["id"], "result": {"protocolVersion": "2025-06-18", "capabilities": {"tools": {}}, "serverInfo": {"name": "sosa", "version": "0.1.1"}}})
        elif meth == "notifications/initialized":
            inited = True
        elif meth == "tools/call":
            with open(os.path.join(d, "call.json"), "w") as f:
                json.dump(m["params"], f)
            if not inited:
                out({"jsonrpc": "2.0", "id": m["id"], "error": {"code": -32600, "message": "not initialized"}})
                continue
            # a server notification first: the client must skip it
            out({"jsonrpc": "2.0", "method": "notifications/message", "params": {"level": "info"}})
            out({"jsonrpc": "2.0", "id": m["id"], "result": tool(m["params"]["name"], m["params"].get("arguments", {}))})
    sys.exit(0)

if args[:1] == ["-d"]:
    dev = args[1]
    d = logdir(dev)
    with open(os.path.join(d, "exec_argv.json"), "w") as f:
        json.dump(args, f)
    if dev.startswith("offline"):
        sys.stderr.write("enishi: peer offline\n")
        sys.exit(255)
    if dev.startswith("denied"):
        sys.stderr.write("enishi: exec not allowed by windows-home\n")
        sys.exit(254)
    raw = sys.stdin.buffer.read()
    try:
        raw.decode("ascii")
    except UnicodeDecodeError:
        sys.stderr.write("stdin is not ASCII\n")
        sys.exit(9)
    with open(os.path.join(d, "stdin.txt"), "wb") as f:
        f.write(raw)
    with open(os.path.join(d, "script.ps1"), "w", encoding="utf-8") as f:
        f.write(base64.b64decode(args[-1]).decode("utf-16-le"))
    first, rest = raw.split(b"\n", 1)
    p = json.loads(first)
    png = base64.b64decode(rest.strip())
    if dev.startswith("trunc"):
        png = png[:-3]  # a transfer cut short
    # like SEND_SCRIPT: verify the transfer before touching disk/clipboard
    if len(png) != p["bytes"] or hashlib.sha256(png).hexdigest() != p["sha256"]:
        out({"error": "transferencia incompleta", "kind": "transfer_incomplete", "got": len(png)})
        sys.exit(4)
    # like SEND_SCRIPT: the PC names the file with its local time
    stem = time.strftime("%Y-%m-%d_%H-%M-%S") + "_" + p["slug"]
    path = p["dir"].rstrip("\\") + "\\" + stem + ".png"
    if dev.startswith("slow"):
        time.sleep(20)
    if dev.startswith("stubborn"):
        # ignores SIGTERM (like a hung remote-session shutdown): needs timeout -k
        import signal
        signal.signal(signal.SIGTERM, signal.SIG_IGN)
        time.sleep(30)
    if dev.startswith("garbage"):
        sys.stdout.write("Add-Type : something exploded\n")
        sys.exit(1)
    if dev.startswith("noperm"):
        # CreateNew denied: nothing was created
        out({"error": "Access to the path is denied.", "kind": "script_error", "saved": None, "partial": None})
        sys.exit(2)
    if dev.startswith("diskfull"):
        # Write failed after CreateNew: a truncated file exists
        out({"error": "There is not enough space on the disk.", "kind": "script_error", "saved": None, "partial": path})
        sys.exit(2)
    if dev.startswith("busy"):
        out({"error": "clipboard busy", "kind": "clipboard_busy", "saved": path})
        sys.exit(3)
    if dev.startswith("collide"):
        path = path[:-4] + "-2.png"
    sha = hashlib.sha256(png).hexdigest()
    if dev.startswith("badsha"):
        sha = "00" * 32
    wsl = "/mnt/" + path[0].lower() + "/" + path[3:].replace("\\", "/")
    # BOM + a stray line before the JSON: the parser takes the last JSON line
    sys.stdout.write("\ufeffWARNING: noise\n")
    out({"path": path, "path_wsl": wsl, "bytes": len(png), "sha256": sha, "formats": p["formats"]})
    sys.exit(0)

sys.stderr.write("fake enishi: unexpected args " + repr(args) + "\n")
sys.exit(2)
