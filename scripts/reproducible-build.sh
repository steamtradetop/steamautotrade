#!/usr/bin/env bash
# 可复现构建：公开部分（client / svcbase / protocol / cf 骨架）源码哈希清单。
# 私有算法库以二进制制品在内部 CI 注入，外部无法验证源码——架构 07 已说明此代价。
set -euo pipefail
cd "$(dirname "$0")/.."
echo "== 开源部分源码哈希 =="
find crates cf-worker -type f \( -name '*.rs' -o -name 'Cargo.toml' \) \
  | sort | xargs sha256sum
echo "== 构建 =="
cargo build --release --workspace
echo "完成。外部可用上面哈希核对二进制是否由声明源码编出。"
