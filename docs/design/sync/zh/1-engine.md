# 同步引擎（engine）

> **状态**：已批准。
>
> **范围**：同步引擎对外提供什么，一轮同步怎么跑，后台循环和「立即同步」有什么不同，怎么保证同时只跑一轮，设备页的状态从哪里来。推送、拉取的内部流程见各自的文档，加密的密钥和信封格式见 ADR-0023。
>
> **相关**：[总览](0-sync-architecture.md) · [拉取](2-pull.md) · [推送](2-push.md) · [云端](4-cloud.md) · ADR-0007 · ADR-0010 · ADR-0011 · ADR-0018 · ADR-0023 · ADR-0024 · ADR-0027

## 0. 概述

同步引擎决定什么时候跑一轮同步，保证同一时刻只跑一轮，并汇总设备页要显示的状态。

```mermaid
flowchart TB
  T["后台循环<br/>每个推送间隔或被唤醒"]
  N["立即同步"]
  C["清空数据、切换后端<br/>等命令"]
  R["Round"]
  P["Paused"]
  G["flush_gate"]
  T -->|"begin"| R
  N -->|"begin"| R
  R -->|"存在期间持有"| G
  C -->|"pause_flushes"| P
  P -->|"存在期间持有"| G
```

- 后台循环和「立即同步」都用 `Round` 跑一轮。`Round` 只有开始、推送、拉取三步。推几批、什么时候拉取、出错后还要不要继续，由两边各自决定（见第 2 节）。
- `Round` 存在期间一直拿着锁 `flush_gate`。有些命令不能和同步同时跑，例如清空数据、切换后端。它们通过 `Paused` 拿同一把锁（见第 3 节）。
- 同步失败时，引擎按 `FailureKind` 给错误加上前缀，前端看前缀决定提示什么（见第 4 节）。

## 1. 对外接口（`SyncEngine`）

命令层只通过 `SyncEngine` 控制同步，每个进程一个实例。

| 方法 | 做什么 |
|---|---|
| `start` / `stop` / `is_running` | 启动、停止后台循环，查询它有没有启动。没登录时循环照样运行，只是每轮跳过 |
| `sync_now` | 立即跑一轮，暂停同步时也可以用。已经有一轮在跑就直接拒绝，不排队 |
| `retry_failed` | 把 outbox 里失败行的失败次数清零，不再等到下次重试时间，马上执行 `sync_now` |
| `set_sync_paused` | 暂停或恢复后台同步，重启后仍然有效。暂停时清除上次的错误，恢复时马上唤醒后台循环 |
| `status` | 返回设备页显示的同步状态（见第 4 节） |
| `clear_last_error` | 清除上次的错误。重新登录后要调用，否则设备页会一直提示重新登录 |
| `enable_encryption` / `disable_encryption` | 开启、关闭本机的端到端加密（ADR-0023） |
| `pause_flushes` | 等正在跑的一轮结束，然后挡住新的一轮，返回 `Paused`（见第 3 节）。只在一个命令执行期间有效，和用户按的「暂停同步」是两回事 |
| `self_id` | 本机的设备 ID |

## 2. 单轮同步（`Round`）

`Round` 是正在跑的一轮同步，定义在 `engine/round.rs`。拿到它时，锁已经加上，登录检查过，密钥也准备好了，可以直接推送和拉取。

### 字段

| 字段 | 说明 |
|---|---|
| `inner` | 引擎状态：主库、本机设备 ID、设备页状态 |
| `cloud` | 本轮使用的 `CloudBackend`，开始时取一次，整轮不变 |
| `key` | 本轮的同步密钥；没开加密时为 `None` |
| `flush_gate` 的锁 | 析构时释放（见第 3 节） |
| `sync_in_flight` 标志 | 析构时清除（见第 3 节） |

### 方法

```text
Round::begin                     开始一轮；未登录时返回 None
├─ cloud.ensure_credential          检查登录
└─ encryption::prepare_round        开关加密或换口令后，先删掉本机在云端的旧文件；取出本轮密钥
Round::push                      推送一批，返回出队行数
└─ PushRound::run
Round::pull                      拉取一次
└─ PullRound::run
```

三个方法出错时，都先把错误记到设备页（见第 4 节），再返回给调用方。要不要继续，由调用方决定。

### 两个调用方

「立即同步」是 `SyncEngine::sync_now`，后台循环是 `engine/round.rs` 里的 `run_loop`。

| 步骤 | 立即同步 | 后台循环 |
|---|---|---|
| 开始前 | 已经有一轮在跑就拒绝；清除上次的错误 | 用户暂停了同步就跳过本轮 |
| `begin` 返回 `None` | 正常结束 | 等下一轮 |
| `begin` 出错 | 返回错误 | 等下一轮 |
| `push` | 反复调用，直到返回 0 | 调用一次 |
| `push` 出错 | 返回错误，不再拉取 | 照常拉取 |
| `pull` | 每次都调用 | 启动后还没拉取过，或者离上次拉取满了一个拉取间隔，才调用 |
| `pull` 出错 | 返回错误 | 等下一轮 |
| 结束后 | 把结果返回给界面 | 睡一个推送间隔，中途可以被唤醒 |

后台循环每调用一次 `pull`，就更新「上次拉取时间」，失败了也更新。如果 `begin` 返回 `None`（没登录）或出错，这一轮走不到 `pull`，时间也就不更新。所以用户登录后，第一轮会马上拉取。「立即同步」的拉取不影响这个时间。

### 启用的数据集

推送和拉取都用 `enabled_datasets`（也在 `engine/round.rs`）决定本轮同步哪些数据集：

- 版本、核心、网站规则、大类：一直启用，版本排第一个。
- AI 总结：看设置里的开关。
- 聊天记录、屏幕记忆：除了各自的开关，记忆库也要能用。

## 3. 互斥（`flush_gate` 与 `Paused`）

`flush_gate` 是一把异步锁，同一时刻只有一方能拿着它：

- **`Round`**：检查登录之前拿到锁，析构时释放。没有这把锁，两轮推送同时跑会丢数据：快的一轮传完新内容，删掉 outbox 里的行；慢的一轮随后用旧内容把它盖掉。outbox 里已经没有这个文件，新内容不会再上传。
- **`Paused`**：由 `pause_flushes` 返回，析构时释放锁。切换后端、清空本地数据、从云端移除设备、忘记其他设备、隐私清理，这几个命令从头到尾都拿着它。不然推送可能刚读完 outbox，数据就被清空了，结果把空内容传上去。

`Paused` 有三个方法：

| 方法 | 做什么 |
|---|---|
| `cloud` | 返回正在使用的后端 |
| `replace_cloud` | 换成新的后端，在切换后端的事务提交以后调用。换后端只能用这个方法 |
| `remove_device` | 给要移除的设备上传墓碑（开了加密就先加密），再删掉它在云端的其他文件（见总览第 0 节的例外） |

`flush_gate` 不可重入：手里拿着 `Round` 或 `Paused` 时，不能再开始一轮，也不能再调用 `pause_flushes`，否则会永远等下去。

还有一个标志 `sync_in_flight`，不管互斥，只有两个用处：显示「同步中」；已经有一轮在跑时，拒绝「立即同步」。`Round::begin` 等锁之前设上它，`Round` 析构时清除；`begin` 没能开始一轮时，返回前就清除。后台循环睡觉之前必须先释放 `Round`，否则设备页会一直显示「同步中」，「立即同步」也会一直被拒绝。

## 4. 设备页状态（`SyncStatus`）

`SyncStatus` 定义在 `engine/status.rs`，由 `SyncEngine::status` 汇总：

| 字段 | 来源 |
|---|---|
| `running` | 后台循环是否已启动 |
| `paused` | 设置里的暂停开关 |
| `sync_in_flight` | 是不是「同步中」（第 3 节的标志） |
| `last_pushed_at` | 最近一次通过 outbox 上传成功的时间；按指纹推送的不算 |
| `last_error` | 最近一次失败，带前缀 |
| `pending` | 失败次数不到 8 次的 outbox 行数。一个文件一行，所以也是等着上传的文件数 |
| `dead_letter` | 失败次数满 8 次的 outbox 行数，也就是失败的文件数；这些行还会继续重试 |
| `encryption` | 本机的加密状态和全量重传进度；进度看 outbox 里还剩几行重传记录（ADR-0023） |
| `update_required` | 有设备的同步版本号比本机高时，本机要更新到哪个版本（ADR-0024） |

### 错误前缀

`last_error` 是前缀加完整的错误文本，前端按前缀决定提示什么：

| `FailureKind` | 前缀 |
|---|---|
| `CredentialInvalid` | `[CRED_EXPIRED] ` |
| `OutOfSpace` | `[OUT_OF_SPACE] ` |
| `AccountExpired` | `[ACCOUNT_EXPIRED] ` |
| `ServerBusy` | `[SERVER_BUSY] ` |
| `Transient` | `[TRANSIENT] ` |

- 错误文本里可能有云端返回的内容，所以写日志时，只有 debug 日志带文本，warn 日志只写错误类型。
- 这几种情况会清除 `last_error`：outbox 推送有文件上传成功、「立即同步」开始、暂停同步、重新登录后调用 `clear_last_error`。只是拉取成功，或者推送成功但没有文件要传，都不清除。

## 5. 文件划分

| 文件 | 内容 |
|---|---|
| `engine/mod.rs` | `SyncEngine` |
| `engine/paused.rs` | `Paused` |
| `engine/inner.rs` | `Inner`：`SyncEngine`、后台循环和每一轮共用的状态 |
| `engine/round.rs` | `Round`、后台循环 `run_loop`、`enabled_datasets` |
| `engine/status.rs` | `SyncStatus`、错误前缀、记录失败 |
| `engine/encryption/` | 端到端加密（ADR-0023） |

### 本地进度存在哪里

要上传的文件和同步进度各存一张表，读写的函数在 `repo/sync/`：

| 文件 | 表 | 内容 |
|---|---|---|
| `repo/sync/outbox.rs` | `sync_outbox` | 哪些文件要上传 |
| `repo/sync/sync_cursor.rs` | `sync_cursor` | 推送指纹、Drive 的拉取游标，以及 WebDAV 的书签、待写入变更和推送次数 |

`sync_cursor` 里每一行的名字和含义见 [database.md](../../database.md)。拉取进度由各后端自己读写（见[云端](4-cloud.md)第 2 节）。引擎只在开启加密或更换口令时清掉拉取进度，其他时候不碰。

### 什么时候重新上传全部文件

有三种情况。每种都在一个事务里做完，都用 `enqueue_every_file` 把全部文件排进 outbox：

| 情况 | 事务在哪里 | 事务里还做什么 |
|---|---|---|
| 切换后端（ADR-0011） | `backend_switch.rs` | 保存新后端的凭证 |
| 开启、关闭加密，或更换口令（ADR-0023） | `engine/encryption/` | 清除推送指纹；开启或更换口令时，拉取进度也一起清除 |
| WebDAV 上本机的 manifest 被删（ADR-0027） | `cloud/webdav/upload.rs` | 先清空 outbox，再清除推送指纹 |
