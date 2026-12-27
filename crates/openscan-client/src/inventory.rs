//! Local Steam inventory snapshot (CS2 by default).
//!
//! 协议动作全部交给 `steam-kit`（请求 Steam Community、解析 assets 与 rgInventory 两代格式、
//! 处理 Cookie 失效与私有库存）。本模块只做两件本地的事：
//! 1. 从 `steam-kit` 拉到的条目映射成本地快照行（字段口径与 `Steamtop.db` 既有表一致）；
//! 2. 把快照写进本地 SQLite。
//!
//! 这里不落任何决策：不下单、不改价、不上传。

use std::sync::Arc;

use steam_kit::inventory::{KitInventoryEntry, KitInventoryScanner, KIT_CONTEXT_NORMAL, KIT_CS2_APPID};

use crate::proxy::{self, ResolvedProxy};
use crate::store::{InventoryItem, InventorySnapshot, LocalAccountStore};

/// Default app/context: CS2 (formerly CS:GO) inventory.
pub const DEFAULT_APPID: i64 = KIT_CS2_APPID;
pub const DEFAULT_CONTEXTID: i64 = KIT_CONTEXT_NORMAL;

/// `steam-kit` 条目 → 本地快照行。
///
/// 名字口径保持既有行为：优先 `market_hash_name`（与市场价、比价口径一致），
/// 退到 `name`，最后给一个可读占位，避免界面出现空名。
fn entry_to_item(entry: &KitInventoryEntry) -> InventoryItem {
    let name = if !entry.hashname.is_empty() {
        entry.hashname.clone()
    } else if !entry.cname.is_empty() {
        entry.cname.clone()
    } else {
        format!("item {}", entry.classid)
    };

    let amount = entry
        .amount
        .trim()
        .parse::<i64>()
        .ok()
        .unwrap_or(1)
        .max(1);

    InventoryItem {
        assetid: entry.assetid.clone(),
        classid: entry.classid.clone(),
        instanceid: entry.instanceid.clone(),
        name,
        market_name: entry.hashname.clone(),
        item_type: entry.item_type.clone(),
        amount,
        tradable: entry.tradable != 0,
        marketable: entry.marketable != 0,
        icon_url: entry.icon_url.clone(),
        sellprice_fen: 0,
        buffbuy_fen: 0,
        buff_sell_num: 0,
        buff_buy_num: 0,
        steamsell: 0,
        steambuy: 0,
        steambuynum: 0,
        steamsellnum: 0,
        steamsell_cny: 0,
        price_at: String::new(),
        raw_json: entry.to_json().to_string(),
    }
}

/// Refresh one account's CS2 inventory and write the snapshot to local SQLite.
pub async fn refresh_account(
    store: Arc<LocalAccountStore>,
    account_id: i64,
) -> Result<InventorySnapshot, String> {
    let cred = store.credential_by_id(account_id)?;
    let steamid = cred.steamid.trim().to_string();
    let cookie = cred.old_cookie.trim().to_string();

    if steamid.is_empty() {
        return Err("account has no SteamID; log in first".into());
    }
    if cookie.is_empty() {
        return Err("account has no saved Cookie; log in first".into());
    }

    // 代理口径与登录一致：Off=强制直连，Manual/Auto=使用解析出的代理
    let resolved = proxy::resolve(&store).await;
    let proxy_url = match &resolved {
        ResolvedProxy::Direct => None,
        ResolvedProxy::Use(url) => Some(url.as_str()),
    };

    let scanner = KitInventoryScanner::new(proxy_url, None).map_err(|e| e.to_string())?;
    let entries = scanner
        .fetch_by_context(&steamid, &cookie, DEFAULT_APPID, DEFAULT_CONTEXTID)
        .await
        .map_err(|e| e.to_string())?;

    let mut items: Vec<InventoryItem> = entries.iter().map(entry_to_item).collect();
    items.sort_by(|a, b| a.name.cmp(&b.name).then(a.assetid.cmp(&b.assetid)));

    let total_items: i64 = items.iter().map(|i| i.amount).sum();
    let tradable_items: i64 = items
        .iter()
        .filter(|i| i.tradable)
        .map(|i| i.amount)
        .sum();

    let snapshot = InventorySnapshot {
        steamid,
        appid: DEFAULT_APPID,
        contextid: DEFAULT_CONTEXTID,
        total_items,
        tradable_items,
        items,
    };

    store.save_inventory(account_id, &snapshot)?;
    Ok(snapshot)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use steam_kit::inventory::kit_parse_inventory_body;

    fn entry(assetid: &str, hashname: &str, cname: &str, amount: &str, tradable: i64) -> KitInventoryEntry {
        KitInventoryEntry {
            assetid: assetid.to_string(),
            classid: "10".to_string(),
            instanceid: "0".to_string(),
            appid: KIT_CS2_APPID,
            contextid: KIT_CONTEXT_NORMAL,
            amount: amount.to_string(),
            hashname: hashname.to_string(),
            cname: cname.to_string(),
            tradable,
            marketable: 1,
            item_type: "Rifle".to_string(),
            icon_url: "-9a81dlWLwJ2UUGcVs_nsVtzdOEdtWwKGZZLQHTxDZ7I56KU0Zwwo4NUX4oFJZEHLbXH5ApeO4YmlhxYQknCRvCo04DEVlxYF7lI".to_string(),
            exterior: Some("Factory New".to_string()),
            state: None,
            selling: false,
        }
    }

    #[test]
    fn maps_kit_entry_to_local_row() {
        let item = entry_to_item(&entry("100", "AK-47 | Test (Field-Tested)", "AK-47 | 测试", "2", 1));
        assert_eq!(item.assetid, "100");
        assert_eq!(item.name, "AK-47 | Test (Field-Tested)");
        assert_eq!(item.market_name, "AK-47 | Test (Field-Tested)");
        assert_eq!(item.item_type, "Rifle");
        assert_eq!(item.amount, 2);
        assert!(item.tradable);
        assert!(item.marketable);
        assert!(!item.icon_url.is_empty());
        assert!(!item.raw_json.is_empty());
    }

    #[test]
    fn falls_back_to_steam_name_when_hash_name_missing() {
        let item = entry_to_item(&entry("101", "", "手提箱", "1", 0));
        assert_eq!(item.name, "手提箱");
        assert!(!item.tradable);
    }

    #[test]
    fn parses_legacy_rg_inventory_body_via_kit() {
        let body = json!({
            "success": true,
            "rgInventory": {
                "100": { "classid": "10", "instanceid": "2", "amount": "2" },
                "101": { "classid": "11", "instanceid": "0", "amount": 1 }
            },
            "rgDescriptions": {
                "10_2": {
                    "name": "AK-47",
                    "market_hash_name": "AK-47 | Test (Field-Tested)",
                    "type": "Rifle",
                    "tradable": 1,
                    "marketable": 1,
                    "icon_url": "icon-ak"
                },
                "11_0": {
                    "name": "Case",
                    "market_hash_name": "Case",
                    "type": "Base Grade Container",
                    "tradable": 0,
                    "marketable": 1,
                    "icon_url": ""
                }
            }
        });

        let entries = kit_parse_inventory_body(&body, DEFAULT_APPID, DEFAULT_CONTEXTID);
        let items: Vec<InventoryItem> = entries.iter().map(entry_to_item).collect();

        assert_eq!(items.len(), 2);
        assert_eq!(items.iter().map(|i| i.amount).sum::<i64>(), 3);
        assert_eq!(
            items.iter().filter(|i| i.tradable).map(|i| i.amount).sum::<i64>(),
            2
        );
        assert!(items.iter().any(|i| i.assetid == "100" && i.tradable));
        assert!(items.iter().any(|i| i.assetid == "101" && !i.tradable));
    }
}
