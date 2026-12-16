# steamautotrade（openscan）

> **数据只存本机。** 所有本地设置——账号、密码、SDA、Cookie、库存快照、SDA salt、界面语言、代理模式与地址——都保存在可执行文件同目录的单一文件 `Steamtop.db` 里。**绝不上传。** 拷走这一个文件到另一台机器，配置就全带过去了。

> **二次码**：账号列表每行有「二次码」按钮。由于 SDA 存在本地，客户端就地解密出 `shared_secret` 并在本地计算 Steam Guard 验证码（标准 TOTP，30 秒周期），无需登录、无需联网。弹窗显示验证码并带倒计时自动刷新，点码即可复制。

> **SDA 填明文 JSON：** 添加账号时直接粘贴明文 JSON（如 maFile 内容，含 `shared_secret`）。客户端会先用本地 salt 做 AES 加密再存入 SQLite，**你无需手动加密**——和原系统一样，库里存的永远是密文、绝不存明文。如果粘贴的是已加密的 base64，也能识别保存，但需把 salt 设成当初加密用的那个值（见下方 salt 说明）。

> **网络代理：** 登录和库存刷新都要访问 Steam。界面提供三种模式：**自动检测**（默认）只检查 Windows 系统代理和常见本地端口（Clash/Mihomo 7890/7897、Shadowsocks 1080、V2RayN 10808/10809、Privoxy/Squid 等），**不读取环境变量**，避免一个残留的 `HTTP_PROXY` 悄悄接管客户端；**手动指定**用你填的地址（如 `http://127.0.0.1:7890` 或 `socks5://127.0.0.1:1080`）；**关闭（直连）**强制忽略所有代理。模式和地址都保存在本地 `Steamtop.db`，检测面板会列出发现的结果并可一键采用。自动模式下，**上次登录成功的代理只要还通就继续优先使用**；你换了代理后，下次登录会自动改用新检测到的。**登录卡在 RSA 请求、报网络错误，基本都是需要代理**——线上系统也是走代理登录的。

> **界面分区**：首页是「账号列表」，加账号走弹窗；软件更新、代理、SDA 加密放在「通用设置」里；「关于我们」单独保留。首页现在同时显示每个账号的库存数、可交易数、库存更新时间和同步状态。

> **库存快照（M2，只读）**：点每行的「库存」刷新单个账号，或点上方「刷新库存」逐个刷新全部账号。客户端用本地保存的 Cookie 直接向 Steam Community 请求 CS2 库存（appid=730、contextid=2），在本机解析 JSON，并把概览和物品明细缓存进 `Steamtop.db`；点「明细」可查看缓存。库存刷新复用登录的代理规则，不查第三方价格、不下单、不上传库存数据。

> **自动更新**：每次发版都是新 tag（v0.1.1、v0.1.2、v0.1.3 ...），客户端拿自己编译进去的版本和 GitHub 最新 release 的 tag 对比；点「立即更新并重启」会下载新 EXE、校验 SHA256、替换当前文件并自动重启。

> STEAM 饰品交易开源基座。**只把「登录 / 下单（交易执行）」开源取信**，中心控制器与护城河算法库以二进制制品交付（私有仓 `openscan-core`）。MVP 不收费。

## 双仓结构（依赖方向：私有 → 公开）

| 仓 | 可见性 | 内容 |
|---|---|---|
| **本仓** `steamautotrade` | 公开（基座） | `svcbase` 基础框架、`protocol` 协议+trait 契约、`openscan-client` 客户端（登录/扫描/下单）、CF Worker 薄入口骨架、文档、可复现构建脚本 |
| `openscan-core` | 私有（cnb） | 中心控制器 `openscanapi`、`buysell-core` / `data-filter` / `pricing-engine` 算法库 |

- 公开仓**完全自包含**：外部可 clone / build / 跑开源部分，不依赖私有仓。
- 私有仓依赖本仓（Cargo git 依赖），实现 `protocol` 里的 trait，内部 CI 编译出完整版上 Cloudflare。
- **没有 submodule**。代码各写一次，不重复。

## 铁律

- **金额单位=分**：全链路 `i64` 分，进系统即换算（`svcbase::yuan_to_fen`），对外才转元。
- **扫描只在客户端**：CF Worker CPU 计费、无常驻进程，不扫描；Worker 只收上传 / 存 D1 / 算策略 / 派单。
- **Cookie 留本机**：登录在本机完成，A/B 形态 Cookie 永不上传中心。
- **取信靠可复现构建**：`scripts/reproducible-build.sh` 输出开源部分源码哈希，外部可核对二进制是否由声明源码编出。

## 目录

```
crates/
  svcbase/           基础框架（配置/日志/DB 抽象，无业务表）
  protocol/          对外 JSON / 对内 schema + trait 契约（公私边界）
  openscan-client/   采集客户端（登录/扫描/下单 M9，公开可审计）
cf-worker/           Cloudflare Worker 薄入口骨架（register_all 占位）
docs/                工程文档集（需求/功能/架构/评估/商业模式等）
data/sqlfile/openscan/  SQL 权威目录（一表一文件）
scripts/             可复现构建脚本
```

## 文档

见 [`docs/README.md`](docs/README.md)。定位 / 范围争议以 `01_需求概述.md` 为唯一基准；系统构成看 `02_功能模型.md`；架构与 crate 切分看 `07_架构设计.md`。

## 许可证

AGPL-3.0-or-later（见 LICENSE）。
