// Windows 实现：读取游戏窗口的真实可视边界与状态，并维护宿主的从属关系
use super::{GameRect, GameState, HostHandle};
use windows_sys::Win32::Foundation::{HWND, RECT};
use windows_sys::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows_sys::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindow, SetForegroundWindow,
    SetWindowLongPtrW, SetWindowPos, GWLP_HWNDPARENT, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
};

/// 读游戏窗口状态。
///
/// @param hwnd  游戏窗口 HWND 的十进制文本
/// @param _scale 屏幕缩放，Windows 不用（GetWindowRect / DWM 给的就是物理像素）
pub fn inspect(hwnd: &str, _scale: f64) -> GameState {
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

/// 层级同步：Windows 靠下面的 owner 关系由窗口管理器维持，不需要反复调层级。
pub fn sync_frontmost(_host: HostHandle, _game: &str) {}

/// 把宿主设成游戏窗口的 owned window。
///
/// <p>`GWLP_HWNDPARENT` 在顶层窗口上设的就是 owner（不是 parent）：
/// owned window 恒在 owner 之上、随 owner 一起最小化、切到别的应用时跟着退到后面。
/// 这比 `TOPMOST` 更接近"游戏内界面"的语义——TOPMOST 是盖住全世界。
pub fn attach(host: HostHandle, game_hwnd: &str) {
    let (HostHandle::Win32(host_raw), Ok(game_raw)) = (host, game_hwnd.parse::<isize>()) else {
        return;
    };
    unsafe {
        SetWindowLongPtrW(host_raw as HWND, GWLP_HWNDPARENT, game_raw);
        // 设完 owner 把自己提到 owner 组顶：不改尺寸、不动位置、不抢激活
        SetWindowPos(
            host_raw as HWND,
            std::ptr::null_mut(),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
    }
}

/// 夺键盘焦点。
///
/// <p>仅靠 `SetForegroundWindow`：宿主进程不是前台进程、也没收到过用户输入，
/// 系统会静默拒绝（返回 0，看起来"什么都没发生"）。标准做法是把自己的线程
/// 挂到游戏线程的输入队列上再抢，抢完立刻摘掉。
pub fn activate(host: HostHandle, game_hwnd: &str) {
    let (HostHandle::Win32(host_raw), Ok(game_raw)) = (host, game_hwnd.parse::<isize>()) else {
        return;
    };
    unsafe {
        let host_hwnd = host_raw as HWND;
        let game_hwnd = game_raw as HWND;
        let game_thread = GetWindowThreadProcessId(game_hwnd, std::ptr::null_mut());
        let my_thread = GetCurrentThreadId();
        let attached = game_thread != 0
            && game_thread != my_thread
            && AttachThreadInput(game_thread, my_thread, 1) != 0;
        SetForegroundWindow(host_hwnd);
        SetFocus(host_hwnd);
        if attached {
            AttachThreadInput(game_thread, my_thread, 0);
        }
    }
}

/// 退出前把前台还给游戏窗口。
///
/// <p>宿主此刻是前台进程，`SetForegroundWindow` 一定被接受；挂到游戏线程的输入队列
/// 上再还，是为了让 `SetFocus` 落到游戏的输入线程上（否则键盘焦点留在已销毁的窗口上）。
/// 进程被强杀（`TerminateProcess`）时根本走不到这里——那种死法没有窗口收尾，
/// 系统不会把激活切回去，游戏要等玩家点一下才活，这正是"关了界面点不动"的成因。
pub fn handback(game_hwnd: &str) {
    let Ok(game_raw) = game_hwnd.parse::<isize>() else {
        return;
    };
    if game_raw == 0 {
        return;
    }
    unsafe {
        let game_hwnd = game_raw as HWND;
        if IsWindow(game_hwnd) == 0 {
            return;
        }
        let game_thread = GetWindowThreadProcessId(game_hwnd, std::ptr::null_mut());
        let my_thread = GetCurrentThreadId();
        let attached = game_thread != 0
            && game_thread != my_thread
            && AttachThreadInput(game_thread, my_thread, 1) != 0;
        let ok_fg = SetForegroundWindow(game_hwnd);
        SetFocus(game_hwnd);
        if attached {
            AttachThreadInput(game_thread, my_thread, 0);
        }
        crate::note(&format!(
            "handback hwnd={} SetForegroundWindow={} attached={}",
            game_raw, ok_fg, attached
        ));
    }
}
