//! Windows：截前台窗口。窗口由 xcap 挑，像素自己读：读出来的那一块缓冲区里，
//! 一次遍历就裁出客户区并转成 RGB，不像 xcap 那样同时留着三份整帧。

use std::mem;

use image::RgbImage;
use winapi::shared::minwindef::BOOL;
use winapi::shared::windef::{HBITMAP, HDC, HGDIOBJ, HWND};
use winapi::um::dwmapi::DwmIsCompositionEnabled;
use winapi::um::wingdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetCurrentObject,
    GetDIBits, GetObjectW, SelectObject, BITMAP, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    DIB_RGB_COLORS, OBJ_BITMAP, SRCCOPY,
};
use winapi::um::winuser::{GetWindowDC, GetWindowInfo, PrintWindow, ReleaseDC, WINDOWINFO};

use super::pixels::{crop_bgra_to_rgb, Rect};

/// Captures the focused window, or returns None when that fails or the foreground is no longer
/// `expected_pid` (unless it is 0).
pub(super) fn grab_focused(expected_pid: u32) -> Option<RgbImage> {
    let windows = xcap::Window::all().ok()?;
    let focused = windows.iter().find(|w| w.is_focused().unwrap_or(false))?;
    if expected_pid != 0 {
        let pid = focused.pid().unwrap_or(0);
        if pid != 0 && pid != expected_pid {
            log::debug!(
                "Screenshot skipped: the foreground switched from pid={expected_pid} to pid={pid}"
            );
            return None;
        }
    }
    // xcap 0.4 在 Windows 上拿 HWND 当窗口 id，截成了 32 位；系统保证 HWND 放得进 32 位，
    // 按有符号数扩展回来就是原值
    let hwnd = focused.id().ok()? as i32 as isize as HWND;
    // SAFETY: hwnd 是 xcap 刚列出来的顶层窗口；窗口要是这时关了，各个调用失败，返回 None
    unsafe { capture_window(hwnd) }
}

/// 把窗口画进一块位图，读出像素，裁出客户区并转成 RGB。
///
/// 画布尺寸、客户区的位置、几种画法的先后，都照 xcap 0.4.1 的 `capture_window`，
/// 截出来的范围跟以前一样。本进程感知 DPI，系统给的坐标已经是物理像素，不用再乘缩放比例。
///
/// 画不出来、读不全时返回 None，不把未定义的像素存下来。
///
/// # Safety
///
/// `hwnd` 必须是窗口句柄；窗口中途关掉只会让这里返回 None。
unsafe fn capture_window(hwnd: HWND) -> Option<RgbImage> {
    let mut info: WINDOWINFO = mem::zeroed();
    info.cbSize = mem::size_of::<WINDOWINFO>() as u32;
    if GetWindowInfo(hwnd, &mut info) == 0 {
        return None;
    }
    let (window, client) = (info.rcWindow, info.rcClient);
    let rect = Rect {
        x: (client.left - window.left).max(0) as u32,
        y: (client.top - window.top).max(0) as u32,
        width: (client.right - client.left).max(0) as u32,
        height: (client.bottom - client.top).max(0) as u32,
    };
    // 最小化的窗口客户区是空的，不用画
    if rect.width == 0 || rect.height == 0 {
        return None;
    }

    let window_dc = WindowDc::get(hwnd)?;
    let (width, height) = bitmap_size(window_dc.dc)
        .unwrap_or((window.right - window.left, window.bottom - window.top));
    if width <= 0 || height <= 0 {
        return None;
    }
    let mem_dc = MemDc::new(window_dc.dc)?;
    let bitmap = Bitmap::new(window_dc.dc, width, height)?;

    {
        let _selected = Selected::new(mem_dc.0, bitmap.0)?;
        if !draw(hwnd, mem_dc.0, window_dc.dc, width, height) {
            return None;
        }
    }
    // 到这里位图已经从 DC 里换出来了，GetDIBits 要求这样
    let buf = read_bgra(mem_dc.0, bitmap.0, width, height)?;
    // 读完就交还 GDI 位图，裁剪的时候只占一份内存
    drop(bitmap);
    drop(mem_dc);
    drop(window_dc);

    crop_bgra_to_rgb(buf, width as u32, rect)
}

/// 窗口 DC 上当前那张位图的尺寸，xcap 拿它当画布尺寸；取不到就返回 None，改用窗口尺寸。
unsafe fn bitmap_size(dc: HDC) -> Option<(i32, i32)> {
    let mut bitmap: BITMAP = mem::zeroed();
    let object = GetCurrentObject(dc, OBJ_BITMAP);
    let size = mem::size_of::<BITMAP>() as i32;
    if GetObjectW(object, size, &mut bitmap as *mut BITMAP as *mut _) == 0 {
        return None;
    }
    Some((bitmap.bmWidth, bitmap.bmHeight))
}

/// 把窗口画进 `mem_dc`，成功返回 true。先试 PrintWindow 的几种参数，都不行再从屏幕上拷。
unsafe fn draw(hwnd: HWND, mem_dc: HDC, window_dc: HDC, width: i32, height: i32) -> bool {
    // PW_RENDERFULLCONTENT：GPU 画的内容（浏览器、Electron 应用）也画出来
    const PW_RENDERFULLCONTENT: u32 = 2;
    if PrintWindow(hwnd, mem_dc, PW_RENDERFULLCONTENT) != 0 {
        return true;
    }
    let mut composition: BOOL = 0;
    if DwmIsCompositionEnabled(&mut composition) >= 0
        && composition != 0
        && PrintWindow(hwnd, mem_dc, 0) != 0
    {
        return true;
    }
    // 4 不在文档里，xcap 用了它
    if PrintWindow(hwnd, mem_dc, 4) != 0 {
        return true;
    }
    BitBlt(mem_dc, 0, 0, width, height, window_dc, 0, 0, SRCCOPY) != 0
}

/// 读出位图的像素：从上到下逐行，每个像素 4 字节，顺序是 B、G、R、A。没读满所有行就返回 None。
///
/// # Safety
///
/// `mem_dc` 和 `bitmap` 必须有效，`bitmap` 不能还选在任何 DC 里。
unsafe fn read_bgra(mem_dc: HDC, bitmap: HBITMAP, width: i32, height: i32) -> Option<Vec<u8>> {
    let len = usize::try_from(width)
        .ok()?
        .checked_mul(usize::try_from(height).ok()?)?
        .checked_mul(4)?;
    let mut info: BITMAPINFO = mem::zeroed();
    info.bmiHeader.biSize = mem::size_of::<BITMAPINFOHEADER>() as u32;
    info.bmiHeader.biWidth = width;
    // 负数表示第一行在最上面
    info.bmiHeader.biHeight = -height;
    info.bmiHeader.biPlanes = 1;
    info.bmiHeader.biBitCount = 32;
    info.bmiHeader.biCompression = BI_RGB;
    // 4 GiB 以上的画布这里写不下，跳过，也免得申请那么大的内存
    info.bmiHeader.biSizeImage = u32::try_from(len).ok()?;

    let mut buf = vec![0u8; len];
    let lines = GetDIBits(
        mem_dc,
        bitmap,
        0,
        height as u32,
        buf.as_mut_ptr() as *mut _,
        &mut info,
        DIB_RGB_COLORS,
    );
    (lines == height).then_some(buf)
}

/// 窗口的 DC，离开作用域时交还。
struct WindowDc {
    hwnd: HWND,
    dc: HDC,
}

impl WindowDc {
    unsafe fn get(hwnd: HWND) -> Option<Self> {
        let dc = GetWindowDC(hwnd);
        (!dc.is_null()).then_some(Self { hwnd, dc })
    }
}

impl Drop for WindowDc {
    fn drop(&mut self) {
        // SAFETY: dc 是 GetWindowDC 给这个窗口的，只交还一次
        unsafe { ReleaseDC(self.hwnd, self.dc) };
    }
}

/// 内存 DC，离开作用域时删掉。
struct MemDc(HDC);

impl MemDc {
    unsafe fn new(dc: HDC) -> Option<Self> {
        let mem_dc = CreateCompatibleDC(dc);
        (!mem_dc.is_null()).then_some(Self(mem_dc))
    }
}

impl Drop for MemDc {
    fn drop(&mut self) {
        // SAFETY: 是 CreateCompatibleDC 建的，只删一次
        unsafe { DeleteDC(self.0) };
    }
}

/// GDI 位图，离开作用域时删掉；删之前必须已经从 DC 里换出来，见 [`Selected`]。
struct Bitmap(HBITMAP);

impl Bitmap {
    unsafe fn new(dc: HDC, width: i32, height: i32) -> Option<Self> {
        let bitmap = CreateCompatibleBitmap(dc, width, height);
        (!bitmap.is_null()).then_some(Self(bitmap))
    }
}

impl Drop for Bitmap {
    fn drop(&mut self) {
        // SAFETY: 是 CreateCompatibleBitmap 建的，只删一次
        unsafe { DeleteObject(self.0 as *mut _) };
    }
}

/// 选进 DC 的位图。离开作用域时把 DC 原来的对象换回去，任何一条返回路径都一样，
/// 所以位图不会在还选着的时候被删掉。
struct Selected {
    dc: HDC,
    previous: HGDIOBJ,
}

impl Selected {
    unsafe fn new(dc: HDC, bitmap: HBITMAP) -> Option<Self> {
        let previous = SelectObject(dc, bitmap as HGDIOBJ);
        (!previous.is_null()).then_some(Self { dc, previous })
    }
}

impl Drop for Selected {
    fn drop(&mut self) {
        // SAFETY: 换回的是这个结构体换下来的那个对象，只换一次
        unsafe { SelectObject(self.dc, self.previous) };
    }
}
