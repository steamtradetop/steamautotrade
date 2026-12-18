/**
 * OpenScan center Worker (public skeleton, Cloudflare D1).
 *
 * 数据模型对齐 pro_steam（表名/列名/类型/索引不变，便于后续与中心交互）：
 *   主表（按天存走势）：
 *     - steam_item_history  Steam 每日快照，一件每天一行，UNIQUE(hashname, ddate)
 *     - buff_item_history   BUFF 每日快照，一件每天一行，UNIQUE(hashname, ddate)
 *   派生现价视图：
 *     - steam_item_basic    聚合两侧最新价，一件一行，由两张 history 同步回写
 *
 * 上报链路（对齐 pro_steam buffscan/steamscan 保存步骤）：
 *   一条上报先写/更新对应当日 history 行，再聚合回写 basic；0 值保留旧价，
 *   basic 值无变化则跳过。
 *
 * 公开端点：
 *   GET  /                 健康检查
 *   GET  /api/price        按 hashname 查询当前价（steam_item_basic）
 *   POST /api/price/upload 客户端上报公开行情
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

/// 中国日期 YYYY-MM-DD（history 当日行去重键）。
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

/// 确定性主键：首版用 hashname 派生（唯一索引在 hashname / hashname+ddate，查询不依赖
/// id 格式）；后续中心采集脚本切雪花 ID 时不改表结构。
function rowId(prefix, hashname) {
  let h = 0;
  for (let i = 0; i < hashname.length; i++) {
    h = (h * 31 + hashname.charCodeAt(i)) >>> 0;
  }
  return `${prefix}${h.toString(16)}`;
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
    steamsell,
    steambuy,
    sellprice,
    buyprice,
    sellnum,
    buynum,
  };
}

/// 写/更新 Steam 当日 history 行（steam_item_history，hashname+ddate 唯一）。
async function upsertSteamHistory(env, it, ddate, stamp) {
  if (it.steamsell === 0 && it.steambuy === 0) return;
  const id = rowId("sh", it.hashname);
  await env.DB.prepare(
    "INSERT INTO steam_item_history (" +
      "id, cid, ddate, hashname, onsalenum, onbuynum, " +
      "steambuymax, steambuymin, steamsellmax, steamsellmin, " +
      "steambuy2, steambuy3, steamsell2, steamsell3, " +
      "steambuynum, steambuynum2, steambuynum3, " +
      "steamsellnum, steamsellnum2, steamsellnum3, " +
      "sellmax, sellmin, sellnum, isdown, upby, uptime, idpk, id, " +
      "remark, remark2, remark3, remark4, remark5, remark6) " +
      "VALUES (?1,'',?2,?3,0,0, ?4,0,0,?5, 0,0,0,0, 0,0,0, 0,0,0, 0,0,0,0,'client',?6,0,?7,'','','','','','') " +
      "ON CONFLICT(hashname, ddate) DO UPDATE SET " +
      "steambuymax = excluded.steambuymax, steamsellmin = excluded.steamsellmin, " +
      "uptime = excluded.uptime"
  )
    .bind(id, ddate, it.hashname, it.steambuy, it.steamsell, stamp, id)
    .run();
}

/// 写/更新 BUFF 当日 history 行（buff_item_history，hashname+ddate 唯一）。
async function upsertBuffHistory(env, it, ddate, stamp) {
  if (it.sellprice === 0 && it.buyprice === 0) return;
  const id = rowId("bh", it.hashname);
  await env.DB.prepare(
    "INSERT INTO buff_item_history (" +
      "id, cid, ddate, hashname, buffid, appid, " +
      "rentprice, rentpricemax, rentpricemin, rentnum, " +
      "sellprice, sellpricemax, sellpricemin, sellnum, " +
      "buyprice, buypricemax, buypricemin, buynum, " +
      "steamprice, steampricecny, isdown, upby, uptime, id, " +
      "remark, remark2, remark3, remark4, remark5, remark6) " +
      "VALUES (?1,'',?2,?3,?4,?5, 0,0,0,0, ?6,?6,?6,?7, ?8,?8,?8,?9, 0,0,0,'client',?10,?11,'','','','','','') " +
      "ON CONFLICT(hashname, ddate) DO UPDATE SET " +
      "buffid = excluded.buffid, appid = excluded.appid, " +
      "sellprice = excluded.sellprice, sellpricemax = excluded.sellpricemax, " +
      "sellpricemin = excluded.sellpricemin, sellnum = excluded.sellnum, " +
      "buyprice = excluded.buyprice, buypricemax = excluded.buypricemax, " +
      "buypricemin = excluded.buypricemin, buynum = excluded.buynum, " +
      "uptime = excluded.uptime"
  )
    .bind(
      id, ddate, it.hashname, it.buffid, it.gameid,
      it.sellprice, it.sellnum, it.buyprice, it.buynum,
      stamp, id
    )
    .run();
}

/// 聚合回写 basic：先查再合并，上报非 0 覆盖、0 保留旧值，一致则跳过。
async function upsertBasic(env, it, stamp) {
  const existing = await env.DB.prepare(
    "SELECT id, cname, kind, steamsellmax, steambuymax, sellprice, buyprice, sellnum, buynum, buffid " +
      "FROM steam_item_basic WHERE hashname = ?1"
  )
    .bind(it.hashname)
    .first();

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
    : { id: rowId("c", it.hashname), cname: "", kind: "", steamsellmax: 0, steambuymax: 0, sellprice: 0, buyprice: 0, sellnum: 0, buynum: 0, buffid: 0 };

  let unchanged = existing ? true : false;

  // Steam 侧：steamsell 卖一、steambuy 买一。
  if (it.steamsell > 0 && it.steamsell !== merged.steamsellmax) { merged.steamsellmax = it.steamsell; unchanged = false; }
  if (it.steambuy > 0 && it.steambuy !== merged.steambuymax) { merged.steambuymax = it.steambuy; unchanged = false; }
  // BUFF 侧。
  if (it.buffid > 0 && it.buffid !== merged.buffid) { merged.buffid = it.buffid; unchanged = false; }
  if (it.sellprice > 0 && it.sellprice !== merged.sellprice) { merged.sellprice = it.sellprice; unchanged = false; }
  if (it.buyprice > 0 && it.buyprice !== merged.buyprice) { merged.buyprice = it.buyprice; unchanged = false; }
  if (it.sellnum > 0 && it.sellnum !== merged.sellnum) { merged.sellnum = it.sellnum; unchanged = false; }
  if (it.buynum > 0 && it.buynum !== merged.buynum) { merged.buynum = it.buynum; unchanged = false; }
  if (it.cname && it.cname !== merged.cname) { merged.cname = it.cname; unchanged = false; }
  if (it.kind && it.kind !== merged.kind) { merged.kind = it.kind; unchanged = false; }

  if (unchanged) return false;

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
  return true;
}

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
  const ddate = cnDate(cnNow());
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
      // 先写当日 history（Steam / BUFF 分表），再聚合回写 basic。
      await upsertSteamHistory(env, it, ddate, stamp);
      await upsertBuffHistory(env, it, ddate, stamp);
      const changed = await upsertBasic(env, it, stamp);
      if (changed) upserted += 1; else skipped += 1;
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
