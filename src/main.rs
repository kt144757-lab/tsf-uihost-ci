// release 下不弹控制台窗口
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod follow;
mod platform;

use tauri::webview::WebviewWindowBuilder;
use tauri::{Manager, Url, WebviewUrl};

/// 宿主启动参数，由 mod 通过命令行传入
struct HostArgs {
    url: String,
    hwnd: Option<String>,
    width: f64,
    height: f64,
}

fn parse_args() -> Result<HostArgs, String> {
    let args: Vec<String> = std::env::args().collect();
    let mut url: Option<String> = None;
    let mut hwnd: Option<String> = None;
    let mut width: Option<f64> = None;
    let mut height: Option<f64> = None;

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
            "--width" => {
                width = val.and_then(|v| v.parse().ok());
                i += 2;
            }
            "--height" => {
                height = val.and_then(|v| v.parse().ok());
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
            width: width.unwrap_or(960.0),
            height: height.unwrap_or(540.0),
        }),
        None => Err("missing required argument: --url".to_string()),
    }
}

/// 点击穿透开关：网页检测到透明区域时调用，让鼠标穿透到游戏
#[tauri::command]
fn set_passthrough(window: tauri::WebviewWindow, ignore: bool) -> Result<(), String> {
    window
        .set_ignore_cursor_events(ignore)
        .map_err(|e| e.to_string())
}

fn main() {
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
        width,
        height,
    } = args;

    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![set_passthrough])
        .setup(move |app| {
            // macOS 裸二进制默认是后台程序，先升格成前台 App 再建窗口
            #[cfg(target_os = "macos")]
            platform::macos::prepare_app();

            let parsed: Url = url.parse()?;
            let window = WebviewWindowBuilder::new(app, "main", WebviewUrl::External(parsed))
                .title("TsfUiHost")
                .inner_size(width, height)
                .resizable(false)
                // 沉浸形态：无边框、透明、置顶、不进任务栏；打开即聚焦，让键盘输入进入界面
                .decorations(false)
                .transparent(true)
                .always_on_top(true)
                .skip_taskbar(true)
                .focused(true)
                .build()?;

            // 显式带到前台并聚焦：透明置顶窗口在部分系统上 builder 的 focused 标志不一定生效
            window.set_focus()?;

            // 启动跟随线程
            follow::spawn(window.app_handle().clone(), hwnd);
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running TsfUiHost");
}
