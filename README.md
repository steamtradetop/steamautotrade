# steamautotrade (openscan)

> Open-source base for Steam item trading. **Only the login / order-execution path is open source to build trust**; the central controller and the moat algorithm crates are delivered as binary artifacts from a private repo. The MVP is free.

[中文说明](README.zh-CN.md)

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

The client is a single binary with an embedded Web UI. It binds to `127.0.0.1` only and stores
accounts / cookies in a local SQLite file -- nothing is uploaded to a center server.

```bash
cargo run -p openscan-client -- --db ./openscan.db --port 8080
# then open http://127.0.0.1:8080 in a browser
```

In the UI: add an account (`suser` + password + encrypted SDA), click **Login** to run the
open-source Steam login flow, and the refreshed Cookie is written back to local SQLite.
Cookie values are never echoed back; only lengths and update time are shown.

> Set the `SDA_SALT` environment variable before starting, so SDA can be decrypted locally:
> `SDA_SALT=<your-salt> cargo run -p openscan-client`

This implements docs `03_功能详述.md` F-101/F-102 (login & Cookie, open source) and the
local-first deployment shape (A) in `07_架构设计.md`.

## Docs

See [`docs/README.md`](docs/README.md). Scope disputes are settled by `01_需求概述.md`; system composition is in `02_功能模型.md`; architecture and crate split are in `07_架构设计.md`.

## License

AGPL-3.0-or-later (see LICENSE).
