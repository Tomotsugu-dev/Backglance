# ADR-0028 · 停止支持 Intel Mac

- **日期**：2026-12-30
- **状态**：已接受
- **相关**：—

llama.cpp 不再发布 Intel Mac 的包，新版本地 AI 引擎在 Intel Mac 上跑不了。以后 macOS 版只为 Apple 芯片编译，0.15.1 是最后一个支持 Intel Mac 的版本。

## 流程

已安装的程序会去 `latest.json` 里找自己平台的那一项。发版时不再写 Intel 那一项，所以 Intel Mac 上装不了新版。

```mermaid
sequenceDiagram
    autonumber
    participant I as Intel Mac 上的<br/>Backglance
    participant L as latest.json
    participant S as Apple 芯片上的<br/>Backglance

    S->>L: darwin-aarch64
    L-->>S: 有新版本
    I->>L: darwin-x86_64
    L-->>I: 没有这一项
    Note over I: 检查以报错结束<br/>程序停在<br/>当前版本
```

| 情况 | 会怎样 |
|---|---|
| Intel Mac，自动检查更新 | 没有提示，停在当前版本 |
| Intel Mac，打开「关于」页 | 提示检查网络连接，但这不是真正的原因 |
| Intel Mac，版本比 0.15.1 旧 | 程序里找不到 0.15.1，要自己去 GitHub 下载 |
| Intel Mac，下载了新版 `.dmg` | macOS 打不开这个程序 |
| Apple 芯片 | 照常更新 |
| Apple 芯片，但设成了用 Rosetta 打开 | 会被当成 Intel，停在当前版本。要手动装一次新版 `.dmg` |

## 背景

- llama.cpp 在 2026-12-11 去掉了 macOS x64 的包。
- 最近几次发版，macOS 双架构版要编译 15 到 20 分钟，是三个平台里最慢的。

## 决定

**macOS 版只为 `aarch64-apple-darwin` 编译**，并从程序里去掉 Intel 版的 llama.cpp 和 ONNX Runtime。

## 备选方案

- **只支持 Apple 芯片（选这个）**：所有平台用同一个引擎版本，发版编译也更快。
- **Intel 停在最后一个有包的引擎版本**：要同时测试和维护两个引擎版本。
- **在程序里加检测，阻止升级**：已经装好的旧版本拿不到这个检测。`latest.json` 里去掉 Intel 那一项，对所有旧版本都有效。

## 影响

- **好处**：macOS 只编译一份，引擎可以继续升级。
- **代价和风险**：Intel Mac 用户不再得到任何修复，包括安全修复。0.15.1 的程序和发版说明都没有告诉他们已停止支持，只有 README 和下一版的发版说明会写。

## 数据、兼容性、安全和隐私

- **已有数据和迁移**：不用迁移。Intel Mac 上的数据还在，已安装的版本照样能打开。
- **新旧版本混用和回退**：Intel Mac 还能和新版设备同步，直到同步版本号变化（ADR-0024），之后就不能同步了。
- **安全和隐私**：没有变化。

## 验证

- 第一个这样发布的版本，`latest.json` 里有 `darwin-aarch64`，没有 `darwin-x86_64`。
- 0.15.1 在 Intel Mac 上，或者用 Rosetta 打开时，停在当前版本。
