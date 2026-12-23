// 平台层：读取游戏窗口在屏幕上的物理位置/状态，并维护宿主与游戏窗口的从属关系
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

/// 宿主自己的原生窗口句柄。
///
/// <p>三端形态不同（HWND / NSWindow* / X11 Window），统一收成一个可 Send 的标量，
/// 因为要在跟随线程里用它去改窗口层级。取不到就是 `Unknown`，此时只做跟随、
/// 不做从属关系——降级成普通窗口，不会因为拿不到句柄就崩。
#[derive(Debug, Clone, Copy)]
#[allow(dead_code)] // 每个平台只构造其中一种，其余变体在本平台是死代码
pub enum HostHandle {
    Win32(isize),
    AppKit(isize),
    X11(u64),
    Unknown,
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
    use super::{GameState, HostHandle};
    pub fn inspect(_hwnd: &str) -> GameState {
        GameState::Unsupported
    }
    pub fn attach(_host: HostHandle, _game: &str) {}
    pub fn activate(_host: HostHandle, _game: &str) {}
    pub fn handback(_game: &str) {}
}

/// 读取游戏窗口当前状态
pub fn inspect(hwnd: &str) -> GameState {
    imp::inspect(hwnd)
}

/// 把宿主挂成游戏窗口的从属窗口。
///
/// <p>这是"像从游戏里打开"的关键：从属窗口在系统层面就只在自己 owner 之上，
/// 不会被别的程序盖住的语义也反过来成立——切到别的应用时它跟着 owner 一起退到后面，
/// owner 最小化时它自动隐藏。用窗口管理器管层级，比"每 100ms 把窗口抬到最顶层"
/// 既省事又不会挡住别人。
pub fn attach(host: HostHandle, game_hwnd: &str) {
    imp::attach(host, game_hwnd)
}

/// 把键盘焦点夺到宿主上。
///
/// <p>必须在 `attach` 之后、窗口已经 show 之后调用：从属窗口抬前台不受前台锁限制，
/// 而普通后台进程调 `SetForegroundWindow` 会被系统静默拒绝。
pub fn activate(host: HostHandle, game_hwnd: &str) {
    imp::activate(host, game_hwnd)
}

/// 退出前把前台交回游戏窗口。
///
/// <p>为什么必须由宿主来做：宿主正是当前前台窗口的属主，只有它有资格、也一定被系统
/// 允许把激活还给别的窗口。反过来让游戏进程事后去抢，会被前台锁静默拒绝——那段时间
/// 游戏窗口收不到鼠标消息，表现就是"界面关了，游戏里点不动，过一会儿才活"。
///
/// <p>所以这条要在进程真正退出**之前**调用（`RunEvent::Exit` 里），而不是等游戏侧补偿。
pub fn handback(game_hwnd: &str) {
    imp::handback(game_hwnd)
}
