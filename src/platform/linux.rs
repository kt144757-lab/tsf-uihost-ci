// Linux（X11）实现：用 --hwnd 传进来的 X11 Window 号读窗口状态与真实位置。
//
// 为什么不走 Wayland：GLFW 在 Wayland 会话下给不出 X11 窗口号（glfwGetX11Window
// 返回 0），mod 那边就会传 "0" 进来，这里判成 Unsupported——宿主照常显示、不跟随，
// 不会因为"跟丢"就把自己关掉。X11 会话下这条是全的。
//
// 位置为什么要 XTranslateCoordinates：XGetWindowAttributes 给的 x/y 是相对**父窗口**的，
// 而 TAURI 要的是屏幕绝对坐标。MC 的窗口一般直接挂在 root 上（那时两者相同），
// 但带窗口装饰或被 WM 重设父窗口时就不一样了，所以统一翻译一次。
use super::{GameRect, GameState};
use std::ffi::{c_char, c_int, c_long, c_ulong, c_void};
use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};
use std::sync::OnceLock;

type Display = c_void;
type Window = c_ulong;

#[repr(C)]
struct XErrorEvent {
    type_: c_int,
    display: *mut Display,
    resource_id: Window,
    serial: c_ulong,
    error_code: u8,
    request_code: u8,
    minor_code: u8,
}

#[repr(C)]
struct XWindowAttributes {
    x: c_int,
    y: c_int,
    width: c_int,
    height: c_int,
    border_width: c_int,
    depth: c_int,
    visual: *mut c_void,
    root: Window,
    class: c_int,
    bit_gravity: c_int,
    win_gravity: c_int,
    backing_store: c_int,
    backing_planes: c_ulong,
    backing_pixel: c_ulong,
    save_under: c_int,
    colormap: c_ulong,
    map_installed: c_int,
    map_state: c_int,
    all_event_masks: c_long,
    your_event_mask: c_long,
    do_not_propagate_mask: c_long,
    override_redirect: c_int,
    screen: *mut c_void,
}

#[link(name = "X11")]
extern "C" {
    fn XOpenDisplay(name: *const c_char) -> *mut Display;
    fn XDefaultRootWindow(display: *mut Display) -> Window;
    fn XGetWindowAttributes(
        display: *mut Display,
        window: Window,
        attrs: *mut XWindowAttributes,
    ) -> c_int;
    fn XTranslateCoordinates(
        display: *mut Display,
        src: Window,
        dest: Window,
        src_x: c_int,
        src_y: c_int,
        dest_x: *mut c_int,
        dest_y: *mut c_int,
        child: *mut Window,
    ) -> c_int;
    fn XSync(display: *mut Display, discard: c_int) -> c_int;
    fn XSetErrorHandler(
        handler: extern "C" fn(*mut Display, *mut XErrorEvent) -> c_int,
    ) -> *mut c_void;
}

/// IsUnmapped：窗口被 WM 收起（最小化）时的 map_state
const IS_UNMAPPED: c_int = 0;
/// BadWindow
const BAD_WINDOW: i32 = 3;

/// 最近一次 X 错误码。Xlib 的错误是异步上报的，只能靠钩子记下来再查。
static LAST_ERROR: AtomicI32 = AtomicI32::new(0);

extern "C" fn on_error(_display: *mut Display, event: *mut XErrorEvent) -> c_int {
    if !event.is_null() {
        LAST_ERROR.store(unsafe { (*event).error_code } as i32, Ordering::Relaxed);
    }
    0
}

/// Display 只开一次并一直留着：跟随线程每 100ms 问一次，反复开关连接既慢又容易漏资源。
static DISPLAY: AtomicUsize = AtomicUsize::new(0);
static HANDLER: OnceLock<()> = OnceLock::new();

fn display() -> Option<*mut Display> {
    let mut addr = DISPLAY.load(Ordering::Acquire);
    if addr == 0 {
        unsafe {
            let d = XOpenDisplay(std::ptr::null());
            if d.is_null() {
                return None;
            }
            // 一个进程只装一次错误钩子；Xlib 是进程级的单例
            HANDLER.get_or_init(|| {
                XSetErrorHandler(on_error);
            });
            addr = d as usize;
            DISPLAY.store(addr, Ordering::Release);
        }
    }
    Some(addr as *mut Display)
}

pub fn inspect(hwnd: &str) -> GameState {
    // 0 / 解析失败 = 这平台拿不到 X11 窗口号（Wayland 会话就是这样）
    let raw: u64 = match hwnd.parse() {
        Ok(v) => v,
        Err(_) => return GameState::Unsupported,
    };
    if raw == 0 {
        return GameState::Unsupported;
    }
    let Some(dpy) = display() else {
        // 连不上 X 服务器：不跟随，但别把宿主关掉
        return GameState::Unsupported;
    };

    unsafe {
        LAST_ERROR.store(0, Ordering::Relaxed);
        let mut attrs: XWindowAttributes = std::mem::zeroed();
        if XGetWindowAttributes(dpy, raw as Window, &mut attrs) == 0 {
            // 取不到属性：窗口没了（BadWindow），或 X 连接断了
            return if LAST_ERROR.load(Ordering::Relaxed) == BAD_WINDOW {
                GameState::Gone
            } else {
                GameState::Unsupported
            };
        }
        if attrs.map_state == IS_UNMAPPED {
            return GameState::Minimized;
        }
        if attrs.width <= 0 || attrs.height <= 0 {
            return GameState::Minimized;
        }

        let root = XDefaultRootWindow(dpy);
        let (mut sx, mut sy) = (0 as c_int, 0 as c_int);
        let mut child: Window = 0;
        LAST_ERROR.store(0, Ordering::Relaxed);
        if XTranslateCoordinates(dpy, raw as Window, root, 0, 0, &mut sx, &mut sy, &mut child) == 0 {
            // 翻译失败多半是窗口正在销毁，按"没了"处理，让宿主跟着退
            return if LAST_ERROR.load(Ordering::Relaxed) != 0 {
                GameState::Gone
            } else {
                GameState::Unsupported
            };
        }
        XSync(dpy, 0);

        GameState::Valid(GameRect {
            x: sx,
            y: sy,
            width: attrs.width as u32,
            height: attrs.height as u32,
        })
    }
}
