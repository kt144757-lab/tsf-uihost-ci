// Windows 实现：读取游戏窗口的真实可视边界与状态，并维护宿主的从属关系
use super::{GameRect, GameState, HostHandle};
use windows_sys::Win32::Foundation::{HWND, RECT};
use windows_sys::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetWindowRect, IsIconic, IsWindow, SetForegroundWindow, SetWindowLongPtrW,
    SetWindowPos, ShowWindow, GWLP_HWNDPARENT, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SW_HIDE,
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
/// <p><b>只对自己进程的窗口开口</b>（1.1.12 起的硬规矩）。以前这里用
/// `AttachThreadInput` 把宿主线程挂到游戏线程的输入队列上再 `SetFocus`；1.1.9 去掉了挂队列，
/// 但还留着跨进程的 `SetForegroundWindow(游戏)` 和 `SwitchToThisWindow`。这两条同样会把
/// "当前活动窗口"这件事牵到别人的输入队列上：游戏线程正在跑 `glfwPollEvents`，它收尾那段
/// `GetActiveWindow()` + `GetPropW(hwnd,"GLFW")` 拿到的就是**另一个客户端进程**的窗口指针，
/// 一读越界即 `glfw.dll+0x10fa1`（12-25 15:46 双开复现、反汇编逐条落到这条读取上）。
///
/// <p>现在只调自己的窗口：宿主是游戏用 {@code ProcessBuilder} 拉起的子进程，而游戏当时就是前台，
/// "由前台进程启动"本身就是系统允许 `SetForegroundWindow` 的条件之一。被前台锁拒绝就让它拒，
/// 不再用任何绕过手段。
///
/// @param host      宿主自己的窗口
/// @param _game_hwnd 游戏窗口 HWND 的十进制文本（这条路上用不到了，留着保持签名一致）
pub fn activate(host: HostHandle, _game_hwnd: &str) {
    let HostHandle::Win32(host_raw) = host else {
        return;
    };
    unsafe {
        let host_hwnd = host_raw as HWND;
        // 只对自己进程的窗口调前台：跨进程那次（1.1.11 及以前还会 SwitchToThisWindow）
        // 会把"活动窗口"这件事牵到别人的输入队列上，正是 15:46 那次崩溃的来路。
        // 被前台锁拒绝就让它拒：宿主是游戏拉起的子进程，正常情况下这条是允许的。
        let ok = SetForegroundWindow(host_hwnd);
        crate::note(&format!(
            "activate hwnd={} SetForegroundWindow={}",
            host_raw, ok
        ));
    }
}

/// 退场：先把自己从屏幕上摘掉，**紧接着把前台交还游戏**。
///
/// <p>两步的顺序是 1.1.10 起就定下的，也是这套东西能"正常用"的前提：
/// 窗口一隐藏，前台归属就交给系统自己挑，而系统经常挑不到游戏（挑到桌面、挑到别的应用，
/// 或者干脆不换）。玩家看到的正是这个问题——"界面关了，游戏点不动，过一会儿再点一下才好"，
/// 那一下点击只是在激活窗口；与此同时 `window.isFocused()` 为假，`pauseIfInactive()`
/// 顺手替玩家弹出暂停菜单。
///
/// <p>隐藏后当场主动交接，前台直接落到游戏窗口上：游戏拿到键盘焦点、门立刻撤、
/// 暂停菜单不弹。这一步是跨进程 `SetForegroundWindow`，但宿主此刻正准备退场、
/// 手里确实握着前台，是 Windows 允许的交接。全程**不 attach 输入队列、不 SetFocus**——
/// 那两条才会把游戏线程的活动窗口牵到别人身上（1.1.8 及以前每次退场必崩就是它）。
///
/// @param host      宿主自己的窗口
/// @param game_hwnd 游戏窗口 HWND 的十进制文本
/// @return 是否真的把自己隐藏了
pub fn retreat(host: HostHandle, game_hwnd: &str) -> bool {
    let HostHandle::Win32(host_raw) = host else {
        return false;
    };
    unsafe {
        let host_hwnd = host_raw as HWND;
        let hidden = ShowWindow(host_hwnd, SW_HIDE);
        // 交还前台。游戏句柄拿不到就只下屏，别把地址 0 传给 SetForegroundWindow。
        let fg = match game_hwnd.parse::<isize>() {
            Ok(raw) if raw != 0 => SetForegroundWindow(raw as HWND),
            _ => 0,
        };
        // 给前台切换一点时间落地：调用方紧接着就要看 isFocused。
        std::thread::sleep(std::time::Duration::from_millis(10));
        crate::note(&format!(
            "retreat hwnd={} hidden={} fg={} wait=10ms",
            host_raw, hidden, fg
        ));
        true
    }
}
