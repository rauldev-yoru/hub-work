"""hub-server HTTP client (127.0.0.1:8795 by default; `HUB_WORK_API` overrides)."""
from __future__ import annotations

import json
import os
import urllib.error
import urllib.request

API = os.environ.get("HUB_WORK_API", "http://127.0.0.1:8795")
TIMEOUT = 120
HOOK_TIMEOUT = 2


def call(method: str, path: str, body: dict | None = None, headers: dict | None = None,
         timeout: float | None = None) -> dict:
    data = json.dumps(body).encode() if body is not None else None
    req = urllib.request.Request(API + path, data=data, method=method,
                                 headers={"content-type": "application/json", **(headers or {})})
    try:
        with urllib.request.urlopen(req, timeout=timeout or TIMEOUT) as r:
            return {"ok": True, "data": json.loads(r.read() or b"null")}
    except urllib.error.HTTPError as e:
        try:
            return {"ok": False, "error": json.loads(e.read()).get("error", str(e))}
        except Exception:
            return {"ok": False, "error": str(e)}
    except Exception as e:  # hub down
        return {"ok": False, "error": f"hub-server unreachable at {API}: {e}"}


def post_quiet(path: str, body: dict) -> None:
    try:
        req = urllib.request.Request(API + path, data=json.dumps(body).encode(), method="POST",
                                     headers={"content-type": "application/json"})
        with urllib.request.urlopen(req, timeout=HOOK_TIMEOUT) as r:
            r.read()
    except Exception:
        pass


def out(r: dict) -> str:
    return json.dumps(r, ensure_ascii=False)
