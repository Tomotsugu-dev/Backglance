//! macOS：按浏览器种类选读法。Safari 和 Chromium 系用 AppleScript，见 [`applescript`]；
//! Firefox 系没有 AppleScript 接口，要有「辅助功能」权限才能读，见 [`accessibility`]。

use super::browsers::BrowserKind;
use crate::capture::focus::WindowInfo;

mod accessibility;
mod applescript;

pub(super) fn read_url(window: &WindowInfo, kind: BrowserKind) -> Option<String> {
    match kind {
        BrowserKind::Safari => applescript::run(&applescript::safari_script(&window.app_name)),
        BrowserKind::Chromium => applescript::run(&applescript::chromium_script(&window.app_name)),
        BrowserKind::Gecko => accessibility::read_url(window),
    }
}
