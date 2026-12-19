//! macOS 平台浏览器 URL 读取分发模块。
//!
//! 按浏览器内核路由至对应实现：
//! - Safari 与 Chromium 系通过 AppleScript 读取（[`applescript`]）。
//! - Firefox / Gecko 系未提供 AppleScript 脚本字典，改由辅助功能（Accessibility）树读取（[`accessibility`]）。

use super::browsers::BrowserKind;
use crate::capture::focus::WindowInfo;

mod accessibility;
mod applescript;

/// 按浏览器类型读取目标窗口当前的 URL；权限不足、无活动文档或解析失败时返回 `None`。
pub(super) fn read_url(window: &WindowInfo, kind: BrowserKind) -> Option<String> {
    match kind {
        BrowserKind::Safari => applescript::run(&applescript::safari_script(&window.app_name)),
        BrowserKind::Chromium => applescript::run(&applescript::chromium_script(&window.app_name)),
        BrowserKind::Gecko => accessibility::read_url(window),
    }
}
