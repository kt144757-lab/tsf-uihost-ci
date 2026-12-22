// Windows 实现：读取游戏窗口的真实可视边界与状态
use super::{GameRect, GameState};
use windows_sys::Win32::Foundation::{HWND, RECT};
use windows_sys::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowRect, IsIconic, IsWindow};

pub fn inspect(hwnd: &str) -> GameState {
    let raw: isize = match hwnd.parse() {
        Ok(v) => v,
        Err(_) => return GameState::Gone,
    };
    let handle = raw as HWND;

    unsafe {
        // 句柄无效：游戏窗口已销毁
        if IsWindow(handle) == 0 {
            return GameState::Gone;
        }
        if IsIconic(handle) != 0 {
            return GameState::Minimized;
        }

        // 优先用 DWM 扩展框架矩形：去掉 Win11 不可见的调整边框/阴影，
        // 得到窗口真实可视边界，保证与宿主外框的居中基准一致
        let mut rect: RECT = std::mem::zeroed();
        let dwm_ok = DwmGetWindowAttribute(
            handle,
            DWMWA_EXTENDED_FRAME_BOUNDS as u32,
            &mut rect as *mut RECT as *mut core::ffi::c_void,
            std::mem::size_of::<RECT>() as u32,
        ) == 0;

        if !dwm_ok && GetWindowRect(handle, &mut rect) == 0 {
            return GameState::Gone;
        }

        let width = rect.right - rect.left;
        let height = rect.bottom - rect.top;
        if width <= 0 || height <= 0 {
            return GameState::Minimized;
        }

        GameState::Valid(GameRect {
            x: rect.left,
            y: rect.top,
            width: width as u32,
            height: height as u32,
        })
    }
}
