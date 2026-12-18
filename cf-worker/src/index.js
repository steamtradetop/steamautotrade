/**
 * OpenScan center Worker (public skeleton, Cloudflare D1).
 *
 * 表结构逐列对齐 pro_steam `steam_item_basic`（表名/列名/类型/索引不变，便于后续与中心交互）：
 *   Steam 侧：steamsellmax/min、steambuymax/min、steamsellnum、steambuynum、isdown
 *   BUFF 侧：buffid、sellprice、buyprice、sellnum、buynum、rentprice、kind
 *   元数据：id、cid、hashname(唯一)、gameid、cname、profit、buyrmb、upby、uptime、remark1-6
 *
 * 首版公开端点：
 *   GET  /                 健康检查
 *   GET  /api/price        按 hashname 查询当前价（steam_item_basic）
 *   POST /api/price/upload 客户端上报公开行情（值无变化则跳过；传 0 保留旧值）
 *
 * 边界：
 *  - 只存取公开行情（价、量），接口不接收、不存储任何账号 Cookie。
 *  - 私有算法（脏数据过滤 / 交叉验证 / 可信度 / 策略决策）由内部 CI 以二进制注入，
 *    本公开骨架只做路由装配与 D1 读写，不含私有实现。
 *  - 业务日期/时间戳按中国时区 UTC+8；CF 免费额度按 UTC 0 点重置，两者不混用。
 */

const CN_OFFSET_MS = 8 * 3600 * 1000;

/// 当前中国时区时间（UTC 时间加 8 小时，分量用 UTC 取，即北京时间）。
function cnNow() {
  return new Date(Date.now() + CN_OFFSET_MS);
}

function pad(n) {
  return String(n).padStart(2, "0");
}

/// 中国日期 YYYY-MM-DD。
function cnDate(d) {
  return `${d.getUTCFullYear()}-${pad(d.getUTCMonth() + 1)}-${pad(d.getUTCDate())}`;
}

/// 中国时间戳 YYYY-MM-DD HH:MM:SS。
function cnStamp(d) {
  return `${cnDate(d)} ${pad(d.getUTCHours())}:${pad(d.getUTCMinutes())}:${pad(d.getUTCSeconds())}`;
}

function json(body, status = 200) {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json; charset=utf-8" },
  });
}

function toInt(v) {
  const n = Number(v);
  return Number.isFinite(n) && n > 0 ? Math.trunc(n) : 0;
}

/// 确定性主键：首版用 hashname 派生（basic 唯一索引在 hashname，查询不依赖 id 格式）；
/// 后续中心采集脚本切雪花 ID 时不改表结构。
function basicId(hashname) {
  let h = 0;
  for (let i = 0; i < hashname.length; i++) {
    h = (h * 31 + hashname.charCodeAt(i)) >>> 0;
  }
  return `c${h.toString(16)}`;
}

/// 规整上报条目。兼容两套键名：inventory_item 风格（steamsell/sellprice_fen/...）与
/// protocol ScanItem 风格（steam_sell_usd_fen/buff_sell_fen/...）。
function normalizeItem(raw) {
  const hashname = String(raw.hashname || raw.market_hash_name || "").trim();
  if (!hashname) return null;

  const steamsell = toInt(raw.steamsell ?? raw.steam_sell_usd_fen);
  const steambuy = toInt(raw.steambuy ?? raw.steam_buy_usd_fen);
  const sellprice = toInt(raw.sellprice_fen ?? raw.buff_sell_fen);
  const buyprice = toInt(raw.buffbuy_fen ?? raw.buff_buy_fen);
  const sellnum = toInt(raw.buff_sell_num ?? raw.sellnum);
  const buynum = toInt(raw.buff_buy_num ?? raw.buynum);

  return {
    hashname,
    gameid: toInt(raw.gameid) || 730,
    cname: String(raw.cname || "").slice(0, 120),
    kind: String(raw.kind || "").slice(0, 64),
    buffid: toInt(raw.buffid),
    steamsellmax: steamsell,
    steambuymax: steambuy,
    sellprice,
    buyprice,
    sellnum,
    buynum,
  };
}

const PRICE_FIELDS = [
  "steamsellmax", "steambuymax", "sellprice", "buyprice", "sellnum", "buynum", "buffid",
];

async function handlePriceGet(env, url) {
  const name = (url.searchParams.get("marketHashName") || url.searchParams.get("hashname") || "").trim();
  if (!name) return json({ ok: false, error: "marketHashName required" }, 400);

  const row = await env.DB.prepare(
    "SELECT id, cid, hashname, gameid, cname, steamsellmax, steamsellmin, steambuymax, steambuymin, " +
      "steamsellnum, steambuynum, isdown, buffid, sellprice, buyprice, sellnum, buynum, rentprice, " +
      "profit, kind, buyrmb, upby, uptime " +
      "FROM steam_item_basic WHERE hashname = ?1"
  )
    .bind(name)
    .first();

  if (!row) return json({ ok: true, found: false, item: null }, 404);
  return json({ ok: true, found: true, item: row });
}

async function handleUpload(env, body) {
  const rawItems = Array.isArray(body.items) ? body.items : [];
  if (rawItems.length === 0) return json({ ok: false, error: "items empty" }, 400);

  const stamp = cnStamp(cnNow());
  let upserted = 0;
  let skipped = 0;
  let failed = 0;
  const failures = [];

  for (const raw of rawItems) {
    const it = normalizeItem(raw);
    if (!it) {
      failed += 1;
      failures.push("empty hashname");
      continue;
    }
    try {
      const existing = await env.DB.prepare(
        "SELECT id, cname, kind, steamsellmax, steambuymax, sellprice, buyprice, sellnum, buynum, buffid " +
          "FROM steam_item_basic WHERE hashname = ?1"
      )
        .bind(it.hashname)
        .first();

      // 合并：上报非 0 字段覆盖，0 保留旧值（对齐 pro_steam sync_from_* 语义）。
      const merged = existing
        ? {
            id: existing.id,
            cname: existing.cname || "",
            kind: existing.kind || "",
            steamsellmax: existing.steamsellmax || 0,
            steambuymax: existing.steambuymax || 0,
            sellprice: existing.sellprice || 0,
            buyprice: existing.buyprice || 0,
            sellnum: existing.sellnum || 0,
            buynum: existing.buynum || 0,
            buffid: existing.buffid || 0,
          }
        : { id: basicId(it.hashname), cname: "", kind: "", steamsellmax: 0, steambuymax: 0, sellprice: 0, buyprice: 0, sellnum: 0, buynum: 0, buffid: 0 };

      let unchanged = existing ? true : false;
      for (const k of PRICE_FIELDS) {
        if (it[k] > 0 && it[k] !== merged[k]) {
          merged[k] = it[k];
          unchanged = false;
        } else if (it[k] > 0 && it[k] === merged[k]) {
          // 同值，不改变
        } else if (it[k] === 0) {
          // 0 保留旧值
        }
      }
      if (it.cname && it.cname !== merged.cname) { merged.cname = it.cname; unchanged = false; }
      if (it.kind && it.kind !== merged.kind) { merged.kind = it.kind; unchanged = false; }

      if (unchanged) {
        skipped += 1;
        continue;
      }

      await env.DB.prepare(
        "INSERT INTO steam_item_basic " +
          "(id, cid, hashname, gameid, cname, steamsellmax, steamsellmin, steambuymax, steambuymin, " +
          "steamsellnum, steambuynum, isdown, buffid, sellprice, buyprice, sellnum, buynum, rentprice, " +
          "profit, kind, buyrmb, upby, uptime, idpk, remark, remark2, remark3, remark4, remark5, remark6) " +
          "VALUES (?1,'',?2,?3,?4,?5,0,?6,0,0,0,0,?7,?8,?9,?10,?11,0,0,?12,0,'client',?13,0,'','','','','','') " +
          "ON CONFLICT(hashname) DO UPDATE SET " +
          "gameid = excluded.gameid, cname = excluded.cname, steamsellmax = excluded.steamsellmax, " +
          "steambuymax = excluded.steambuymax, buffid = excluded.buffid, sellprice = excluded.sellprice, " +
          "buyprice = excluded.buyprice, sellnum = excluded.sellnum, buynum = excluded.buynum, " +
          "kind = excluded.kind, upby = excluded.upby, uptime = excluded.uptime"
      )
        .bind(
          merged.id, it.hashname, it.gameid, merged.cname,
          merged.steamsellmax, merged.steambuymax, merged.buffid,
          merged.sellprice, merged.buyprice, merged.sellnum, merged.buynum,
          merged.kind, stamp
        )
        .run();

      upserted += 1;
    } catch (err) {
      failed += 1;
      failures.push(`${it.hashname}: ${String(err && err.message || err)}`);
    }
  }

  return json({
    ok: failed === 0,
    upserted,
    skipped,
    failed,
    failures: failures.slice(0, 20),
  });
}

export default {
  async fetch(request, env) {
    const url = new URL(request.url);
    try {
      if (url.pathname === "/" && request.method === "GET") {
        return json({ ok: true, service: "openscan-api", time: cnStamp(cnNow()) });
      }
      if (url.pathname === "/api/price" && request.method === "GET") {
        return await handlePriceGet(env, url);
      }
      if (url.pathname === "/api/price/upload" && request.method === "POST") {
        const body = await request.json().catch(() => null);
        if (!body) return json({ ok: false, error: "invalid JSON" }, 400);
        return await handleUpload(env, body);
      }
      return json({ ok: false, error: "not found" }, 404);
    } catch (err) {
      return json({ ok: false, error: String(err && err.message || err) }, 500);
    }
  },
};
