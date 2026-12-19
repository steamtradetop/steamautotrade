# m78project — 本项目专属知识库

> 与个人跨项目公共知识库（独立 `memory78` 仓库）区分：**本目录只存 steamautotrade 项目专属知识**。

## 目录结构

```
m78project/
├── steamautotrade/            # apisys（一级：系统/项目）
│   ├── steamautotrade.md       #   同名说明，登记 apimicro 清单
│   └── <apimicro>/             #   二级：模块/能力域
│       └── <apiobj>/           #       三级：类/能力/步骤，知识 .md 放这里
└── system/
    ├── wait/                   # 候选池：AI 可自动写待提炼草稿
    └── static/
        ├── daily/              # 工作日记：m78 daily 写入本地索引库（不落盘 md）
        └── memo/               # 经验总结：经批准后写入
```

## 路径配置

`docs/config/memory78.ini`：`memory78_path=m78project`（相对仓库根）。m78 读取优先级：环境变量 `MEMORY78_PATH` > 该 ini > 根目录 `memory78.db` > 默认 `./memory78/`。

## 写入铁律

AI 只允许自动写两类：

1. **工作日记** `system/static/daily/`（`m78 daily "…"`）
2. **wait 候选池** `system/wait/`（草稿 .md）

其余入库操作必须逐条经用户批准：正式三级结构 `m78 add`、`m78 import` 批量导入、memo 总结、改删/移动已有条目。

## 命令速查

```bash
m78 list --limit 10                 # 列出条目
m78 search "关键词"                 # auto：按可用级别降级
m78 search "关键词" --mode text     # L0 全文检索（零模型，开箱即用）
m78 get <id>                        # 看详情
m78 daily "当日工作总结"            # 写工作日记（可自动）
m78 scan --fix                      # 同步各层同名.md 的子目录清单
```

> 语义/混合/QMD 搜索需下载 GGUF 模型（L1 ~350MB、L2 ~2GB），首版仅用 L0 文本检索，模型按需再下。
> SQLite 索引 `m78project/memory78.db` 为派生数据，可由文件重建，已在 .gitignore 忽略。
