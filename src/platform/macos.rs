// macOS 实现：只按 PID 读"游戏那扇窗口在屏幕上的位置"，绝不跨进程碰游戏的 NSWindow。
//
// 为什么不能用 NSWindow 指针（1.1.6 及以前的做法，已炸）：
// 客户端用 `glfwGetCocoaWindow` 取到的是**游戏进程地址空间里**的 NSWindow。宿主是独立
// 进程，把这个地址当对象发消息，就是对一个不属于自己的虚拟地址做 objc_msgSend——
// 实测 SIGBUS / EXC_BAD_ACCESS / KERN_PROTECTION_FAILURE，三次启动三份 .ips，全崩在
// platform::macos::attach。HWND 和 X11 window id 是系统级/服务器端资源 ID，跨进程合法，
// 只有 mac 的"对象指针"不是。
//
// 所以这里做的每一件事都必须只用公开、且跨进程安全的接口：
//   · 位置：CGWindowListCopyWindowInfo 按 kCGWindowOwnerPID 过滤（CoreGraphics 的
//     窗口服务查询，返回的是数据副本，不是别人的对象）
//   · 进程状态：NSRunningApplication（系统提供的跨进程代理对象，专门为此设计）
//   · 前台归还：NSRunningApplication.activateWithOptions:（同上）
//   · 层级：自己窗口的 level / collectionBehavior（碰的是自己的窗口）
//
// 坐标：CGWindowBounds 是**点**、原点在主屏左上角；TAURI 的 set_position 要物理像素、
// 原点也是左上角。两者之间只差一个屏幕缩放，由调用方（follow 线程，用宿主窗口自己的
// scale_factor）传进来。混合 DPI 的多屏下这个换算是近似的——和 Windows 端跨屏时的
// DWM 取法同一档精度。
use super::{GameRect, GameState, HostHandle};
use std::ffi::{c_char, c_void, CString};
use std::sync::atomic::{AtomicI64, Ordering};

type Id = *mut c_void;
type Sel = *const c_void;

// 同一个符号按不同返回类型各声明一次，是 objc_msgSend 在 Rust 里的标准写法；
// rustc 会提示 clashing_extern_declarations，这里明确关掉——变参函数只能这样表达。
#[allow(clashing_extern_declarations)]
#[link(name = "objc")]
extern "C" {
    fn sel_registerName(name: *const c_char) -> Sel;

    #[link_name = "objc_msgSend"]
    fn msg_bool(receiver: Id, sel: Sel) -> i8;
    #[link_name = "objc_msgSend"]
    fn msg_i32(receiver: Id, sel: Sel) -> i32;
    #[link_name = "objc_msgSend"]
    fn msg_i64(receiver: Id, sel: Sel) -> i64;
    #[link_name = "objc_msgSend"]
    fn msg_id(receiver: Id, sel: Sel) -> Id;
    // setActivationPolicy:(NSInteger) -> BOOL
    #[link_name = "objc_msgSend"]
    fn msg_bool_arg_i64(receiver: Id, sel: Sel, arg: i64) -> i8;
    // runningApplicationWithProcessIdentifier:(pid_t) -> NSRunningApplication*
    #[link_name = "objc_msgSend"]
    fn msg_id_arg_i32(receiver: Id, sel: Sel, arg: i32) -> Id;
    // activateIgnoringOtherApps:(BOOL) -> void
    #[link_name = "objc_msgSend"]
    fn msg_void_arg_i8(receiver: Id, sel: Sel, arg: i8);
    // setLevel:(NSInteger) -> void
    #[link_name = "objc_msgSend"]
    fn msg_void_arg_i64(receiver: Id, sel: Sel, arg: i64);
    // setCollectionBehavior:(NSUInteger) -> void
    #[link_name = "objc_msgSend"]
    fn msg_void_arg_u64(receiver: Id, sel: Sel, arg: u64);
    // activateWithOptions:(NSApplicationActivationOptions) -> BOOL
    #[link_name = "objc_msgSend"]
    fn msg_bool_arg_u64(receiver: Id, sel: Sel, arg: u64) -> i8;
    // makeKeyAndOrderFront:(id) -> void
    #[link_name = "objc_msgSend"]
    fn msg_void_arg_id(receiver: Id, sel: Sel, a: Id);

    fn objc_getClass(name: *const c_char) -> Id;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFArrayGetCount(array: *const c_void) -> isize;
    fn CFArrayGetValueAtIndex(array: *const c_void, index: isize) -> *const c_void;
    fn CFDictionaryGetValue(dict: *const c_void, key: *const c_void) -> *const c_void;
    fn CFNumberGetValue(number: *const c_void, kind: i32, out: *mut c_void) -> u8;
    fn CFStringCreateWithCString(
        alloc: *const c_void,
        c_str: *const c_char,
        encoding: u32,
    ) -> *const c_void;
    fn CFRelease(obj: *const c_void);
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGWindowListCopyWindowInfo(option: u32, relative_to: u32) -> *const c_void;
    // 这三个是"指向 CFStringRef 的全局变量"，读出来才是 key 本身
    static kCGWindowBounds: *const c_void;
    static kCGWindowOwnerPID: *const c_void;
    static kCGWindowLayer: *const c_void;
}

/// kCGWindowListOptionOnScreenOnly：只要屏幕上真有的窗口。
///
/// <p>最小化的窗口不在这个列表里——正好是"宿主该跟着收起来"的判据，不用另找。
const LIST_ON_SCREEN_ONLY: u32 = 1 << 0;
/// kCGWindowListOptionExcludeDesktopElements：排除桌面/图标那层
const LIST_EXCLUDE_DESKTOP: u32 = 1 << 4;

/// kCFNumberFloat64Type
const CF_NUMBER_F64: i32 = 6;
/// kCFStringEncodingUTF8
const CF_UTF8: u32 = 0x0800_0100;

// NSWindowLevel。floating = 3 是 NSFloatingWindowLevel 的原始值；官方口径是
// "Useful for floating palettes"——层级高于所有普通窗口，与"哪个 App 在前台"无关。
const LEVEL_NORMAL: i64 = 0;
const LEVEL_FLOATING: i64 = 3;

// NSWindowCollectionBehavior
/// FullScreenAuxiliary：官方原文"窗口显示在全屏窗口所在的同一个 Space"。
/// 游戏独占全屏时会开一个新的 Space，没有这一位宿主就跟不过去。
const CB_FULLSCREEN_AUXILIARY: u64 = 1 << 8;
/// IgnoresCycle：不进 Cmd+` 的窗口循环，别让玩家在那儿看见一个"TsfUiHost"
const CB_IGNORES_CYCLE: u64 = 1 << 6;

/// 上一次下发过的层级。i64::MIN 表示"还没设过"，第一轮必定下发一次。
///
/// <p>Mac 上的层级只能靠轮询前台 App 来维持（`NSWorkspace` 的激活通知要注册
/// ObjC 选择器，纯 Rust 侧写不了），40ms 一轮两次 objc 调用，代价可以忽略；
/// 但**下发**必须去重，否则每轮都在动窗口层级，反而会闪。
static LAST_LEVEL: AtomicI64 = AtomicI64::new(i64::MIN);

fn sel(name: &str) -> Sel {
    let c = CString::new(name).unwrap_or_default();
    unsafe { sel_registerName(c.as_ptr()) }
}

unsafe fn cls(name: &str) -> Id {
    let c = CString::new(name).unwrap_or_default();
    objc_getClass(c.as_ptr())
}

/// 让宿主从命令行程序"升格"为普通前台 App。
///
/// <p>不打成 .app 直接跑裸二进制时，macOS 默认按后台 App 处理：窗口能画出来，但
/// 不抢焦点、不进 Dock、菜单栏也不切换，玩家会看到界面在、键盘却进不去。这里把
/// 激活策略设成 Regular（0）并主动激活一次。失败也只是没焦点，不 panic。
pub fn prepare_app() {
    unsafe {
        let app_cls = cls("NSApplication");
        if app_cls.is_null() {
            return;
        }
        let app = msg_id(app_cls, sel("sharedApplication"));
        if app.is_null() {
            return;
        }
        // NSApplicationActivationPolicyRegular = 0
        msg_bool_arg_i64(app, sel("setActivationPolicy:"), 0);
        // activateIgnoringOtherApps: YES —— 已废弃但仍生效，没用它就是不给前台
        msg_void_arg_i8(app, sel("activateIgnoringOtherApps:"), 1);
    }
}

/// 宿主自己的 NSWindow。raw-window-handle 给的是 NSView，`[view window]` 换出窗口。
///
/// <p>这里碰的是**本进程**的对象，跨进程不适用（那正是 1.1.6 崩掉的原因）。
unsafe fn host_window(view_raw: isize) -> Id {
    if view_raw == 0 {
        return std::ptr::null_mut();
    }
    msg_id(view_raw as Id, sel("window"))
}

/// 按 PID 拿系统的跨进程代理对象。进程不存在返回空指针。
unsafe fn running_app(pid: i32) -> Id {
    msg_id_arg_i32(
        cls("NSRunningApplication"),
        sel("runningApplicationWithProcessIdentifier:"),
        pid,
    )
}

/// 从 CFDictionary 里按 CFString 键取数字。
fn cf_number_at(dict: *const c_void, key: *const c_void) -> Option<f64> {
    if dict.is_null() || key.is_null() {
        return None;
    }
    unsafe {
        let v = CFDictionaryGetValue(dict, key);
        if v.is_null() {
            return None;
        }
        let mut out: f64 = 0.0;
        let ok = CFNumberGetValue(v, CF_NUMBER_F64, &mut out as *mut f64 as *mut c_void);
        if ok == 0 {
            None
        } else {
            Some(out)
        }
    }
}

/// 从 CFDictionary 里按字面字符串键取数字。
///
/// <p>用于 `kCGWindowBounds` 里面那层：它的键就是 "X"/"Y"/"Width"/"Height" 四个
/// 普通 CFString，按内容建一个同样的串就能命中。
fn cf_number(dict: *const c_void, key: &str) -> Option<f64> {
    let c = CString::new(key).ok()?;
    unsafe {
        let k = CFStringCreateWithCString(std::ptr::null(), c.as_ptr(), CF_UTF8);
        if k.is_null() {
            return None;
        }
        let v = cf_number_at(dict, k);
        CFRelease(k);
        v
    }
}

/// 读游戏窗口当前状态。
///
/// @param game  游戏进程号（macOS 上客户端传的是 PID，不是 NSWindow 指针）
/// @param scale 屏幕缩放（宿主窗口的 scale_factor）；CG 给的是点，要换成物理像素
pub fn inspect(game: &str, scale: f64) -> GameState {
    // 解析不出来或为 0：这平台的窗口读不到（例如 Command 行没传对），
    // 当作"不跟随"而不是"游戏没了"——后者会直接关掉宿主。
    let Ok(pid) = game.trim().parse::<i32>() else {
        return GameState::Unsupported;
    };
    if pid <= 0 {
        return GameState::Unsupported;
    }
    let scale = if scale > 0.0 { scale } else { 1.0 };

    unsafe {
        // 进程没了就是真没了；Cmd+H 隐藏按最小化处理（和 Windows 的 IsIconic 一档）
        let app = running_app(pid);
        if app.is_null() {
            return GameState::Gone;
        }
        if msg_bool(app, sel("isTerminated")) != 0 {
            return GameState::Gone;
        }
        if msg_bool(app, sel("isHidden")) != 0 {
            return GameState::Minimized;
        }

        // 只查屏幕上真有的窗口：最小化/隐藏的窗口不会出现，等于天然给出了收起的判据
        let list = CGWindowListCopyWindowInfo(LIST_ON_SCREEN_ONLY | LIST_EXCLUDE_DESKTOP, 0);
        if list.is_null() {
            return GameState::Minimized;
        }
        let count = CFArrayGetCount(list);
        // 同一 PID 可能有好几扇窗（GLFW 会建隐藏辅助窗），取 layer 0 里面积最大的那扇：
        // 不需要窗口标题（kCGWindowName 要"屏幕录制"权限，没授权就是空的，不能拿来匹配）
        let mut best: Option<(f64, f64, f64, f64, f64)> = None;
        for i in 0..count {
            let info = CFArrayGetValueAtIndex(list, i);
            if info.is_null() {
                continue;
            }
            if cf_number_at(info, kCGWindowOwnerPID).map(|v| v as i32) != Some(pid) {
                continue;
            }
            // layer 0 = 普通应用窗口；菜单栏、浮层、Dock 都不在这个层
            if cf_number_at(info, kCGWindowLayer).unwrap_or(1.0) != 0.0 {
                continue;
            }
            let bounds = CFDictionaryGetValue(info, kCGWindowBounds);
            if bounds.is_null() {
                continue;
            }
            let (Some(x), Some(y), Some(w), Some(h)) = (
                cf_number(bounds, "X"),
                cf_number(bounds, "Y"),
                cf_number(bounds, "Width"),
                cf_number(bounds, "Height"),
            ) else {
                continue;
            };
            if w <= 0.0 || h <= 0.0 {
                continue;
            }
            if best.map(|b| w * h > b.4).unwrap_or(true) {
                best = Some((x, y, w, h, w * h));
            }
        }
        CFRelease(list);

        let Some((x, y, w, h, _)) = best else {
            // 进程活着、没隐藏，但屏幕上没有它的 layer-0 窗口：就是最小化了
            return GameState::Minimized;
        };

        GameState::Valid(GameRect {
            x: (x * scale).round() as i32,
            y: (y * scale).round() as i32,
            width: (w * scale).round() as u32,
            height: (h * scale).round() as u32,
        })
    }
}

/// 建立"像从游戏里打开"的层级，不跨进程挂窗口。
///
/// <p>1.1.6 用 `addChildWindow:ordered:` 把宿主挂成游戏窗口的 child——那是跨进程操作
/// 别人的 NSWindow，崩溃点就在这里。macOS 上跨进程的窗口从属关系没有任何公开接口
/// （Apple 文档、CocoaDev、Xojo 论坛的用例全是同一个 App 内的两扇窗）。
///
/// <p>所以改成两条公开语义等价物：
/// <ol>
///   <li>collectionBehavior 加 FullScreenAuxiliary——游戏独占全屏时宿主跟到同一个 Space；</li>
///   <li>层级用 floating + 前台判定（见 {@link sync_frontmost}）——游戏是前台时压着它，
///       切到第三方 App 时降回 normal，不会被别人家的窗口压在下面，也不会压住别人。</li>
/// </ol>
pub fn attach(host: HostHandle, game: &str) {
    let HostHandle::AppKit(view_raw) = host else {
        crate::note(&format!("mac 层级设置跳过: 句柄不可用 host={host:?}"));
        return;
    };
    unsafe {
        let win = host_window(view_raw);
        if win.is_null() {
            crate::note("mac 层级设置跳过: [view window] 返回空");
            return;
        }
        msg_void_arg_u64(
            win,
            sel("setCollectionBehavior:"),
            CB_FULLSCREEN_AUXILIARY | CB_IGNORES_CYCLE,
        );
        // 起手就压在游戏上；sync_frontmost 会在下一轮按真实前台收敛
        msg_void_arg_i64(win, sel("setLevel:"), LEVEL_FLOATING);
        LAST_LEVEL.store(LEVEL_FLOATING, Ordering::Relaxed);
        crate::note(&format!(
            "mac 层级已接管 win={} level=FLOATING collectionBehavior={}",
            msg_i64(win, sel("windowNumber")),
            CB_FULLSCREEN_AUXILIARY | CB_IGNORES_CYCLE
        ));
        let _ = game;
    }
}

/// 让宿主成为 key window 并把 App 激活到前台。
///
/// <p>裸二进制默认是后台 App，`makeKeyAndOrderFront:` 在没激活过的 App 上不生效，
/// 所以还要再叫一次 `prepare_app()`（Regular + activateIgnoringOtherApps）。
pub fn activate(host: HostHandle, _game: &str) {
    let HostHandle::AppKit(view_raw) = host else {
        crate::note(&format!("makeKeyAndOrderFront 跳过: 句柄不可用 host={host:?}"));
        return;
    };
    unsafe {
        let win = host_window(view_raw);
        if win.is_null() {
            crate::note("makeKeyAndOrderFront 跳过: [view window] 返回空");
            return;
        }
        msg_void_arg_id(win, sel("makeKeyAndOrderFront:"), std::ptr::null_mut());
        crate::note(&format!(
            "makeKeyAndOrderFront 已下发 win={}",
            msg_i64(win, sel("windowNumber"))
        ));
    }
    prepare_app();
}

/// 按"当前前台是谁"维持宿主层级。
///
/// <p>判据不能写成"前台是不是游戏"，否则玩家点自己界面（宿主成为前台）就会把层级
/// 降回 normal、瞬间沉到游戏下面。正确判据是"前台是游戏或宿主自己 → floating"，
/// 只有切到第三方 App（浏览器、桌面）才降级——那一格才是"不该压着别人"的场景。
///
/// <p>每 40ms 由跟随线程调用一次；层级没变直接返回，不产生窗口操作。
pub fn sync_frontmost(host: HostHandle, game: &str) {
    let HostHandle::AppKit(view_raw) = host else {
        return;
    };
    let Ok(game_pid) = game.trim().parse::<i32>() else {
        return;
    };
    if game_pid <= 0 {
        return;
    }
    unsafe {
        let ws = msg_id(cls("NSWorkspace"), sel("sharedWorkspace"));
        if ws.is_null() {
            return;
        }
        let front = msg_id(ws, sel("frontmostApplication"));
        let front_pid = if front.is_null() {
            0
        } else {
            msg_i32(front, sel("processIdentifier"))
        };
        let ours = std::process::id() as i32;
        let want = if front_pid == game_pid || front_pid == ours {
            LEVEL_FLOATING
        } else {
            LEVEL_NORMAL
        };
        if LAST_LEVEL.load(Ordering::Relaxed) == want {
            return;
        }
        let win = host_window(view_raw);
        if win.is_null() {
            return;
        }
        msg_void_arg_i64(win, sel("setLevel:"), want);
        LAST_LEVEL.store(want, Ordering::Relaxed);
        crate::note(&format!(
            "宿主层级切换 level={} 前台pid={front_pid} 游戏pid={game_pid}",
            if want == LEVEL_FLOATING { "FLOATING" } else { "NORMAL" }
        ));
    }
}

/// 退出前把前台还给游戏。
///
/// <p>不能对游戏的 NSWindow 发 `makeKeyAndOrderFront:`——那是跨进程对象，正是崩溃源。
/// 用 `NSRunningApplication.activateWithOptions:`：系统提供的跨进程代理，专门干这件事，
/// 传的是 PID 不是指针。
///
/// <p>NSApplicationActivateIgnoringOtherApps = 1 << 1。
pub fn handback(game: &str) {
    let Ok(pid) = game.trim().parse::<i32>() else {
        crate::note(&format!("handback 跳过: 游戏标识不是进程号 game={game}"));
        return;
    };
    if pid <= 0 {
        crate::note("handback 跳过: 游戏进程号为 0");
        return;
    }
    unsafe {
        let app = running_app(pid);
        if app.is_null() {
            crate::note(&format!("handback 跳过: 游戏进程已不存在 pid={pid}"));
            return;
        }
        let ok = msg_bool_arg_u64(app, sel("activateWithOptions:"), 2);
        crate::note(&format!("handback 已把前台还给游戏 pid={pid} 结果={ok}"));
    }
}
