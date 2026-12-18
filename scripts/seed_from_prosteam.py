#!/usr/bin/env python3
"""
中心初始化导入：把 pro_steam 导出的价格 JSON 分批灌入中心 D1 `steam_item_basic`。

用途：中心刚部署、basic 为空时，先用 pro_steam 已有现价初始化一份打底；后续客户端上行
与中心采集再逐步补齐。表名/列名与 pro_steam、本地客户端保持一致，不另建表。

输入 JSON：对象数组，键名对齐 basic 列名（兼容短键）：
  hashname/n, gameid, cname/c, buffid/i, kind/k,
  steamsellmax/s, steambuymax/b, sellprice/bs, buyprice/bb, sellnum/sn, buynum/bn

凭据/资源 id 读本地配置（不入库、不进开源仓）：
  ~/.config/steamtop/cf_token、cf_account_id、d1_db_id
  或环境变量 CLOUDFLARE_API_TOKEN、CLOUDFLARE_ACCOUNT_ID、D1_DB_ID。

注意：
  - 本脚本用于空库初始化；0 值保留旧价的口径由 Worker 上报链路（upsertBasic）负责。
  - 不对 BUFF 做任何主动探测；只读写现成的中心数据库。
"""

import argparse
import json
import os
import threading
import time
from concurrent.futures import ThreadPoolExecutor, as_completed
from pathlib import Path

import requests

CONFIG = Path(os.path.expanduser("~/.config/steamtop"))
# D1 单语句绑定变量上限约 100；16 列/行，取 6 行 = 96 参数。
BATCH = 6
WORKERS = 2
CN_STAMP = "1900-01-01 00:00:00.000"

# 复用 keep-alive 连接池，避免每请求重新 TLS 握手触发偶发超时。
SESSION = requests.Session()


def read_cfg(name: str, env: str) -> str:
    if os.environ.get(env):
        return os.environ[env].strip()
    return (CONFIG / name).read_text(encoding="utf-8").strip()


def to_int(v) -> int:
    try:
        n = int(v)
        return n if n > 0 else 0
    except (TypeError, ValueError):
        return 0


def row_id(hashname: str) -> str:
    h = 0
    for ch in hashname:
        h = (h * 31 + ord(ch)) & 0xFFFFFFFF
    return f"c{h:08x}"


def normalize(it: dict) -> dict:
    name = str(it.get("hashname") or it.get("n") or "").strip()
    if not name:
        return None
    return {
        "hashname": name,
        "gameid": to_int(it.get("gameid")) or 730,
        "cname": str(it.get("cname") or it.get("c") or "").strip(),
        "buffid": to_int(it.get("buffid") if it.get("buffid") is not None else it.get("i")),
        "kind": str(it.get("kind") or "").strip(),
        "steamsellmax": to_int(it.get("steamsellmax") if it.get("steamsellmax") is not None else it.get("s")),
        "steambuymax": to_int(it.get("steambuymax") if it.get("steambuymax") is not None else it.get("b")),
        "sellprice": to_int(it.get("sellprice") if it.get("sellprice") is not None else it.get("bs")),
        "buyprice": to_int(it.get("buyprice") if it.get("buyprice") is not None else it.get("bb")),
        "sellnum": to_int(it.get("sellnum") if it.get("sellnum") is not None else it.get("sn")),
        "buynum": to_int(it.get("buynum") if it.get("buynum") is not None else it.get("bn")),
    }


def d1_exec(account: str, token: str, d1_id: str, sql: str, params: list) -> None:
    url = f"https://api.cloudflare.com/client/v4/accounts/{account}/d1/database/{d1_id}/query"
    body = json.dumps({"sql": sql, "params": params}).encode("utf-8")
    headers = {"Authorization": f"Bearer {token}", "Content-Type": "application/json"}
    last_err = None
    for attempt in range(5):
        try:
            resp = SESSION.post(url, data=body, headers=headers, timeout=12)
            out = resp.json()
            if out.get("success"):
                return
            last_err = out.get("errors")
        except Exception as exc:  # 偶发 TLS 握手超时/网络错误，退避重试
            last_err = str(exc)
        time.sleep(2 * (attempt + 1))
    raise SystemExit(f"D1 写入失败: {last_err}")


SQL_UPSERT_HEAD = """
INSERT INTO steam_item_basic (
    id, cid, hashname, gameid, cname, buffid, kind,
    steamsellmax, steambuymax, sellprice, buyprice, sellnum, buynum,
    upby, uptime, idpk
) VALUES
"""

SQL_UPSERT_TAIL = """
ON CONFLICT(hashname) DO UPDATE SET
    gameid = excluded.gameid, cname = excluded.cname, buffid = excluded.buffid,
    kind = excluded.kind, steamsellmax = excluded.steamsellmax,
    steambuymax = excluded.steambuymax, sellprice = excluded.sellprice,
    buyprice = excluded.buyprice, sellnum = excluded.sellnum,
    buynum = excluded.buynum, upby = excluded.upby, uptime = excluded.uptime
"""


def build_batch(batch: list) -> tuple[str, list]:
    placeholders = []
    params = []
    for r in batch:
        # 16 列：id, cid, hashname, gameid, cname, buffid, kind,
        # steamsellmax, steambuymax, sellprice, buyprice, sellnum, buynum,
        # upby, uptime, idpk
        row_params = [
            row_id(r["hashname"]), "", r["hashname"], r["gameid"], r["cname"],
            r["buffid"], r["kind"], r["steamsellmax"], r["steambuymax"],
            r["sellprice"], r["buyprice"], r["sellnum"], r["buynum"],
            "seed", CN_STAMP, 0,
        ]
        slots = ["?" for _ in row_params]
        params.extend(row_params)
        placeholders.append("(" + ",".join(slots) + ")")
    sql = SQL_UPSERT_HEAD + ", ".join(placeholders) + SQL_UPSERT_TAIL
    return sql, params


def main() -> None:
    ap = argparse.ArgumentParser(description="把 pro_steam 导出价格 JSON 灌入中心 D1 basic")
    ap.add_argument("input", help="pro_steam 导出的 JSON 文件路径")
    args = ap.parse_args()

    data = json.loads(Path(args.input).read_text(encoding="utf-8"))
    if isinstance(data, dict):
        data = data.get("items") or data.get("data") or []
    rows = [r for r in (normalize(x) for x in data) if r]
    if not rows:
        raise SystemExit("导入数据为空，未写入")

    token = read_cfg("cf_token", "CLOUDFLARE_API_TOKEN")
    account = read_cfg("cf_account_id", "CLOUDFLARE_ACCOUNT_ID")
    d1_id = read_cfg("d1_db_id", "D1_DB_ID")

    batches = [rows[i:i + BATCH] for i in range(0, len(rows), BATCH)]
    tasks = [build_batch(b) for b in batches]
    done = 0
    lock = threading.Lock()

    def work(task: tuple[str, list]) -> None:
        sql, params = task
        d1_exec(account, token, d1_id, sql, params)

    with ThreadPoolExecutor(max_workers=WORKERS) as ex:
        futures = [ex.submit(work, t) for t in tasks]
        for fut in as_completed(futures):
            fut.result()  # 失败在此抛错，带重试已在 d1_exec
            with lock:
                done += 1
                if done % 20 == 0 or done == len(tasks):
                    print(f"批次 {done}/{len(tasks)}（累计 {min(done * BATCH, len(rows))} 条）")

    print(f"完成：共写入 {len(rows)} 条到 steam_item_basic")


if __name__ == "__main__":
    main()
