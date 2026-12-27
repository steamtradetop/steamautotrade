# steamautotrade (openscan)

> Open-source base for Steam item trading. **Only the login / order-execution path is open source to build trust**; the central controller and the moat algorithm crates are delivered as binary artifacts from a private repo. The MVP is free.

[中文说明](README.zh-CN.md)

> **Your data stays on your machine.** All local settings -- accounts, passwords, SDA, Cookies,
> cached inventory snapshots, the SDA salt and the UI language -- are stored in one file,
> `Steamtop.db`, next to the executable. **Nothing is uploaded.** Copy that single file to another
> computer and all your configuration comes with it.

## Two-repo structure (dependency direction: private -> public)

| Repo | Visibility | Contents |
|---|---|---|
| **This repo** `steamautotrade` | public (base) | `svcbase` framework, `protocol` schema + trait contracts, `openscan-client` client (login / scan / order placement), Cloudflare Worker thin entry skeleton, docs, reproducible-build script |
| `steamautotrade78` (openscan-core) | private (CNB) | central controller `openscanapi`, algorithm crates `buysell-core` / `data-filter` / `pricing-engine` |

- The public repo is **fully self-contained**: anyone can clone / build / run the open-source parts without the private repo.
- The private repo depends on this repo via a Cargo git dependency, implements the traits in `protocol`, and internal CI builds the full version for deployment on Cloudflare.
- **No submodules.** Each piece of code is written exactly once, never duplicated.

## Invariants

- **Monetary unit = fen (cents)**: `i64` fen end to end; convert on ingress (`svcbase::yuan_to_fen`), convert to yuan only for display.
- **Scanning happens only on the client**: Cloudflare Workers bill by CPU time and have no long-running process; the Worker only receives uploads / persists to D1 / computes strategy / dispatches tasks.
- **Cookies stay local**: login completes on the local machine; account Cookies are never uploaded to the center.
- **Inventory snapshots stay local**: CS2 inventory is fetched directly from Steam with the local Cookie and cached in `Steamtop.db`; no prices or orders are involved.
- **Trust via reproducible builds**: `scripts/reproducible-build.sh` emits source hashes of the open-source parts so anyone can verify that a binary was built from the declared sources.

## Layout

```
crates/
  svcbase/           base framework (config / logging / DB abstraction, no business tables)
  protocol/          external JSON / internal schema + trait contracts (public/private boundary)
  steam-login/       Steam Cookie login algorithm (traits injected by the private repo)
  openscan-client/   collection client (login / scan / order placement M9, publicly auditable)
cf-worker/           Cloudflare Worker thin entry skeleton (register_all placeholder)
docs/                engineering docs (requirements / features / architecture / evaluation / business model)
scripts/             reproducible-build script
```

## Run the local client (M1: login & Cookie)

The client is a single executable named **`Steamtop.exe`** with an embedded Web UI.
**Double-click `Steamtop.exe` and it just works** -- it starts the local service on `127.0.0.1`
inside the process and shows the UI in a **native window** (WebView2 on Windows, WKWebView on
macOS): no browser tab, no address bar, no command line, no environment variables, no
configuration files. Run `Steamtop.exe --no-window` (or set `STEAMTOP_NO_WINDOW=1`) if you prefer
the old behaviour of opening your default browser.

Accounts and cookies are stored in `Steamtop.db` next to the executable. Nothing is uploaded:
the service binds to localhost only, and the UI never echoes back raw cookie values (only lengths
and update time).

In the app window, the left menu has three entries: **Accounts** (the home page), **General
settings** (software update, network proxy and SDA salt) and **About**. Adding an account opens
a modal dialog, so the home page stays clean. Click **Login** to run the open-source Steam login
flow, and the refreshed Cookie is written back to local SQLite.

**Inventory snapshot (M2, read-only):** the home table now shows per-account **Items**,
**Tradable**, **Inventory updated** and **Status**. Click **Stock** to refresh one account, or
**Refresh inventory** to refresh all accounts sequentially. The client requests the CS2 inventory
(`appid=730`, `contextid=2`) directly from Steam Community using the saved local Cookie, parses
the JSON locally, and caches both the overview and item details in `Steamtop.db`. Click **Details**
to inspect the cached inventory. The same proxy rules as login apply. This feature does not read
third-party prices, place orders, or upload inventory data.

**SDA input is plaintext JSON.** Paste the SDA as plaintext JSON (e.g. the contents of a maFile
containing `shared_secret`). The client AES-encrypts it with the local salt *before* saving to
SQLite, so you never have to encrypt it by hand -- exactly how the original system stores SDA
(encrypted, never plaintext). Already-encrypted base64 is also accepted; in that case set the salt
that was used to encrypt it (see below). What is stored in `Steamtop.db` is always ciphertext.

**2FA codes:** each account row has a **2FA code** button. Since the SDA is stored locally, the
client decrypts its `shared_secret` on demand and computes the Steam Guard code locally (standard
TOTP, 30-second period) -- no login and no network needed. The popup shows the code with a live
countdown and auto-refreshes; click the code to copy it.

**Language:** the Web UI supports English and Chinese; switch with the buttons in the top-right.
The choice follows your browser on first run and is then saved locally. **All local settings
(accounts, cookies, SDA salt, UI language, proxy mode/URL and last successful proxy) live in `Steamtop.db`** -- nothing is uploaded, and
copying that one file to another machine carries your configuration with it.

**Small binary:** the release profile is tuned for size (`opt-level="z"`, LTO, strip, panic=abort),
producing a ~3.3 MB exe. Building natively on Windows does not make it smaller; size is driven by
compiler flags, not the host platform.

**Self-update:** the Settings page has **Check for updates**. Every release carries a new tag
(`v0.1.1`, `v0.1.2`, `v0.1.3`, ...); the client compares its compiled version with the latest GitHub release
tag, so "latest" is unambiguous. **Update now & restart** downloads the new EXE, verifies its
SHA256 against the `Steamtop.exe.sha256` file published in the same release, replaces the running
file and restarts automatically. No GitHub API is used, so the check is not rate-limited.

**SDA salt (private, local only).** The salt used to decrypt SDA is never bundled with this
open-source client. In the UI you can set your own salt (saved in `Steamtop.db`, never uploaded).
If you leave it unset, a stable default is derived from your first account name plus a fixed
public seed, so a reinstall / machine change with the same account reproduces the same salt.
If your SDA was exported from another system, set the salt that system used to encrypt it.

**Network proxy.** Login and inventory refresh talk to Steam. The UI offers three modes:
**Auto detect** (default) checks the Windows system proxy and common local ports (Clash / Mihomo
7890/7897, Shadowsocks 1080, V2RayN 10808/10809, Privoxy/Squid...), then uses the first working
proxy. Environment variables are deliberately ignored, so a stale `HTTP_PROXY` can never take over
the client. **Manual** uses the URL you enter, e.g.
`http://127.0.0.1:7890` or `socks5://127.0.0.1:1080`. **Off (direct)** ignores every proxy.
The mode and URL are saved locally in `Steamtop.db`; the detection panel shows what was found and
lets you adopt any candidate with one click. In auto mode, the proxy from the last successful login
is preferred while it is still reachable — when you switch proxies, the next login automatically
picks up the new one. A login that fails at the RSA step with a network error almost always needs a
proxy. The production system likewise logs in through proxies.

> Advanced: `--port` picks a port (default 8080; auto-increments if taken), `--db` picks the
> SQLite path. Neither is needed for normal use.

Building the Windows executable (maintainers; end users just get the `.exe`):
```bash
./scripts/build-windows.sh    # needs mingw-w64 + the windows-gnu Rust target
# output: dist/Steamtop.exe -- copy this single file to a Windows PC and double-click
```

This implements docs `03_功能详述.md` F-101/F-102 (login & Cookie, open source), the local
read-only part of F-501 (inventory snapshot) and the local-first deployment shape (A) in
`07_架构设计.md`.

**Steam community market and trade offers (L2-L4, partially).** The **Steam market** module
(turned on from the app market; depends on Inventory) works on the Steam side with the same local
Cookie and proxy rules: read my listings / list an item / cancel / reprice (cancel + re-list) /
build and apply a batch reprice plan; wallet balance snapshots; a facts-only record of listings
that disappeared; an exact trade ledger (bought / sold, price per item, paged from the new
`/market/actions?q=QueryMyHistory` endpoint); list received trade offers, send and accept trade
offers; and approve pending mobile confirmations signed with the locally stored SDA. The key
difference: **market sales need no mobile confirmation**, while **trade offers do**. Pricing rule
is `target receive = max(per-item/global floor, BUFF reference price x markup)` -- items without
a reference price are left alone rather than guessed. Steam throttles the history endpoint (about
one request per 15s, falling back to the first SSR page when rate-limited), so pulling a long
history takes a while; details and boundaries are in
[`docs/09_steam市场与报价.md`](docs/09_steam市场与报价.md).


## Docs

See [`docs/README.md`](docs/README.md). Scope disputes are settled by `01_需求概述.md`; system composition is in `02_功能模型.md`; architecture and crate split are in `07_架构设计.md`.

## License

AGPL-3.0-or-later (see LICENSE).
