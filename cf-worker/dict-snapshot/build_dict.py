#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""
字典快照生成脚本（中心侧工具，开源仓不内置任何 Key）。

链路：SteamDT `/base` 全量清单 → 精简为本地客户端用的小字典 → gzip 快照 + manifest。

- 输入：本地 `base_raw.json`（当日已拉取的原始 base）；加 `--fetch` 则带 Key 现拉。
- 输出：`items.json.gz`（字典主体）、`manifest.json`（日期/条数/版本/校验值）、`base_raw.json.gz`（原始缓存）。
- Key 来源：环境变量 `STEAMDT_API_KEY` > `~/.config/steamtop/steamdt_key`；脚本不写死 Key。
- 字段：`n`=marketHashName(主键)，`c`=中文名 cname，`b`=BUFF 商品 id(buffid)。
  物品类型 kind 不在 base 返回中，首版预留；gameid 固定 730，写在 manifest 不逐条冗余。
"""

import argparse
import gzip
import hashlib
import json
import os
import sys
import datetime
from pathlib import Path

BASE_URL = "https://open.steamdt.com/open/cs2/v1/base"
GAME_ID = 730
HERE = Path(__file__).resolve().parent
RAW_JSON = HERE / "base_raw.json"
RAW_GZ = HERE / "base_raw.json.gz"
ITEMS_GZ = HERE / "items.json.gz"
MANIFEST = HERE / "manifest.json"
KEY_FILE = Path.home() / ".config" / "steamtop" / "steamdt_key"


def load_key() -> str:
    key = os.environ.get("STEAMDT_API_KEY", "").strip()
    if key:
        return key
    if KEY_FILE.exists():
        return KEY_FILE.read_text(encoding="utf-8").strip()
    return ""


def fetch_base(key: str) -> list:
    import urllib.request

    if not key:
        sys.exit("错误：未配置 SteamDT Key（环境变量 STEAMDT_API_KEY 或 ~/.config/steamtop/steamdt_key）")
    req = urllib.request.Request(BASE_URL, headers={"Authorization": f"Bearer {key}"})
    with urllib.request.urlopen(req, timeout=180) as resp:
        body = json.loads(resp.read().decode("utf-8"))
    if not body.get("success"):
        sys.exit(f"base 返回失败: {body.get('errorMsg')} (code={body.get('errorCode')})")
    arr = body.get("data") or []
    if not arr:
        sys.exit("base 返回 data 为空")
    RAW_JSON.write_text(json.dumps(body, ensure_ascii=False), encoding="utf-8")
    return arr


def load_local() -> list:
    if not RAW_JSON.exists():
        sys.exit(f"错误：找不到 {RAW_JSON}，请先拉取 base 或加 --fetch")
    body = json.loads(RAW_JSON.read_text(encoding="utf-8"))
    arr = body.get("data") or []
    if not arr:
        sys.exit("本地 base_raw.json 为空")
    return arr


def pick_buff_id(platform_list) -> int:
    for p in platform_list or []:
        if p.get("name") == "BUFF":
            raw = str(p.get("itemId", "")).strip()
            if raw.isdigit():
                return int(raw)
    return 0


def build(arr: list):
    items = []
    seen = set()
    buff_count = 0
    for it in arr:
        name = (it.get("marketHashName") or "").strip()
        if not name or name in seen:
            continue
        seen.add(name)
        cname = (it.get("name") or "").strip()
        buffid = pick_buff_id(it.get("platformList"))
        if buffid > 0:
            buff_count += 1
        items.append({"n": name, "c": cname, "b": buffid})
    return items, buff_count


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--fetch", action="store_true", help="带 Key 现拉 base（每日限 1 次）")
    args = ap.parse_args()

    arr = fetch_base(load_key()) if args.fetch else load_local()
    items, buff_count = build(arr)

    # 原始 base gzip 缓存（当日缓存，避免重复拉取消耗额度）
    if RAW_JSON.exists():
        RAW_GZ.write_bytes(gzip.compress(RAW_JSON.read_bytes(), 9))

    payload = {"gameid": GAME_ID, "items": items}
    raw_bytes = json.dumps(payload, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
    gz_bytes = gzip.compress(raw_bytes, 9)
    ITEMS_GZ.write_bytes(gz_bytes)

    manifest = {
        "version": 1,
        "date": datetime.date.today().isoformat(),
        "gameid": GAME_ID,
        "count": len(items),
        "buff_count": buff_count,
        "sha256": hashlib.sha256(gz_bytes).hexdigest(),
        "bytes": len(gz_bytes),
        "raw_bytes": len(raw_bytes),
    }
    MANIFEST.write_text(json.dumps(manifest, ensure_ascii=False, indent=2), encoding="utf-8")

    print(f"字典条目: {len(items)}（含 buffid: {buff_count}）")
    print(f"items.json.gz: {len(gz_bytes)/1024:.1f} KB（解压 {len(raw_bytes)/1024:.1f} KB）")
    print(f"manifest: {MANIFEST}")


if __name__ == "__main__":
    main()
