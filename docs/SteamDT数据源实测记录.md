---
name: SteamDT 数据源实测记录
overview: 2026-12-15 对 SteamDT 开放平台 API 的调研 + 用真实 API Key 实测，判断能否替代自建 buffscan / steamscan 采集。含接口权限、返回结构、实测数据、发现的坑。
date: 2026-12-15
status: 实测记录，结论待用户最终拍板
---

# SteamDT 数据源实测记录

> 建立：2026-12-15
> 背景：讨论"行情站数据怎么来""能否用免费/低价 API 替代自建采集"时，对 SteamDT 开放平台做了调研与实测。

---

## 一、结论先行

| 问题 | 结论 |
|---|---|
| API Key 页面是否关闭 | 没关，只是域名从 `gcdn.steamdt.com` 重定向到 `www.steamdt.com`，页面称 API/MCP 面向所有用户开放申请 |
| 数据是否实时 | ✅ 实测时间戳为当天，延迟极低 |
| 价格口径 | **人民币元（CNY）**，非 USD |
| BUFF 在售/求购价 | ✅ 完整、合理，可替代 buffscan 取价 |
| STEAM 在售价 | ✅ 有值，可替代 steamscan 在售部分 |
| **STEAM 求购价** | ❌ **接口恒返回 0，拿不到**（不是 Steam 没有求购，是数据源不提供） |
| 成交量 | ❌ K线接口明确"不包含成交数据" |
| 能否全替代 steamscan | 在售价能换；**求购价换不了**（需另找 Steam 社区公开 Order Histogram） |
| 战略建议 | 前期用 API 快速起量省成本；保留自有采集做差异化 + 交叉验证，不急着砍 |

---

## 二、接口权限表（用户提供，官方）

| 接口 | 用途 | 权限/限流 |
|---|---|---|
| `/open/cs2/v1/wear` | 检视链接查磨损度 | 每小时 36000 次 |
| `/open/cs2/v2/wear` | ASMD 参数查磨损度 | 每小时 36000 次 |
| `/open/cs2/v1/inspect` | 检视链接生成检视图（需先有磨损度） | **每日 100 次** |
| `/open/cs2/v2/inspect` | ASMD 生成检视图 | **每日 100 次** |
| `/open/cs2/v1/price/single` | 单品价格 | 每分钟 60 次 |
| `/open/cs2/v1/price/batch` | 批量价格 | **每分钟 1 次**（一次可塞 100 个） |
| `/open/cs2/v1/base` | 全量饰品基础信息 | **每日 1 次** |
| `/open/cs2/item/v1/kline` | 饰品 K 线 | 每分钟 120 次 |
| `/open/cs2/v1/price/avg` | 全平台近 7 天均价（文档有，权限表未列） | 实测可通 |

**吞吐量测算**：batch 每分钟 1 次 × 每次 100 个 = 每分钟 100 个。队列每天几百~上千个 → 约 10 分钟跑完，绰绰有余；全量 4.5 万件 → 约 456 次 / 7.6 小时，一天可扫完。**注意加节流，否则触发 4005 限流。**

---

## 三、各接口返回结构（实测）

### 3.1 `/open/cs2/v1/base` 基础信息

- 用法：每天调 1 次，返回后**落库保存**，后续所有接口都拿这里的 `marketHashName` 去查。
- 实测：**45,620 件**饰品，12.4 MB。
- 单条结构：

```json
{
  "name": "AWP | 响尾蛇 (略有磨损)",
  "marketHashName": "AWP | Pit Viper (Minimal Wear)",
  "platformList": [
    {"name": "C5", "itemId": "22313"},
    {"name": "HALOSKINS", "itemId": "22313"},
    {"name": "YOUPIN", "itemId": "2923"},
    {"name": "BUFF", "itemId": "34123"}
  ]
}
```

- 各平台映射数量：C5 45606 / BUFF 38078 / HALOSKINS 37244 / YOUPIN 35804。
- 价值：可直接作为**全量商品清单来源**，省掉自己维护饰品字典。

### 3.2 `/open/cs2/v1/price/single` 与 `/price/batch` 价格

两者返回**同一套字段**（single 传 1 个名字、batch 传多个）。每个平台一条：

```json
{
  "platform": "BUFF",
  "platformItemId": "35862",
  "sellPrice": 29.36,     // 在售价（出售底价）
  "sellCount": 19,        // 在售数量
  "biddingPrice": 19.4,   // 最高求购价
  "biddingCount": 2,      // 求购数量
  "updateTime": 1797319874
}
```

### 3.3 `/open/cs2/item/v1/kline` K 线

- 请求参数：`marketHashName`（必填）、`type`（1~3，必填，实测 type=1 为小时级）、`platform`（可选，ALL/BUFF/YOUPIN/C5/STEAM/HALOSKINS）、`specialStyle`（可选）。
- 返回：`data` 是二维数组，每个点 5 个字段：

```json
["1797318000", 147.99, 147.99, 147.99, 147.99]
// [更新时间(字符串秒级时间戳), 开盘, 收盘, 最高, 最低]
```

- 实测 AK-47 红皮（BUFF, type=1）返回 **2159 个点**。
- 注意：文档明确"不包含成交数据"，只能看价格走势，拿不到成交量。

### 3.4 `/open/cs2/v1/price/avg` 近 7 天均价

- 请求：`GET /open/cs2/v1/price/avg?marketHashName=xxx`
- 返回：`avgPrice`（总均价）+ `dataList[{platform, avgPrice}]`。
- 实测 AK-47 表面淬火：总均 1161.07；STEAM 1365.14 / BUFF 1106.63 / YOUPIN 1089.64 / C5 1118.07 / HALOSKINS 1125.85。
- 价值：过滤短期炒作/闪崩噪音，可作为 buysell 的 `buyrmb` 兜底参考，或"现价 vs 7 日均偏离度"套利信号。

---

## 四、实测数据样本（10 个物品，BUFF vs STEAM）

一次 batch 调用，10 个物品全部返回成功：

| 物品 | BUFF 售/购 | STEAM 售/购 |
|---|---|---|
| AWP 响尾蛇(略磨) | 4.80 / 4.70 | 5.96 / **0** |
| AUG 变色龙(久沙) | 415.0 / 391.0 | 539.58 / **0** |
| AUG 翅膀(崭新) | 79.0 / 51.0 | 71.37 / **0** |
| Five-SeveN 耍猴(久沙) | 67.88 / 64.0 | 76.39 / **0** |
| Nova 骷髅(略磨) | 29.36 / 19.4 | 34.51 / **0** |
| StatTrak 沙鹰 纳迦(破损) | 20.99 / 21.7 | 26.4 / **0** |
| AWP 响尾蛇(久沙) | 4.8 / 4.7 | 5.96 / **0** |
| MP7 核心(久沙) | 1.81 / 1.2 | 2.01 / **0** |
| AUG 变色龙(久沙) / Torque(崭新) | 50.68 / 44.4 | 62.72 / **0** |
| FAMAS 殖民(破损) | 0.22 / 0.02 | 0.26 / **0** |

> 注：AUG 翅膀出现 BUFF 79 > STEAM 71.37 的倒挂，说明数据真实反映市场。

---

## 五、发现的坑（重点）

1. **4 个僵尸平台**：WAXPEER / DMARKET / CSMONEY / SKINPORT 返回全 0，时间戳停在 2025 年 7-9 月。真正有效的只有 **BUFF / YOUPIN / C5 / STEAM / HALOSKINS** 五家。用前必须过滤 0 值和过期时间戳。

2. **STEAM 求购价恒为 0**：实测所有物品 STEAM 的 `biddingPrice=0`。查证 Steam 官方 FAQ，Steam 社区市场**确实有 Buy Order（订购单）机制**且列表公开。所以真相是 **SteamDT 不提供 Steam 求购数据**，不是 Steam 没有求购。`llms.txt` 全部接口中也无单独的 Steam 求购接口。

3. **求购价异常偶发**：早期实测 AWP 渐变之景曾出现 C5 求购 790 > 在售 593、YOUPIN 求购 5200 的离谱值，疑因求购价绑定 float 等单件条件而响应不含条件。**求购价不能无条件信任**，要做异常过滤，不能直接算套利。

4. **币种口径**：价格是 CNY。buysell 公式里 `steamsell * usa`（USD×汇率）若改用此数据，**要去掉 `usa`**，避免重复换算。

5. **限流**：batch 每分钟 1 次，密集调用触发 `4005 当前接口请求已达到上限`。代码必须加节流。

---

## 六、替代结论

| 职能 | 能否用 SteamDT API 替代 | 说明 |
|---|---|---|
| BUFF 在售价/求购价 | ✅ 完全能 | 数据齐、合理、实时 |
| STEAM 在售价 | ✅ 能 | CNY 口径，公式去掉 usa |
| STEAM 求购价 | ❌ 不能 | API 恒 0；需另找 Steam 社区公开 Order Histogram |
| 全量饰品字典 | ✅ 能 | base 接口 4.5 万件 |
| K线走势 | ✅ 能 | 无成交量 |
| 成交量 | ❌ 不能 | 接口不带成交数据 |

> **战略取舍**：全用 API = 放弃自有数据资产和积分闭环的基础。前期替代省事可以，长期是否保留采集待用户拍板。

---

## 七、相关文档

- `商业模式草稿.md` —— 变现模式与积分闭环
- `竞品调研-发布必要性.md` —— Steamauto 等竞品
- `00_新定位草稿.md` —— 产品定位
