#!/usr/bin/env python3
"""Deploy the OpenScan center Worker (ES module) to Cloudflare and bind the D1 database.

Credentials and resource IDs are read from local config (never committed to the repo):
  ~/.config/steamtop/cf_token       Cloudflare API token
  ~/.config/steamtop/cf_account_id  Cloudflare account id
  ~/.config/steamtop/d1_db_id       D1 database uuid (binding name DB)

Env vars override the files: CLOUDFLARE_API_TOKEN, CLOUDFLARE_ACCOUNT_ID, D1_DB_ID.
"""
import json
import os
import urllib.request
import uuid
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
WORKER_JS = ROOT / "cf-worker" / "src" / "index.js"
SCRIPT_NAME = "openscan-api"
CONFIG = Path(os.path.expanduser("~/.config/steamtop"))


def read_cfg(name: str, env: str) -> str:
    if os.environ.get(env):
        return os.environ[env].strip()
    return (CONFIG / name).read_text().strip()


def main() -> None:
    token = read_cfg("cf_token", "CLOUDFLARE_API_TOKEN")
    account = read_cfg("cf_account_id", "CLOUDFLARE_ACCOUNT_ID")
    d1_id = read_cfg("d1_db_id", "D1_DB_ID")

    script = WORKER_JS.read_text(encoding="utf-8")
    metadata = {
        "main_module": "index.js",
        "compatibility_date": "2026-12-18",
        "bindings": [{"type": "d1", "name": "DB", "id": d1_id}],
    }

    boundary = "----opencand" + uuid.uuid4().hex
    parts = []

    def add_field(name: str, data: bytes, ctype: str, filename: str) -> None:
        parts.append(
            f"--{boundary}\r\n"
            f'Content-Disposition: form-data; name="{name}"; filename="{filename}"\r\n'
            f"Content-Type: {ctype}\r\n\r\n".encode()
            + data
            + b"\r\n"
        )

    add_field("metadata", json.dumps(metadata).encode(), "application/json", "metadata.json")
    add_field("index.js", script.encode("utf-8"), "application/javascript+module", "index.js")
    parts.append(f"--{boundary}--\r\n".encode())
    body = b"".join(parts)

    url = f"https://api.cloudflare.com/client/v4/accounts/{account}/workers/scripts/{SCRIPT_NAME}"
    req = urllib.request.Request(
        url,
        data=body,
        method="PUT",
        headers={
            "Authorization": f"Bearer {token}",
            "Content-Type": f"multipart/form-data; boundary={boundary}",
        },
    )
    with urllib.request.urlopen(req, timeout=30) as resp:
        out = json.load(resp)
    if not out.get("success"):
        raise SystemExit(f"deploy failed: {out.get('errors')}")
    print("deployed worker:", SCRIPT_NAME)
    print("d1 binding: DB ->", d1_id)

    # 启用该 Worker 的 workers.dev 路由（REST 上传默认可能为 disabled）。
    sub_url = f"https://api.cloudflare.com/client/v4/accounts/{account}/workers/scripts/{SCRIPT_NAME}/subdomain"
    sub_body = json.dumps({"enabled": True}).encode()
    sub_req = urllib.request.Request(
        sub_url,
        data=sub_body,
        method="POST",
        headers={"Authorization": f"Bearer {token}", "Content-Type": "application/json"},
    )
    with urllib.request.urlopen(sub_req, timeout=30) as resp:
        sub = json.load(resp)
    if not sub.get("success"):
        raise SystemExit(f"enable workers.dev failed: {sub.get('errors')}")
    print("workers.dev enabled:", SCRIPT_NAME)


if __name__ == "__main__":
    main()
