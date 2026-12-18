#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""
价格快照生成脚本（中心侧工具，开源仓不内置任何 Key）。

链路：中心 `steam_item_basic` 现价视图（或 pro_steam 导出的本地 JSON）→ 精简短键 → gzip 快照 + manifest。

快照只落最新现价（客户端打底查询用）；按天走势历史由客户端本地两张 history 表维护，不在本快照内。

数据源二选一：
  - 默认 `--d1`：通过 Cloudflare D1 REST 从中心 basic 表分页导出；
    凭据/资源 id 读本地配置（不入库）：
      ~/.config/steamtop/cf_token、cf_account_id、d1_db_id
  - `--input local.json`：从 pro_steam 导出的本地 JSON 读入（数组，对象键名对齐 basic 列名）。

输出：
  - `prices.json.gz`：现价主体，`{gameid, items:[{n,c,i,k,s,b,bs,bb,sn,bn}]}`；
  - `manifest.json`：日期/条数/版本/校验值。

短键口径（与客户端 `price.rs` 解析一致）：
  n=hashname, c=中文名, i=buffid, k=类型,
  s=Steam卖一(美分), b=Steam买一(美分), bs=BUFF在售(分), bb=BUFF求购(分),
  sn=在售量, bn=求购量。
"""

import argparse
import gzip
import hashlib
import json
import os
import datetime
import urllib.request
from pathlib import Path

GAME_ID = 730
HERE = Path(__file__).resolve().parent
PRICES_GZ = HERE / "prices.json.gz"
MANIFEST = HERE / "manifest.json"
CONFIG = Path(os.path.expanduser("~/.config/steamtop"))
PAGE_SIZE = 5000


def read_cfg(name: str, env: str) -> str:
    if os.environ.get(env):
        return os.environ[env].strip()
    return (CONFIG / name).read_text(encoding="utf-8").strip()


def d1_query(sql: str, params: list) -> list:
    token = read_cfg("cf_token", "CLOUDFLARE_API_TOKEN")
    account = read_cfg("cf_account_id", "CLOUDFLARE_ACCOUNT_ID")
    d1_id = read_cfg("d1_db_id", "D1_DB_ID")
    url = (
        f"https://api.cloudflare.com/client/v4/accounts/{account}"
        f"/d1/database/{d1_id}/query"
    )
    body = json.dumps({"sql": sql, "params": params}).encode("utf-8")
    req = urllib.request.Request(
        url,
        data=body,
        method="POST",
        headers={"Authorization": f"Bearer {token}", "Content-Type": "application/json"},
    )
    with urllib.request.urlopen(req, timeout=60) as resp:
        out = json.load(resp)
    if not out.get("success"):
        raise SystemExit(f"D1 查询失败: {out.get('errors')}")
    result = out.get("result") or []
    # D1 REST 返回 [{"results": [...], "meta": {...}}]
    if result and isinstance(result[0], dict):
        return result[0].get("results") or []
    return result


def fetch_basic_from_d1() -> list:
    rows = []
    offset = 0
    while True:
        page = d1_query(
            "SELECT hashname, gameid, cname, buffid, kind, "
            "steamsellmax, steambuymax, sellprice, buyprice, sellnum, buynum "
            "FROM steam_item_basic ORDER BY hashname LIMIT ?1 OFFSET ?2",
            [PAGE_SIZE, offset],
        )
        if not page:
            break
        rows.extend(page)
        if len(page) < PAGE_SIZE:
            break
        offset += PAGE_SIZE
    return rows


def load_local(path: str) -> list:
    p = Path(path)
    if not p.exists():
        raise SystemExit(f"错误：找不到导出文件 {p}")
    data = json.loads(p.read_text(encoding="utf-8"))
    if isinstance(data, dict):
        data = data.get("items") or data.get("data") or []
    if not isinstance(data, list):
        raise SystemExit("本地导出 JSON 应为对象数组")
    return data


def to_int(v) -> int:
    try:
        n = int(v)
        return n if n > 0 else 0
    except (TypeError, ValueError):
        return 0


def build(rows: list) -> list:
    items = []
    seen = set()
    for it in rows:
        name = str(it.get("hashname") or it.get("n") or "").strip()
        if not name or name in seen:
            continue
        seen.add(name)
        items.append({
            "n": name,
            "c": str(it.get("cname") or it.get("c") or "").strip(),
            "i": to_int(it.get("buffid") if it.get("buffid") is not None else it.get("i")),
            "k": str(it.get("kind") or "").strip(),
            "s": to_int(it.get("steamsellmax") if it.get("steamsellmax") is not None else it.get("s")),
            "b": to_int(it.get("steambuymax") if it.get("steambuymax") is not None else it.get("b")),
            "bs": to_int(it.get("sellprice") if it.get("sellprice") is not None else it.get("bs")),
            "bb": to_int(it.get("buyprice") if it.get("buyprice") is not None else it.get("bb")),
            "sn": to_int(it.get("sellnum") if it.get("sellnum") is not None else it.get("sn")),
            "bn": to_int(it.get("buynum") if it.get("buynum") is not None else it.get("bn")),
        })
    return items


def main() -> None:
    ap = argparse.ArgumentParser(description="生成价格快照 prices.json.gz + manifest.json")
    ap.add_argument("--input", help="pro_steam 导出的本地 JSON（不连 D1）")
    ap.add_argument("--d1", action="store_true", help="从中心 D1 basic 表导出（默认）")
    args = ap.parse_args()

    rows = load_local(args.input) if args.input else fetch_basic_from_d1()
    items = build(rows)
    if not items:
        raise SystemExit("快照主体为空，未生成文件（basic 表暂无价格）")

    payload = {"gameid": GAME_ID, "items": items}
    raw_bytes = json.dumps(payload, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
    gz_bytes = gzip.compress(raw_bytes, 9)
    PRICES_GZ.write_bytes(gz_bytes)

    manifest = {
        "version": 1,
        "date": datetime.date.today().isoformat(),
        "gameid": GAME_ID,
        "count": len(items),
        "sha256": hashlib.sha256(gz_bytes).hexdigest(),
        "bytes": len(gz_bytes),
        "raw_bytes": len(raw_bytes),
    }
    MANIFEST.write_text(json.dumps(manifest, ensure_ascii=False, indent=2), encoding="utf-8")

    print(f"价格条目: {len(items)}")
    print(f"prices.json.gz: {len(gz_bytes)/1024:.1f} KB（解压 {len(raw_bytes)/1024:.1f} KB）")
    print(f"manifest: {MANIFEST}")


if __name__ == "__main__":
    main()
