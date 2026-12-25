// release 下不弹控制台窗口
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod follow;
mod platform;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use tauri::webview::WebviewWindowBuilder;
use tauri::{Manager, PhysicalPosition, Url, WebviewUrl};

/// 宿主启动参数，由 mod 通过命令行传入
struct HostArgs {
    url: String,
    hwnd: Option<String>,
    /// 协作退出信号文件：游戏侧写出来，宿主自己走正常退出流程
    quit_file: Option<String>,
    /// 常驻控制文件：一行「序号 TAB 命令 TAB 参数」，宿主 30ms 看一眼。
    ///
    /// <p>为什么要有这条：宿主原来「开一页起一个进程、关页就退出」，而**窗口的创建和销毁
    /// 本身**在双开环境下会让同屏另一个游戏进程的 GLFW 事件泵读到野指针（`glfw.dll+0x10fa1`，
    /// 实测：双开各开一个农庄大厅页、几乎同时按 ESC，崩的是没关窗的那台）。
    /// 改成常驻之后页面开关只是「显示/隐藏 + 换 URL」，窗口一次都不销毁。
    ctl_file: Option<String>,
    /// 游戏窗口左上角（屏幕物理像素），用来建窗即定位，避免先闪左上角再跳正中
    x: Option<i32>,
    y: Option<i32>,
    width: f64,
    height: f64,
    /// 页面排版的设计宽（CSS 像素）。窗口按 width/design_w 整体缩放页面，
    /// 小窗和全屏因此是同一张版面，只是大小不同。
    design_w: f64,
}

fn parse_args() -> Result<HostArgs, String> {
    let args: Vec<String> = std::env::args().collect();
    let mut url: Option<String> = None;
    let mut hwnd: Option<String> = None;
    let mut quit_file: Option<String> = None;
    let mut ctl_file: Option<String> = None;
    let mut x: Option<i32> = None;
    let mut y: Option<i32> = None;
    let mut width: Option<f64> = None;
    let mut height: Option<f64> = None;
    let mut design_w: Option<f64> = None;

    let mut i = 1;
    while i < args.len() {
        let key = args[i].clone();
        let val = if i + 1 < args.len() {
            Some(args[i + 1].clone())
        } else {
            None
        };
        match key.as_str() {
            "--url" => {
                url = val;
                i += 2;
            }
            "--hwnd" => {
                hwnd = val;
                i += 2;
            }
            "--quit-file" => {
                quit_file = val;
                i += 2;
            }
            "--ctl" => {
                ctl_file = val;
                i += 2;
            }
            "--x" => {
                x = val.and_then(|v| v.parse().ok());
                i += 2;
            }
            "--y" => {
                y = val.and_then(|v| v.parse().ok());
                i += 2;
            }
            "--width" => {
                width = val.and_then(|v| v.parse().ok());
                i += 2;
            }
            "--height" => {
                height = val.and_then(|v| v.parse().ok());
                i += 2;
            }
            "--design-w" => {
                design_w = val.and_then(|v| v.parse().ok());
                i += 2;
            }
            "--version" => {
                // 从包版本取，别手写：上一版这里硬编码 1.0.0，升版本时会忘
                println!("tsf-ui-host {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            _ => {
                i += 1;
            }
        }
    }

    match url {
        Some(url) => Ok(HostArgs {
            url,
            hwnd,
            quit_file,
            ctl_file,
            x,
            y,
            width: width.unwrap_or(960.0),
            height: height.unwrap_or(540.0),
            // 没传设计宽就当窗口本身就是设计尺寸（缩放 1），不至于把窗口缩成别的形状
            design_w: design_w.unwrap_or(width.unwrap_or(960.0)),
        }),
        None => Err("missing required argument: --url".to_string()),
    }
}

/// 把 panic 连同调用栈直接写进诊断日志。
///
/// <p>Rust 默认的 panic 只往 stderr 打一行，而宿主的 stderr 由客户端转存到它自己的
/// 数据目录——出问题的那台机器上，这行字很容易跟着进程一起消失。装了这个钩子之后
/// "宿主 panic" 和 "宿主被系统信号杀掉" 在日志上是两种可分辨的形状：前者有
/// {@code PANIC thread=… msg=…} 加一段栈，后者什么都没有、只剩系统 {@code .ips}。
///
/// <p>栈用 {@code Backtrace::force_capture()} 抓，不依赖 {@code RUST_BACKTRACE}——
/// 玩家机器上没人设这个环境变量，靠它等于永远拿不到栈。
fn install_panic_hook() {
    let fallback = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let bt = std::backtrace::Backtrace::force_capture();
        let at = info
            .location()
            .map(|l| format!("{}:{}", l.file(), l.line()))
            .unwrap_or_else(|| "<未知位置>".to_string());
        let msg = if let Some(s) = info.payload().downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "<非字符串 payload>".to_string()
        };
        note(&format!(
            "PANIC thread={} at={at} msg={msg}\n{bt}",
            std::thread::current().name().unwrap_or("<unnamed>")
        ));
        fallback(info);
    }));
}

/// 诊断用的落盘日志。
///
/// <p>宿主是 GUI 程序（Windows 上 `windows_subsystem = "windows"`），release 下没有控制台；
/// 而"窗口有没有挂到游戏上、退出时到底有没有交还前台"这件事只能看现场。诊断日志同时
/// 被客户端转存到 `config/tsf/uihost/host.log`，这里再写一份固定路径的副本，方便远程
/// 测试的人只发一个文件。
pub(crate) fn note(msg: &str) {
    use std::io::Write;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let path = diagnostic_log_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let _ = writeln!(f, "{stamp} {msg}");
    }
}

/// 诊断日志的落点。
///
/// <p>原来写 `temp_dir()`，在 macOS 上是 `/var/folders/xx/…/T/`——玩家和远程测试的人
/// 根本找不到，等于没日志。改成各平台的用户数据目录，路径固定、可预期，出问题只要
/// "把这个文件发过来"。
///
/// <p>macOS 刻意用 `~/Library/Application Support/TsfUiHost/`（不是 temp），Linux 按
/// XDG 落到 `$XDG_STATE_HOME` 或 `~/.local/state`，Windows 用 `%LOCALAPPDATA%`。
pub(crate) fn diagnostic_log_path() -> std::path::PathBuf {
    log_dir().join("host.log")
}

#[cfg(target_os = "macos")]
fn log_dir() -> std::path::PathBuf {
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from).unwrap_or_default();
    home.join("Library/Application Support/TsfUiHost")
}

#[cfg(target_os = "windows")]
fn log_dir() -> std::path::PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .or_else(|| std::env::var_os("APPDATA"))
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir())
        .join("TsfUiHost")
}

#[cfg(all(unix, not(target_os = "macos")))]
fn log_dir() -> std::path::PathBuf {
    let base = match std::env::var_os("XDG_STATE_HOME") {
        Some(v) => std::path::PathBuf::from(v),
        None => std::env::var_os("HOME")
            .map(std::path::PathBuf::from)
            .unwrap_or_default()
            .join(".local/state"),
    };
    base.join("TsfUiHost")
}

/// 从页面地址里取令牌（查询串里的 `t=`）。取不到返回空串。
///
/// <p>页面服务器的每个受保护入口都校验这个令牌，关窗接口也一样；宿主是拉页面的一方，
/// 令牌就在它拿到的地址里，不需要再问游戏要一次。
fn url_token(url: &str) -> String {
    for part in url.split(&['?', '&'][..]) {
        if let Some(v) = part.strip_prefix("t=") {
            return v.to_string();
        }
    }
    String::new()
}

/// ESC 关窗脚本。
///
/// <p>窗口是宿主管的，关闭键就该宿主管，不指望每一页（画布页、皮肤页、服务端下发页）
/// 各自去接一遍。用 `initialization_script` 注入，页面脚本之前就位，任何一页都自带。
///
/// <p>关窗走页面服务器已有的 `POST /close`：那条路径同时管宿主退出和游戏里的输入门。
/// 不用 `window.close()`——非脚本打开的窗口它关不掉，只能当兜底。
///
/// <p><b>令牌在按键那一刻现取</b>（`location.search` 里的 `t=`），不用建窗时烧进脚本的那份：
/// 宿主常驻之后同一个窗口会换页（每次 `openPage` 都带新令牌），烧死的那份一换页就过期，
/// ESC 会被页面服务器按无效令牌拒掉——表现是"这页按 ESC 关不掉"。
fn esc_close_script(token: &str) -> String {
    format!(
        r#"(function () {{
  if (window.__tsfEscClose) {{ return; }}
  window.__tsfEscClose = 1;
  var baked = {tok};
  function token() {{
    try {{
      var got = new URLSearchParams(location.search).get('t');
      if (got) {{ return got; }}
    }} catch (e) {{}}
    return baked;
  }}
  window.addEventListener('keydown', function (e) {{
    if (e.key !== 'Escape' && e.keyCode !== 27) {{ return; }}
    e.preventDefault();
    e.stopPropagation();
    try {{
      fetch('/close?t=' + encodeURIComponent(token()), {{ method: 'POST', keepalive: true }});
    }} catch (err) {{
      try {{ window.close(); }} catch (e2) {{}}
    }}
  }}, true);
}})();"#,
        tok = format!("{:?}", token)
    )
}

/// 取宿主自己的原生窗口句柄。
///
/// <p>走 raw-window-handle（Tauri 的传递依赖），三端一个入口，避免各自去猜
/// `hwnd()` / `ns_window()` 这类平台专用 API 的返回类型。取不到就 `Unknown`，
/// 上层只做跟随、不做从属关系。
fn host_handle(window: &tauri::WebviewWindow) -> platform::HostHandle {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let Ok(handle) = window.window_handle() else {
        return platform::HostHandle::Unknown;
    };
    match handle.as_raw() {
        RawWindowHandle::Win32(w) => platform::HostHandle::Win32(w.hwnd.get()),
        // AppKit 在 raw-window-handle 里给的是 NSView（不是 NSWindow），
        // 平台层用 `[view window]` 换出真正的窗口对象再挂 child。
        RawWindowHandle::AppKit(w) => platform::HostHandle::AppKit(w.ns_view.as_ptr() as isize),
        RawWindowHandle::Xlib(w) => platform::HostHandle::X11(w.window as u64),
        RawWindowHandle::Xcb(w) => platform::HostHandle::X11(w.window.get() as u64),
        _ => platform::HostHandle::Unknown,
    }
}

/// 退场只做一次：quit 线程与 `RunEvent::Exit` 是两条路，谁先到谁做，后到的直接返回。
///
/// <p>为什么必须只做一次：退场要动一次窗口可见性，重复跑等于对着已经隐藏的窗口再摆一次，
/// 白白多出几帧不确定状态。
static RETIRED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 走完退场（只下屏，不碰前台），再让调用方去退出进程。
///
/// <p>顺序见 {@link platform::retreat} 的注释：1.1.12 起前台一律不归宿主管——
/// 宿主只把自己从屏幕上摘掉，焦点回到游戏由游戏进程自己（`GLFW.glfwFocusWindow`）做。
///
/// @param app    应用句柄，用来取宿主窗口的本机句柄
/// @param game   游戏窗口标识（1.1.12 起只用于日志，不再参与前台交接）
/// @param reason 日志里用来说明是谁触发的（quit 信号 / RunEvent::Exit）
fn retire(app: &tauri::AppHandle, game: Option<&str>, reason: &str) {
    if RETIRED.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    let host = app
        .get_webview_window("main")
        .map(|w| host_handle(&w))
        .unwrap_or(platform::HostHandle::Unknown);
    note(&format!("退场({reason})：下屏，不碰前台"));
    let ok = platform::retreat(host, game.unwrap_or("0"));
    note(&format!(
        "退场完成 已下屏={}",
        if ok { 1 } else { 0 }
    ));
}

/// 点击穿透开关：网页检测到透明区域时调用，让鼠标穿透到游戏
#[tauri::command]
fn set_passthrough(window: tauri::WebviewWindow, ignore: bool) -> Result<(), String> {
    window
        .set_ignore_cursor_events(ignore)
        .map_err(|e| e.to_string())
}

/// 按"窗口逻辑宽 ÷ 设计宽"设置 WebView 缩放。
///
/// <p>WebView 的 zoom 就是浏览器缩放：设成 z 之后，页面看到的 viewport 变成
/// 窗口逻辑宽 ÷ z 个 CSS 像素。取 z = 逻辑宽 / 设计宽，viewport 就恒等于设计宽，
/// 页面按设计尺寸排版、由内核缩到窗口里——和"游戏里打开的一层界面"是同一件事。
///
/// <p>WebView2 只接受 0.25~5，越界会被拒绝，所以先夹再设，并留下日志便于对账。
fn apply_zoom(window: &tauri::WebviewWindow, logical_w: f64, design_w: f64) {
    if !(logical_w > 0.0) || !(design_w > 0.0) {
        return;
    }
    let zoom = (logical_w / design_w).clamp(0.25, 5.0);
    match window.set_zoom(zoom) {
        Ok(()) => note(&format!(
            "页面缩放 zoom={zoom:.3} 逻辑宽={logical_w:.0} 设计宽={design_w:.0}"
        )),
        Err(e) => note(&format!("设置页面缩放失败 zoom={zoom:.3}: {e}")),
    }
}

/// 执行一条常驻控制命令（见 `--ctl` 那段注释）。
///
/// @param app    应用句柄
/// @param game   游戏窗口标识；无跟随模式为 `None`
/// @param want   共享的"该不该出现在屏幕上"
/// @param design 共享的当前页面设计宽（f64 的位模式）
/// @param body   命令本体，形如 `show<TAB>地址<TAB>x<TAB>y<TAB>宽<TAB>高<TAB>设计宽`
fn run_ctl(
    app: &tauri::AppHandle,
    game: Option<&str>,
    want: &Arc<AtomicBool>,
    design: &Arc<AtomicU64>,
    body: &str,
) {
    let (cmd, arg) = body.split_once('\t').unwrap_or((body, ""));
    match cmd {
        "hide" => {
            // 先落旗标再下屏：跟随线程每 40ms 会看一眼这个旗标，先把"不该显示"钉住，
            // 免得它下一轮又把窗口 show 回来。
            want.store(false, Ordering::SeqCst);
            match game {
                Some(game) => {
                    note("收到 hide：先下屏，再交还前台（进程常驻）");
                    let host = app
                        .get_webview_window("main")
                        .map(|w| host_handle(&w))
                        .unwrap_or(platform::HostHandle::Unknown);
                    let ok = platform::retreat(host, game);
                    note(&format!(
                        "hide 完成 已下屏={}",
                        if ok { 1 } else { 0 }
                    ));
                }
                None => {
                    if let Some(w) = app.get_webview_window("main") {
                        let _ = w.hide();
                    }
                    note("收到 hide：无跟随模式，直接隐藏");
                }
            }
        }
        "show" => {
            let f: Vec<&str> = arg.split('\t').collect();
            let url = f.first().copied().unwrap_or("");
            let w: f64 = f.get(3).and_then(|v| v.parse().ok()).unwrap_or(960.0);
            let h: f64 = f.get(4).and_then(|v| v.parse().ok()).unwrap_or(540.0);
            let dw: f64 = f.get(5).and_then(|v| v.parse().ok()).unwrap_or(w);
            design.store(dw.to_bits(), Ordering::SeqCst);
            want.store(true, Ordering::SeqCst);
            let Some(win) = app.get_webview_window("main") else {
                note("收到 show：宿主窗口不在了");
                return;
            };
            // 先改尺寸与缩放，再换页：新页面加载完就已经是目标版面，
            // 不会出现"旧尺寸的一帧新页面再跳大小"。
            let _ = win.set_size(tauri::LogicalSize::new(w, h));
            apply_zoom(&win, w, dw);
            match url.parse::<Url>() {
                Ok(u) => {
                    if let Err(e) = win.navigate(u) {
                        note(&format!("换页失败: {e}"));
                    }
                }
                Err(e) => note(&format!("换页地址无效: {e}")),
            }
            // 初始化脚本不保证每次导航都重注，换页后主动补一次：
            // 保证复用窗口上的 ESC 带的是**这一页**的令牌。
            let _ = win.eval(&esc_close_script(&url_token(url)));
            // 无跟随模式（没传 --hwnd）没有跟随线程替我们 show，这里自己显示一次
            if game.is_none() {
                let _ = win.show();
                let _ = win.set_focus();
            }
            note(&format!(
                "收到 show：换页并显示 w={w:.0} h={h:.0} 设计宽={dw:.0}"
            ));
        }
        "die" => {
            want.store(false, Ordering::SeqCst);
            note("收到 die：退场后退出");
            retire(app, game, "die");
            app.exit(0);
        }
        other => note(&format!("未知控制命令: {other}")),
    }
}

fn main() {
    // 先装钩子再碰别的东西：后面任何一步（解析参数、解压、创建窗口、objc 调用）
    // 出错都能在固定路径的 host.log 里留下现场，而不是只在 stderr 打一行就没了。
    install_panic_hook();
    // 只记开关名，不记值——--url 里带页面令牌，写进日志等于把令牌抄在磁盘上
    let switches = std::env::args()
        .skip(1)
        .filter(|a| a.starts_with("--"))
        .collect::<Vec<_>>()
        .join(",");
    note(&format!(
        "宿主启动 pid={} ver={} os={} arch={} 参数=[{switches}]",
        std::process::id(),
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH
    ));
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    };

    let HostArgs {
        url,
        hwnd,
        quit_file,
        ctl_file,
        x,
        y,
        width,
        height,
        design_w,
    } = args;

    // 常驻宿主的两个共享开关（跟随线程与控制线程都要看）：
    // want_visible = 现在该不该出现在屏幕上；design = 当前页面的排版设计宽。
    // 页面开关只改这两个值，窗口本身始终存在——不创建、不销毁。
    let want_visible = Arc::new(AtomicBool::new(true));
    let design = Arc::new(AtomicU64::new(design_w.to_bits()));
    let follow_want = want_visible.clone();
    let follow_design = design.clone();

    // 退出时要把前台还给游戏窗口，所以句柄在 setup 之外也留一份
    let handback_hwnd = hwnd.clone();
    // ESC 关窗脚本：令牌从页面地址里取，注入到页面脚本之前
    let esc_script = esc_close_script(&url_token(&url));

    let app = tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![set_passthrough])
        .setup(move |app| {
            // macOS 裸二进制默认是后台程序，先升格成前台 App 再建窗口
            #[cfg(target_os = "macos")]
            platform::macos::prepare_app();

            let parsed: Url = url.parse()?;
            let window = WebviewWindowBuilder::new(app, "main", WebviewUrl::External(parsed))
                .title("TsfUiHost")
                .initialization_script(&esc_script)
                .inner_size(width, height)
                .resizable(false)
                // 沉浸形态：无边框、透明、不进任务栏。
                //
                // 这里**不用 always_on_top**：那是 TOPMOST，会盖住所有程序（切到浏览器也压着）。
                // 要的语义是"游戏窗口的一层从属界面"，靠 platform::attach 的 owner/child/transient
                // 关系实现，由窗口管理器负责层级与"跟游戏一起最小化"。
                //
                // 也**先不显示**：等跟随线程算好坐标、摆到位再 show，否则会先在系统默认位置
                // （左上角/层叠位）闪一两帧再跳到屏幕正中。
                .decorations(false)
                .transparent(true)
                .skip_taskbar(true)
                .visible(false)
                .build()?;

            // 整体等比缩放：页面按 design_w 排版，窗口只有 width 宽，两者之比就是缩放倍数。
            //
            // 为什么不在页面里用 CSS transform/zoom：那会把 vh、position:fixed 这些
            // 视口单位全部算错（缩放后的 100vh 不是窗口高），每一页都得改一遍。
            // WebView 自己的 zoom 等价于浏览器缩放：viewport 变成 design_w 那么宽，
            // vh/vw/百分比全部照旧成立，页面一行代码都不用动。
            apply_zoom(&window, width, design_w);

            // 建窗即定位：位置由客户端主线程从游戏窗口读到后传进来。
            // set_position 是物理像素，和后面跟随线程用的是同一套坐标系，不会因为
            // builder 的 logical/physical 差异在高 DPI 下偏一段。
            if let (Some(px), Some(py)) = (x, y) {
                let _ = window.set_position(PhysicalPosition::new(px, py));
            }

            let host = host_handle(&window);
            // 先把窗口换成 nonactivating panel（仅 mac 有实现），再定层级关系：
            // 换类要在窗口第一次上屏之前做完，否则会先以普通窗口闪一帧并抢一次前台。
            platform::make_nonactivating_panel(host);
            // mac 上客户端传的 x/y 是 GLFW 的屏幕点坐标，和宿主要的物理像素不是一个单位。
            // 这平台干脆不带初值：交给跟随线程用 CoreGraphics 的点位自己算首帧位置，
            // 比把它的点当成物理像素摆一遍再纠正更准（窗口此时还藏着，不会看到中间帧）。
            #[cfg(target_os = "macos")]
            let initial = None;
            #[cfg(not(target_os = "macos"))]
            let initial = x.zip(y);

            match hwnd.clone() {
                Some(game) => {
                    // 先定层级关系，再让跟随线程 show + 抢焦点。
                    // 顺序不能反：层级/从属关系先落定，抬前台那一下才落在正确的层上。
                    platform::attach(host, &game);
                    follow::spawn(
                        window.app_handle().clone(),
                        Some(game),
                        host,
                        initial,
                        follow_design,
                        follow_want,
                    );
                }
                None => {
                    // 没传游戏窗口句柄：不跟随，居中显示即可
                    let _ = window.center();
                    let _ = window.show();
                }
            }
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building TsfUiHost");

    // 协作退出：游戏侧写信号文件，宿主自己收尾（先交还前台再退）。
    //
    // 为什么不用 WM_CLOSE / taskkill：实测这扇无边框窗口对 WM_CLOSE 完全不理——发了
    // 四秒都不退，RunEvent::Exit 也不触发；进程只能被强杀，而强杀没有退出收尾，
    // 前台就烂在一扇已经消失的窗口上，游戏那边表现成"点不动、过会儿才活"。
    if let Some(path) = quit_file {
        let quit_path = std::path::PathBuf::from(path);
        let quit_hwnd = handback_hwnd.clone();
        let handle = app.handle().clone();
        std::thread::spawn(move || loop {
            if quit_path.exists() {
                let _ = std::fs::remove_file(&quit_path);
                note("收到 quit 信号，退场后退出");
                retire(&handle, quit_hwnd.as_deref(), "quit");
                handle.exit(0);
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(30));
        });
    }

    // 前台交还必须在进程真正退出之前做，而且只能由宿主自己做：
    // 宿主是当前前台的属主，只有它的 SetForegroundWindow 一定被系统接受。
    // 放在游戏侧事后去抢会被前台锁拒绝，那段时间游戏收不到鼠标消息——
    // 玩家看到的就是"界面关了，游戏里点不动，过一会儿自己又好了"。
    //
    // 而且不能只"还前台"就完：窗口的销毁本身也会把激活从游戏身上带走一瞬，
    // 所以退场统一走 retire（先下屏 → 还前台 → 确认前台已到游戏）。
    // 常驻控制：游戏侧写「序号 TAB 命令 TAB 参数」，这里 30ms 看一眼执行。
    //
    // 命令只有三条，语义刻意压到最小：
    //   show 换页并显示（窗口复用，不新建）
    //   hide 下屏并把前台还给游戏（进程留着）
    //   die  走完整退场后退出进程（只在游戏自己退出时用）
    //
    // 用序号而不是"文件存在与否"：同一个文件被连续写多次，靠内容变化判断才不会漏掉
    // 紧接着的第二次开页；用存在性判断的话，中间那次关闭会被下一次打开直接吞掉。
    if let Some(path) = ctl_file {
        let ctl_path = std::path::PathBuf::from(path);
        let ctl_hwnd = handback_hwnd.clone();
        let handle = app.handle().clone();
        let want = want_visible.clone();
        let design_now = design.clone();
        std::thread::spawn(move || {
            let mut last_seq: u64 = 0;
            loop {
                if let Ok(text) = std::fs::read_to_string(&ctl_path) {
                    if let Some((seq, body)) = text.trim_end().split_once('\t') {
                        if let Ok(seq) = seq.trim().parse::<u64>() {
                            if seq > last_seq {
                                last_seq = seq;
                                run_ctl(&handle, ctl_hwnd.as_deref(), &want, &design_now, body);
                            }
                        }
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(30));
            }
        });
    }

    note("run 开始");
    app.run(move |_app, event| {
        if let tauri::RunEvent::Exit = event {
            note("RunEvent::Exit 到达");
            retire(_app, handback_hwnd.as_deref(), "exit");
        }
    });
}
