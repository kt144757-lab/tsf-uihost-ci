// 跟随线程：每 100ms 读取游戏窗口真实可视边界，把宿主外框居中对齐并跟随
use std::time::Duration;
use tauri::{AppHandle, Manager, PhysicalPosition};

use crate::platform::{self, GameState};

const POLL_MS: u64 = 100;

pub fn spawn(app: AppHandle, hwnd: Option<String>) {
    let Some(hwnd) = hwnd else {
        // 没有游戏窗口句柄：不跟随，窗口保持普通独立形态
        return;
    };

    std::thread::spawn(move || {
        // 缓存上一次物理位置，只有变化时才移动，避免重复调用
        let mut last: Option<(i32, i32)> = None;
        let mut hidden = false;

        loop {
            match platform::inspect(&hwnd) {
                GameState::Unsupported => {
                    // 平台读不到游戏窗口（如 Wayland 会话里拿不到 X11 窗口号）：
                    // 放弃跟随，但先把窗口摆到当前屏幕正中，别让它停在系统给的默认角落
                    if let Some(win) = app.get_webview_window("main") {
                        let _ = win.center();
                    }
                    return;
                }
                GameState::Gone => {
                    // 游戏窗口已销毁：退出整个宿主进程，防孤儿
                    app.exit(0);
                    return;
                }
                GameState::Minimized => {
                    if let Some(win) = app.get_webview_window("main") {
                        if !hidden {
                            let _ = win.hide();
                            hidden = true;
                        }
                    }
                }
                GameState::Valid(game) => {
                    let Some(win) = app.get_webview_window("main") else {
                        std::thread::sleep(Duration::from_millis(POLL_MS));
                        continue;
                    };

                    if hidden {
                        let _ = win.show();
                        hidden = false;
                    }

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

                    let target = Some((x, y));
                    if target != last {
                        let _ = win.set_position(PhysicalPosition::new(x, y));
                        last = target;
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(POLL_MS));
        }
    });
}
