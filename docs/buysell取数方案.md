---
name: buysell 取数方案（改版扫描程序）
overview: 2026-12-15 定的取数架构——实时三价走 SteamDT API，steambuy 用历史并加过期降级，buyrmb 照旧每天算一次写基础表。供改版扫描程序时对照。
date: 2026-12-15
status: 方案已定，待改版实现
---

# buysell 取数方案（改版扫描程序）

> 建立：2026-12-15
> 背景：实测 SteamDT API 后，决定改版扫描程序——砍掉实时采集，改用 API 出实时价；steambuy 用历史兜底。

---

## 一、buysell 需要的数据与来源分工

核心公式（`buysell/calc.rs`）：

```
cost = if buyrmb > 0 { buyrmb } else { max(buffbuy, steambuy × usa) }
sper（b2steam）= (steamsell × 0.87 × usa − cost) / cost
bper（s2buff） = (buffsell × 0.95 − cost) / cost
```

字段到基础表的映射（`calc.rs:88-99`）：

| buysell 字段 | 基础表字段 | 单位 | 来源分工（本次定的） |
|---|---|---|---|
| `steamsell` | Steam 在售价 | 美分 | 🟢 **SteamDT API 实时**（platform=STEAM sellPrice） |
| `buffsell` | BUFF 在售价 | 分 | 🟢 **SteamDT API 实时**（platform=BUFF sellPrice） |
| `buffbuy` | BUFF 求购价 | 分 | 🟢 **SteamDT API 实时**（platform=BUFF biddingPrice） |
| `steambuy` | `steambuymax` | 美分 | 🟡 **历史库**（API 拿不到，恒 0） |
| `steambuynum` | `steambuynum` | 个 | 🟡 **历史库**（L5 分层用，见第五节） |
| `buyrmb` | `buyrmb` | 人民币分 | 🟢 每天算一次写基础表（算法另定） |

> ⚠️ **币种口径**：SteamDT 价格是 **CNY**；代码里 `steamsell`/`steambuy` 是**美分**、要乘 `usa`。用 API 数据时必须统一口径——**要么把 API 的 CNY 反算回美分，要么改公式直接用 CNY**，二者只能取一，不能混用（否则重复换算）。这是改版第一件要定死的事。

---

## 二、实时三价：走 SteamDT `/price/batch`

- 接口：`POST /open/cs2/v1/price/batch`，每分钟 1 次，一次最多 100 个 marketHashName。
- 从返回里按 `platform` 取：
  - `STEAM` → `sellPrice` = steamsell
  - `BUFF` → `sellPrice` = buffsell
  - `BUFF` → `biddingPrice` = buffbuy
- **过滤规则**：`sellPrice/biddingPrice = 0` 或 `updateTime` 过期（4 小时阈值 `PRICE_MAX_AGE_HOURS`）的数据不用。
- **僵尸平台**：WAXPEER/DMARKET/CSMONEY/SKINPORT 恒 0，直接忽略。
- **节流**：每分钟 1 次，代码必须限流，否则触发 4005。队列几百~上千个约 10 分钟跑完。
- marketHashName 来源：`/base` 每天拉一次全量字典（4.5 万件）落库。

---

## 三、steambuy：用历史 + 过期降级（关键设计）

SteamDT **不提供 Steam 求购价**（实测 `platform=STEAM` 的 `biddingPrice` 恒 0；Steam 官方市场其实有 Buy Order，但该数据源不返回）。

处理方案：

1. **用历史库**：扫描程序此前采过的 `steambuymax` 保留，继续作为 steambuy 来源。
2. **带时间戳**：存历史价时记录采集时间。
3. **过期降级**（防算错利润，最重要）：
   - 陈旧 steambuy **偏高** → cost 高估 → 利润算低 → 保守、漏机会（安全）
   - 陈旧 steambuy **偏低** → cost 低估 → 利润算高 → **可能误判亏本卖（危险）**
   - 因此：**超过阈值（建议 3 天）的 steambuy 不许进 `max()`，cost 退回只用 buffbuy 单侧**。
4. **注意 max 的实际影响**：只有 `steambuy × usa > buffbuy` 时 steambuy 才主导 cost；平时实时 buffbuy 就兜住了，陈旧值不参与。所以过期降级的代价只是少了半个兜底，不会算错。

---

## 四、buyrmb：照旧每天算一次

- 每天算一次写 `steam_item_basic.buyrmb`，算法后面再定。
- buysell 运行时 `buyrmb > 0` 就直接用，不走兜底——**这是主路径**，steambuy 只在 buyrmb 缺失时才用。
- 所以 steambuy 的陈旧问题影响面很小（只在 buyrmb=0 的物品上），进一步降低风险。

---

## 五、L5 分层的 steambuynum（改版时要一起处理）

- L5「有求购」判定：`steambuynum >= 3`（`calc.rs:43-51,195`）。
- **已知 BUG**：采集端没采上来，2.1 万条里 85% 是 0，L5 命中率极低；用户此前决定"保留 L5、回头修采集端、不在 buysell 侧换数据源"。
- **本次改版正好是"修采集端"的时机**：
  - SteamDT API 的 `biddingCount`（求购数量）来自第三方平台，**不是 Steam 社区市场的求购人数**，语义不同，不能直接拿来当 `steambuynum`。
  - 要恢复 L5，得确认 `steambuynum` 的真实来源（Steam 社区市场 Buy Order 深度）能否采到；采不到就维持现状（L5 低命中），不要拿 BUFF 的 buynum 顶替（此前已决定暂不启用）。
  - **此点待用户拍板**，本次改版先不擅自动 L5 逻辑。

---

## 六、改版检查清单

- [ ] 币种口径统一（API CNY vs 代码美分 × usa）——第一优先级
- [ ] `/base` 每天拉全量字典落库
- [ ] `/price/batch` 加节流（1 次/分、100 个/次）+ 过滤 0 值/过期/僵尸平台
- [ ] steambuy 历史库加时间戳 + 3 天过期降级到 buffbuy 单侧
- [ ] 保留采集链路（不整删），历史库是 steambuy 来源也是数据资产根基
- [ ] steambuynum / L5 单独评估，不擅自改

---

## 七、相关文档

- `SteamDT数据源实测记录.md` —— 接口权限、返回结构、实测数据、坑
- `商业模式草稿.md` —— 变现模式与积分闭环
- `../buysell/calc.rs`（本地代码）—— 公式与字段定义的权威来源
