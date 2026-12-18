/**
 * OpenScan center Worker (public skeleton, Cloudflare D1).
 *
 * 首版只做行情当前价的存取：
 *   GET  /                 健康检查
 *   GET  /api/price        按 marketHashName 查询当前价
 *   POST /api/price/upload 客户端上报公开行情（当日去重 upsert）
 *
 * 边界：
 *  - 只存取公开行情（价、量），接口不接收、不存储任何账号 Cookie。
 *  - 私有算法（脏数据过滤 / 交叉验证 / 可信度 / 策略决策）由内部 CI 以二进制注入，
 *    本公开骨架只做路由装配与 D1 读写，不含私有实现。
 *  - 业务日期一律按中国时区 UTC+8；CF 免费额度按 UTC 0 点重置，两者不混用。
 */

const CN_OFFSET_MS = 8 * 3600 * 1000;

/// 当前中国时区时间（UTC 时间加 8 小时，分量用 UTC 取，即北京时间）。
function cnNow() {
  return new Date(Date.now() + CN_OFFSET_MS);
}

function pad(n) {
  return String(n).padStart(2, "0");
}

/// 中国日期 YYYY-MM-DD（当日去重依据）。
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

/// 规整上报条目：兼容 hashname / market_hash_name 两种键名。
function normalizeItem(raw) {
  const hashname = String(raw.hashname || raw.market_hash_name || "").trim();
  if (!hashname) return null;
  return {
    hashname,
    gameid: toInt(raw.gameid) || 730,
    steamsell: toInt(raw.steamsell),
    steambuy: toInt(raw.steambuy),
    sellprice_fen: toInt(raw.sellprice_fen),
    buffbuy_fen: toInt(raw.buffbuy_fen),
    buff_sell_num: toInt(raw.buff_sell_num),
    buff_buy_num: toInt(raw.buff_buy_num),
    source: String(raw.source || "client").slice(0, 16),
  };
}

async function handlePriceGet(env, url) {
  const name = (url.searchParams.get("marketHashName") || url.searchParams.get("hashname") || "").trim();
  if (!name) return json({ ok: false, error: "marketHashName required" }, 400);

  const row = await env.DB.prepare(
    "SELECT market_hash_name, gameid, steamsell, steambuy, sellprice_fen, buffbuy_fen, " +
      "buff_sell_num, buff_buy_num, price_at, source, updated_at " +
      "FROM price_current WHERE market_hash_name = ?1"
  )
    .bind(name)
    .first();

  if (!row) return json({ ok: true, found: false, item: null }, 404);
  return json({ ok: true, found: true, item: row });
}

async function handleUpload(env, body) {
  const rawItems = Array.isArray(body.items) ? body.items : [];
  if (rawItems.length === 0) return json({ ok: false, error: "items empty" }, 400);

  const today = cnDate(cnNow());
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
        "SELECT price_at FROM price_current WHERE market_hash_name = ?1"
      )
        .bind(it.hashname)
        .first();

      // 当日去重：今天中心已覆盖则跳过，以中心值为准。
      if (existing && existing.price_at === today) {
        skipped += 1;
        continue;
      }

      await env.DB.prepare(
        "INSERT INTO price_current " +
          "(market_hash_name, gameid, steamsell, steambuy, sellprice_fen, buffbuy_fen, " +
          "buff_sell_num, buff_buy_num, price_at, source, updated_at) " +
          "VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11) " +
          "ON CONFLICT(market_hash_name) DO UPDATE SET " +
          "gameid = excluded.gameid, steamsell = excluded.steamsell, steambuy = excluded.steambuy, " +
          "sellprice_fen = excluded.sellprice_fen, buffbuy_fen = excluded.buffbuy_fen, " +
          "buff_sell_num = excluded.buff_sell_num, buff_buy_num = excluded.buff_buy_num, " +
          "price_at = excluded.price_at, source = excluded.source, updated_at = excluded.updated_at"
      )
        .bind(
          it.hashname, it.gameid, it.steamsell, it.steambuy,
          it.sellprice_fen, it.buffbuy_fen, it.buff_sell_num, it.buff_buy_num,
          today, it.source, stamp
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
    today,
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
