"""Flow Launcher plugin for Totality: search every file Totality has indexed (all PC drives and connected Mac disks).

Talks to a running Totality through its local named pipe `\\\\.\\pipe\\totality-search-v1` (one JSON line in, one JSON line
out, see crates/totality-service/src/api.rs). Flow Launcher's JSON-RPC v1: it starts this script with one JSON argument
{"method": ..., "parameters": [...]} and reads one JSON object from stdout. Standard library only.
"""
import ctypes
import json
import os
import sys
import time

PIPE = r"\\.\pipe\totality-search-v1"
ICON = "Images\\icon.png"
LIMIT = 30


class BlockNotRunning(Exception):
    pass


def _once(req, pipe_path):
    with open(pipe_path, "r+b", buffering=0) as f:
        f.write(json.dumps(req).encode("utf-8") + b"\n")
        buf = b""
        while not buf.endswith(b"\n"):
            chunk = f.read(65536)
            if not chunk:
                break
            buf += chunk
    return buf


def send(req, pipe_path=PIPE):
    """One request line to Totality, the answer line back (a dict). Raises BlockNotRunning when nobody listens.
    A connection that ends without an answer (Totality was busy starting or quitting) is retried a few times."""
    last = "no answer"
    for attempt in range(4):
        try:
            buf = _once(req, pipe_path)
        except OSError as e:  # FileNotFoundError, PermissionError, pipe busy ...
            last = str(e)
            if attempt == 0 and isinstance(e, FileNotFoundError):
                break  # nobody listens: no point in waiting
            time.sleep(0.05)
            continue
        if buf.strip():
            try:
                return json.loads(buf.decode("utf-8"))
            except ValueError:
                last = "answer is not JSON"
        time.sleep(0.05)
    raise BlockNotRunning(last)


def item(title, subtitle="", action=None, context=None, score=0):
    r = {"Title": title, "SubTitle": subtitle, "IcoPath": ICON, "Score": score}
    if action:
        r["JsonRPCAction"] = action
    if context is not None:
        r["ContextData"] = context
    return r


def query(text, send=send):
    text = (text or "").strip()
    if not text:
        return [item("Search with Totality", "Type part of a file name. ext:pdf, size:>10mb, \"exact words\" work too")]
    try:
        r = send({"v": 1, "op": "search", "q": text, "scope": "everywhere", "limit": LIMIT})
    except BlockNotRunning:
        return [item("Totality is not running", "Start Totality (it keeps the index), then search again")]
    if not r.get("ok"):
        return [item("Totality could not search", str(r.get("error", "unknown error")))]
    hits = r.get("hits", [])
    if not hits:
        return [item("No matches", "Nothing in Totality's index matches \"%s\"" % text)]
    out = []
    for n, h in enumerate(hits):
        folder = h["fullpath"][: -len(h["name"])].rstrip("\\/") if h["fullpath"].endswith(h["name"]) else h["fullpath"]
        out.append(item(
            h["name"] + ("\\" if h.get("is_dir") else ""),
            folder,
            {"method": "open_item", "parameters": [h["location"], h["path"]]},
            [h["location"], h["path"], h["fullpath"], bool(h.get("is_dir"))],
            score=LIMIT - n,
        ))
    return out


def context_menu(data):
    location, path, fullpath, is_dir = data
    return [
        item("Show in Explorer", fullpath, {"method": "reveal_item", "parameters": [location, path]}),
        item("Copy path", fullpath, {"method": "copy_path", "parameters": [fullpath]}),
        item("Show in Totality", "Open Totality's window at this item", {"method": "show_in_block", "parameters": [location, path]}),
    ]


def copy_to_clipboard(text):
    """Put text on the clipboard without starting any program (CF_UNICODETEXT through user32/kernel32)."""
    u, k = ctypes.windll.user32, ctypes.windll.kernel32
    k.GlobalAlloc.restype = ctypes.c_void_p
    k.GlobalLock.restype = ctypes.c_void_p
    data = (text + "\0").encode("utf-16-le")
    if not u.OpenClipboard(None):
        return False
    try:
        u.EmptyClipboard()
        h = k.GlobalAlloc(0x0002, len(data))  # GMEM_MOVEABLE
        p = k.GlobalLock(ctypes.c_void_p(h))
        ctypes.memmove(p, data, len(data))
        k.GlobalUnlock(ctypes.c_void_p(h))
        u.SetClipboardData(13, ctypes.c_void_p(h))  # CF_UNICODETEXT
    finally:
        u.CloseClipboard()
    return True


def do_op(op, location, path, send=send):
    try:
        r = send({"v": 1, "op": op, "location": location, "path": path})
    except BlockNotRunning:
        return False
    return bool(r.get("ok"))


def handle(request, send=send, clip=copy_to_clipboard):
    """The JSON-RPC dispatcher: request is the decoded argument, the return value is what Flow Launcher reads."""
    method = request.get("method", "")
    params = request.get("parameters", [])
    if method == "query":
        return {"result": query(params[0] if params else "", send)}
    if method == "context_menu":
        return {"result": context_menu(params)}
    if method == "open_item":
        do_op("open", params[0], params[1], send)
    elif method == "reveal_item":
        do_op("reveal", params[0], params[1], send)
    elif method == "show_in_block":
        do_op("showitem", params[0], params[1], send)
    elif method == "copy_path":
        clip(params[0])
    return {}


if __name__ == "__main__":
    arg = json.loads(sys.argv[1]) if len(sys.argv) > 1 else {"method": "query", "parameters": [""]}
    sys.stdout.write(json.dumps(handle(arg)))
