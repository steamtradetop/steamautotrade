//! Local Steam inventory snapshot (CS2 by default).
//!
//! Uses the Cookie saved by the local login flow. Inventory JSON is fetched directly from
//! Steam Community, parsed locally, and cached in `Steamtop.db`. Nothing is uploaded to a
//! central server. This module intentionally does not place orders or modify listings.

use std::sync::Arc;
use std::time::Duration;

use reqwest::{Client, Proxy};
use serde_json::Value;

use crate::proxy::{self, ResolvedProxy};
use crate::store::{InventoryItem, InventorySnapshot, LocalAccountStore};

/// Default app/context: CS2 (formerly CS:GO) inventory.
pub const DEFAULT_APPID: i64 = 730;
pub const DEFAULT_CONTEXTID: i64 = 2;

const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0 Safari/537.36";

/// Build a direct/proxied client using the same proxy rules as login.
fn build_client(resolved: &ResolvedProxy) -> Result<Client, String> {
    let mut builder = Client::builder()
        .timeout(Duration::from_secs(30))
        .danger_accept_invalid_certs(true)
        .cookie_store(false)
        .user_agent(USER_AGENT);

    builder = match resolved {
        ResolvedProxy::Direct => builder.no_proxy(),
        ResolvedProxy::Use(url) => {
            let proxy = Proxy::all(url).map_err(|e| format!("invalid proxy '{}': {}", url, e))?;
            builder.proxy(proxy)
        }
    };

    builder
        .build()
        .map_err(|e| format!("failed to build HTTP client: {}", e))
}

fn json_string(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

fn json_i64(value: Option<&Value>) -> Option<i64> {
    match value {
        Some(Value::Number(n)) => n.as_i64(),
        Some(Value::String(s)) => s.trim().parse::<i64>().ok(),
        _ => None,
    }
}

fn json_flag(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_i64().unwrap_or(0) == 1,
        Some(Value::String(s)) => s == "1" || s.eq_ignore_ascii_case("true"),
        _ => false,
    }
}

fn find_description<'a>(
    map: Option<&'a serde_json::Map<String, Value>>,
    classid: &str,
    instanceid: &str,
) -> Option<&'a Value> {
    let map = map?;
    let instance = if instanceid.is_empty() {
        "0"
    } else {
        instanceid
    };
    map.get(&format!("{}_{}", classid, instance))
        .or_else(|| map.get(&format!("{}_0", classid)))
        .or_else(|| map.get(classid))
}

/// Parse Steam Community inventory JSON into the local snapshot format.
fn parse_inventory_json(steamid: String, body: &Value) -> Result<InventorySnapshot, String> {
    if !json_flag(body.get("success")) {
        return Err("Steam inventory is private or the Cookie has expired".into());
    }

    let rg_inventory = body
        .get("rgInventory")
        .and_then(Value::as_object)
        .ok_or_else(|| "Steam response has no rgInventory object".to_string())?;
    let rg_descriptions = body.get("rgDescriptions").and_then(Value::as_object);

    let mut items: Vec<InventoryItem> = Vec::new();
    let mut total_items: i64 = 0;
    let mut tradable_items: i64 = 0;

    for (assetid, inv) in rg_inventory {
        let classid = json_string(inv.get("classid"));
        let instanceid = json_string(inv.get("instanceid"));
        let amount = json_i64(inv.get("amount")).unwrap_or(1).max(1);
        let description = find_description(rg_descriptions, &classid, &instanceid);

        let tradable = json_flag(description.and_then(|d| d.get("tradable")));
        let marketable = json_flag(description.and_then(|d| d.get("marketable")));
        if tradable {
            tradable_items += amount;
        }
        total_items += amount;

        let market_name = json_string(description.and_then(|d| d.get("market_name")));
        let display_name = json_string(description.and_then(|d| d.get("market_hash_name")));
        let plain_name = json_string(description.and_then(|d| d.get("name")));
        let name = if !display_name.is_empty() {
            display_name
        } else if !market_name.is_empty() {
            market_name.clone()
        } else if !plain_name.is_empty() {
            plain_name
        } else {
            format!("item {}", classid)
        };

        items.push(InventoryItem {
            assetid: assetid.clone(),
            classid,
            instanceid,
            name,
            market_name,
            item_type: json_string(description.and_then(|d| d.get("type"))),
            amount,
            tradable,
            marketable,
            icon_url: json_string(description.and_then(|d| d.get("icon_url"))),
            sellprice_fen: 0,
            buffbuy_fen: 0,
            buff_sell_num: 0,
            buff_buy_num: 0,
            steamsell: 0,
            steambuy: 0,
            steambuynum: 0,
            steamsellnum: 0,
            price_at: String::new(),
            raw_json: description.map(|d| d.to_string()).unwrap_or_default(),
        });
    }

    items.sort_by(|a, b| a.name.cmp(&b.name).then(a.assetid.cmp(&b.assetid)));

    Ok(InventorySnapshot {
        steamid,
        appid: DEFAULT_APPID,
        contextid: DEFAULT_CONTEXTID,
        total_items,
        tradable_items,
        items,
    })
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

    let resolved = proxy::resolve(&store).await;
    let client = build_client(&resolved)?;
    let url = format!(
        "https://steamcommunity.com/profiles/{}/inventory/json/{}/{}?l=english",
        steamid, DEFAULT_APPID, DEFAULT_CONTEXTID
    );

    let response = client
        .get(&url)
        .header("Cookie", cookie)
        .header("Accept", "application/json, text/plain, */*")
        .send()
        .await
        .map_err(|e| format!("Steam inventory request failed: {}", e))?;

    let status = response.status();
    let text = response
        .text()
        .await
        .map_err(|e| format!("failed to read Steam inventory response: {}", e))?;
    if !status.is_success() {
        return Err(format!("Steam returned HTTP {}", status));
    }

    let body: Value = serde_json::from_str(&text).map_err(|_| {
        "Steam did not return inventory JSON (Cookie may be invalid or inventory private)"
            .to_string()
    })?;
    let snapshot = parse_inventory_json(steamid, &body)?;
    store.save_inventory(account_id, &snapshot)?;
    Ok(snapshot)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parse_inventory_counts_stacks_and_tradable_items() {
        let body = json!({
            "success": true,
            "rgInventory": {
                "100": { "classid": "10", "instanceid": "2", "amount": "2" },
                "101": { "classid": "11", "instanceid": "0", "amount": 1 }
            },
            "rgDescriptions": {
                "10_2": {
                    "name": "AK-47",
                    "market_name": "AK-47 | Test",
                    "market_hash_name": "AK-47 | Test (Field-Tested)",
                    "type": "Rifle",
                    "tradable": 1,
                    "marketable": 1,
                    "icon_url": "icon-ak"
                },
                "11_0": {
                    "name": "Case",
                    "market_name": "Case",
                    "type": "Base Grade Container",
                    "tradable": 0,
                    "marketable": 1,
                    "icon_url": ""
                }
            }
        });

        let snapshot = parse_inventory_json("76561199".into(), &body).unwrap();
        assert_eq!(snapshot.appid, DEFAULT_APPID);
        assert_eq!(snapshot.contextid, DEFAULT_CONTEXTID);
        assert_eq!(snapshot.total_items, 3);
        assert_eq!(snapshot.tradable_items, 2);
        assert_eq!(snapshot.items.len(), 2);
        assert!(snapshot
            .items
            .iter()
            .any(|i| i.assetid == "100" && i.tradable));
    }

    #[test]
    fn parse_inventory_rejects_failed_response() {
        let body = json!({ "success": false });
        assert!(parse_inventory_json("1".into(), &body).is_err());
    }
}
