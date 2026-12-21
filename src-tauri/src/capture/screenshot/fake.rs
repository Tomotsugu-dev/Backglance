//! 测试编译用的截图，代替平台实现：不碰真屏幕。

use image::RgbImage;

/// 给一张 32×32 的空白图。
pub(super) fn grab_focused(_expected_pid: u32) -> Option<RgbImage> {
    Some(RgbImage::new(32, 32))
}
