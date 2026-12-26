# 云端（cloud）

> **状态**：已批准。
>
> **范围**：云端层提供什么接口，拉取进度怎么记，Google Drive 和 WebDAV 各自怎么实现。WebDAV 的目录布局和 manifest 格式见 ADR-0007、ADR-0009。Google 登录流程不写在这里。
>
> **相关**：[总览](0-sync-architecture.md) · [同步引擎](1-engine.md) · [拉取](2-pull.md) · [推送](2-push.md) · ADR-0007 · ADR-0008 · ADR-0009 · ADR-0010 · ADR-0011 · ADR-0012 · ADR-0018 · ADR-0023 · ADR-0026 · ADR-0027

## 0. 概述

上层只看到一个云端目录，通过 `CloudBackend` 存取里面的文件，不用管它在 Google Drive 上还是在 WebDAV 服务器上。

```mermaid
flowchart TB
  U["推送、拉取<br/>与云端清理命令"]
  CB["CloudBackend"]
  D["DriveClient"]
  W["WebDavClient"]
  GD["Google Drive<br/>appDataFolder"]
  WS["WebDAV 服务器"]
  U -->|"上传、列举<br/>下载、删除"| CB
  CB -->|"Drive"| D
  CB -->|"WebDAV"| W
  D -->|"REST API"| GD
  W -->|"PROPFIND、GET、PUT<br/>MOVE、DELETE、MKCOL"| WS
```

两个后端最大的区别是怎么发现新文件。Drive 可以直接按修改时间查。WebDAV 不行，所以每台设备在云端放一份 manifest，列出自己的文件，给其他设备读（ADR-0008、ADR-0009）。

拉取进度和凭证也由两个后端各管各的。

## 1. `CloudBackend` 接口

`CloudBackend` 内部是一个枚举，每个方法用 `match` 转给对应的后端（ADR-0018）：

| 用途 | 方法 | 做什么 |
|---|---|---|
| 拉取 | `list(datasets)` | 返回这些数据集里还没处理的文件（按修改时间从早到晚），以及本轮的 `RoundProgress`（见第 2 节） |
| | `mark_handled(progress, file)` | 记下这个文件处理完了：已经合并，或者确定不用合并 |
| | `download(id)` | 下载整个文件；文件已经不在云端时返回 `None` |
| 推送 | `upsert_by_name(name, content)` | 有同名文件就覆盖，没有就新建，修改时间更新为当前时间 |
| | `end_push_round` | 每轮推送结束时调用，不管成功还是失败 |
| 清理 | `list_all` | 列举云端全部文件，清理旧版本留下的文件时用；WebDAV 总是返回空列表 |
| | `delete(id)` | 永久删除文件；文件本来就不在也算成功 |
| | `delete_device_files(device_id)` | 删除这台设备的数据文件，留下墓碑和 manifest |
| | `remove_device(device_id, …)` | 先上传墓碑，再删除这台设备的其他文件 |
| 凭证 | `ensure_credential` | 准备好本轮要用的凭证；没登录时返回 `Ok(false)`，本轮跳过，不算失败 |
| 错误 | `failure_kind(e)` | 把错误归到五种 `FailureKind` 之一；结果里没有错误文本，可以写进日志 |
| 间隔 | `push_interval` / `pull_interval` | 后台多久推送一次，两次拉取至少隔多久 |
| 命名 | `push_fingerprint_name`、`version_fingerprint_name` | 推送指纹在 `sync_cursor` 里叫什么名字；每个后端用自己的名字，不会读到对方的进度（ADR-0011） |

`cloud/mod.rs` 里还有两个公共函数：

- `clear_all_push_fingerprints`：清除所有后端的推送指纹，要重新上传全部文件时用。
- `http_client`：创建 HTTP 客户端，连接和等回复都有超时。

## 2. 拉取进度

上层只调用 `list` 和 `mark_handled`，进度怎么存由各后端决定：

| | Google Drive | WebDAV |
|---|---|---|
| 存什么 | 每个数据集一个时间点（游标） | 给其他每台设备的每个数据集各存一份书签，进度记到单个文件 |
| 哪些算没处理 | 修改时间晚于游标的文件 | 推送次数大于书签记录的文件 |
| 什么时候写 | 排在前面的文件都处理完，才往前推 | 每处理完一个文件就写 |
| 一个文件失败后 | 下一轮从它开始重新列举，后面已经处理过的也会再列一次 | 下一轮只重试这一个 |

### `RoundProgress`：只给 Drive 用

Drive 的游标只是一个时间点。推过了头，前面没处理完的文件就再也不会列出来。所以 Drive 用 `RoundProgress` 记下本轮每个文件处理完没有。它由 `list` 创建、`mark_handled` 更新，只在内存里，一轮结束就丢掉。WebDAV 按文件记进度，用不着它，返回的是空的。

游标停在第一个没处理完的文件之前，而且必须**严格早于**它的修改时间。例如：

| 列表顺序 | 修改时间 | 结果 |
|---|---|---|
| f1 | 10:00 | 处理完 |
| f2 | 10:01 | 处理完 |
| f3 | 10:02 | 失败 |
| f4 | 10:02 | 处理完 |
| f5 | 10:03 | 处理完 |

游标停在 10:01。如果推到 10:02，下一轮只列举晚于 10:02 的文件，f3 就永远漏掉了。下一轮会重新列出 f3、f4、f5，其中 f4、f5 再合并一次，结果不变。

## 3. Google Drive（`drive/`）

`DriveClient` 用主库读写 `auth_state` 里的令牌和 `sync_cursor` 里的游标，用 `Server` 发请求。测试时 `Server` 换成内存里的假 Drive。

### 实现要点

| 项目 | 说明 |
|---|---|
| 存放位置 | `appDataFolder`：用户看不到，登录同一个账号的设备共用 |
| 令牌 | 每次请求前读本地的令牌，过期了先刷新；接口返回 401 时强制刷新，再试一次 |
| 列举文件 | 先找出启用的数据集里最早的游标，按它查一次；再逐个数据集去掉修改时间不晚于自己游标的文件 |
| 推进游标 | 没有新文件的数据集，列举完就推进。其他的每处理完一个文件看一次能不能推进（规则见第 2 节）。游标不会往回走 |
| 在 `sync_cursor` 里的名字 | 游标是 `pull.<dataset>`，只有核心数据集沿用以前的名字 `drive_files`；推送指纹是 `push.<dataset>`、`push.version` |
| 同步间隔 | 推送和拉取都是 5 分钟（ADR-0010） |
| `end_push_round` | 什么都不做 |
| `remove_device` | 墓碑传不上去就报错，云端什么都不动；之后删其他文件时，单个失败只记日志 |
| 错误分类 | 归为 `CredentialInvalid` 的有三种：刷新令牌被拒（400/401）、本机密钥解不开令牌、缺少 `drive.appdata` 权限。其他都是 `Transient` |

### 文件划分

| 文件 | 内容 |
|---|---|
| `drive/mod.rs` | 前半是 `DriveClient`，后半是 `Server` 和 Drive REST API 的调用 |
| `drive/auth.rs` | Google 登录、刷新令牌 |
| `drive/auth_callback.rs` | OAuth 登录回调处理 |
| `drive/fake.rs` | 测试用的假 Drive |

## 4. WebDAV（`webdav/`）

`WebDavClient` 在 `sync_cursor` 里的名字都以 `webdav.<host>.` 开头，换一台服务器就是另一套进度。

```text
WebDavClient
├─ connect / ensure_credential  mod.rs     连接服务器，从 auth_state 读取凭证
├─ list / mark_handled          list.rs    读取其他设备的 manifest，结合书签找出还没处理的文件；处理完就更新书签
├─ download                     mod.rs     下载文件内容
├─ upsert_by_name / delete      upload.rs  上传或删除本机在云端的文件，并记录待写入 manifest 的变更
├─ end_push_round               upload.rs  将待写入变更合并进本机 manifest 并上传
└─ delete_device_files          upload.rs  删除设备目录，保留 manifest
```

### 推送次数

每台设备都给自己的推送编号，每上传一次 manifest 加 1，这就是推送次数。manifest 给每个文件记一个次数，表示它最近一次上传是第几次推送。文件重新上传，次数就变大，其他设备就知道它变了。

### 列举还没处理的文件（`list.rs`）

```text
list(datasets)
├─ peer_manifests              列一次根目录，得到其他设备的 manifest 及其修改时间
├─ 逐台设备：list_peer
│  ├─ datasets_behind          挑出书签还没记到这一版 manifest 的数据集
│  │                           一个都没有：结束，不下载 manifest
│  ├─ download_manifest        下载并解析 manifest
│  └─ 逐个数据集比对书签
│     ├─ 有没处理的文件        返回推送次数大于书签记录的文件
│     └─ 全部处理完了          书签记下这一版 manifest 的时间，下一轮不用再下载
└─ 按修改时间从早到晚排序
```

manifest 的修改时间只用来看它变没变。文件处理过没有，只看推送次数（ADR-0026）。

一份书签有三个字段：

| 字段 | 含义 |
|---|---|
| `processed` | 推送次数不超过它的文件都处理完了 |
| `handled` | 次数比 `processed` 大、但已经处理完的文件，以及各自的次数。和它同一次、以及更早推送的文件都处理完后，`processed` 往前走，这条记录就删掉 |
| `manifest_time` | 全部处理完的那一版 manifest 的修改时间；时间没变就不下载 |

如果书签里的次数比 manifest 里最大的还大，说明对方从头数过（旧版本的设备在 manifest 被删后会从 1 开始数）。这时清空书签，重新拉取这台设备的文件。

只影响一台设备的错误，跳过这台设备，下一轮再试。别的设备也会遇到的错误，整次失败：

| 情况 | 怎么做 |
|---|---|
| 根目录不存在（404） | 是新账号，返回空列表 |
| 列根目录时的其他错误 | 整次失败 |
| 下载 manifest 时密码失效或被限流 | 整次失败 |
| 下载 manifest 时的其他错误，包括 404 | 跳过这台设备 |
| manifest 没有修改时间，或无法解析 | 跳过这台设备 |
| manifest 里有不认识的文件 | 跳过这个文件 |

### 写 manifest（`upload.rs`）

上传或删除一个文件后，马上把它记进 `sync_cursor` 的 `pending`（待写入变更）。一轮推送结束时，`end_push_round` 把它们写进 manifest：

```text
end_push_round
├─ 没有待写入变更：结束，不发请求
├─ 从云端读本机的 manifest
│  └─ 没有，但本机记过推送次数     manifest 被用户删了：全部文件重新排进队列
├─ 本轮次数 = 云端和本机记的次数里大的那个 + 1
├─ 把待写入变更合并进 manifest
├─ 在本机记下本轮次数（push_count）
├─ 上传 manifest
└─ 清除待写入变更
```

- 每次都从云端读 manifest，本机不留副本，免得两边不一致（ADR-0009）。
- 先记次数，再上传。上传成功但没收到回复时，本机记的也不会比云端小。
- manifest 被删时，先把全部文件重新排进队列，再上传新的 manifest。反过来的话，刚传完新 manifest 就退出，下次就看不出它被删过（ADR-0027）。
- 两次上传 manifest 至少隔 1 秒。服务器的修改时间只精确到秒，同一秒里的两版，其他设备分不出来。

### 实现要点

| 项目 | 说明 |
|---|---|
| 同步间隔 | 推送和拉取都是 5 分钟，因为坚果云限制请求次数 |
| 上传方式 | 坚果云直接 `PUT`。其他服务器先 `PUT` 到 `.tmp-` 临时文件再 `MOVE`，免得其他设备读到只写了一半的文件（ADR-0009） |
| 建目录 | 上传返回 403、404 或 409 时，可能是父目录不存在，逐级建好目录后再传一次 |
| 在 `sync_cursor` 里的名字 | `peer.<device_id>`（书签）、`pending`（待写入变更）、`push_count`（推送次数）、`push.<dataset>` 和 `push.version`（推送指纹），前面都加上 `webdav.<host>.` |
| `remove_device` | 还没做，直接返回错误（方案见 ADR-0012） |

错误分类：

| 情况 | `FailureKind` |
|---|---|
| 401，或本机密钥解不开密码 | `CredentialInvalid` |
| 507 | `OutOfSpace` |
| 403，而且响应体里有 `AccountExpired` | `AccountExpired` |
| 429、503 | `ServerBusy` |
| 其他 | `Transient` |

### 文件划分

| 文件 | 内容 |
|---|---|
| `webdav/mod.rs` | `WebDavClient` 的定义，连接服务器、读凭证、下载文件 |
| `webdav/list.rs` | `list` 和 `mark_handled`，以及书签（`Bookmark`）的读写 |
| `webdav/upload.rs` | 上传、删除、写本机 manifest，以及待写入变更（`PendingChanges`）和推送次数的读写 |
| `webdav/dav.rs` | 分两层：`DavOps` 发请求，原样返回状态码；`Dav` 把状态码变成调用方要的结果，例如 404 表示文件不存在 |
| `webdav/propfind.rs` | 解析 `PROPFIND` 返回的 XML |
| `webdav/manifest.rs` | manifest 的格式、解析和文件名 |
| `webdav/layout.rs` | 文件名和服务器路径互相转换 |
| `webdav/account_hash.rs` | 用服务器地址和用户名算出账号标识，以及 `webdav.<host>.` 这个前缀（ADR-0011） |
| `webdav/fake.rs` | 测试用的假 WebDAV 服务器 |
