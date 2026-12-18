#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""
快照 Release 发布脚本（中心侧工具，开源仓不内置任何 token）。

把字典/价格静态快照产物上传到 GitHub Release（tag 独立于客户端版本号）：
  - tag `dict`  → items.json.gz + manifest.json
  - tag `price` → prices.json.gz + manifest.json

快照 Release 必须标为预发布（prerelease），否则会被 GitHub 选为 `/releases/latest`，
顶替客户端版本号、破坏客户端更新检查。客户端按固定 tag URL 拉取，预发布不影响下载。

凭据来源（不入库）：环境变量 GITHUB_TOKEN > 解析 ~/.git-credentials 中 github.com 条目。

用法示例：
  python3 scripts/publish_snapshot_release.py \
      --tag price --dir cf-worker/price-snapshot \
      --assets prices.json.gz manifest.json \
      --name "价格现价快照（独立于客户端版本）"
"""

import argparse
import re
from pathlib import Path

import requests

REPO = "steamtradetop/steamautotrade"
API = f"https://api.github.com/repos/{REPO}"
HEADERS = {"User-Agent": "snapshot-release-agent", "Accept": "application/vnd.github+json"}


def read_token() -> str:
    import os

    env = os.environ.get("GITHUB_TOKEN", "").strip()
    if env:
        return env
    cred = Path.home() / ".git-credentials"
    if cred.exists():
        m = re.search(r"https://[^:]+:([^@]+)@github\.com", cred.read_text())
        if m:
            return m.group(1)
    raise SystemExit("未找到 GitHub token：设置 GITHUB_TOKEN 或在 git-credentials 中保存 github.com 条目")


def content_type(name: str) -> str:
    if name.endswith(".gz"):
        return "application/gzip"
    if name.endswith(".json"):
        return "application/json"
    return "application/octet-stream"


def find_release(session: requests.Session, tag: str):
    resp = session.get(f"{API}/releases", headers=HEADERS, timeout=20)
    resp.raise_for_status()
    for rel in resp.json():
        if rel["tag_name"] == tag:
            return rel
    return None


def ensure_release(session: requests.Session, tag: str, name: str, body: str) -> dict:
    rel = find_release(session, tag)
    if rel:
        return rel
    payload = {
        "tag_name": tag,
        "target_commitish": "main",
        "name": name,
        "body": body,
        "prerelease": True,  # 关键：排除出 /releases/latest，避免顶替客户端版本
        "make_latest": "false",
    }
    resp = session.post(f"{API}/releases", headers=HEADERS, json=payload, timeout=20)
    if not resp.ok:
        raise SystemExit(f"创建 Release 失败: {resp.status_code} {resp.text[:200]}")
    return resp.json()


def upload_asset(session: requests.Session, release_id: int,
                 asset_name: str, file_path: Path) -> None:
    # 同名旧资产先删除，保证幂等覆盖
    rel = session.get(f"{API}/releases/{release_id}", headers=HEADERS, timeout=20).json()
    for old in rel.get("assets", []):
        if old["name"] == asset_name:
            d = session.delete(old["url"], headers=HEADERS, timeout=20)
            if not d.ok:
                raise SystemExit(f"删除旧资产 {asset_name} 失败: {d.status_code}")

    data = file_path.read_bytes()
    upload_url = f"https://uploads.github.com/repos/{REPO}/releases/{release_id}/assets"
    resp = session.post(
        upload_url,
        params={"name": asset_name},
        headers={**HEADERS, "Content-Type": content_type(asset_name)},
        data=data,
        timeout=60,
    )
    if not resp.ok:
        raise SystemExit(f"上传 {asset_name} 失败: {resp.status_code} {resp.text[:200]}")
    out = resp.json()
    print(f"  资产 {asset_name}: {out.get('size')} 字节")


def main() -> None:
    ap = argparse.ArgumentParser(description="上传字典/价格快照到 GitHub Release（预发布）")
    ap.add_argument("--tag", required=True, help="Release tag，如 dict / price")
    ap.add_argument("--dir", required=True, help="快照产物所在目录")
    ap.add_argument("--assets", required=True, nargs="+", help="要上传的文件名（相对 --dir）")
    ap.add_argument("--name", default="快照（独立于客户端版本）")
    ap.add_argument("--body", default="中心静态快照，供客户端首拉；按天历史由客户端本地维护。")
    args = ap.parse_args()

    token = read_token()
    base = Path(args.dir)
    missing = [a for a in args.assets if not (base / a).exists()]
    if missing:
        raise SystemExit(f"缺少产物文件: {missing}")

    session = requests.Session()
    session.headers["Authorization"] = f"Bearer {token}"
    rel = ensure_release(session, args.tag, args.name, args.body)
    release_id = rel["id"]
    print(f"Release {args.tag} (id {release_id})，上传 {len(args.assets)} 个资产：")
    for asset in args.assets:
        upload_asset(session, release_id, asset, base / asset)
    print("完成。")


if __name__ == "__main__":
    main()
