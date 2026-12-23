// macOS 实现：用 --hwnd 传进来的 NSWindow 指针读窗口状态与真实位置。
//
// 为什么不直接读 NSWindow.frame：结构体返回值在 x86_64 上要走 objc_msgSend_stret、
// 在 arm64 上走寄存器，两套 ABI 都得写一遍，写错了就是随机脏数据。这里绕开它：
// 先把 NSWindow 转成 windowNumber（一个整数），再让 CoreGraphics 按窗口号给出边界
// （kCGWindowBounds，点坐标、原点在主屏左上角），只有标量返回值和字典取值两件事要处理。
//
// 坐标换算：CoreGraphics 给的是"点"，TAURI 要的是物理像素，所以乘上这块窗口自己的
// backingScaleFactor。混合 DPI（外接屏 1x + 内建屏 2x）下这个换算是近似的——
// 窗口跨屏时会有几像素偏差，和 Windows 端 DWM 的取法在跨屏时也不是绝对精确，同一档。
use super::{GameRect, GameState, HostHandle};
use std::ffi::{c_char, c_void, CString};

type Id = *mut c_void;
type Sel = *const c_void;

// 同一个符号按不同返回类型各声明一次，是 objc_msgSend 在 Rust 里的标准写法；
// rustc 会提示 clashing_extern_declarations，这里明确关掉——变参函数只能这样表达。
#[allow(clashing_extern_declarations)]
#[link(name = "objc")]
extern "C" {
    fn sel_registerName(name: *const c_char) -> Sel;

    // 同一个符号按不同返回类型各声明一次：objc_msgSend 是变参函数，Rust 侧必须
    // 给出确定的签名，否则返回值怎么解释是未定义的。
    #[link_name = "objc_msgSend"]
    fn msg_bool(receiver: Id, sel: Sel) -> i8;
    #[link_name = "objc_msgSend"]
    fn msg_i64(receiver: Id, sel: Sel) -> i64;
    #[link_name = "objc_msgSend"]
    fn msg_f64(receiver: Id, sel: Sel) -> f64;
    #[link_name = "objc_msgSend"]
    fn msg_id(receiver: Id, sel: Sel) -> Id;
    // setActivationPolicy:(NSInteger) -> BOOL
    #[link_name = "objc_msgSend"]
    fn msg_bool_arg_i64(receiver: Id, sel: Sel, arg: i64) -> i8;
    // activateIgnoringOtherApps:(BOOL) -> void
    #[link_name = "objc_msgSend"]
    fn msg_void_arg_i8(receiver: Id, sel: Sel, arg: i8);
    // addChildWindow:(NSWindow*) ordered:(NSWindowOrderingMode) -> void
    #[link_name = "objc_msgSend"]
    fn msg_void_arg_id_id(receiver: Id, sel: Sel, a: Id, b: i64);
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
    // 这两个是"指向 CFStringRef 的全局变量"，读出来才是 key 本身
    static kCGWindowBounds: *const c_void;
}

/// kCGWindowListOptionIncludingWindow：只按窗口号取这一扇，不列整屏
const LIST_INCLUDING_WINDOW: u32 = 1 << 3;

/// kCFNumberFloat64Type
const CF_NUMBER_F64: i32 = 6;

/// kCFStringEncodingUTF8
const CF_UTF8: u32 = 0x0800_0100;

fn sel(name: &str) -> Sel {
    let c = CString::new(name).unwrap_or_default();
    unsafe { sel_registerName(c.as_ptr()) }
}

/// 让宿主从命令行程序"升格"为普通前台 App。
///
/// <p>不打成 .app 直接跑裸二进制时，macOS 默认按后台 App 处理：窗口能画出来，但
/// 不抢焦点、不进 Dock、菜单栏也不切换，玩家会看到界面在、键盘却进不去。这里把
/// 激活策略设成 Regular（0）并主动激活一次。失败也只是没焦点，不 panic。
pub fn prepare_app() {
    unsafe {
        let cls_name = CString::new("NSApplication").unwrap_or_default();
        let cls = objc_getClass(cls_name.as_ptr());
        if cls.is_null() {
            return;
        }
        let app = msg_id(cls, sel("sharedApplication"));
        if app.is_null() {
            return;
        }
        // NSApplicationActivationPolicyRegular = 0
        msg_bool_arg_i64(app, sel("setActivationPolicy:"), 0);
        // activateIgnoringOtherApps: YES —— 已废弃但仍生效，没用它就是不给前台
        msg_void_arg_i8(app, sel("activateIgnoringOtherApps:"), 1);
    }
}

fn cf_number(dict: *const c_void, key: &str) -> Option<f64> {
    let c = CString::new(key).ok()?;
    unsafe {
        let k = CFStringCreateWithCString(std::ptr::null(), c.as_ptr(), CF_UTF8);
        if k.is_null() {
            return None;
        }
        let v = CFDictionaryGetValue(dict, k);
        CFRelease(k);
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

pub fn inspect(hwnd: &str) -> GameState {
    // 句柄是 NSWindow 指针的十进制文本；解析不出来或为 0 说明这平台的窗口拿不到
    // （例如 Wayland / 自绘窗口），当作"不跟随"而不是"游戏没了"——后者会直接关掉宿主。
    let raw: isize = match hwnd.parse() {
        Ok(v) => v,
        Err(_) => return GameState::Unsupported,
    };
    if raw == 0 {
        return GameState::Unsupported;
    }
    let window = raw as Id;

    unsafe {
        // 最小化：窗口还在，但画面上看不见，宿主一起收起来
        if msg_bool(window, sel("isMiniaturized")) != 0 {
            return GameState::Minimized;
        }
        // 隐藏（cmd-H、切 Space）也按最小化处理
        if msg_bool(window, sel("isVisible")) == 0 {
            return GameState::Minimized;
        }

        let number = msg_i64(window, sel("windowNumber"));
        if number <= 0 {
            return GameState::Gone;
        }

        let list = CGWindowListCopyWindowInfo(LIST_INCLUDING_WINDOW, number as u32);
        if list.is_null() {
            return GameState::Gone;
        }
        if CFArrayGetCount(list) < 1 {
            CFRelease(list);
            return GameState::Gone;
        }
        let first = CFArrayGetValueAtIndex(list, 0);
        if first.is_null() {
            CFRelease(list);
            return GameState::Gone;
        }
        let bounds = CFDictionaryGetValue(first, kCGWindowBounds);
        if bounds.is_null() {
            CFRelease(list);
            return GameState::Gone;
        }

        let (x, y, w, h) = (
            cf_number(bounds, "X"),
            cf_number(bounds, "Y"),
            cf_number(bounds, "Width"),
            cf_number(bounds, "Height"),
        );
        CFRelease(list);

        let (Some(x), Some(y), Some(w), Some(h)) = (x, y, w, h) else {
            return GameState::Gone;
        };
        if w <= 0.0 || h <= 0.0 {
            return GameState::Minimized;
        }

        let mut scale = msg_f64(window, sel("backingScaleFactor"));
        if !(scale > 0.0) {
            scale = 1.0;
        }

        GameState::Valid(GameRect {
            x: (x * scale).round() as i32,
            y: (y * scale).round() as i32,
            width: (w * scale).round() as u32,
            height: (h * scale).round() as u32,
        })
    }
}

/// NSWindowAbove
const NS_WINDOW_ABOVE: i64 = 1;

/// 把宿主加成游戏窗口的 child window。
///
/// <p>child window 恒在 parent 之上、随 parent 一起移动/最小化，切到别的 App 时
/// 跟着 parent 一起退到后面——正是"从游戏里打开的一层界面"该有的层级。
/// 不用 floating level（那是盖住所有 App 的置顶）。
pub fn attach(host: HostHandle, game_hwnd: &str) {
    let (HostHandle::AppKit(view_raw), Ok(game_raw)) = (host, game_hwnd.parse::<isize>()) else {
        crate::note(&format!(
            "addChildWindow 跳过: 句柄不可用 host={:?} game={game_hwnd}",
            host
        ));
        return;
    };
    unsafe {
        // raw-window-handle 给的是 NSView；`[view window]` 换出所属 NSWindow
        let host_window = msg_id(view_raw as Id, sel("window"));
        if host_window.is_null() {
            crate::note("addChildWindow 跳过: [view window] 返回空");
            return;
        }
        msg_void_arg_id_id(
            game_raw as Id,
            sel("addChildWindow:ordered:"),
            host_window,
            NS_WINDOW_ABOVE,
        );
        // 这两条是 mac 上唯一能证明"层级挂上了"的证据：窗口号相同就说明挂在同一个
        // NSWindow 树上，玩家看到的是"压在游戏之上"而不是"盖住所有 App"。
        crate::note(&format!(
            "addChildWindow 已下发 host={} game={} order=above",
            msg_i64(host_window, sel("windowNumber")),
            msg_i64(game_raw as Id, sel("windowNumber"))
        ));
    }
}

/// 让宿主成为 key window 并激活到前台。
///
/// <p>裸二进制默认是后台 App，`makeKeyAndOrderFront:` 在没激活过的 App 上不生效，
/// 所以还要再叫一次 `prepare_app()`（Regular + activateIgnoringOtherApps）。
pub fn activate(host: HostHandle, _game_hwnd: &str) {
    let HostHandle::AppKit(view_raw) = host else {
        crate::note(&format!("makeKeyAndOrderFront 跳过: 句柄不可用 host={host:?}"));
        return;
    };
    unsafe {
        let host_window = msg_id(view_raw as Id, sel("window"));
        if host_window.is_null() {
            crate::note("makeKeyAndOrderFront 跳过: [view window] 返回空");
            return;
        }
        msg_void_arg_id(
            host_window,
            sel("makeKeyAndOrderFront:"),
            std::ptr::null_mut(),
        );
        crate::note(&format!(
            "makeKeyAndOrderFront 已下发 win={}",
            msg_i64(host_window, sel("windowNumber"))
        ));
    }
    prepare_app();
}

/// 退出前把 key window 还给游戏窗口。
///
/// <p>宿主是 child window，child 销毁后 parent 一般会自动取回 key，但强杀（SIGKILL）
/// 或 WebView 进程先崩时这个顺序不一定发生；显式 `makeKeyAndOrderFront:` 一次，
/// 让游戏窗口在宿主消失的那一帧就已经是 key，玩家不会看到"窗口没了但点不动"。
pub fn handback(game_hwnd: &str) {
    let Ok(raw) = game_hwnd.parse::<isize>() else {
        crate::note(&format!("handback 跳过: 句柄不是数字 game={game_hwnd}"));
        return;
    };
    if raw == 0 {
        crate::note("handback 跳过: 游戏窗口指针为 0");
        return;
    }
    unsafe {
        msg_void_arg_id(
            raw as Id,
            sel("makeKeyAndOrderFront:"),
            std::ptr::null_mut(),
        );
        crate::note(&format!(
            "handback 已把前台还给游戏 win={}",
            msg_i64(raw as Id, sel("windowNumber"))
        ));
    }
}

