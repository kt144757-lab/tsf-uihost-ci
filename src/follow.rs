// 跟随线程：每 40ms 读取游戏窗口真实可视边界，把宿主外框居中对齐并跟随
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tauri::{AppHandle, Manager, PhysicalPosition};

use crate::platform::{self, GameState, HostHandle};

/// 跟随轮询间隔。100ms 的时候拖动游戏窗口，宿主是"追着跳"的；40ms 才跟得上手。
/// 每次轮询只有一次 DWM/GetWindowRect，代价可以忽略。
const POLL_MS: u64 = 40;

/// 位置收敛容差（物理像素）。窗口刚建时 `outer_size` 会因为 DPI/边框还没稳定而
/// 差一两像素，不做容差就会连续 set_position，看起来就是"窗口在原地抖几下"。
const POS_EPSILON: i32 = 2;

/// 启动跟随线程。
///
/// <p>宿主窗口在 `main` 里是以 `visible(false)` 建的，**由这里负责每一次 show**：
/// 先在游戏窗口里居中对齐，再显示、再抢焦点。这样从创建到出现，画面里不会出现
/// 位于左上角或系统默认位置的中间帧。
///
/// <p>宿主常驻之后，"显示"这件事有两条来源：第一次建窗，和游戏侧下发的
/// `show` 控制命令。统一收在 `want` 这个旗标上——线程自己不去判断该不该显示，
/// 只忠实执行"旗标说显示且当前藏着，就摆好位置再显示"。
///
/// @param app      应用句柄
/// @param hwnd     游戏原生窗口句柄；`None` 表示不跟随（`main` 已自行居中显示）
/// @param host     宿主自己的原生窗口句柄，用于挂从属关系后抢焦点
/// @param initial  建窗时已经摆好的位置；有值就把它当"上一次位置"，首帧不再重复移动
/// @param design   当前页面的排版设计宽（f64 位模式）。换页改尺寸时要跟着变，
///                 这里每轮都读，变了就重算缩放
/// @param want     现在该不该出现在屏幕上。false 时窗口保持隐藏（进程留着）
pub fn spawn(
    app: AppHandle,
    hwnd: Option<String>,
    host: HostHandle,
    initial: Option<(i32, i32)>,
    design: Arc<AtomicU64>,
    want: Arc<AtomicBool>,
) {
    let Some(hwnd) = hwnd else {
        // 没有游戏窗口句柄：不跟随，窗口保持普通独立形态
        return;
    };

    std::thread::spawn(move || {
        // 缓存上一次物理位置，只有变化时才移动，避免重复调用
        let mut last: Option<(i32, i32)> = initial;
        let mut shown = false;
        // 只用于日志措辞：区分"第一次显示"和"最小化之后恢复"，排查时这两件事的现场差别很大
        let mut ever_shown = false;
        // 上一次的页面缩放。窗口被拖到另一块不同 DPI 的屏上时，同一块物理像素对应的
        // 逻辑宽度会变，缩放必须跟着重算，否则界面相对窗口又变大/变小。
        // 初值给 NaN，第一轮必定算一次并落定。
        let mut last_zoom = f64::NAN;
        // 上一次用的设计宽。换页改了版面宽度（小窗→全屏）时必须强制重算缩放，
        // 否则两页设计宽不同却沿用旧缩放，页面会按错的宽度排版。
        let mut last_design = f64::NAN;
        // 轮次计数：层级维护不需要每轮都做，按轮次分频
        let mut tick: u32 = 0;

        loop {
            let design_w = f64::from_bits(design.load(Ordering::SeqCst));
            let want_shown = want.load(Ordering::SeqCst);
            if !(last_design.is_finite() && (last_design - design_w).abs() < 0.5) {
                last_design = design_w;
                last_zoom = f64::NAN;
            }
            // 屏幕缩放：mac 的 CoreGraphics 给的是"点"，要换成物理像素；Windows/Linux 不关心。
            // 取宿主窗口自己的 scale——它就在游戏窗口上面，必然是同一块屏，比另找主屏准。
            let scale = app
                .get_webview_window("main")
                .and_then(|w| w.scale_factor().ok())
                .unwrap_or(1.0);
            tick = tick.wrapping_add(1);
            match platform::inspect(&hwnd, scale) {
                GameState::Unsupported => {
                    // 平台读不到游戏窗口（如 Wayland 会话里拿不到 X11 窗口号）：
                    // 放弃跟随，但先把窗口摆到当前屏幕正中再显示，别让它停在系统给的默认角落
                    crate::note(&format!("读不到游戏窗口状态，放弃跟随 game={hwnd}"));
                    if want_shown {
                        if let Some(win) = app.get_webview_window("main") {
                            let _ = win.center();
                            let _ = win.show();
                            // mac 不能用 Tauri 的 set_focus：内部会 activateIgnoringOtherApps 抢前台。
                            // 拿键盘交给 platform::activate（nonactivating panel 自己取 key）。
                            #[cfg(not(target_os = "macos"))]
                            let _ = win.set_focus();
                        }
                        // AppKit 只认主线程：窗口层级的改动必须回主线程做
                        let g = hwnd.clone();
                        let _ = app.run_on_main_thread(move || platform::activate(host, &g));
                    }
                    return;
                }
                GameState::Gone => {
                    // 游戏窗口已销毁：退出整个宿主进程，防孤儿
                    crate::note("游戏窗口已消失，宿主自退");
                    app.exit(0);
                    return;
                }
                GameState::Minimized => {
                    if let Some(win) = app.get_webview_window("main") {
                        if shown {
                            let _ = win.hide();
                            shown = false;
                            crate::note("游戏最小化，宿主隐藏");
                        }
                    }
                }
                GameState::Valid(game) => {
                    let Some(win) = app.get_webview_window("main") else {
                        std::thread::sleep(Duration::from_millis(POLL_MS));
                        continue;
                    };

                    // 宿主外框物理尺寸（含系统边框），与目标真实可视边界做居中
                    let outer = match win.outer_size() {
                        Ok(s) => s,
                        Err(_) => {
                            std::thread::sleep(Duration::from_millis(POLL_MS));
                            continue;
                        }
                    };

                    // 外框在目标可视区内居中；超出时 saturating 自然贴边
                    let x = game.x + (game.width.saturating_sub(outer.width) as i32) / 2;
                    let y = game.y + (game.height.saturating_sub(outer.height) as i32) / 2;

                    let moved = match last {
                        Some((lx, ly)) => {
                            (x - lx).abs() > POS_EPSILON || (y - ly).abs() > POS_EPSILON
                        }
                        None => true,
                    };
                    if moved {
                        let _ = win.set_position(PhysicalPosition::new(x, y));
                        last = Some((x, y));
                    }

                    // DPI 跟随：物理尺寸 ÷ 系统缩放 = 逻辑宽，再除以设计宽就是该有的缩放。
                    // 放在第一次 show 之前算：窗口还藏着时设缩放不会闪一下。
                    // 之后只在真的变了才下发，40ms 一轮不至于一直往主线程抛消息。
                    if design_w > 0.0 {
                        if let Ok(sf) = win.scale_factor() {
                            if sf > 0.0 {
                                let z = (outer.width as f64 / sf / design_w).clamp(0.25, 5.0);
                                let changed = !last_zoom.is_finite() || (last_zoom - z).abs() > 0.02;
                                if changed && win.set_zoom(z).is_ok() {
                                    last_zoom = z;
                                    crate::note(&format!(
                                        "跟随缩放 zoom={z:.3} 外框宽={} dpi={sf:.2} 设计宽={design_w:.0}",
                                        outer.width
                                    ));
                                }
                            }
                        }
                    }

                    if !want_shown {
                        // 页面已关：只隐藏，**不销毁窗口**。
                        // 位置和缩放照常算完（下面那段不分显示与否），下次 show 时
                        // 窗口已经在正确的位置和版面上，不用再挪一次。
                        if shown {
                            let _ = win.hide();
                            shown = false;
                            crate::note("页面已关，宿主隐藏（进程常驻，窗口未销毁）");
                        }
                    } else if !shown {
                        // 位置先落地再显示：第一次 show 出来的那一帧就在正确位置
                        let _ = win.show();
                        // mac 不能用 Tauri 的 set_focus：内部会 activateIgnoringOtherApps 抢前台。
                        // 拿键盘交给 platform::activate（nonactivating panel 自己取 key）。
                        #[cfg(not(target_os = "macos"))]
                        let _ = win.set_focus();
                        // AppKit 只认主线程：取 key、改层级都要回主线程做
                        let g = hwnd.clone();
                        let _ = app.run_on_main_thread(move || platform::activate(host, &g));
                        shown = true;
                        // 首帧与"最小化后恢复"分开记：前者能看出有没有停在左上角再挪过来，
                        // 后者能看出 minimize 跟随有没有真的走完一轮。
                        crate::note(&format!(
                            "{} 位置=({x},{y}) 外框={}x{} 游戏=({},{} {}x{})",
                            if ever_shown { "游戏恢复，宿主重新显示" } else { "首帧显示" },
                            outer.width,
                            outer.height,
                            game.x,
                            game.y,
                            game.width,
                            game.height
                        ));
                        ever_shown = true;
                    }

                    // 层级维护（仅 mac 有实际动作）：前台是游戏或自己就压在游戏上，
                    // 切到浏览器/桌面就降回普通层，不压别人。160ms 一次足够——
                    // 人手切 App 比这慢得多，而每轮都派主线程任务不值当。
                    if tick % 4 == 0 {
                        let g = hwnd.clone();
                        let _ =
                            app.run_on_main_thread(move || platform::sync_frontmost(host, &g));
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(POLL_MS));
        }
    });
}
