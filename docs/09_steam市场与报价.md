---
name: Steam 市场与交易报价（09/12）
overview: 本轮补齐的 Steam 侧执行能力（L2 上架/撤单/改价、L3 钱包与挂单消失、L4 发/接报价 + SDA 确认）的设计与边界；协议动作全部在 steam-kit，本仓只做决策与落库。
status: 已实现（L2 / L3 / L4 全部动作落地）
date: 2026-12-27
todos:
  - id: split
    content: 协议动作只在 steam-kit，本仓不复制协议实现
    status: completed
  - id: money
    content: 金额一律人民币分；买家支付价与卖家到手价按约 15% 手续费换算
    status: completed
  - id: confirm
    content: SDA 确认只批准显式给出的 id，不提供"全批"默认路径
    status: completed
  - id: gap
    content: 成交流水与列收到的报价已补齐，二者的限速与翻页边界写在第六节
    status: completed
---

# Steam 市场与交易报价

> 文档序号：**09 / 12**
> 建立：2026-12-27
> 关联：`steam-kit`（MIT 基础动作库）、`03_功能详述.md`（M9 执行引擎）

---

## 一、这次做了什么

| 层 | 能力 | 状态 |
|---|---|---|
| **L2 卖** | 读我的 Steam 在售挂单、单件上架、撤单、改价（撤旧挂新）、批量改价计划与执行 | 已实现 |
| **L3 收** | 钱包余额快照（可用/待处理）、挂单消失记录（事实性）、**精确成交流水**（买入/卖出、成交价） | 已实现 |
| **L4 报价** | **列出收到的报价**、发送交易报价、接受指定报价、拉取待确认动作、按勾选批准 | 已实现 |

Steam 社区市场**成交不需要手机确认**（低风险官方接口）；**交易报价才需要 SDA**。这条区别决定了 L2 可以快速做、L4 必须慢一步并配确认面板。

## 二、分层：谁做什么

```
UI（本机内嵌窗口：WebView2 / WKWebView；服务只绑 127.0.0.1，不开浏览器）
  └─ openscan-client（本仓）
       ├─ 决策：目标到手价 = max(底价, 参照价 × 系数)
       ├─ 落库：steam_listing / steam_wallet / steam_listing_gone / steam_market_event
       └─ steam-kit（MIT 公开库）
            ├─ market：sellitem / removelisting / 在售单扫描 / 钱包 / 成交流水（QueryMyHistory）
            └─ trade：send_offer / accept_offer / 确认（SDA 签名）/ 列收到的报价（报价页解析）
```

本仓**不复制**任何协议实现。缺能力就在 kit 新增，本仓只调用——这条与"开源壳+私有核心"的分层一致：协议动作公开可审计，决策逻辑各写各的。

## 三、金额口径

- 单位一律**人民币分**（`i64` fen）。
- `price_fen` = **买家支付价**（Steam 页面显示价）；`receive_fen` = **卖家到手价**。
- 换算按 15% 手续费估算（Steam 5% + 游戏 10%）：
  `receive = price - ceil(price × 15%)`，反之 `price = receive + ceil(receive × 15%)`。
- **这条是近似**：Steam 实际按"卖家输入到手价 → 前端算买家价"逐分取整，近似会有 1~2 分误差。误差只影响挂价位次，不影响资金安全；后续有实测账号时可用真实成交价校准 `FEE_PERCENT` 常量。

## 四、定价口径

目标到手价 = `max(底价, 参照价 × 系数)`

- **参照价**：库存快照里同一 `market_hash_name` 的 **BUFF 在售最低价**（人民币分）。没有参照价的饰品不参与自动改价——宁可不动，不凭猜测定价。
- **系数**：`app_config.steam_markup_pct`，默认 100（等于参照价）。
- **底价**：`strategy_price_limit` 单件覆盖；为 0 时用 `app_config.default_floor_fen` 全局底价；再为 0 表示不设底线。
- 与 BUFF 侧"绝对底价拦截"同一个口径，避免两套策略互相矛盾。

> 为什么不用 Steam 自己的最低在售价做参照：本仓只拿得到**自己账号**的挂单，拿不到全站最低价；`inventory_item.steamsell` 是美元美分且仓内没有汇率模块。用 BUFF 人民币价做参照是国内客户最直观、且数据已在本地的一条路。

## 五、表与接口

### 表（`sqlfile/openscan/*.sql`，`store.rs::open()` 启动即建）

| 表 | 语义 | 关键列 |
|---|---|---|
| `steam_listing` | 当前在售快照（整表替换） | `listingid` UNIQUE、`price_fen`、`receive_fen` |
| `steam_wallet` | 钱包余额快照（追加式） | `balance_fen`、`pending_fen`、`uptime` |
| `steam_listing_gone` | 已消失挂单（只记一次） | `listingid`、`last_price_fen`、`gone_at` |
| `steam_market_event` | 成交流水（追加式，`account_id + event_key` 去重） | `kind`（buy/sell）、`price_fen`、`event_key`、`event_date` |

### 接口

| 方法 | 路径 | 说明 |
|---|---|---|
| GET | `/api/market/listings?account_id=` | 本地在售快照（不联网） |
| POST | `/api/market/accounts/:id/listings/refresh` | 拉远端快照 + 差分记 gone |
| GET | `/api/market/accounts/:id/candidates` | 可上架候选（可市场交易且未在架） |
| POST | `/api/market/accounts/:id/list` | 上架（入参 `receive_fen`） |
| POST | `/api/market/accounts/:id/cancel` | 撤单 |
| POST | `/api/market/accounts/:id/reprice` | 改价（撤旧挂新） |
| GET | `/api/market/accounts/:id/reprice/plan` | 改价计划（只读） |
| POST | `/api/market/accounts/:id/reprice/apply` | 批量改价（`assetids` 可选过滤） |
| GET/POST | `/api/market/accounts/:id/wallet[/refresh]` | 钱包快照 / 读取余额 |
| GET | `/api/market/accounts/:id/listings/gone` | 已消失挂单 |
| GET | `/api/market/accounts/:id/history?limit=` | 本地成交流水（不联网，默认 200 条） |
| POST | `/api/market/accounts/:id/history/refresh` | 从 Steam 拉成交流水并落库 |
| GET | `/api/trade/accounts/:id/offer/incoming` | 列出收到的报价（报价号 + 对方 steamid64） |
| POST | `/api/trade/accounts/:id/offer/send` | 发送报价（`partner` 17 位、`assetids`、`message`） |
| POST | `/api/trade/accounts/:id/offer/accept` | 接受指定报价（`tradeofferid`、`partner`） |
| GET | `/api/trade/accounts/:id/confirmations` | 待确认动作 |
| POST | `/api/trade/accounts/:id/confirmations/accept` | 按 `ids` 批准 |

## 六、边界与未完成项（写清楚，别让后面的人猜）

1. **成交流水走新版接口**：Steam 2026-12 改版后 `/market/myhistory/render` 对所有会话 404，登录态统一改走 `GET /market/actions?q=QueryMyHistory&qp=[start,50]`。一次性拉不全时按下面三条处理：同账号请求间隔 ≥15s；429 冷却 60s 只重试一次；**第一页就 429** 时回退 SSR `/market/history`——SSR 只含前 50 条、URL 翻页参数无效，此时结果标记 `incomplete=true`，UI 提示"只拿到第一页，稍后再刷"。
2. **`steam_listing_gone` 仍不猜原因**：挂单消失可能是成交、手动撤单或审核未过，官方接口不区分。这张表只记事实；要确认是否成交看 `steam_market_event`。
3. **成交流水的买卖金额口径不同**：`kind=buy` 的 `price_fen` 是买家支付价（含手续费），`kind=sell` 是卖家到手价（已扣手续费），**不能直接相加比较**，UI 分开统计。
4. **列收到的报价只取第一页**：解析 `/profiles/{steamid}/tradeoffers`，最多 20 条（kit `MAX_OFFERS`）。实战约束都在 kit 的 `trade::incoming` 里：必须 `http1_only` + 桌面 Chrome UA（HTTP/2 指纹会被 WAF 拦成 429 空体）、禁自动重定向、`302 -> /id/{vanity}/tradeoffers` 是 vanity 规范化不是未登录（follow 一次再判断）。
5. **报价页面的另一半代价**：列报价只需要 cookie + steamid，不要求 SDA；批准确认才需要 SDA 解密。两者分开取凭据，避免"没 SDA 就看不到报价列表"。
6. **SDA 确认的口径**：只批勾选的 id；`ids` 为空直接报错，不给"一次全批"的默认路径。这与私有仓的护栏思路一致——自动化的每一步都要有人点过。
7. **代理口径不变**：所有 Steam 请求走已配置代理，`socks5://` 统一升级为 `socks5h://`（`kit_normalize_proxy`），避免 DNS 泄漏导致出口不匹配。
8. **BUFF 指令未新增**：本轮不碰 BUFF 写接口；`cancel_buy_order`（撤 BUFF 求购）仍未进 kit。

## 七、验收标准（能自己跑）

- `cargo test -p openscan-client` 全绿（当前 78 条）；`cd steamkit && cargo test` 全绿（当前 64 条）。
- 成交流水：点「刷新成交流水」后 `/api/market/accounts/:id/history` 应出现 buy/sell 行；重复刷新不产生重复行（`event_key` 去重）。
- 列报价：点「刷新收到的报价」应列出待接受报价；行内「接受」走原有确认弹窗，不新增自动接受路径。
- 上架 → 刷新 → 快照里出现该 `listingid`；再撤单 → 刷新 → 该行消失且落进 `steam_listing_gone`。
- 改价：把到手价设成明显不同的值，执行后 `listingid` 变化（撤旧挂新），旧号进 gone 表。
- 报价：给自己发报价被拦（"不能给自己发报价"）；`partner` 非 17 位被拦；确认批准时不勾选被拦。
