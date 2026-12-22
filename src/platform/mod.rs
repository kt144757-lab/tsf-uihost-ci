// 平台层：只负责读取游戏窗口在屏幕上的物理位置/状态
// 移动宿主窗口本身用 TAURI 跨平台 API，不在这里做

#[derive(Debug, Clone, Copy)]
pub struct GameRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Copy)]
#[allow(dead_code)] // 部分平台变体在特定平台编译时不参与构造
pub enum GameState {
    /// 游戏窗口正常，附带屏幕物理矩形
    Valid(GameRect),
    /// 游戏窗口最小化
    Minimized,
    /// 游戏窗口句柄已失效（游戏退出/崩溃）
    Gone,
    /// 当前平台不支持跟随定位
    Unsupported,
}

#[cfg(target_os = "windows")]
mod windows;
#[cfg(target_os = "windows")]
use windows as imp;

// macos 必须 pub(crate)：main.rs 在 mac 上要直接调 macos::prepare_app()，
// 声明成私有模块只有 macOS 目标才会报 E0603（Windows/Linux 编译时被 cfg 掉，看不出来）。
#[cfg(target_os = "macos")]
pub(crate) mod macos;
#[cfg(target_os = "macos")]
use macos as imp;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux as imp;

#[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
mod imp {
    use super::GameState;
    pub fn inspect(_hwnd: &str) -> GameState {
        GameState::Unsupported
    }
}

/// 读取游戏窗口当前状态
pub fn inspect(hwnd: &str) -> GameState {
    imp::inspect(hwnd)
}
