#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""
一次性只读合并：把扫描生产机两侧 basic 导出 JSON 按 hashname 合并去重。
- Steam 价（steamsellmax/steambuymax）优先取 scan 侧；
- BUFF 价/量（sellprice/buyprice/sellnum/buynum）与 buffid 取 buff 侧；
- cname/kind/gameid 取非空优先；两侧价格全 0 的行不纳入。
输入 /tmp/seed_scan.json、/tmp/seed_buff.json；输出 /tmp/seed_merged.json(.gz)。
"""
import gzip
import json
from pathlib import Path

NUM_KEYS = ["gameid", "buffid", "steamsellmax", "steambuymax",
            "sellprice", "buyprice", "sellnum", "buynum"]
STR_KEYS = ["cname", "kind"]


def load(path):
    return json.loads(Path(path).read_text(encoding="utf-8"))


def absorb(m: dict, rec: dict) -> None:
    for k in NUM_KEYS:
        v = rec.get(k)
        if v is None:
            continue
        try:
            v = int(v)
        except (TypeError, ValueError):
            v = 0
        cur = m.get(k, 0)
        if v > 0 and not cur:
            m[k] = v
    for k in STR_KEYS:
        v = rec.get(k)
        if v is None:
            continue
        v = str(v).strip()
        cur = m.get(k, "")
        if v and not cur:
            m[k] = v


def main() -> None:
    scan = load("/tmp/seed_scan.json")
    buff = load("/tmp/seed_buff.json")
    merged: dict[str, dict] = {}

    for rec in scan:
        name = str(rec.get("hashname") or "").strip()
        if not name:
            continue
        absorb(merged.setdefault(name, {"hashname": name}), rec)
    for rec in buff:
        name = str(rec.get("hashname") or "").strip()
        if not name:
            continue
        absorb(merged.setdefault(name, {"hashname": name}), rec)

    out = []
    for m in merged.values():
        if not (m.get("steamsellmax", 0) > 0 or m.get("steambuymax", 0) > 0
                or m.get("sellprice", 0) > 0 or m.get("buyprice", 0) > 0):
            continue
        m.setdefault("gameid", 730)
        m.setdefault("cname", "")
        m.setdefault("kind", "")
        m.setdefault("buffid", 0)
        for k in ["steamsellmax", "steambuymax", "sellprice", "buyprice",
                  "sellnum", "buynum"]:
            m.setdefault(k, 0)
        out.append(m)

    out.sort(key=lambda x: x["hashname"])
    raw = json.dumps(out, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
    Path("/tmp/seed_merged.json").write_bytes(raw)
    Path("/tmp/seed_merged.json.gz").write_bytes(gzip.compress(raw, 9))

    steam = sum(1 for m in out if m["steamsellmax"] > 0 or m["steambuymax"] > 0)
    buff = sum(1 for m in out if m["sellprice"] > 0 or m["buyprice"] > 0)
    print(f"合并后条目: {len(out)}（Steam有价 {steam}，BUFF有价 {buff}）")
    print(f"原始 {len(raw)/1024:.1f} KB，gz {len(gzip.compress(raw,9))/1024:.1f} KB")


if __name__ == "__main__":
    main()
