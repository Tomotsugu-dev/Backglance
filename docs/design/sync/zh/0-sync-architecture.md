# 同步模块架构

> **状态**：已批准。英文版见 [en/0-sync-architecture.md](../en/0-sync-architecture.md)。
>
> **范围**：多设备同步分哪几层，每层做什么。推送、拉取的内部细节和登录流程不写在这里。文件字段见 `payload.rs`，本地表结构见 [database.md](../../database.md)。
>
> **相关**：ADR-0006 · ADR-0008 · ADR-0009 · ADR-0011 · ADR-0013 · ADR-0018 · ADR-0023 · ADR-0024 · ADR-0026 · ADR-0027

## 0. 核心原则：每台设备只写自己的文件

多台设备共用同一个云端目录。文件名里带着设备 ID，每台设备只写带自己 ID 的文件，别人的文件只读不写。

```mermaid
flowchart LR
  A["设备 A"]
  F["云端目录<br/>device.A.…<br/>device.B.…"]
  B["设备 B"]
  A -->|"写 device.A.…"| F
  F -->|"读 device.B.…"| A
  B -->|"写 device.B.…"| F
  F -->|"读 device.A.…"| B
```

按这个约定：

- 两台设备不会写同一个文件，不用处理写冲突。
- 每次更新都把整个文件重写一遍。
- 分类、应用组、网站规则这些共享数据，每台设备各自上传一份完整快照。其他设备拉取后按修改时间合并，新的覆盖旧的（LWW）。
- 每台设备在本地记自己的拉取进度。

唯一的例外是「从云端移除设备」：本机替被移除的设备写一份墓碑文件，再删掉它在云端的数据文件。

## 1. 术语说明

| 术语 | 说明 |
|---|---|
| 文件类型（`FileKind`） | 云端的一个文件装的是哪种数据，例如某一天的活动、分类、应用图标、某一天的屏幕记忆，共 13 种 |
| 数据集（`Dataset`） | 共用同一份拉取进度的一组文件类型。活动、分类、图标等都属于「核心」数据集。AI 总结、聊天记录、屏幕记忆在设置里可以单独开关，各是一个数据集 |
| outbox | 本地的待上传队列（`sync_outbox`）。核心数据变了就写一行，只标记哪个文件要重传，不存内容。推送时再从本地表生成完整文件 |
| 指纹 | AI 总结、聊天记录、屏幕记忆不走 outbox，靠指纹判断要不要重传。每轮根据本地表算出一个值（例如最新时间加行数），和上次上传时的不一样才重传 |
| 游标 | Google Drive 的拉取进度，每个数据集记一个时间点。修改时间不晚于它的文件都处理完了，下一轮只列举更晚的文件 |
| 书签 | WebDAV 的拉取进度，给其他每台设备的每个数据集各记一份。里面记着这个数据集的每个文件处理到对方的第几次推送（ADR-0026） |
| 墓碑 | 把设备「从云端移除」时写的标记文件。其他设备拉到后，删除那台设备在移除之前的活动记录，并把它的设备卡片标为已删除 |
| 版本文件 | 每台设备一份，写着自己的同步版本号。发现别的设备版本号比本机高时，本机停止合并，也不再上传别的文件，只传自己的版本文件，直到客户端更新（ADR-0024） |
| manifest | 只有 WebDAV 用的清单文件，每台设备一份。里面列出这台设备的所有文件，以及每个文件最近一次上传是第几次推送。其他设备靠它发现新增和更新过的文件（ADR-0008、ADR-0009） |

## 2. 四层架构

```mermaid
flowchart TB
  CMD["命令入口<br/>设备页、设置"]
  subgraph E["① engine"]
    SE["SyncEngine"]
    R["round"]
  end
  subgraph PP["② push / pull"]
    PU["push"]
    PL["pull"]
  end
  subgraph K["③ kinds"]
    B["push/kinds/"]
    M["pull/kinds/"]
  end
  subgraph C["④ cloud"]
    CB["CloudBackend"]
    D["drive/"]
    W["webdav/"]
  end
  CMD -->|"启动、立即同步<br/>查询状态"| SE
  SE -->|"执行一轮"| R
  R -->|"校验凭证"| CB
  R -->|"1. 推送"| PU
  R -->|"2. 拉取"| PL
  PU -->|"生成文件"| B
  PL -->|"合并文件"| M
  PU -->|"按文件名上传"| CB
  PL -->|"列举新文件、下载"| CB
  CB -->|"Google Drive"| D
  CB -->|"WebDAV"| W
```

- **① engine**：决定什么时候推送、什么时候拉取，一轮里先推后拉，同一时刻只跑一轮。设备页显示的状态也由它汇总。
- **② push / pull**：`push` 找出本机变过的文件并上传，`pull` 下载其他设备的新文件并合并。文件的内容怎么生成、怎么合并，交给下一层。
- **③ kinds**：按文件类型分模块。`push/kinds/` 从本地表生成文件，`pull/kinds/` 把文件合并进本地表。只读写表，不碰云端，也不管同步进度。
- **④ cloud**：按文件名上传、下载、删除，列举新文件，并记录拉取进度。Drive 和 WebDAV 的差别都留在这一层，上面三层看不到。

几层共用的代码：

- `file_name.rs`：从文件名看出文件类型和数据集。
- `payload.rs`：每种文件的字段，以及同步版本号。
- `engine/encryption/`：端到端加密。
- `repo/sync/`：读写同步用的四张表：设备、outbox、同步进度、各设备的版本。

## 3. 单轮同步流程

```mermaid
sequenceDiagram
  participant R as round
  participant C as cloud
  participant E as encryption
  participant P as push
  participant L as pull
  R->>C: 校验凭证
  R->>E: 准备本轮加密状态
  E-->>R: 返回密钥或明文模式
  R->>P: 推送本机变更
  R->>L: 拉取其他设备的新文件
```

后台定时同步，间隔由各后端决定。拉取的间隔可以比推送长，所以不一定每轮都拉取。点「立即同步」时，会一直推送到 outbox 清空，再拉取一次。

## 4. 目录结构

```text
sync/
├─ mod.rs
├─ file_name.rs           文件名与文件类型、数据集的对应
├─ payload.rs             各类文件的字段定义与同步版本号
├─ local_key.rs           本机主密钥，用于加密存储本地凭证
├─ backend_switch.rs      切换云端后端与账号
├─ engine/
│  ├─ mod.rs              对外入口（SyncEngine）
│  ├─ inner.rs            引擎内部共享的状态（Inner）
│  ├─ paused.rs           暂停同步期间的操作（Paused）
│  ├─ round.rs            单轮同步（Round）与后台循环
│  ├─ status.rs           设备页状态与错误前缀
│  ├─ encryption/
│  │  ├─ key.rs           口令派生密钥
│  │  ├─ envelope.rs      单文件密文信封的封装与解封
│  │  └─ coordinator.rs   加密开关、每轮准备与加密状态
│  ├─ pull/
│  │  ├─ mod.rs           单轮拉取流程
│  │  ├─ dataset.rs       单个数据集的拉取
│  │  └─ kinds/
│  │     ├─ mod.rs        按文件类型分发
│  │     ├─ lww.rs        LWW 合并的公共函数
│  │     └─ <kind>.rs     把一种文件合并到本地表
│  ├─ push/
│  │  ├─ mod.rs           单轮推送流程，以及指纹推送
│  │  ├─ outbox.rs        outbox 推送
│  │  └─ kinds/
│  │     ├─ mod.rs        按文件类型分发
│  │     ├─ snapshot.rs   把整张表读成 JSON 数组
│  │     └─ <kind>.rs     从本地表生成一种文件
│  └─ e2e_tests/          端到端测试：几台设备共用一个假云端
│     ├─ fixtures.rs      公共辅助函数
│     ├─ <场景>.rs        一个场景一个文件
│     └─ proptest/        随机测试：三台设备随机操作，检查不丢数据、不重复下载
└─ cloud/
   ├─ mod.rs              CloudBackend 接口
   ├─ drive/
   │  ├─ mod.rs           Google Drive 后端与 REST API 调用
   │  ├─ auth.rs          Google 登录与 token 刷新
   │  ├─ auth_callback.rs OAuth 登录回调处理
   │  └─ fake.rs          测试用的假 Drive
   └─ webdav/
      ├─ mod.rs           WebDAV 后端、连接与凭证
      ├─ dav.rs           WebDAV HTTP 请求与状态码的含义
      ├─ propfind.rs      目录列表（PROPFIND）的解析
      ├─ list.rs          列举还没处理的文件，书签
      ├─ upload.rs        上传、删除与 manifest 写入
      ├─ manifest.rs      manifest 的格式与解析
      ├─ layout.rs        文件名与服务器路径的转换
      ├─ account_hash.rs  计算 WebDAV 账号标识
      └─ fake.rs          测试用的假 WebDAV 服务器
repo/sync/
├─ devices.rs             devices 表读写
├─ outbox.rs              sync_outbox 表读写
├─ sync_cursor.rs         sync_cursor 表读写
└─ sync_versions.rs       sync_versions 表读写
```
