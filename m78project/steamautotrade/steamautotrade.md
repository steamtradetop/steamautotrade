# steamautotrade

> apisys: steamautotrade（开源客户端项目专属知识）

本目录是项目知识库的一级分类（apisys）。二级为 apimicro（模块/能力域），三级为 apiobj（类/能力/步骤），知识条目 Markdown 放在 apiobj 目录下。

| apimicro | 说明 | apiobj 数 | 链接 |
|---|---|---|---|
| *(待填充)* | | | |

## 模块参考（代码侧）

- `crates/openscan-client/`：开源客户端（二进制 Steamtop），本地服务 + 内嵌页面
- `crates/svcbase/`：基础库（金额换算、日志等）
- `cf-worker/`：Cloudflare 中心（只汇总数据，不跑策略）
