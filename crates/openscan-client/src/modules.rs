//! Local pluggable module registry (open source).
//!
//! A module is a first-class capability unit (see docs `02_功能模型.md` §7): the
//! app market and about pages are enabled by default to bootstrap the rest; every
//! other module starts disabled and is turned on/off by the user from the market.
//! Only enabled modules appear in the sidebar / home. Activation stores a flag
//! in the local SQLite; nothing is uploaded.
//!
//! Dependency rule: a module can only be enabled after its required dependencies
//! are enabled. Disabling a module also disables the modules that depend on it.

use std::sync::Arc;

use serde::Serialize;

/// Stable module identifier. Used as the local DB key and the frontend page id.
pub const MODULE_MARKET: &str = "market";
pub const MODULE_ACCOUNTS: &str = "accounts";
pub const MODULE_INVENTORY: &str = "inventory";
pub const MODULE_PRICING: &str = "pricing";
pub const MODULE_STRATEGY: &str = "strategy";
pub const MODULE_COMPARE: &str = "compare";
pub const MODULE_STEAM: &str = "steam";
pub const MODULE_SETTINGS: &str = "settings";
pub const MODULE_ABOUT: &str = "about";

/// Static module definition.
#[derive(Debug, Clone, Serialize)]
pub struct ModuleDef {
    /// Stable id.
    pub id: &'static str,
    /// Dependencies (module ids) that must be enabled first.
    pub depends_on: &'static [&'static str],
    /// Enabled by default on first launch.
    pub default_enabled: bool,
    /// Placeholder module: UI entry exists, real feature not wired yet.
    pub placeholder: bool,
    /// Short English label (i18n key lives in the frontend).
    pub label_key: &'static str,
    /// Short description i18n key.
    pub desc_key: &'static str,
}

/// All registered modules, in sidebar order.
pub const MODULES: &[ModuleDef] = &[
    ModuleDef {
        id: MODULE_MARKET,
        depends_on: &[],
        default_enabled: true,
        placeholder: false,
        label_key: "nav_market",
        desc_key: "market_desc",
    },
    ModuleDef {
        id: MODULE_ACCOUNTS,
        // Settings hold the proxy / salt the login flow needs to work.
        depends_on: &[MODULE_SETTINGS],
        default_enabled: false,
        placeholder: false,
        label_key: "nav_accounts",
        desc_key: "accounts_desc",
    },
    ModuleDef {
        id: MODULE_INVENTORY,
        // Inventory reads the saved Cookie of a bound account.
        depends_on: &[MODULE_ACCOUNTS],
        default_enabled: false,
        placeholder: false,
        label_key: "nav_inventory",
        desc_key: "inventory_desc",
    },
    ModuleDef {
        id: MODULE_PRICING,
        depends_on: &[],
        default_enabled: false,
        placeholder: false,
        label_key: "nav_pricing",
        desc_key: "pricing_desc",
    },
    ModuleDef {
        // 本地卖出建议：基于库存与行情在本机出层级/方向/建议价，不自动下单。
        id: MODULE_STRATEGY,
        depends_on: &[MODULE_INVENTORY, MODULE_PRICING],
        default_enabled: false,
        placeholder: false,
        label_key: "nav_strategy",
        desc_key: "strategy_desc",
    },
    ModuleDef {
        // 跨平台比价报表：本地已扫价饰品并列买卖双向价差/利润率，供选品参考，不下单。
        id: MODULE_COMPARE,
        depends_on: &[MODULE_INVENTORY, MODULE_PRICING],
        default_enabled: false,
        placeholder: false,
        label_key: "nav_compare",
        desc_key: "compare_desc",
    },
    ModuleDef {
        // Steam 社区市场（L2）：本账号在售挂单的读取 / 上架 / 撤单 / 改价。
        // 走官方市场接口，不需要手机确认，风险等级低于交易报价。
        id: MODULE_STEAM,
        depends_on: &[MODULE_INVENTORY],
        default_enabled: false,
        placeholder: false,
        label_key: "nav_steam",
        desc_key: "steam_desc",
    },
    ModuleDef {
        id: MODULE_SETTINGS,
        depends_on: &[],
        default_enabled: false,
        placeholder: false,
        label_key: "nav_settings",
        desc_key: "settings_desc",
    },
    ModuleDef {
        id: MODULE_ABOUT,
        depends_on: &[],
        default_enabled: true,
        placeholder: false,
        label_key: "nav_about",
        desc_key: "about_desc",
    },
];

/// Look up a static definition by id.
pub fn def(id: &str) -> Option<&'static ModuleDef> {
    MODULES.iter().find(|m| m.id == id)
}

/// A module's state as shown to the UI.
#[derive(Debug, Clone, Serialize)]
pub struct ModuleView {
    pub id: &'static str,
    pub enabled: bool,
    pub depends_on: &'static [&'static str],
    /// Dependency ids that are currently off (block enabling this module).
    pub missing_deps: Vec<String>,
    pub default_enabled: bool,
    pub placeholder: bool,
    pub label_key: &'static str,
    pub desc_key: &'static str,
}

/// Result of an enable/disable request, returned to the UI after re-evaluation.
#[derive(Debug, Clone, Serialize)]
pub struct ModuleChangeOutcome {
    pub ok: bool,
    pub message: String,
    /// Dependencies that are still off (only when enabling was blocked).
    pub missing_deps: Vec<String>,
    /// Affected modules after the change (self + cascade).
    pub affected: Vec<String>,
}

/// Module persistence backed by the local account store.
pub trait ModuleStore {
    /// Read the raw enabled flag. Unknown / unset → the definition's default.
    fn module_enabled(&self, id: &str) -> Result<bool, String>;
    /// Persist the raw enabled flag for one module.
    fn set_module_enabled(&self, id: &str, enabled: bool) -> Result<(), String>;
}

impl ModuleStore for crate::store::LocalAccountStore {
    fn module_enabled(&self, id: &str) -> Result<bool, String> {
        let key = format!("module:{}", id);
        match self.get_config(&key)? {
            Some(v) => Ok(v == "1"),
            None => Ok(def(id).map(|d| d.default_enabled).unwrap_or(false)),
        }
    }

    fn set_module_enabled(&self, id: &str, enabled: bool) -> Result<(), String> {
        let key = format!("module:{}", id);
        self.set_config(&key, if enabled { "1" } else { "0" })
    }
}

// `AppState` hands the store out behind an Arc; delegate through it.
impl ModuleStore for Arc<crate::store::LocalAccountStore> {
    fn module_enabled(&self, id: &str) -> Result<bool, String> {
        (**self).module_enabled(id)
    }
    fn set_module_enabled(&self, enabled_id: &str, enabled: bool) -> Result<(), String> {
        (**self).set_module_enabled(enabled_id, enabled)
    }
}

/// Snapshot of every module with its computed state and missing dependencies.
pub fn list_modules<S: ModuleStore>(store: &S) -> Result<Vec<ModuleView>, String> {
    let mut out = Vec::with_capacity(MODULES.len());
    for m in MODULES {
        let enabled = store.module_enabled(m.id)?;
        let mut missing_deps = Vec::new();
        for dep in m.depends_on {
            if !store.module_enabled(dep)? {
                missing_deps.push((*dep).to_string());
            }
        }
        out.push(ModuleView {
            id: m.id,
            enabled,
            depends_on: m.depends_on,
            missing_deps,
            default_enabled: m.default_enabled,
            placeholder: m.placeholder,
            label_key: m.label_key,
            desc_key: m.desc_key,
        });
    }
    Ok(out)
}

/// Enable a module. Its disabled dependencies are enabled automatically along
/// the chain (e.g. enabling inventory turns on accounts and settings too).
/// Idempotent: enabling an already-on module reports it as such.
pub fn enable_module<S: ModuleStore>(store: &S, id: &str) -> Result<ModuleChangeOutcome, String> {
    if def(id).is_none() {
        return Err(format!("unknown module: {}", id));
    }
    let mut affected = Vec::new();
    enable_chain(store, id, &mut affected)?;

    let already = affected.iter().all(|a| a != id);
    Ok(ModuleChangeOutcome {
        ok: true,
        message: if already { "already enabled".into() } else { "module enabled".into() },
        missing_deps: vec![],
        affected,
    })
}

/// Recursively enable a module and every dependency it needs, recording each
/// newly enabled id in `affected`.
fn enable_chain<S: ModuleStore>(
    store: &S,
    id: &str,
    affected: &mut Vec<String>,
) -> Result<(), String> {
    let m = match def(id) {
        Some(m) => m,
        None => return Err(format!("unknown module: {}", id)),
    };
    for dep in m.depends_on {
        if !store.module_enabled(dep)? {
            enable_chain(store, dep, affected)?;
        }
    }
    if !store.module_enabled(id)? {
        store.set_module_enabled(id, true)?;
        affected.push(id.to_string());
    }
    Ok(())
}

/// Disable a module. Also disables dependents that would otherwise lose a
/// dependency, so the sidebar never shows a broken module. Built-in modules
/// (market, about) cannot be disabled.
pub fn disable_module<S: ModuleStore>(store: &S, id: &str) -> Result<ModuleChangeOutcome, String> {
    let def = match def(id) {
        Some(d) => d,
        None => return Err(format!("unknown module: {}", id)),
    };
    if def.default_enabled {
        return Ok(ModuleChangeOutcome {
            ok: false,
            message: "built-in module cannot be disabled".into(),
            missing_deps: vec![],
            affected: vec![],
        });
    }
    let mut affected = vec![id.to_string()];
    store.set_module_enabled(id, false)?;

    // Cascade: any module whose dependency is now off gets disabled too.
    let mut changed = true;
    while changed {
        changed = false;
        for m in MODULES {
            if m.id == id || affected.iter().any(|a| a == m.id) {
                continue;
            }
            let still_enabled = store.module_enabled(m.id)?;
            if !still_enabled {
                continue;
            }
            let dep_off = m
                .depends_on
                .iter()
                .any(|dep| affected.iter().any(|a| a == dep));
            if dep_off {
                store.set_module_enabled(m.id, false)?;
                affected.push(m.id.to_string());
                changed = true;
            }
        }
    }

    Ok(ModuleChangeOutcome {
        ok: true,
        message: "module disabled".into(),
        missing_deps: vec![],
        affected,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MemStore {
        flags: std::sync::Mutex<std::collections::HashMap<String, bool>>,
    }

    impl MemStore {
        fn new() -> Self {
            Self {
                flags: std::sync::Mutex::new(std::collections::HashMap::new()),
            }
        }
    }

    impl ModuleStore for MemStore {
        fn module_enabled(&self, id: &str) -> Result<bool, String> {
            let g = self.flags.lock().unwrap();
            Ok(g.get(id).copied().unwrap_or_else(|| {
                def(id).map(|d| d.default_enabled).unwrap_or(false)
            }))
        }
        fn set_module_enabled(&self, id: &str, enabled: bool) -> Result<(), String> {
            self.flags.lock().unwrap().insert(id.to_string(), enabled);
            Ok(())
        }
    }

    #[test]
    fn market_is_default_bootstrap() {
        let store = MemStore::new();
        assert!(store.module_enabled(MODULE_MARKET).unwrap());
        assert!(!store.module_enabled(MODULE_ACCOUNTS).unwrap());
    }

    #[test]
    fn about_is_default_on_and_undisablable() {
        let store = MemStore::new();
        assert!(store.module_enabled(MODULE_ABOUT).unwrap());
        let res = disable_module(&store, MODULE_ABOUT).unwrap();
        assert!(!res.ok);
        assert!(store.module_enabled(MODULE_ABOUT).unwrap());
    }

    #[test]
    fn accounts_auto_enables_settings() {
        let store = MemStore::new();
        let res = enable_module(&store, MODULE_ACCOUNTS).unwrap();
        assert!(res.ok);
        // Enabling accounts brings its dependency settings along.
        assert!(store.module_enabled(MODULE_SETTINGS).unwrap());
        assert!(store.module_enabled(MODULE_ACCOUNTS).unwrap());
        assert!(res.affected.contains(&MODULE_SETTINGS.to_string()));
        assert!(res.affected.contains(&MODULE_ACCOUNTS.to_string()));
    }

    #[test]
    fn inventory_auto_enables_accounts_and_settings() {
        let store = MemStore::new();
        let res = enable_module(&store, MODULE_INVENTORY).unwrap();
        assert!(res.ok);
        // One click on inventory turns on the whole chain: settings -> accounts -> inventory.
        assert!(store.module_enabled(MODULE_SETTINGS).unwrap());
        assert!(store.module_enabled(MODULE_ACCOUNTS).unwrap());
        assert!(store.module_enabled(MODULE_INVENTORY).unwrap());
        for dep in [MODULE_SETTINGS, MODULE_ACCOUNTS, MODULE_INVENTORY] {
            assert!(res.affected.contains(&dep.to_string()));
        }
    }

    #[test]
    fn disable_cascades_to_dependents() {
        let store = MemStore::new();
        enable_module(&store, MODULE_SETTINGS).unwrap();
        enable_module(&store, MODULE_ACCOUNTS).unwrap();
        enable_module(&store, MODULE_INVENTORY).unwrap();

        let res = disable_module(&store, MODULE_SETTINGS).unwrap();
        assert!(res.ok);
        assert!(res.affected.contains(&MODULE_ACCOUNTS.to_string()));
        assert!(res.affected.contains(&MODULE_INVENTORY.to_string()));
        assert!(!store.module_enabled(MODULE_ACCOUNTS).unwrap());
        assert!(!store.module_enabled(MODULE_INVENTORY).unwrap());
    }

    #[test]
    fn enable_is_idempotent() {
        let store = MemStore::new();
        enable_module(&store, MODULE_SETTINGS).unwrap();
        let first = enable_module(&store, MODULE_SETTINGS).unwrap();
        let second = enable_module(&store, MODULE_SETTINGS).unwrap();
        assert!(first.ok && second.ok);
    }
}
